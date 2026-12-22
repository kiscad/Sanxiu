//! Three-way comparison of verified, portable snapshots. All SQLite files here
//! were created by unpack() or init_schema(), never supplied by another device.
mod conflict_copy;
mod review;
pub use review::{ConflictDetails, NoteChoice, NoteChoices};

use super::{
    BundleManifest, MAX_BUNDLE_BYTES, TABLES, VaultBundle, clear, invalid, parent, rebuild,
    snapshot_assets, staging_dir, unpack, validate_content,
};
use crate::schema::{self, StoreError};
use crate::writer_queue::{CHECKPOINT_WINDOW, WriterStore};
use rusqlite::{Connection, ErrorCode};
use std::{fs, io, path::Path};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergePolicy {
    /// Report divergent edits without creating a file.
    Auto,
    /// Keep both histories, assigning the second branch a stable new sheet ID.
    KeepBoth,
    /// Choose this side only for sheets changed differently by both writers.
    PreferLocal,
    PreferRemote,
    ByNote(NoteChoices),
}

impl MergePolicy {
    fn choice(&self, id: &str) -> NoteChoice {
        match self {
            // Auto validates a throwaway candidate, never writes it out.
            Self::Auto | Self::PreferLocal => NoteChoice::Local,
            Self::PreferRemote => NoteChoice::Remote,
            Self::KeepBoth => NoteChoice::KeepBoth,
            Self::ByNote(choices) => choices.get(id),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct MergeConflict {
    pub sheet_id: String,
    /// A missing title denotes a deleted or purged sheet on that side.
    pub local_title: Option<String>,
    pub remote_title: Option<String>,
    /// Short, in-memory excerpts around the first differing source character.
    /// Equal text (object/history/metadata conflicts) has no excerpts.
    pub local_preview: Option<String>,
    pub remote_preview: Option<String>,
    pub local_details: ConflictDetails,
    pub remote_details: ConflictDetails,
}

// Deriving Debug here would allow private excerpts into diagnostics via Review.
impl std::fmt::Debug for MergeConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MergeConflict").finish_non_exhaustive()
    }
}

fn preview(source: &str, difference: usize) -> String {
    use writer_core::{clamp_to_grapheme_boundary, next_grapheme_boundary, prev_grapheme_boundary};
    let mut start = clamp_to_grapheme_boundary(source, difference);
    for _ in 0..10 {
        if start == 0 {
            break;
        }
        start = prev_grapheme_boundary(source, start);
    }
    let mut end = start;
    for _ in 0..40 {
        if end == source.len() {
            break;
        }
        end = next_grapheme_boundary(source, end);
    }
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    // Cap even a single very large cluster of combining marks. Keep the
    // original text untouched, including its selection and object offsets.
    let mut chars = source[start..end].chars();
    for ch in chars.by_ref().take(128) {
        out.push(match ch {
            '\n' => '↵',
            c if c.is_control() => ' ',
            c => c,
        });
    }
    if chars.next().is_some() || end < source.len() {
        out.push('…');
    }
    out
}

fn conflict(row: &rusqlite::Row<'_>) -> rusqlite::Result<MergeConflict> {
    let local_title: Option<String> = row.get(1)?;
    let remote_title: Option<String> = row.get(2)?;
    let left: String = row.get(3)?;
    let right: String = row.get(4)?;
    let at = left
        .bytes()
        .zip(right.bytes())
        .position(|(a, b)| a != b)
        .unwrap_or_else(|| left.len().min(right.len()));
    let show =
        at != left.len() || at != right.len() || local_title.is_none() || remote_title.is_none();
    Ok(MergeConflict {
        sheet_id: row.get(0)?,
        local_preview: (show && local_title.is_some()).then(|| preview(&left, at)),
        remote_preview: (show && remote_title.is_some()).then(|| preview(&right, at)),
        local_title,
        remote_title,
        local_details: Default::default(),
        remote_details: Default::default(),
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeReport {
    /// None means the caller must leave both inputs intact and request a decision.
    pub merged: Option<BundleManifest>,
    pub conflicts: Vec<MergeConflict>,
    /// At least one operation cannot be resolved one sheet at a time.
    pub structural_conflict: bool,
    pub local_changes: usize,
    pub remote_changes: usize,
}

impl VaultBundle {
    /// Compare two descendants of the caller's verified common ancestor. Never
    /// opens the live vault. The caller must still fence publication and apply.
    pub fn merge(
        base: &Path,
        local: &Path,
        remote: &Path,
        output: &Path,
        now_secs: i64,
        policy: MergePolicy,
    ) -> Result<MergeReport, StoreError> {
        if output.try_exists()? {
            return Err(io::Error::from(io::ErrorKind::AlreadyExists).into());
        }
        let dir = parent(output);
        fs::create_dir_all(dir)?;
        let root = staging_dir(dir)?;
        let db = Connection::open(root.path().join("library.sqlite"))?;
        schema::init_schema(&db)?;
        let mut inputs = Vec::new();
        for (name, path) in [("ancestor", base), ("ours", local), ("theirs", remote)] {
            let stage = staging_dir(dir)?;
            let meta = unpack(
                path,
                stage.path(),
                MAX_BUNDLE_BYTES,
                crate::space::Area::Temp,
            )?;
            let file = stage.path().join("library.sqlite");
            db.execute(
                &format!("ATTACH DATABASE ?1 AS {name}"),
                [file
                    .to_str()
                    .ok_or_else(|| invalid("invalid staging path"))?],
            )?;
            inputs.push((stage, meta));
        }

        let tx = schema::write_transaction(&db)?;
        let mut report = compare(&tx)?;
        if let MergePolicy::ByNote(choices) = &policy
            && (report.conflicts.is_empty()
                || choices.overrides.keys().any(|id| {
                    report
                        .conflicts
                        .binary_search_by(|c| c.sheet_id.cmp(id))
                        .is_err()
                }))
        {
            return Err(invalid("conflict selection is stale"));
        }
        // A fast-forward or two identical branches require no composition, even
        // when they contain a group move or a multi-sheet operation.
        let chosen = if inputs[1].1.digest == inputs[0].1.digest {
            Some(2)
        } else if inputs[2].1.digest == inputs[0].1.digest
            || inputs[1].1.digest == inputs[2].1.digest
        {
            Some(1)
        } else {
            None
        };
        if let Some(i) = chosen {
            drop(tx);
            drop(db);
            let (source, _) = inputs.swap_remove(i);
            drop(inputs);
            let store = WriterStore::open(source.path())?;
            report.merged = Some(Self::create(&store, output, now_secs)?);
            return Ok(report);
        }
        report.structural_conflict = !independent(&tx)?;
        if report.structural_conflict {
            return Ok(report);
        }
        // A same-sheet conflict can coexist with an unrelated structural
        // collision. Validate the candidate in isolation before offering a
        // per-sheet decision. Auto never exports an unresolved candidate.

        let result = compose(&tx, &report.conflicts, &policy, &inputs[1].1, &inputs[2].1)
            .and_then(|()| tx.commit().map_err(StoreError::from));
        match result {
            Ok(()) => (),
            // Each input was verified separately. A joint constraint failure
            // (e.g. a fourth pin or a reused object ID) requires whole-vault review.
            Err(e) if incompatible(&e) => {
                report.structural_conflict = true;
                return Ok(report);
            }
            Err(e) => return Err(e),
        }
        drop(db);
        if policy == MergePolicy::Auto && !report.conflicts.is_empty() {
            return Ok(report);
        }
        let assets = root.path().join("assets");
        fs::create_dir(&assets)?;
        for hash in snapshot_assets(&root.path().join("library.sqlite"))? {
            let relative = Path::new(&hash[..2]).join(&hash);
            let target = assets.join(&relative);
            fs::create_dir_all(parent(&target))?;
            let from = inputs[1..]
                .iter()
                .map(|(dir, _)| dir.path().join("assets").join(&relative))
                .find(|file| file.is_file())
                .ok_or_else(|| invalid("missing merged attachment"))?;
            // These are sibling, private unpack directories on one filesystem.
            // Relocate already verified bytes. The output backup verifies them again.
            fs::rename(from, target)?;
        }
        drop(inputs);
        let store = WriterStore::open(root.path())?;
        report.merged = Some(Self::create(&store, output, now_secs)?);
        Ok(report)
    }
}

fn incompatible(error: &StoreError) -> bool {
    match error {
        StoreError::Sqlite(e) => e.sqlite_error_code() == Some(ErrorCode::ConstraintViolation),
        StoreError::IntegrityFailed(_) | StoreError::Serde(_) => true,
        _ => false,
    }
}

// The owner column determines both what is compared and what is copied. Every
// column comes from the same allowlist used by the wire format.
fn owner(table: &str) -> Result<Option<&'static str>, StoreError> {
    Ok(match table {
        "sheets" => Some("id"),
        "checkpoints" | "unbound_asset_uris" | "changes" | "versions" | "objects"
        | "sheet_goals" | "sheet_pins" | "sheet_keywords" => Some("sheet_id"),
        "asset_refs" => Some("owner_id"),
        "trash" => Some("entity_id"),
        "spaces" | "nodes" | "glue_members" | "keywords" | "assets" | "filters" => None,
        _ => return Err(invalid("unsupported merge table")),
    })
}

// NULL-safe indexed comparisons. Do not materialize all original text and
// history in RAM or compare only timestamps, head revisions or visible text.
fn equality(columns: &str) -> String {
    columns
        .split(',')
        .map(|c| format!("a.{c} IS b.{c}"))
        .collect::<Vec<_>>()
        .join(" AND ")
}

fn compare(db: &Connection) -> Result<MergeReport, StoreError> {
    db.execute_batch(
        "CREATE TEMP TABLE plan(
            id TEXT PRIMARY KEY, l INTEGER DEFAULT 0, r INTEGER DEFAULT 0,
            different INTEGER DEFAULT 0, take_remote INTEGER DEFAULT 0,
            l_content INTEGER DEFAULT 0, r_content INTEGER DEFAULT 0,
            l_tags INTEGER DEFAULT 0, r_tags INTEGER DEFAULT 0,
            l_pins INTEGER DEFAULT 0, r_pins INTEGER DEFAULT 0,
            l_other INTEGER DEFAULT 0, r_other INTEGER DEFAULT 0,
            organizer TEXT
         ) WITHOUT ROWID;
         INSERT INTO plan(id)
            SELECT id FROM ancestor.sheets UNION SELECT id FROM ours.sheets UNION SELECT id FROM theirs.sheets;",
    )?;
    for &(table, _, columns) in TABLES {
        let Some(owner) = owner(table)? else { continue };
        let equal = equality(columns);
        for (flag, x, y) in [
            ("l", "ours", "ancestor"),
            ("r", "theirs", "ancestor"),
            ("different", "ours", "theirs"),
        ] {
            // Qualify only *pure* organizational edits for composition
            // with an editor's payload. Unknown metadata stays indivisible.
            let mark = match (flag, table) {
                ("different", _) | (_, "sheets") => String::new(),
                (_, "sheet_keywords") => format!(", {flag}_tags=1"),
                (_, "sheet_pins") => format!(", {flag}_pins=1"),
                (
                    _,
                    "changes" | "checkpoints" | "unbound_asset_uris" | "versions" | "objects"
                    | "asset_refs",
                ) => {
                    format!(", {flag}_content=1")
                }
                _ => format!(", {flag}_other=1"),
            };
            // Both directions matter for deletions and moved object IDs.
            for (left, right) in [(x, y), (y, x)] {
                db.execute(
                    &format!(
                        "UPDATE plan SET {flag}=1{mark} WHERE id IN (
                       SELECT a.{owner} FROM {left}.{table} a
                       WHERE NOT EXISTS (SELECT 1 FROM {right}.{table} b WHERE {equal})
                     )"
                    ),
                    [],
                )?;
            }
        }
    }
    // Only the organizer may change placement, its group-local pin, or tags.
    // The other side must have advanced normal editing history in place.
    // Head changes are independently validated against the transaction chain.
    for (org, o, editor, e) in [("ours", "l", "theirs", "r"), ("theirs", "r", "ours", "l")] {
        db.execute(&format!(
            "UPDATE plan SET organizer='{org}'
             FROM ancestor.sheets b JOIN {org}.sheets a ON a.id=b.id
             JOIN {editor}.sheets c ON c.id=b.id
             WHERE plan.id=b.id AND plan.l AND plan.r AND plan.different
               AND NOT plan.l_other AND NOT plan.r_other
               AND NOT plan.{o}_content AND a.head_rev=b.head_rev
               AND (a.group_id<>b.group_id OR (plan.{o}_tags AND NOT plan.{o}_pins))
               AND NOT plan.{e}_tags AND NOT plan.{e}_pins AND c.head_rev>b.head_rev
               AND c.group_id=b.group_id AND c.manual_order=b.manual_order
               AND b.deleted=0 AND a.deleted=0 AND c.deleted=0
               AND (a.markup,a.material,a.favorite,a.created_at) IS (b.markup,b.material,b.favorite,b.created_at)
               AND (c.markup,c.material,c.favorite,c.created_at) IS (b.markup,b.material,b.favorite,b.created_at)"
        ), [])?;
    }
    let (local_changes, remote_changes) = db.query_row(
        "SELECT count(*) FILTER (WHERE l), count(*) FILTER (WHERE r) FROM plan",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let mut conflicts: Vec<MergeConflict> = db
        .prepare(
            "SELECT p.id,
           CASE WHEN l.deleted=0 THEN substr(li.title,1,120) END,
           CASE WHEN r.deleted=0 THEN substr(ri.title,1,120) END,
           coalesce(lc.source,bc.source,''), coalesce(rc.source,bc.source,'')
         FROM plan p LEFT JOIN ours.sheets l ON l.id=p.id LEFT JOIN theirs.sheets r ON r.id=p.id
         LEFT JOIN ours.sheet_index li ON li.sheet_id=p.id
         LEFT JOIN theirs.sheet_index ri ON ri.sheet_id=p.id
         LEFT JOIN ours.checkpoints lc ON lc.sheet_id=l.id AND lc.rev=l.head_rev
         LEFT JOIN theirs.checkpoints rc ON rc.sheet_id=r.id AND rc.rev=r.head_rev
         LEFT JOIN ancestor.sheets b ON b.id=p.id
         LEFT JOIN ancestor.checkpoints bc ON bc.sheet_id=b.id AND bc.rev=b.head_rev
         WHERE p.l AND p.r AND p.different AND p.organizer IS NULL ORDER BY p.id",
        )?
        .query_map([], conflict)?
        .collect::<Result<_, _>>()?;
    review::populate(db, &mut conflicts)?;
    Ok(MergeReport {
        merged: None,
        conflicts,
        structural_conflict: false,
        local_changes,
        remote_changes,
    })
}

/// When the common head has aged out, a sequence of revision numbers alone
/// cannot establish that two notes have the same origin. Replay the journal
/// from the verified ancestor and compare the result with the retained tail.
/// Missing or non-replayable edits require whole-vault review, never a guess.
fn matches_pruned_ancestry(db: &Connection, branch: &str) -> Result<bool, StoreError> {
    use writer_core::{
        EditTransaction, GroupId, Revision, SheetId, SheetSnapshot, apply_transaction,
    };

    #[derive(serde::Deserialize)]
    struct JournalEntry {
        #[serde(flatten)]
        tx: EditTransaction,
        journal_base: Option<[u8; 32]>,
    }

    let mut bases = db.prepare(&format!(
        "SELECT b.id,b.group_id,b.head_rev,k.source,k.objects_json,s.head_rev,b.markup,
            EXISTS (SELECT 1 FROM {branch}.checkpoints c
                    WHERE c.sheet_id=b.id AND c.rev=b.head_rev)
         FROM ancestor.sheets b JOIN {branch}.sheets s ON s.id=b.id
         JOIN ancestor.checkpoints k ON k.sheet_id=b.id AND k.rev=b.head_rev
         WHERE s.head_rev>b.head_rev AND s.head_rev-b.head_rev+1<>(
             SELECT count(*) FROM {branch}.checkpoints c
              WHERE c.sheet_id=b.id AND c.rev BETWEEN b.head_rev AND s.head_rev)"
    ))?;
    let mut changes = db.prepare(&format!(
        "SELECT c.tx_id,c.tx_json,k.source,k.objects_json
         FROM {branch}.changes c LEFT JOIN {branch}.checkpoints k
         ON k.sheet_id=c.sheet_id AND k.rev=c.rev
         WHERE c.sheet_id=?1 AND c.rev>?2 AND c.rev<=?3 ORDER BY c.rev"
    ))?;
    let mut rows = bases.query([])?;
    while let Some(row) = rows.next()? {
        let id = SheetId(row.get(0)?);
        let mut sheet =
            SheetSnapshot::new(id.clone(), GroupId(row.get(1)?), &row.get::<_, String>(3)?);
        sheet.rev = Revision(row.get(2)?);
        sheet.objects = serde_json::from_str(&row.get::<_, String>(4)?)?;
        let head: u64 = row.get(5)?;
        sheet.markup = row.get(6)?;
        // The overlapping row was already compared byte for byte. Without
        // it, require the first edit to identify its preimage: a replacement
        // can otherwise replay successfully over unrelated text of equal length.
        let mut anchored: bool = row.get(7)?;
        let mut content = sheet.content_id();
        let mut edits = changes.query(rusqlite::params![id.0, sheet.rev.0, head])?;
        while let Some(edit) = edits.next()? {
            let Ok(JournalEntry { tx, journal_base }) =
                serde_json::from_str(&edit.get::<_, String>(1)?)
            else {
                return Ok(false);
            };
            if tx.id.0 != edit.get::<_, String>(0)?
                || journal_base.map_or(!anchored, |base| base != content)
            {
                return Ok(false);
            }
            let Ok((next, history)) = apply_transaction(&sheet, &tx) else {
                return Ok(false);
            };
            anchored = true;
            // apply_transaction has already hashed the post-edit state for undo.
            let Some(next_content) = history.inverse_base else {
                return Ok(false);
            };
            content = next_content;
            sheet = next;
            if let Some(source) = edit.get::<_, Option<String>>(2)?
                && (sheet.text_string() != source
                    || sheet.objects
                        != serde_json::from_str::<Vec<writer_core::InlineObject>>(
                            &edit.get::<_, String>(3)?,
                        )?)
            {
                return Ok(false);
            }
        }
        if sheet.rev.0 != head {
            return Ok(false);
        }
    }
    Ok(true)
}

fn independent(db: &Connection) -> Result<bool, StoreError> {
    // Cross-sheet operations cannot be split safely. Existing structure and
    // order must stay fixed, except for renames and append-only moves.
    // New independent groups, tags and filters are fine.
    for (branch, dirty) in [("ours", "l"), ("theirs", "r")] {
        for &(table, _, columns) in TABLES {
            if matches!(
                table,
                "nodes" | "spaces" | "glue_members" | "keywords" | "filters"
            ) {
                let equal = if table == "nodes" {
                    equality(&columns.replace(",name,", ","))
                } else {
                    equality(columns)
                };
                if db
                    .prepare(&format!(
                        "SELECT 1 FROM ancestor.{table} a WHERE NOT EXISTS
                         (SELECT 1 FROM {branch}.{table} b WHERE {equal})"
                    ))?
                    .exists([])?
                {
                    return Ok(false);
                }
                if table == "glue_members"
                    && db
                        .prepare(&format!(
                            "SELECT 1 FROM {branch}.glue_members a WHERE NOT EXISTS
                         (SELECT 1 FROM ancestor.glue_members b WHERE {equal})"
                        ))?
                        .exists([])?
                {
                    return Ok(false);
                }
            } else if matches!(
                table,
                "checkpoints" | "unbound_asset_uris" | "changes" | "versions"
            ) {
                // Journal entries and named versions must survive unchanged.
                // An advanced branch can retire old automatic copies, but
                // every overlapping row must still match byte for byte.
                let retained = if matches!(table, "checkpoints" | "unbound_asset_uris") {
                    format!("AND (s.head_rev=base.head_rev OR a.rev>s.head_rev-{CHECKPOINT_WINDOW}
                       OR EXISTS(SELECT 1 FROM {branch}.checkpoints k WHERE k.sheet_id=a.sheet_id AND k.rev=a.rev))")
                } else {
                    String::new()
                };
                let equal = equality(columns);
                if db
                    .prepare(&format!(
                        "SELECT 1 FROM ancestor.{table} a
                     JOIN plan p ON p.id=a.sheet_id AND p.{dirty}
                     JOIN {branch}.sheets s ON s.id=a.sheet_id
                     JOIN ancestor.sheets base ON base.id=a.sheet_id
                     WHERE NOT EXISTS (SELECT 1 FROM {branch}.{table} b WHERE {equal}) {retained}"
                    ))?
                    .exists([])?
                {
                    return Ok(false);
                }
            }
        }
        // Split and merge write a new checkpoint without the individual text
        // transaction. Combining just one half could duplicate or lose content.
        if db.prepare(&format!(
            "SELECT 1 FROM {branch}.sheets s JOIN ancestor.sheets b ON b.id=s.id
             WHERE s.created_at<>b.created_at
                OR (s.group_id=b.group_id AND s.manual_order<>b.manual_order)
                OR (s.group_id<>b.group_id AND (
                    s.deleted<>0 OR b.deleted<>0 OR NOT EXISTS(
                        SELECT 1 FROM {branch}.nodes n WHERE n.id=s.group_id AND n.deleted=0 AND n.archived=0)
                    OR EXISTS(SELECT 1 FROM ancestor.sheets t
                              WHERE t.group_id=s.group_id AND t.manual_order>=s.manual_order)))
                OR s.head_rev-b.head_rev<>(SELECT count(*) FROM {branch}.changes c
                    WHERE c.sheet_id=s.id AND c.rev>b.head_rev AND c.rev<=s.head_rev
                      AND c.base_rev=c.rev-1 AND (c.rev<=s.head_rev-{CHECKPOINT_WINDOW} OR EXISTS (
                          SELECT 1 FROM {branch}.checkpoints k WHERE k.sheet_id=s.id AND k.rev=c.rev)))
             UNION ALL SELECT 1 FROM {branch}.asset_refs a
                WHERE owner_kind<>'sheet' OR NOT EXISTS(SELECT 1 FROM {branch}.sheets WHERE id=a.owner_id)
             UNION ALL SELECT 1 FROM {branch}.trash t
                WHERE entity_kind<>'sheet' OR NOT EXISTS(
                     SELECT 1 FROM {branch}.sheets WHERE id=t.entity_id AND deleted<>0)"
        ))?.exists([])? || !matches_pruned_ancestry(db, branch)? {
            return Ok(false);
        }
    }
    // Revealing two "deleted" choices with no live branch to duplicate, or
    // splitting a glued chain, would make a per-note decision misleading.
    Ok(!db
        .prepare(
            "SELECT 1 FROM plan p WHERE p.l AND p.r AND p.different AND (
           EXISTS(SELECT 1 FROM ancestor.glue_members g WHERE g.sheet_id=p.id)
           OR (NOT EXISTS(SELECT 1 FROM ours.sheets s WHERE s.id=p.id AND s.deleted=0)
               AND NOT EXISTS(SELECT 1 FROM theirs.sheets s WHERE s.id=p.id AND s.deleted=0)))",
        )?
        .exists([])?)
}

fn compose(
    db: &Connection,
    conflicts: &[MergeConflict],
    policy: &MergePolicy,
    local: &BundleManifest,
    remote: &BundleManifest,
) -> Result<(), StoreError> {
    clear(db)?;
    db.execute(
        "UPDATE plan SET take_remote=coalesce(organizer='ours', r AND NOT l)",
        [],
    )?;
    let mut select = db.prepare("UPDATE plan SET take_remote=1 WHERE id=?1")?;
    for conflict in conflicts {
        let choice = policy.choice(&conflict.sheet_id);
        // Keep a tombstone under its original ID. Only the live branch
        // becomes an editable copy, regardless of which side deleted it.
        if choice == NoteChoice::Remote
            || (choice == NoteChoice::KeepBoth && conflict.remote_title.is_none())
        {
            select.execute([&conflict.sheet_id])?;
        }
    }
    db.execute_batch(
        "CREATE TEMP TABLE pins(sheet_id TEXT PRIMARY KEY,group_id TEXT,slot INTEGER);",
    )?;
    for &(table, _, columns) in TABLES {
        if let Some(owner) = owner(table)? {
            let dest = if table == "sheet_pins" { "pins" } else { table };
            let selector = if matches!(table, "sheet_keywords" | "sheet_pins") {
                "coalesce(organizer='theirs',take_remote)"
            } else {
                "take_remote"
            };
            for (src, take_remote) in [("ours", false), ("theirs", true)] {
                db.execute(
                    &format!(
                        "INSERT INTO {dest}({columns}) SELECT {columns} FROM {src}.{table}
                     WHERE {owner} IN (SELECT id FROM plan WHERE {selector}=?1)"
                    ),
                    [take_remote],
                )?;
            }
        } else if table == "nodes" {
            // Each changed definition wins over its unchanged ancestor. Two
            // different renames of one ID collide on the primary key.
            db.execute(
                &format!(
                    "INSERT INTO main.nodes({columns})
                 SELECT {columns} FROM ours.nodes n WHERE NOT EXISTS (
                    SELECT 1 FROM ancestor.nodes b JOIN theirs.nodes t ON t.id=b.id
                    WHERE b.id=n.id AND b.name=n.name AND t.name<>b.name)
                 UNION SELECT {columns} FROM theirs.nodes n WHERE NOT EXISTS (
                    SELECT 1 FROM ancestor.nodes b WHERE b.id=n.id AND b.name=n.name)"
                ),
                [],
            )?;
        } else if !matches!(table, "assets" | "keywords") {
            // A shared identifier with divergent definitions fails the primary
            // key or uniqueness constraint instead of overwriting either side.
            db.execute(
                &format!(
                    "INSERT INTO main.{table}({columns})
                 SELECT {columns} FROM ours.{table} UNION SELECT {columns} FROM theirs.{table}"
                ),
                [],
            )?;
        }
    }
    for src in ["ours", "theirs"] {
        db.execute(
            &format!(
                "UPDATE main.sheets SET group_id=s.group_id,manual_order=s.manual_order,
                updated_at=max(sheets.updated_at,s.updated_at)
             FROM {src}.sheets s JOIN plan p ON p.id=s.id
             WHERE sheets.id=s.id AND p.organizer='{src}'"
            ),
            [],
        )?;
    }
    // Concurrent moves can append to exactly the same slot. Reordering
    // existing notes would invent intent, so ask for whole-vault review.
    if db
        .prepare(
            "SELECT 1 FROM main.sheets s JOIN ancestor.sheets b ON b.id=s.id
         WHERE s.group_id<>b.group_id AND EXISTS (
             SELECT 1 FROM main.sheets t WHERE t.id<>s.id
               AND t.group_id=s.group_id AND t.manual_order=s.manual_order)",
        )?
        .exists([])?
    {
        return Err(invalid("ambiguous move order"));
    }
    let mut copies = Vec::new();
    for conflict in conflicts {
        if policy.choice(&conflict.sheet_id) == NoteChoice::KeepBoth {
            let (source, digest) = if conflict.remote_title.is_some() {
                ("theirs", &remote.digest)
            } else if conflict.local_title.is_some() {
                ("ours", &local.digest)
            } else {
                return Err(invalid("cannot clone two deleted branches"));
            };
            copies.push(conflict_copy::copy(db, source, &conflict.sheet_id, digest)?);
        }
    }
    // The immutable bytes have a single metadata row. Independent imports with
    // different timestamps converge. Incompatible names or MIME types need review.
    db.execute_batch(
        "-- Two machines can assign different IDs to the same new tag.
         -- Merge only exact definitions; differing names, colors or scopes
         -- still encounter the dictionary's uniqueness constraints.
         CREATE TEMP TABLE tags(id TEXT PRIMARY KEY,canonical TEXT,scope_id TEXT,
                                name TEXT,match_key TEXT,color TEXT,favorite INTEGER);
         INSERT INTO tags
         SELECT id,min(id) OVER (PARTITION BY scope_id,name,match_key,color,favorite),
                scope_id,name,match_key,color,favorite
         FROM (SELECT id,scope_id,name,match_key,color,favorite FROM ours.keywords
               UNION SELECT id,scope_id,name,match_key,color,favorite FROM theirs.keywords);
         INSERT INTO main.keywords(id,scope_id,name,match_key,color,favorite)
         SELECT id,scope_id,name,match_key,color,favorite FROM tags WHERE id=canonical;
         UPDATE main.sheet_keywords SET keyword_id=canonical FROM tags
            WHERE keyword_id=tags.id AND tags.id<>canonical;
         INSERT INTO main.assets(sha256,mime,byte_len,original_name,created_at)
         SELECT sha256,mime,byte_len,original_name,min(created_at)
         FROM (SELECT sha256,mime,byte_len,original_name,created_at FROM ours.assets
               UNION ALL SELECT sha256,mime,byte_len,original_name,created_at FROM theirs.assets)
         WHERE sha256 IN (SELECT sha256 FROM main.asset_refs)
            OR (sha256 NOT IN (SELECT sha256 FROM ours.asset_refs)
                AND sha256 NOT IN (SELECT sha256 FROM theirs.asset_refs)
                AND (sha256 NOT IN (SELECT sha256 FROM ancestor.assets)
                     OR (sha256 IN (SELECT sha256 FROM ours.assets)
                         AND sha256 IN (SELECT sha256 FROM theirs.assets))))
         GROUP BY sha256,mime,byte_len,original_name;
         -- Slots have no display meaning. Repair a collision only if the group
         -- fits within the schema's three-pin limit.
         INSERT INTO main.sheet_pins(sheet_id,group_id,slot)
         SELECT sheet_id,group_id,
           CASE WHEN group_id IN (SELECT group_id FROM pins GROUP BY group_id,slot HAVING count(*)>1)
                THEN row_number() OVER (PARTITION BY group_id ORDER BY slot,sheet_id)
                ELSE slot END FROM pins;
         -- Never renumber existing rows (including trashed positions). Assign
         -- stable positions at each edge only for additions in a colliding group.
         WITH edges AS (
            SELECT group_id,min(manual_order) AS lo,max(manual_order) AS hi
            FROM ancestor.sheets GROUP BY group_id
         ), additions AS (
            SELECT s.id,s.group_id,s.manual_order,s.created_at,e.lo,e.hi
              FROM main.sheets s LEFT JOIN edges e ON s.group_id=e.group_id
             WHERE s.id NOT IN (SELECT id FROM ancestor.sheets)
               AND s.group_id IN (
                   SELECT group_id FROM main.sheets GROUP BY group_id,manual_order HAVING count(*)>1
               )
         ), ranked AS MATERIALIZED (
            SELECT id,lo-row_number() OVER (
                PARTITION BY group_id ORDER BY manual_order DESC,created_at DESC,id DESC
            ) AS pos FROM additions WHERE manual_order<lo
            UNION ALL
            SELECT id,coalesce(hi,-1)+row_number() OVER (
                PARTITION BY group_id ORDER BY manual_order,created_at,id
            ) FROM additions WHERE lo IS NULL OR manual_order>=lo
         )
         UPDATE main.sheets SET manual_order=pos FROM ranked WHERE sheets.id=ranked.id;",
    )?;
    if db
        .prepare("SELECT 1 FROM main.sheets WHERE typeof(manual_order)<>'integer'")?
        .exists([])?
    {
        return Err(invalid("merged order exceeds integer range"));
    }
    for id in copies {
        conflict_copy::materialize(db, &id)?;
    }
    validate_content(db)?;
    crate::assets::validate_references(db)?;
    rebuild(db)
}
