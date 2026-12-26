//! Reads always operate on an immutable rendition. A preferred revision can
//! change without changing the byte coordinates of a saved annotation.
use super::*;
use rusqlite::functions::FunctionFlags;
use std::collections::{HashMap, HashSet};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use unicode_segmentation::UnicodeSegmentation;
use sanxiu_core::coords::is_grapheme_boundary;

const SUMMARY: &str = "SELECT s.id,r.id,
    coalesce((SELECT e.request FROM events e WHERE e.source=s.id AND e.revision=r.id AND e.undone=0 ORDER BY e.seq DESC LIMIT 1),''),
    coalesce(nullif(s.title,''),r.title),r.author,r.platform,r.published,r.url,r.scope,r.preview,
    coalesce((SELECT e.note FROM events e WHERE e.source=s.id AND e.undone=0 AND length(e.note)>0 ORDER BY e.seq DESC LIMIT 1),''),
    coalesce((SELECT e.created FROM events e WHERE e.source=s.id AND e.revision=r.id AND e.undone=0 ORDER BY e.seq DESC LIMIT 1),r.created),
    r.missing,r.saved,(SELECT count(*) FROM visible v WHERE v.source=s.id),
    s.state,s.archived,s.trashed,CASE WHEN s.reading=r.id THEN s.block ELSE 0 END,
    CASE WHEN s.reading=r.id THEN s.pos ELSE 0 END
    FROM sources s CROSS JOIN visible r ON r.source=s.id";
// Delivery of a deferred image creates a new revision of an older event.
// Given equal completeness, prefer the most recently collected text.
const BEST: &str = "SELECT v.id FROM visible v WHERE v.source=s.id
    ORDER BY EXISTS(SELECT 1 FROM events e WHERE e.source=v.source AND e.revision=v.id AND e.undone=0) DESC,
             v.score DESC,
             (SELECT e.seq FROM events e WHERE e.source=v.source AND e.revision=v.id AND e.undone=0 ORDER BY e.seq DESC LIMIT 1) DESC,
             v.seq DESC LIMIT 1";
