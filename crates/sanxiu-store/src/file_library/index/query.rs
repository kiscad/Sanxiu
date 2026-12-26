//! B04.04: Fresh search, quick-open, and backlinks over a pinned `FastView`
//! combined with an optional (possibly stale or partial) `IndexReader`.
use super::{IndexReader, extract_note};
use crate::{
    file_library::{
        Result,
        fast::FastView,
        model::string,
    },
    library::excerpt,
    note_links::NoteLink,
};
use rusqlite::params;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QueryScope {
    All,
    Title,
    Keywords,
    Group(String),
    Tag(String),
    Filter {
        group_id: Option<String>,
        tag: Option<String>,
        favorite: Option<bool>,
        material: Option<bool>,
    },
}

#[derive(Clone, Debug)]
pub struct SearchRequest {
    pub query: String,
    pub scope: QueryScope,
    pub offset: usize,
    pub limit: usize,
    /// When `index` is missing or incomplete, if `allow_full_scan` is true we
    /// scan unindexed buckets on demand so results are complete; if false we
    /// return partial results and mark `coverage.complete = false`.
    pub allow_full_scan: bool,
    /// When false (e.g. `quick_open`), SQLite may short-circuit after finding
    /// `limit` top-ranked hits instead of counting every match across 10k+ notes.
    pub compute_total: bool,
}