fn summary(row: &rusqlite::Row<'_>) -> rusqlite::Result<Summary> {
    Ok(Summary {
        source_id: row.get(0)?,
        revision_id: row.get(1)?,
        request_id: row.get(2)?,
        title: row.get(3)?,
        author: row.get(4)?,
        platform: row.get(5)?,
        published: row.get(6)?,
        url: row.get(7)?,
        scope: row.get(8)?,
        preview: row.get(9)?,
        note: row.get(10)?,
        saved_at: row.get(11)?,
        missing_images: row.get(12)?,
        saved_images: row.get(13)?,
        versions: row.get(14)?,
        state: row.get(15)?,
        archived: row.get(16)?,
        trashed: row.get(17)?,
        block: row.get(18)?,
        offset: row.get(19)?,
        hit: None,
    })
}
fn preferred() -> String {
    format!(
        "coalesce((SELECT v.id FROM visible v WHERE v.source=s.id AND v.id=s.reading),({BEST}))"
    )
}
fn get_summary(db: &Connection, source: &str, revision: Option<&str>) -> Result<Summary> {
    let stmt = format!(
        "{SUMMARY} WHERE s.id=?1 AND r.id=coalesce(?2,{})",
        preferred()
    );
    db.query_row(&stmt, params![source, revision], summary)
        .optional()?
        .ok_or_else(absent)
}
fn get_article(
    db: &Connection,
    source: &str,
    revision: Option<&str>,
    store: &CaptureStore,
    cancelled: Option<&AtomicBool>,
) -> Result<(Article, HashMap<String, PathBuf>)> {
    let check = || {
        if cancelled.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            Err(invalid("reading cancelled"))
        } else {
            Ok(())
        }
    };
    check()?;
    let mut summary = get_summary(db, source, revision)?;
    let mut input = ingest::payload(db, &summary.revision_id)?;
    let blobs = store.blobs()?;
    let mut images = HashMap::new();
    let mut slots =
        db.prepare_cached("SELECT 1 FROM images WHERE revision=?1 AND slot=?2 AND hash=?3")?;
    for (i, b) in input.blocks.iter_mut().enumerate() {
        if b.image.is_empty() {
            continue;
        }
        check()?;
        if slots.exists(params![summary.revision_id, i, b.image])?
            && (images.contains_key(&b.image) || blobs.verify_blob(&b.image)?)
        {
            images
                .entry(b.image.clone())
                .or_insert_with(|| blobs.path_for(&b.image));
        } else {
            b.image.clear();
            summary.saved_images = summary.saved_images.saturating_sub(1);
            summary.missing_images += 1;
        }
    }
    let notes = db
        .prepare("SELECT note FROM events WHERE source=? AND note<>'' AND undone=0 ORDER BY seq")?
        .query_map([source], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut projects: Vec<String> = db
        .prepare("SELECT project FROM projects WHERE source=? ORDER BY project")?
        .query_map([source], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<_>>()?;
    if !projects.is_empty() {
        retain_study_projects(&store.vault, &mut projects)?;
    }
    check()?;
    Ok((
        Article {
            summary,
            blocks: input.blocks,
            gaps: input.gaps,
            notes,
            projects,
        },
        images,
    ))
}
const STUDY: &str = "SELECT 1 FROM nodes s JOIN nodes p ON s.parent_id=p.id
    WHERE p.kind='project' AND s.kind='study_sources' AND p.deleted=0 AND s.deleted=0 AND (s.id=?1 OR p.id=?1)";

fn valid_study_projects(vault: &Path) -> Result<Option<HashSet<String>>> {
    if vault.join("FORMAT").is_file() {
        let view = crate::file_library::fast::FastView::open(vault)?;
        let mut valid = HashSet::new();
        if let Some(nodes) = view.directory()["nodes"].as_array() {
            let live_projects: HashSet<&str> = nodes
                .iter()
                .filter(|p| p["kind"] == "project" && p["deleted"] == 0)
                .filter_map(|p| p["id"].as_str())
                .collect();
            for s in nodes {
                if s["kind"] == "study_sources"
                    && s["deleted"] == 0
                    && let Some(parent_id) = s["parent_id"].as_str()
                    && live_projects.contains(parent_id)
                {
                    valid.insert(parent_id.to_owned());
                    if let Some(sid) = s["id"].as_str() {
                        valid.insert(sid.to_owned());
                    }
                }
            }
        }
        Ok(Some(valid))
    } else {
        Ok(None)
    }
}

fn study_project_exists(vault: &Path, project_id: &str) -> Result<bool> {
    if let Some(valid) = valid_study_projects(vault)? {
        Ok(valid.contains(project_id))
    } else if vault.join("library.sqlite").is_file() {
        Ok(sqlite(&vault.join("library.sqlite"), false)?
            .prepare(STUDY)?
            .exists([project_id])?)
    } else {
        Ok(false)
    }
}

fn retain_study_projects(vault: &Path, projects: &mut Vec<String>) -> Result<()> {
    if let Some(valid) = valid_study_projects(vault)? {
        projects.retain(|p| valid.contains(p));
    } else if vault.join("library.sqlite").is_file() {
        let main = sqlite(&vault.join("library.sqlite"), false)?;
        let mut valid = main.prepare(STUDY)?;
        projects.retain(|p| valid.exists([p]).unwrap_or(false));
    } else {
        projects.clear();
    }
    Ok(())
}

/// Map the folded match back to the original graphemes. In particular a
/// lowercase expansion cannot move a hit onto a different emoji or word.
fn find_hit(blocks: &[Block], query: &str) -> Option<Selection> {
    for (index, b) in blocks.iter().enumerate() {
        if b.kind == "gap" {
            continue;
        }
        let folded = b.text.to_lowercase();
        if !folded.contains(query) {
            continue;
        }
        if let Some(start) = folded.find(query)
            && (folded == b.text || b.text.is_ascii())
            && is_grapheme_boundary(&b.text, start)
            && is_grapheme_boundary(&b.text, start + query.len())
        {
            return Some(Selection {
                block: index,
                start,
                end: start + query.len(),
            });
        }
        let mut lower = String::new();
        let mut positions = Vec::new();
        for (i, s) in b.text.grapheme_indices(true) {
            positions.push((lower.len(), i));
            lower.push_str(&s.to_lowercase());
        }
        positions.push((lower.len(), b.text.len()));
        if let Some(start) = lower.find(query) {
            // A partial match inside a grapheme (e.g. a skin tone or a
            // lowercase expansion) still refers to one visible character.
            let left = positions.partition_point(|(byte, _)| *byte <= start) - 1;
            let right = positions.partition_point(|(byte, _)| *byte < start + query.len());
            return Some(Selection {
                block: index,
                start: positions[left].1,
                end: positions[right].1,
            });
        }
    }
    None
}
fn anchor_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Anchor> {
    let ranges: String = r.get(3)?;
    Ok(Anchor {
        id: r.get(0)?,
        source_id: r.get(1)?,
        revision_id: r.get(2)?,
        ranges: serde_json::from_str(&ranges).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(3, rusqlite::types::Type::Text, Box::new(e))
        })?,
        quote: r.get(4)?,
        comment: r.get(5)?,
        citation: r.get(6)?,
    })
}
const ANCHORS: &str = "SELECT a.id,r.source,a.revision,a.ranges,a.quote,a.comment,a.citation
    FROM anchors a JOIN revisions r ON r.id=a.revision";
pub(super) fn extract(blocks: &[Block], ranges: &[Selection]) -> Result<String> {
    if ranges.is_empty() || ranges.len() > 4096 {
        return Err(invalid("invalid selection size"));
    }
    let mut quote = String::new();
    let mut last = None;
    for range in ranges {
        let b = blocks.get(range.block).ok_or_else(absent)?;
        if range.start >= range.end
            || last.is_some_and(|l| l > (range.block, range.start))
            || b.kind == "gap"
            || !is_grapheme_boundary(&b.text, range.start)
            || !is_grapheme_boundary(&b.text, range.end)
        {
            return Err(invalid("invalid quote boundary · 请重选原句"));
        }
        if last.is_some() {
            quote.push('\n');
        }
        quote.push_str(b.text.get(range.start..range.end).ok_or_else(absent)?);
        last = Some((range.block, range.end));
    }
    if quote.trim().is_empty() {
        return Err(invalid("empty quote"));
    }
    Ok(quote)
}
pub(super) fn anchors(
    db: &Connection,
    source: Option<&str>,
    citation: Option<bool>,
) -> Result<Vec<Anchor>> {
    let sql = format!(
        "{ANCHORS} WHERE (?1 IS NULL OR r.source=?1) AND (?2 IS NULL OR a.citation=?2) ORDER BY r.seq,a.rowid"
    );
    let mut rows = db
        .prepare(&sql)?
        .query_map(params![source, citation], anchor_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.sort_by_key(|a| a.ranges.first().map(|r| (r.block, r.start)));
    Ok(rows)
}

impl CaptureStore {
    pub fn get(&self, source: &str, revision: Option<&str>) -> Result<Article> {
        self.read(|db| get_article(db, source, revision, self, None).map(|(article, _)| article))
    }

    /// Read and authenticate the current page under a single vault lease.
    /// A page switch can stop this work between files. Only verified local
    /// paths belonging to this revision are ever returned to the renderer.
    pub fn get_for_reading(
        &self,
        source: &str,
        revision: Option<&str>,
        cancelled: &AtomicBool,
    ) -> Result<(Article, HashMap<String, PathBuf>)> {
        self.read(|db| get_article(db, source, revision, self, Some(cancelled)))
    }
    pub fn revisions(&self, source: &str) -> Result<Vec<Summary>> {
        self.read(|db| {
            Ok(db
                .prepare(&format!("{SUMMARY} WHERE s.id=? ORDER BY r.seq DESC"))?
                .query_map([source], summary)?
                .collect::<rusqlite::Result<_>>()?)
        })
    }
    /// Return the last reading position even when new saves pushed it past
    /// the first page. Local navigation hints can be absent after restore.
    /// Only a live, unarchived in-progress edition may be opened.
    pub fn resume(&self, recent: &[String]) -> Result<Option<Summary>> {
        self.read(|db| {
            let sql=format!("{SUMMARY} WHERE s.trashed=0 AND s.archived=0 AND s.state='reading' AND s.reading=r.id AND r.scope<>'link'");
            let mut preferred = db.prepare(&format!("{sql} AND s.id=?1"))?;
            for id in recent.iter().take(20) {
                if let Some(row) = preferred.query_row([id], summary).optional()? {
                    return Ok(Some(row));
                }
            }
            Ok(db.query_row(&format!("{sql} ORDER BY s.last_event DESC LIMIT 1"), [], summary).optional()?)
        })
    }
    pub fn list(&self, filter: &Filter) -> Result<Vec<Summary>> {
        self.search(filter, None)
    }
    /// Cancellation interrupts SQLite even if a scan has produced no results.
    /// A cancelled page must not replace a newer one.
    pub fn list_cancellable(
        &self,
        filter: &Filter,
        cancelled: Arc<AtomicBool>,
    ) -> Result<Vec<Summary>> {
        self.search(filter, Some(cancelled))
    }
    fn search(&self, filter: &Filter, cancelled: Option<Arc<AtomicBool>>) -> Result<Vec<Summary>> {
        self.read(|db| self.search_page(db, filter, cancelled))
    }
    fn search_page(
        &self,
        db: &Connection,
        filter: &Filter,
        cancelled: Option<Arc<AtomicBool>>,
    ) -> Result<Vec<Summary>> {
        let stop = || {
            cancelled
                .as_ref()
                .is_some_and(|c| c.load(Ordering::Acquire))
        };
        if stop() {
            return Ok(vec![]);
        }
        if let Some(token) = cancelled.clone() {
            db.progress_handler(1000, Some(move || token.load(Ordering::Acquire)))?;
        }
        if !filter.project.is_empty() && !study_project_exists(&self.vault, &filter.project)? {
            return Ok(vec![]);
        }
        let search = filter.query.trim().to_lowercase();
        let view = match filter.view.as_str() {
            "trash" => "s.trashed=1",
            "archived" => "s.trashed=0 AND s.archived=1",
            "all" | "titles" => "s.trashed=0",
            "link" => "s.trashed=0 AND r.scope='link'",
            "incomplete" => {
                "s.trashed=0 AND (r.scope IN ('partial','link','preview') OR r.missing>0)"
            }
            "read" | "reading" | "unread" => "s.trashed=0 AND s.archived=0 AND s.state=?1",
            "" | "inbox" if !search.is_empty() => "s.trashed=0",
            "" | "inbox" => "s.trashed=0 AND s.archived=0",
            _ => return Err(invalid("unknown capture filter")),
        };
        let history = if filter.history {
            String::new()
        } else {
            format!(" AND r.id={}", preferred())
        };
        // The connection is read-only and lives only for this request.
        // SQLite can map immutable text pages instead of reading each
        // overflow page separately on every body scan.
        if !search.is_empty() {
            db.execute_batch("PRAGMA mmap_size=268435456;")?;
        }
        // Use Unicode lowercase rather than SQLite's ASCII-only lower().
        let flags = FunctionFlags::SQLITE_UTF8
            | FunctionFlags::SQLITE_DETERMINISTIC
            | FunctionFlags::SQLITE_DIRECTONLY;
        let query = search.clone();
        db.create_scalar_function("contains_label", 1, flags, move |ctx| {
            Ok(ctx
                .get_raw(0)
                .as_str()
                .is_ok_and(|text| text.to_lowercase().contains(&query)))
        })?;
        // Restrict the first pass to the narrow headings index. Recheck
        // the selected revision, as another edition may have a new title.
        let title_only = filter.view == "titles";
        let fields = if title_only {
            "contains_label(title)"
        } else {
            "contains_label(title) OR contains_label(author)"
        };
        let header = if title_only {
            "(contains_label(s.title) OR contains_label(r.title))"
        } else {
            "(contains_label(s.title) OR contains_label(r.title) OR contains_label(r.author))"
        };
        let headings = format!(
            "s.id IN (SELECT id FROM sources WHERE contains_label(title)
                UNION SELECT source FROM revisions INDEXED BY headings WHERE {fields}) AND {header}"
        );
        // Match folded text once in physical order. Join only matching
        // sources back to the preferred revision and its display metadata.
        let matching_anchor = if filter.history {
            "av.id=r.id"
        } else {
            "av.source=s.id"
        };
        let body = format!(
            "s.id IN (
                SELECT source FROM revisions WHERE instr(folded,?4)>0
                UNION SELECT source FROM events WHERE undone=0 AND note<>'' AND contains_label(note)
                UNION SELECT av.source FROM anchors a JOIN revisions av ON av.id=a.revision
                    WHERE contains_label(a.comment) OR contains_label(a.quote)
                ) AND NOT {header} AND (instr(r.folded,?4)>0
                  OR EXISTS(SELECT 1 FROM events e WHERE e.source=s.id AND e.undone=0 AND contains_label(e.note))
                  OR EXISTS(SELECT 1 FROM anchors a JOIN revisions av ON av.id=a.revision
                     WHERE {matching_anchor} AND (contains_label(a.comment) OR contains_label(a.quote))))"
        );
        let limit = if filter.limit == 0 {
            100
        } else {
            filter.limit.min(2000)
        };
        let mut skip = filter.offset;
        let mut out = Vec::new();
        let first = if search.is_empty() {
            "1"
        } else {
            headings.as_str()
        };
        for clause in [first, &body] {
            let sql = format!(
                "{SUMMARY} WHERE {view} {history}
                    AND (?2='' OR r.platform=?2)
                    AND (?3='' OR EXISTS(SELECT 1 FROM projects p WHERE p.source=s.id AND p.project=?3))
                    AND {clause}
                    ORDER BY s.last_event DESC LIMIT ?5"
            );
            let mut stmt = db.prepare(&sql)?;
            let mut rows = stmt.query(params![
                filter.view,
                filter.platform,
                filter.project,
                search,
                skip.saturating_add(limit - out.len())
            ])?;
            while !stop() {
                let Some(row) = rows.next()? else {
                    break;
                };
                if skip > 0 {
                    skip -= 1;
                    continue;
                }
                let mut item = summary(row)?;
                if !search.is_empty() && clause != first {
                    let mut input = ingest::payload(db, &item.revision_id)?;
                    item.hit = find_hit(&input.blocks, &search);
                    // A saved comment belongs to its exact edition. A match
                    // must not select the same byte range in a later version.
                    if item.hit.is_none()
                        && let Some(a) = db
                            .query_row(
                                &format!(
                                    "{ANCHORS} WHERE r.source=?1 AND (?2=0 OR a.revision=?3)
                          AND (contains_label(a.comment) OR contains_label(a.quote))
                          ORDER BY a.rowid DESC LIMIT 1"
                                ),
                                params![item.source_id, filter.history, item.revision_id],
                                anchor_row,
                            )
                            .optional()?
                    {
                        if a.revision_id != item.revision_id {
                            item = get_summary(db, &a.source_id, Some(&a.revision_id))?;
                            input = ingest::payload(db, &item.revision_id)?;
                        }
                        if extract(&input.blocks, &a.ranges)? != a.quote {
                            return Err(invalid("quote unavailable · 请核对原句"));
                        }
                        item.hit = a.ranges.first().cloned();
                    }
                    if let Some(hit) = &item.hit {
                        let text = &input.blocks[hit.block].text;
                        let start = text[..hit.start]
                            .char_indices()
                            .rev()
                            .nth(38)
                            .map_or(0, |v| v.0);
                        item.preview = text[start..].chars().take(160).collect();
                    }
                }
                out.push(item);
            }
            if search.is_empty() || title_only || out.len() == limit || stop() {
                break;
            }
        }
        Ok(out)
    }
    fn annotate(
        &self,
        revision: &str,
        ranges: &[Selection],
        comment: &str,
        citation: bool,
    ) -> Result<Anchor> {
        let comment = ingest::clean(comment, 16384)?;
        self.write(|db| {
            let source = db
                .query_row("SELECT r.source FROM visible r JOIN sources s ON s.id=r.source WHERE r.id=? AND s.trashed=0 AND r.scope<>'link'", [revision], |r| {
                    r.get::<_, String>(0)
                })
                .optional()?
                .ok_or_else(absent)?;
            let copy = ingest::payload(db, revision)?;
            let quote = extract(&copy.blocks, ranges)?;
            if citation
                && ranges.windows(2).any(|pair| {
                    let (before, after) = (pair[0].block, pair[1].block);
                    before < after && copy.blocks[before + 1..after].iter().any(|b| b.kind == "gap")
                })
            {
                return Err(invalid("quote spans a gap · 选段跨过缺口，请分开引用"));
            }
            let id = uuid();
            db.execute(
                "INSERT INTO anchors VALUES(?,?,?,?,?,?,?)",
                params![id, revision, serde_json::to_string(ranges)?, quote, comment, citation, !citation],
            )?;
            Ok(Anchor {
                id,
                source_id: source,
                revision_id: revision.to_owned(),
                ranges: ranges.to_vec(),
                quote,
                comment,
                citation,
            })
        })
    }
    pub fn mark(&self, revision: &str, ranges: &[Selection], comment: &str) -> Result<Anchor> {
        self.annotate(revision, ranges, comment, false)
    }
    pub fn cite(&self, revision: &str, ranges: &[Selection]) -> Result<Anchor> {
        self.annotate(revision, ranges, "", true)
    }
    pub fn confirm_citation(&self, id: &str) -> Result<()> {
        self.modify(
            "UPDATE anchors SET confirmed=1 WHERE id=? AND citation=1",
            [id],
        )
    }
    pub fn marks(&self, source: &str) -> Result<Vec<Anchor>> {
        self.read(|db| anchors(db, Some(source), Some(false)))
    }
    pub fn citations(&self, source: &str) -> Result<Vec<Anchor>> {
        self.read(|db| anchors(db, Some(source), Some(true)))
    }
    pub fn remove_mark(&self, id: &str) -> Result<()> {
        self.modify("DELETE FROM anchors WHERE id=? AND citation=0", [id])
    }
    pub fn resolve(&self, id: &str) -> Result<(Article, Anchor)> {
        self.read(|db| {
            let a = db
                .query_row(&format!("{ANCHORS} WHERE a.id=?"), [id], anchor_row)
                .optional()?
                .ok_or_else(absent)?;
            let (article, _) = get_article(db, &a.source_id, Some(&a.revision_id), self, None)?;
            if article.summary.trashed || extract(&article.blocks, &a.ranges)? != a.quote {
                return Err(invalid("quote unavailable · 请核对原句"));
            }
            Ok((article, a))
        })
    }
    pub fn set_progress(
        &self,
        source: &str,
        state: &str,
        block: usize,
        offset: usize,
    ) -> Result<()> {
        self.progress(source, None, state, block, offset)
    }
    pub fn set_progress_at(
        &self,
        source: &str,
        revision: &str,
        state: &str,
        block: usize,
        offset: usize,
    ) -> Result<()> {
        self.progress(source, Some(revision), state, block, offset)
    }
    fn progress(
        &self,
        source: &str,
        revision: Option<&str>,
        state: &str,
        block: usize,
        offset: usize,
    ) -> Result<()> {
        self.write(|db| {
            let summary = get_summary(db, source, revision)?;
            let input = ingest::payload(db, &summary.revision_id)?;
            if !(input.blocks.is_empty() && block == 0 && offset == 0
                || input
                    .blocks
                    .get(block)
                    .is_some_and(|b| is_grapheme_boundary(&b.text, offset)))
            {
                return Err(invalid("invalid reading position"));
            }
            let id = (state == "reading").then_some(summary.revision_id);
            db.execute(
                "UPDATE sources SET state=?,reading=?,block=?,pos=? WHERE id=?",
                params![state, id, block, offset, source],
            )?;
            Ok(())
        })
    }
    fn modify(&self, sql: &str, args: impl rusqlite::Params) -> Result<()> {
        self.write(|db| {
            if db.execute(sql, args)? == 0 {
                Err(absent())
            } else {
                Ok(())
            }
        })
    }
    /// Show only explicit neighbours. A link from A to B says nothing about
    /// C, and never changes which revision a citation in a note resolves to.
    pub fn related(&self, source: &str) -> Result<Vec<Summary>> {
        self.read(|db| {
            let sql = format!(
                "{SUMMARY} WHERE s.trashed=0 AND s.id IN (
                    SELECT right_id FROM related WHERE left_id=?1
                    UNION SELECT left_id FROM related WHERE right_id=?1
                ) AND r.id={} ORDER BY s.last_event DESC",
                preferred()
            );
            Ok(db
                .prepare(&sql)?
                .query_map([source], summary)?
                .collect::<rusqlite::Result<_>>()?)
        })
    }

    /// An equal title (including the generated title of an unlinked, pasted
    /// copy) can suggest a relationship, but never establishes identity.
    pub fn suggestions(&self, source: &str) -> Result<Vec<Summary>> {
        self.read(|db| {
            let current = get_summary(db, source, None)?;
            if current.trashed {
                return Ok(vec![]);
            }
            let (original, digest): (String, String) = db.query_row("SELECT title,digest FROM revisions WHERE id=?", [&current.revision_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
            let sql = format!(
                "{SUMMARY} WHERE s.trashed=0 AND s.id<>?1 AND s.id IN (
                    SELECT id FROM sources WHERE title=?2 COLLATE NOCASE
                    UNION SELECT source FROM revisions INDEXED BY headings WHERE title=?2 COLLATE NOCASE OR title=?3
                ) AND s.id NOT IN (
                    SELECT right_id FROM related WHERE left_id=?1
                    UNION SELECT left_id FROM related WHERE right_id=?1
                ) AND r.id={} AND (r.digest=?4 OR (?2<>'图片' AND coalesce(nullif(s.title,''),r.title)=?2 COLLATE NOCASE))
                ORDER BY s.last_event DESC LIMIT 12",
                preferred()
            );
            Ok(db.prepare(&sql)?.query_map(params![source, current.title, original, digest], summary)?.collect::<rusqlite::Result<_>>()?)
        })
    }
    pub fn set_related(&self, source: &str, other: &str, linked: bool) -> Result<()> {
        if source == other {
            return Err(invalid("cannot relate source to itself"));
        }
        let pair = if source < other {
            [source, other]
        } else {
            [other, source]
        };
        self.write(|db| {
            if linked {
                if db.query_row(
                    "SELECT count(*) FROM sources WHERE id IN (?,?) AND trashed=0",
                    pair,
                    |r| r.get::<_, usize>(0),
                )? != 2
                {
                    return Err(absent());
                }
                db.execute("INSERT OR IGNORE INTO related VALUES(?,?)", pair)?;
            } else {
                db.execute("DELETE FROM related WHERE left_id=? AND right_id=?", pair)?;
            }
            Ok(())
        })
    }
    pub fn set_archived(&self, source: &str, value: bool) -> Result<()> {
        self.modify(
            "UPDATE sources SET archived=? WHERE id=?",
            params![value, source],
        )
    }
    pub fn set_trashed(&self, source: &str, value: bool) -> Result<()> {
        self.modify(
            "UPDATE sources SET trashed=? WHERE id=?",
            params![value, source],
        )
    }
    pub fn rename(&self, source: &str, title: &str) -> Result<()> {
        self.modify(
            "UPDATE sources SET title=? WHERE id=?",
            params![ingest::clean(title.trim(), 4096)?, source],
        )
    }
    pub fn set_project(&self, source: &str, project: &str, value: bool) -> Result<()> {
        self.write(|db| {
            if value {
                if !study_project_exists(&self.vault, project)? {
                    return Err(absent());
                }
                db.execute(
                    "INSERT OR IGNORE INTO projects VALUES(?,?)",
                    params![source, project],
                )?;
            } else {
                db.execute(
                    "DELETE FROM projects WHERE source=? AND project=?",
                    params![source, project],
                )?;
            }
            Ok(())
        })
    }
    /// A purge is explicit and only possible after trashing. Keep an opaque
    /// replay barrier, without storing URLs, quotes or text in the tombstone.
    pub fn purge(&self, source: &str) -> Result<()> {
        self.write(|db| {
            db.execute(
                "INSERT INTO retired SELECT request FROM events WHERE source=?",
                [source],
            )?;
            if db.execute("DELETE FROM sources WHERE id=? AND trashed=1", [source])? == 0 {
                return Err(absent());
            }
            Ok(())
        })?;
        self.cleanup_orphans()?;
        Ok(())
    }
    pub fn cleanup_orphans(&self) -> Result<usize> {
        self.access(true, |db| {
            let referenced = db
                .prepare("SELECT DISTINCT hash FROM images")?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<HashSet<String>>>()?;
            let mut count = 0;
            for sub in fs::read_dir(self.dir.join("blobs"))? {
                let sub = sub?;
                let prefix = sub.file_name();
                if !sub.file_type()?.is_dir()
                    || prefix.len() != 2
                    || !prefix.as_encoded_bytes().iter().all(u8::is_ascii_hexdigit)
                {
                    continue;
                }
                for file in fs::read_dir(sub.path())? {
                    let file = file?;
                    let Some(key) = file.file_name().to_str().map(str::to_string) else {
                        continue;
                    };
                    if file.file_type()?.is_file()
                        && crate::assets::valid_hash(&key)
                        && key.starts_with(&*prefix.to_string_lossy())
                        && !referenced.contains(&key)
                    {
                        fs::remove_file(file.path())?;
                        count += 1;
                    }
                }
            }
            Ok(count)
        })
    }
}