impl SearchRequest {
    pub fn new(query: impl Into<String>, scope: QueryScope, limit: usize) -> Self {
        Self {
            query: query.into(),
            scope,
            offset: 0,
            limit,
            allow_full_scan: true,
            compute_total: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Coverage {
    pub indexed_notes: usize,
    pub total_notes: usize,
    pub complete: bool,
    /// True when hits are empty while coverage is incomplete (never claim definitive zero!).
    pub uncertain_zero: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SearchHit {
    pub sheet_id: String,
    pub title: String,
    pub group_id: String,
    pub group_label: String,
    pub score: i32,
    pub snippet: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchPage {
    pub hits: Vec<SearchHit>,
    pub total: usize,
    pub coverage: Coverage,
    pub used_index: bool,
    pub dirty_buckets_scanned: usize,
}

fn score_match(title_folded: &str, body_folded: &str, needle: &str, title_only: bool) -> Option<i32> {
    if needle.is_empty() {
        return Some(10);
    }
    if title_folded == needle {
        return Some(1000);
    }
    if title_folded.starts_with(needle) {
        return Some(500);
    }
    if title_folded.contains(needle) {
        return Some(250);
    }
    if !title_only && body_folded.contains(needle) {
        return Some(100);
    }
    None
}

fn matches_scope_meta(
    scope: &QueryScope,
    group_id: &str,
    favorite: bool,
    material: bool,
    tags: &[String],
    needle: &str,
) -> Option<Option<String>> {
    match scope {
        QueryScope::All | QueryScope::Title => Some(None),
        QueryScope::Keywords => {
            if needle.is_empty() {
                tags.first().map(|t| Some(t.clone()))
            } else {
                tags.iter()
                    .find(|t| t.to_lowercase().contains(needle))
                    .map(|t| Some(t.clone()))
            }
        }
        QueryScope::Group(g) => (group_id == g).then_some(None),
        QueryScope::Tag(tag) => {
            let want = tag.trim().to_lowercase();
            tags.iter()
                .any(|t| t.to_lowercase() == want)
                .then_some(None)
        }
        QueryScope::Filter {
            group_id: fg,
            tag: ft,
            favorite: ffav,
            material: fmat,
        } => {
            if fg.as_deref().is_some_and(|g| g != group_id) {
                return None;
            }
            if ffav.is_some_and(|v| v != favorite) {
                return None;
            }
            if fmat.is_some_and(|v| v != material) {
                return None;
            }
            if let Some(tag) = ft {
                let want = tag.trim().to_lowercase();
                if !tags.iter().any(|t| t.to_lowercase() == want) {
                    return None;
                }
            }
            Some(None)
        }
    }
}

/// Execute a fresh search against `view`, leveraging `index` for clean buckets
/// while overlaying any dirty/missing buckets directly from `view`.
pub fn search(
    view: &FastView,
    index: Option<&IndexReader>,
    req: &SearchRequest,
) -> Result<SearchPage> {
    let needle = req.query.trim().to_lowercase();
    let active_groups = view.active_group_ids();
    let group_paths = view.group_paths();
    let tags_map = view.note_tags_map();
    let title_only = matches!(req.scope, QueryScope::Title);
    let keywords_only = matches!(req.scope, QueryScope::Keywords);

    let all_buckets: BTreeSet<String> = view.bucket_names().into_iter().collect();
    let (dirty_buckets, used_index, index_complete, indexed_count, index_total) = match index {
        Some(idx) => {
            let dirty = idx.dirty_buckets(view)?;
            let m = idx.meta();
            (dirty, true, m.complete, m.indexed_notes, m.total_notes)
        }
        None => (all_buckets.clone(), false, false, 0, 0),
    };

    // Fast two-phase SQLite pushdown when index is complete & clean and no deleted groups exist.
    let has_deleted_groups = view
        .directory()
        .get("nodes")
        .and_then(|v| v.as_array())
        .is_some_and(|nodes| nodes.iter().any(|n| n["deleted"] != 0));
    if let Some(idx) = index
        && index_complete
        && dirty_buckets.is_empty()
        && !has_deleted_groups
        && matches!(
            req.scope,
            QueryScope::All | QueryScope::Title | QueryScope::Group(_)
        )
    {
        let group_filter = match &req.scope {
            QueryScope::Group(g) => Some(g.as_str()),
            _ => None,
        };
        if let Some(g) = group_filter
            && !active_groups.contains(g)
        {
            return Ok(SearchPage {
                hits: Vec::new(),
                total: 0,
                coverage: Coverage {
                    indexed_notes: index_total,
                    total_notes: index_total,
                    complete: true,
                    uncertain_zero: false,
                },
                used_index: true,
                dirty_buckets_scanned: 0,
            });
        }

        // Ultra-fast short-circuiting path for `quick_open` (`compute_total == false, offset == 0`):
        // Phase 1 scans ONLY the skinny `index_notes` table (~1.5 MB for 10k notes) for title hits.
        // Phase 2 runs ONLY if title hits < limit, stopping after finding the remaining body hits
        // in `sheet_id ASC` order without scanning the rest of `index_bodies`.
        if !req.compute_total && req.offset == 0 {
            let mut page_hits = Vec::with_capacity(req.limit);
            let mut seen = BTreeSet::new();

            let mut tstmt = idx.conn().prepare(
                "SELECT sheet_id, group_id, title,
                        CASE WHEN ?1 = '' THEN 10
                             WHEN title_folded = ?1 THEN 1000
                             WHEN instr(title_folded, ?1) = 1 THEN 500
                             ELSE 250 END AS score
                 FROM index_notes
                 WHERE deleted = 0 AND (?2 = '' OR group_id = ?2)
                   AND (?1 = '' OR instr(title_folded, ?1) > 0)
                 ORDER BY score DESC, sheet_id ASC
                 LIMIT ?3",
            )?;
            let mut trows = tstmt.query(params![
                &needle,
                group_filter.unwrap_or(""),
                req.limit as i64
            ])?;
            while let Some(r) = trows.next()? {
                let sheet_id: String = r.get(0)?;
                let group_id: String = r.get(1)?;
                let title: String = r.get(2)?;
                let score: i32 = r.get(3)?;
                seen.insert(sheet_id.clone());
                let group_label = group_paths
                    .get(&group_id)
                    .cloned()
                    .unwrap_or_else(|| group_id.clone());
                page_hits.push(SearchHit {
                    sheet_id,
                    snippet: excerpt(&title, &needle),
                    title,
                    group_id,
                    group_label,
                    score,
                });
            }

            if !title_only && !needle.is_empty() && page_hits.len() < req.limit {
                let remaining = req.limit - page_hits.len();
                let mut bstmt = idx.conn().prepare(
                    "SELECT b.sheet_id, n.group_id, n.title, b.body_folded
                     FROM index_bodies b
                     CROSS JOIN index_notes n ON n.sheet_id = b.sheet_id
                     WHERE instr(b.body_folded, ?1) > 0
                       AND n.deleted = 0
                       AND (?2 = '' OR n.group_id = ?2)
                       AND instr(n.title_folded, ?1) = 0
                     ORDER BY +b.sheet_id ASC
                     LIMIT ?3",
                )?;
                let mut brows = bstmt.query(params![
                    &needle,
                    group_filter.unwrap_or(""),
                    remaining as i64
                ])?;
                while let Some(r) = brows.next()? {
                    let sheet_id: String = r.get(0)?;
                    if !seen.insert(sheet_id.clone()) {
                        continue;
                    }
                    let group_id: String = r.get(1)?;
                    let title: String = r.get(2)?;
                    let body_folded: String = r.get(3)?;
                    let group_label = group_paths
                        .get(&group_id)
                        .cloned()
                        .unwrap_or_else(|| group_id.clone());
                    page_hits.push(SearchHit {
                        sheet_id,
                        title,
                        group_id,
                        group_label,
                        score: 100,
                        snippet: excerpt(&body_folded, &needle),
                    });
                }
            }

            let count = page_hits.len();
            return Ok(SearchPage {
                hits: page_hits,
                total: count,
                coverage: Coverage {
                    indexed_notes: index_total.max(count),
                    total_notes: index_total.max(count),
                    complete: true,
                    uncertain_zero: false,
                },
                used_index: true,
                dirty_buckets_scanned: 0,
            });
        }

        let where_match = if title_only {
            "(?1 = '' OR instr(n.title_folded, ?1) > 0)"
        } else {
            "(?1 = '' OR instr(n.title_folded, ?1) > 0 OR instr(b.body_folded, ?1) > 0)"
        };
        let page_sql = format!(
            "WITH matched AS (
                SELECT n.sheet_id, n.group_id, n.title,
                       CASE WHEN ?1 = '' THEN 10
                            WHEN n.title_folded = ?1 THEN 1000
                            WHEN instr(n.title_folded, ?1) = 1 THEN 500
                            WHEN instr(n.title_folded, ?1) > 0 THEN 250
                            ELSE 100 END AS score
                FROM index_notes n
                JOIN index_bodies b ON b.sheet_id = n.sheet_id
                WHERE n.deleted = 0 AND {where_match} AND (?2 = '' OR n.group_id = ?2)
             ), ranked AS MATERIALIZED (
                SELECT sheet_id, group_id, title, score,
                       COUNT(*) OVER() AS total_hits
                FROM matched
                ORDER BY score DESC, sheet_id ASC
                LIMIT ?3 OFFSET ?4
             )
             SELECT r.sheet_id, r.group_id, r.title, r.score, r.total_hits,
                    CASE WHEN r.score >= 250 THEN '' ELSE b.body_folded END
             FROM ranked r
             JOIN index_bodies b ON b.sheet_id = r.sheet_id
             ORDER BY r.score DESC, r.sheet_id ASC"
        );
        let mut stmt = idx.conn().prepare(&page_sql)?;
        let mut rows = stmt.query(params![
            &needle,
            group_filter.unwrap_or(""),
            req.limit as i64,
            req.offset as i64
        ])?;
        let mut page_hits = Vec::with_capacity(req.limit);
        let mut total = 0usize;
        while let Some(r) = rows.next()? {
            let sheet_id: String = r.get(0)?;
            let group_id: String = r.get(1)?;
            let title: String = r.get(2)?;
            let score: i32 = r.get(3)?;
            total = r.get::<_, i64>(4)?.max(0) as usize;
            let body_folded: String = r.get(5)?;
            let snippet = if score >= 250 {
                excerpt(&title, &needle)
            } else {
                excerpt(&body_folded, &needle)
            };
            let group_label = group_paths
                .get(&group_id)
                .cloned()
                .unwrap_or_else(|| group_id.clone());
            page_hits.push(SearchHit {
                sheet_id,
                title,
                group_id,
                group_label,
                score,
                snippet,
            });
        }
        if page_hits.is_empty() && req.offset > 0 {
            let count_sql = format!(
                "SELECT COUNT(*) FROM index_notes n JOIN index_bodies b ON b.sheet_id = n.sheet_id WHERE n.deleted = 0 AND {where_match} AND (?2 = '' OR n.group_id = ?2)"
            );
            total = idx.conn().query_row(
                &count_sql,
                params![&needle, group_filter.unwrap_or("")],
                |r| r.get::<_, i64>(0),
            )? as usize;
        }
        return Ok(SearchPage {
            hits: page_hits,
            total,
            coverage: Coverage {
                indexed_notes: index_total.max(total),
                total_notes: index_total.max(total),
                complete: true,
                uncertain_zero: false,
            },
            used_index: true,
            dirty_buckets_scanned: 0,
        });
    }

    // Map sheet_id -> SearchHit so overlay cleanly deduplicates.
    let mut hits = BTreeMap::<String, SearchHit>::new();

    // 1. Query clean buckets from SQLite index (if available).
    if let Some(idx) = index {
        let mut sql = String::from(
            "SELECT n.sheet_id, n.bucket, n.group_id, n.favorite, n.material, n.title, n.title_folded, b.body_folded
             FROM index_notes n
             JOIN index_bodies b ON b.sheet_id = n.sheet_id
             WHERE n.deleted = 0",
        );
        if !needle.is_empty() && !keywords_only {
            if title_only {
                sql.push_str(" AND instr(n.title_folded, ?1) > 0");
            } else {
                sql.push_str(" AND (instr(n.title_folded, ?1) > 0 OR instr(b.body_folded, ?1) > 0)");
            }
        }
        let mut stmt = idx.conn().prepare(&sql)?;
        let mut rows = if !needle.is_empty() && !keywords_only {
            stmt.query(params![&needle])?
        } else {
            stmt.query([])?
        };
        while let Some(r) = rows.next()? {
            let bucket: String = r.get(1)?;
            if index_complete && dirty_buckets.contains(&bucket) {
                continue;
            }
            let group_id: String = r.get(2)?;
            if !active_groups.contains(&group_id) {
                continue;
            }
            let sheet_id: String = r.get(0)?;
            let favorite = r.get::<_, i64>(3)? != 0;
            let material = r.get::<_, i64>(4)? != 0;
            let tags = tags_map.get(&sheet_id).map(Vec::as_slice).unwrap_or(&[]);
            let Some(matched_kw) =
                matches_scope_meta(&req.scope, &group_id, favorite, material, tags, &needle)
            else {
                continue;
            };
            let title: String = r.get(5)?;
            let title_folded: String = r.get(6)?;
            let body_folded: String = r.get(7)?;
            let score = if keywords_only {
                100
            } else {
                let Some(s) = score_match(&title_folded, &body_folded, &needle, title_only) else {
                    continue;
                };
                s
            };
            let snippet = if let Some(kw) = matched_kw {
                excerpt(&kw, &needle)
            } else if score >= 250 {
                excerpt(&title, &needle)
            } else {
                excerpt(&body_folded, &needle)
            };
            let group_label = group_paths
                .get(&group_id)
                .cloned()
                .unwrap_or_else(|| group_id.clone());
            hits.insert(
                sheet_id.clone(),
                SearchHit {
                    sheet_id,
                    title,
                    group_id,
                    group_label,
                    score,
                    snippet,
                },
            );
        }
    }

    // 2. Overlay dirty buckets from `view` (if allowed or if index was complete).
    let scan_dirty = req.allow_full_scan || index_complete;
    let mut dirty_scanned = 0usize;
    if scan_dirty {
        for bucket in &dirty_buckets {
            if !all_buckets.contains(bucket) {
                continue;
            }
            dirty_scanned += 1;
            let rows_in_bucket = view.bucket_rows(bucket)?;
            for row in &rows_in_bucket {
                if row["deleted"] != 0 {
                    continue;
                }
                let group_id = string(&row["group_id"])?.to_owned();
                if !active_groups.contains(&group_id) {
                    continue;
                }
                let sheet_id = string(&row["id"])?.to_owned();
                let favorite = row["favorite"] == 1;
                let material = row["material"] == 1;
                let tags = tags_map.get(&sheet_id).map(Vec::as_slice).unwrap_or(&[]);
                let Some(matched_kw) =
                    matches_scope_meta(&req.scope, &group_id, favorite, material, tags, &needle)
                else {
                    continue;
                };
                let file_sha = string(&row["file"]["sha256"])?;
                // Reuse cached text from SQLite if this specific note's file didn't change!
                let cached = index.and_then(|idx| {
                    idx.conn()
                        .query_row(
                            "SELECT n.title, n.title_folded, b.body_folded
                             FROM index_notes n
                             JOIN index_bodies b ON b.sheet_id = n.sheet_id
                             WHERE n.sheet_id = ?1 AND n.file_sha256 = ?2",
                            params![&sheet_id, file_sha],
                            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
                        )
                        .ok()
                });
                let (title, title_folded, body_folded) = if let Some(c) = cached {
                    c
                } else {
                    let doc = view.load_note_doc(row)?;
                    let sheet = FastView::snapshot_from_doc(row, &doc)?;
                    let e = extract_note(row, &sheet)?;
                    (e.title, e.title_folded, e.body_folded)
                };
                let score = if keywords_only {
                    100
                } else {
                    let Some(s) = score_match(&title_folded, &body_folded, &needle, title_only)
                    else {
                        continue;
                    };
                    s
                };
                let snippet = if let Some(kw) = matched_kw {
                    excerpt(&kw, &needle)
                } else if score >= 250 {
                    excerpt(&title, &needle)
                } else {
                    excerpt(&body_folded, &needle)
                };
                let group_label = group_paths
                    .get(&group_id)
                    .cloned()
                    .unwrap_or_else(|| group_id.clone());
                hits.insert(
                    sheet_id.clone(),
                    SearchHit {
                        sheet_id,
                        title,
                        group_id,
                        group_label,
                        score,
                        snippet,
                    },
                );
            }
        }
    }

    let mut ranked: Vec<SearchHit> = hits.into_values().collect();
    ranked.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.sheet_id.cmp(&b.sheet_id))
    });
    let total = ranked.len();
    let start = req.offset.min(total);
    let end = start.saturating_add(req.limit).min(total);
    let page_hits = ranked[start..end].to_vec();

    let complete = index_complete || scan_dirty;
    let coverage = Coverage {
        indexed_notes: if complete {
            index_total.max(indexed_count).max(total)
        } else {
            indexed_count
        },
        total_notes: if complete {
            index_total.max(indexed_count).max(total)
        } else {
            index_total
        },
        complete,
        uncertain_zero: !complete && page_hits.is_empty(),
    };

    Ok(SearchPage {
        hits: page_hits,
        total,
        coverage,
        used_index,
        dirty_buckets_scanned: dirty_scanned,
    })
}

/// Quick-open convenience wrapper matching Sanxiu's `quick_open` ranking.
/// Short-circuits once `limit` top-ranked hits are found.
pub fn quick_open(
    view: &FastView,
    index: Option<&IndexReader>,
    query: &str,
    limit: usize,
) -> Result<SearchPage> {
    let mut req = SearchRequest::new(query, QueryScope::All, limit);
    req.compute_total = false;
    search(view, index, &req)
}

/// Resolve incoming backlinks to `target_id` (matching optional `created_at`
/// disambiguation), combining clean index entries with dirty-bucket overlay.
pub fn backlinks(
    view: &FastView,
    index: Option<&IndexReader>,
    target_id: &str,
    target_created: i64,
) -> Result<Vec<String>> {
    let active_groups = view.active_group_ids();
    let all_buckets: BTreeSet<String> = view.bucket_names().into_iter().collect();
    let dirty_buckets = match index {
        Some(idx) if idx.meta().complete => idx.dirty_buckets(view)?,
        _ => all_buckets.clone(),
    };
    let mut sources = BTreeSet::new();

    if let Some(idx) = index
        && idx.meta().complete
    {
        let mut stmt = idx.conn().prepare(
            "SELECT l.source_id, n.bucket, n.group_id, l.target_created
             FROM index_links l
             JOIN index_notes n ON n.sheet_id = l.source_id
             WHERE l.target_id = ?1 AND n.deleted = 0",
        )?;
        let mut rows = stmt.query([target_id])?;
        while let Some(r) = rows.next()? {
            let bucket: String = r.get(1)?;
            let group_id: String = r.get(2)?;
            let link_created: Option<i64> = r.get(3)?;
            if !dirty_buckets.contains(&bucket)
                && active_groups.contains(&group_id)
                && link_created.is_none_or(|c| c == target_created)
            {
                sources.insert(r.get::<_, String>(0)?);
            }
        }
    }

    for bucket in &dirty_buckets {
        if !all_buckets.contains(bucket) {
            continue;
        }
        for row in view.bucket_rows(bucket)? {
            if row["deleted"] != 0 {
                continue;
            }
            let group_id = string(&row["group_id"])?;
            if !active_groups.contains(group_id) {
                continue;
            }
            let doc = view.load_note_doc(&row)?;
            if let Some(links) = doc["links"].as_array() {
                let matched = links.iter().filter_map(|v| v.as_str()).any(|raw| {
                    NoteLink::parse(raw).is_some_and(|l| {
                        l.id.0 == target_id && l.created.is_none_or(|c| c == target_created)
                    })
                });
                if matched {
                    sources.insert(string(&row["id"])?.to_owned());
                }
            }
        }
    }

    Ok(sources.into_iter().collect())
}
