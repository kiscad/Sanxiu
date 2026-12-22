//! All retained checkpoints and named versions belong to their sheet, including
//! while it is in the trash. Keep one binding per sheet and hash for historical
//! use, instead of copying the binding once per keystroke.
use super::{AssetStore, valid_hash};
use crate::schema::{self, StoreError};
use crate::writer_queue::sha256_str;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{BTreeMap, BTreeSet};
use writer_core::{
    BlockKind, InlineObject, InlineSpanKind, ObjectKind, SheetSnapshot,
    xl::{BlockScanner, parse_inline_spans},
};

type Refs = BTreeMap<String, &'static str>;

fn collect_source(source: &str, refs: &mut Refs) {
    if !source.contains("asset://") {
        return;
    }
    let mut blocks = BlockScanner::default();
    let mut offset = 0;
    for line in source.split('\n') {
        let kind = blocks.classify_markdown(line, offset);
        offset += line.len() + 1;
        if !line.contains("asset://")
            || matches!(
                kind,
                BlockKind::CodeBlock { .. } | BlockKind::RawSourceBlock
            )
        {
            continue;
        }
        // A bare digest, an external URL containing the scheme as a query,
        // and examples in code are not attachments. Empty Markdown alt text
        // is legal too, even though the XL link parser expects a label.
        let spans = if line.contains(['`', '~']) {
            parse_inline_spans(line, 0, &[])
        } else {
            Vec::new()
        };
        for (start, _) in line.match_indices("asset://") {
            if line[..start]
                .chars()
                .next_back()
                .is_some_and(|c| !c.is_whitespace() && !matches!(c, '(' | '<' | '[' | '"' | '\''))
                || spans.iter().any(|span| {
                    matches!(
                        span.kind,
                        InlineSpanKind::InlineCode | InlineSpanKind::RawSourceInline
                    ) && span.full_range.contains(&start)
                })
            {
                continue;
            }
            let value = &line[start + "asset://".len()..];
            let Some((hash, tail)) = value.split_at_checked(64) else {
                continue;
            };
            if !valid_hash(hash) {
                continue;
            }
            let (extension, tail) = if let Some(after_dot) = tail.strip_prefix('.') {
                let n = after_dot
                    .bytes()
                    .take_while(u8::is_ascii_alphanumeric)
                    .count();
                if n == 0 {
                    continue;
                }
                after_dot.split_at(n)
            } else {
                ("", tail)
            };
            if tail.chars().next().is_some_and(|c| {
                !c.is_whitespace()
                    && !matches!(c, ')' | '>' | ']' | '"' | '\'' | ',' | ';' | '。' | '，')
            }) {
                continue;
            }
            let role = if extension.eq_ignore_ascii_case("lottie") {
                "dotlottie"
            } else if !extension.is_empty()
                && !matches!(
                    extension.to_ascii_lowercase().as_str(),
                    "png"
                        | "jpg"
                        | "jpeg"
                        | "gif"
                        | "webp"
                        | "bmp"
                        | "svg"
                        | "avif"
                        | "tif"
                        | "tiff"
                        | "ico"
                        | "qoi"
                )
            {
                "file"
            } else {
                "image"
            };
            refs.insert(hash.to_owned(), role);
        }
    }
}

pub(super) fn collect(source: &str, objects: &[InlineObject]) -> Refs {
    let mut refs = Refs::new();
    let mut stack = vec![(source, objects)];
    while let Some((source, objects)) = stack.pop() {
        collect_source(source, &mut refs);
        for object in objects {
            match &object.kind {
                ObjectKind::Image {
                    asset: Some(hash), ..
                } => {
                    refs.entry(hash.0.clone()).or_insert("image");
                }
                ObjectKind::Footnote { body } | ObjectKind::Annotation { note: body } => {
                    stack.push((&body.source, &body.objects));
                }
                ObjectKind::Video { url, .. } | ObjectKind::Link { url: Some(url), .. } => {
                    collect_source(url, &mut refs);
                }
                ObjectKind::Table { rows, .. } => {
                    for cell in rows.iter().flatten().filter(|cell| !cell.is_placeholder) {
                        collect_source(&cell.text, &mut refs);
                    }
                }
                _ => {}
            }
        }
    }
    refs
}

/// The same graph drives recovery, retention and integrity checks. A draft
/// may contain new Markdown URLs that have not reached the database yet.
pub fn referenced_hashes(sheet: &SheetSnapshot) -> Vec<String> {
    collect(&sheet.text_string(), &sheet.objects)
        .into_keys()
        .collect()
}

fn insert_ref(conn: &Connection, sheet: &str, hash: &str, role: &str) -> Result<(), StoreError> {
    // A pasted Markdown URI alone does not register a blob. Preserve it
    // verbatim so the link checker can still find and relink it.
    conn.execute(
        "INSERT OR IGNORE INTO asset_refs (sha256,owner_kind,owner_id,role)
         SELECT sha256,'sheet',?1,?2 FROM assets WHERE sha256=?3",
        params![sheet, role, hash],
    )?;
    Ok(())
}

pub(crate) fn tracks_unbound(conn: &Connection) -> Result<bool, StoreError> {
    Ok(conn
        .prepare("SELECT 1 FROM sqlite_master WHERE type='table' AND name='unbound_asset_uris'")?
        .exists([])?)
}

/// Older v2 vaults have no explicit distinction. Only classify a plain URI
/// as unbound if neither registration, payload nor object survives. The v1
/// recovery path and named versions always require the original attachments.
pub(crate) fn backfill_unbound(conn: &Connection) -> Result<(), StoreError> {
    let assets = local_assets(conn)?;
    let mut stmt = conn.prepare(
        "SELECT sheet_id,rev,source,objects_json FROM checkpoints WHERE instr(source,'asset://')>0",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let source: String = row.get(2)?;
        let objects: Vec<InlineObject> = serde_json::from_str(&row.get::<_, String>(3)?)?;
        let mut refs = Refs::new();
        collect_source(&source, &mut refs);
        let structured = collect("", &objects);
        for hash in refs.keys() {
            if !structured.contains_key(hash) && unknown_uri(conn, &assets, hash)? {
                conn.execute(
                    "INSERT INTO unbound_asset_uris(sheet_id,rev,sha256) VALUES(?1,?2,?3)",
                    params![row.get::<_, String>(0)?, row.get::<_, i64>(1)?, hash],
                )?;
            }
        }
    }
    Ok(())
}

fn local_assets(conn: &Connection) -> Result<AssetStore, StoreError> {
    let parent = conn
        .path()
        .and_then(|p| std::path::Path::new(p).parent())
        .unwrap_or_else(|| std::path::Path::new("."));
    AssetStore::for_vault(parent.join("assets"), true)
}

fn unknown_uri(conn: &Connection, assets: &AssetStore, hash: &str) -> Result<bool, StoreError> {
    Ok(!conn.prepare_cached(
        "SELECT 1 FROM assets WHERE sha256=?1 UNION ALL SELECT 1 FROM asset_refs WHERE sha256=?1"
    )?.exists([hash])? && assets.existing_blob(hash)?.is_none())
}

pub(crate) fn current_unbound(
    conn: &Connection,
    id: &writer_core::SheetId,
) -> Result<Vec<String>, StoreError> {
    Ok(conn.prepare_cached(
        "SELECT u.sha256 FROM unbound_asset_uris u JOIN sheets s ON s.id=u.sheet_id AND s.checkpoint_rev=u.rev WHERE s.id=?1"
    )?.query_map([&id.0], |row| row.get(0))?.collect::<Result<_,_>>()?)
}

/// Resolve preview rights once, in the same database view as the content.
/// Image rendering must not do per-frame SQLite reads or probe other vaults'
/// residual blobs. Legacy read-only snapshots can lack the marker table.
pub(crate) fn bound_assets(
    conn: &Connection,
    sheet: &writer_core::SheetId,
    rev: u64,
) -> Result<std::sync::Arc<BTreeSet<String>>, StoreError> {
    let mut hashes = conn
        .prepare_cached(
            "SELECT r.sha256 FROM asset_refs r JOIN assets a ON a.sha256=r.sha256
         JOIN sheets s ON s.id=r.owner_id AND s.checkpoint_rev=?2
         WHERE r.owner_kind='sheet' AND r.owner_id=?1 AND r.role<>'history'",
        )?
        .query_map(params![sheet.0, rev], |r| r.get(0))?
        .collect::<Result<BTreeSet<String>, _>>()?;
    if !hashes.is_empty() && tracks_unbound(conn)? {
        for literal in current_unbound(conn, sheet)? {
            hashes.remove(&literal);
        }
    }
    Ok(hashes.into())
}

/// Propagate verified literal links when re-keying a note. The destination
/// may already hold the same hash on a different note.
pub(crate) fn mark_unbound(
    conn: &Connection,
    sheet: &SheetSnapshot,
    hashes: &[String],
) -> Result<(), StoreError> {
    if hashes.is_empty() {
        return Ok(());
    }
    let mut refs = Refs::new();
    collect_source(&sheet.text_string(), &mut refs);
    let structured = collect("", &sheet.objects);
    for hash in hashes {
        if !refs.contains_key(hash) || structured.contains_key(hash) {
            return Err(StoreError::IntegrityFailed(
                "invalid literal attachment link".into(),
            ));
        }
        conn.execute(
            "INSERT OR IGNORE INTO unbound_asset_uris(sheet_id,rev,sha256) VALUES(?1,?2,?3)",
            params![sheet.id.0, sheet.rev.0, hash],
        )?;
        conn.execute(
            "DELETE FROM asset_refs WHERE owner_kind='sheet' AND owner_id=?1 AND sha256=?2
             AND role IN ('image','dotlottie','file')",
            params![sheet.id.0, hash],
        )?;
    }
    Ok(())
}

fn literal(conn: &Connection, sheet: &str, rev: u64, hash: &str) -> Result<bool, StoreError> {
    Ok(conn
        .prepare_cached(
            "SELECT 1 FROM unbound_asset_uris WHERE sheet_id=?1 AND rev=?2 AND sha256=?3",
        )?
        .exists(params![sheet, rev, hash])?)
}

/// A foreign URI stays text across edits, even if another note imports
/// matching bytes. A verified import on this note can bind it explicitly.
fn unbound_on_save(
    conn: &Connection,
    sheet: &str,
    rev: u64,
    hash: &str,
) -> Result<bool, StoreError> {
    if literal(conn, sheet, rev, hash)? {
        return Ok(true);
    }
    let registered = conn
        .prepare_cached("SELECT 1 FROM assets WHERE sha256=?1")?
        .exists([hash])?;
    let inherited = conn.prepare_cached(
        "SELECT 1 FROM unbound_asset_uris u JOIN sheets s ON s.id=u.sheet_id AND s.checkpoint_rev=u.rev
         WHERE s.id=?1 AND u.sha256=?2"
    )?.exists(params![sheet, hash])?;
    if registered {
        return Ok(inherited && !conn.prepare_cached(
            "SELECT 1 FROM asset_refs WHERE owner_kind='sheet' AND owner_id=?1 AND sha256=?2 AND role<>'history'"
        )?.exists(params![sheet, hash])?);
    }
    if !inherited {
        // A previously managed link cannot turn into plain text just because
        // its metadata was damaged. Only inspect the old body on first paste.
        let previous = conn
            .prepare_cached(
                "SELECT c.source,c.objects_json FROM sheets s JOIN checkpoints c
             ON s.id=c.sheet_id AND s.checkpoint_rev=c.rev WHERE s.id=?1 AND c.rev<>?2
             AND (instr(c.source,?3)>0 OR instr(c.objects_json,?3)>0)",
            )?
            .query_row(params![sheet, rev, hash], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .optional()?;
        if let Some((source, objects)) = previous {
            let objects: Vec<InlineObject> = serde_json::from_str(&objects)?;
            if collect(&source, &objects).contains_key(hash) {
                return Err(StoreError::IntegrityFailed(format!(
                    "lost asset metadata for {hash}"
                )));
            }
        }
    }
    Ok(true)
}

/// Called in the checkpoint transaction, before advancing checkpoint_rev.
/// Only inspect old contents if a managed reference actually disappears.
pub(crate) fn record_current(
    conn: &Connection,
    sheet: &str,
    source: &str,
    objects: &[InlineObject],
    revision: Option<u64>,
) -> Result<usize, StoreError> {
    let mut current = collect(source, objects);
    if let Some(rev) = revision
        && !current.is_empty()
    {
        let structured = collect("", objects);
        let mut unbound = Vec::new();
        for hash in current.keys() {
            if !structured.contains_key(hash) && unbound_on_save(conn, sheet, rev, hash)? {
                conn.execute(
                    "INSERT OR IGNORE INTO unbound_asset_uris(sheet_id,rev,sha256) VALUES(?1,?2,?3)",
                    params![sheet, rev, hash],
                )?;
                unbound.push(hash.to_owned());
            }
        }
        for hash in unbound {
            current.remove(&hash);
        }
    }
    let managed = conn
        .prepare(
            "SELECT sha256,role FROM asset_refs WHERE owner_kind='sheet' AND owner_id=?1
         AND role IN ('image','dotlottie','file')",
        )?
        .query_map([sheet], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (hash, role) in &current {
        insert_ref(conn, sheet, hash, role)?;
        conn.execute(
            "DELETE FROM asset_refs WHERE owner_kind='sheet' AND owner_id=?1 AND sha256=?2 AND role='history'",
            params![sheet, hash],
        )?;
    }
    let mut removed = 0;
    for (hash, role) in managed {
        if current.get(&hash).is_some_and(|r| *r == role) {
            continue;
        }
        if !current.contains_key(&hash) {
            if retained_by_sheet(conn, sheet, &hash)? {
                insert_ref(conn, sheet, &hash, "history")?;
            } else if revision.is_some() {
                // Importing a file and committing its URI are separate writer
                // jobs. An intervening save must not unpin a pending import.
                continue;
            }
        }
        removed += conn.execute(
            "DELETE FROM asset_refs WHERE owner_kind='sheet' AND owner_id=?1 AND sha256=?2 AND role=?3",
            params![sheet, hash, role],
        )?;
    }
    Ok(removed)
}

fn retained_by_sheet(conn: &Connection, sheet: &str, hash: &str) -> Result<bool, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT source,objects_json FROM checkpoints WHERE sheet_id=?1
            AND (instr(source,?2)>0 OR instr(objects_json,?2)>0)
         UNION ALL SELECT source,objects_json FROM versions WHERE sheet_id=?1
            AND (instr(source,?2)>0 OR instr(objects_json,?2)>0)",
    )?;
    let mut rows = stmt.query(params![sheet, hash])?;
    while let Some(row) = rows.next()? {
        let source: String = row.get(0)?;
        let json: String = row.get(1)?;
        let objects: Vec<InlineObject> = serde_json::from_str(&json)?;
        if collect(&source, &objects).contains_key(hash) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[derive(Debug)]
struct Missing {
    role: &'static str,
    origin: String,
}

type MissingRefs = BTreeMap<(String, String), Missing>;

/// Read before writing. A reference owned by another sheet is insufficient:
/// purging that sheet must not make this checkpoint unrestorable.
fn scan(
    conn: &Connection,
    full: bool,
    source_assets: Option<&AssetStore>,
) -> Result<MissingRefs, StoreError> {
    let legacy = schema::schema_version(conn)? == Some(1);
    if conn.prepare(
        "SELECT 1 FROM sheets s LEFT JOIN checkpoints c ON c.sheet_id=s.id AND c.rev=s.checkpoint_rev
         WHERE c.sheet_id IS NULL OR (?1 AND s.head_rev <> s.checkpoint_rev)",
    )?.exists([!legacy])? {
        return Err(StoreError::IntegrityFailed("missing or stale current checkpoint".into()));
    }
    let mut stmt = conn.prepare(
        "SELECT c.sheet_id,c.source,c.objects_json,c.rev=s.checkpoint_rev,c.checksum,c.rev,NULL
           FROM checkpoints c JOIN sheets s ON c.sheet_id=s.id
          WHERE ?1 OR c.objects_json<>'[]' OR instr(c.source,'asset://')>0
         UNION ALL
         SELECT sheet_id,source,objects_json,0,NULL,rev,id FROM versions
          WHERE ?1 OR objects_json<>'[]' OR instr(source,'asset://')>0",
    )?;
    let mut linked = conn.prepare(
        "SELECT 1 FROM asset_refs r JOIN assets a ON a.sha256=r.sha256
          WHERE r.owner_kind='sheet' AND r.owner_id=?1 AND r.sha256=?2 AND (?3=0 OR r.role<>'history')",
    )?;
    let tracked = tracks_unbound(conn)?;
    let local;
    let assets = if let Some(assets) = source_assets {
        assets
    } else {
        local = local_assets(conn)?;
        &local
    };
    let mut missing = MissingRefs::new();
    let mut rows = stmt.query([full])?;
    while let Some(row) = rows.next()? {
        let sheet: String = row.get(0)?;
        let source: String = row.get(1)?;
        let json: String = row.get(2)?;
        let current: bool = row.get(3)?;
        let checksum: Option<String> = row.get(4)?;
        let revision: i64 = row.get(5)?;
        let version: Option<String> = row.get(6)?;
        if checksum.is_some_and(|checksum| sha256_str(&source, &json) != checksum) {
            return Err(StoreError::IntegrityFailed(format!(
                "checkpoint checksum mismatch for sheet {sheet} revision {revision}"
            )));
        }
        let objects: Vec<InlineObject> = serde_json::from_str(&json)?;
        let mut refs = collect(&source, &objects);
        if tracked && version.is_none() && !legacy {
            let mut literals = conn.prepare_cached(
                "SELECT sha256 FROM unbound_asset_uris WHERE sheet_id=?1 AND rev=?2",
            )?;
            let mut marked = literals.query(params![sheet, revision])?;
            while let Some(mark) = marked.next()? {
                let hash: String = mark.get(0)?;
                if refs.remove(&hash).is_none() || collect("", &objects).contains_key(&hash) {
                    return Err(StoreError::IntegrityFailed(format!(
                        "invalid literal asset URI for sheet {sheet} revision {revision}"
                    )));
                }
            }
        }
        for (hash, role) in refs {
            if !valid_hash(&hash) {
                return Err(StoreError::IntegrityFailed(format!(
                    "invalid image hash for sheet {sheet} revision {revision}"
                )));
            }
            if linked.exists(params![sheet, hash, current])? {
                continue;
            }
            // Pre-upgrade safety copies must be readable without modifying
            // the source. Once tracked, never guess from the filesystem.
            if !tracked
                && !legacy
                && version.is_none()
                && !collect("", &objects).contains_key(&hash)
                && unknown_uri(conn, assets, &hash)?
            {
                continue;
            }
            let key = (sheet.clone(), hash);
            if current || !missing.contains_key(&key) {
                let origin = match &version {
                    Some(id) => format!("version {id}"),
                    None => format!("checkpoint {revision}"),
                };
                missing.insert(
                    key,
                    Missing {
                        role: if current { role } else { "history" },
                        origin,
                    },
                );
            }
        }
    }
    Ok(missing)
}

pub(crate) fn validate_references(conn: &Connection) -> Result<(), StoreError> {
    validate_references_with_assets(conn, None)
}

pub(crate) fn validate_references_with_assets(
    conn: &Connection,
    source_assets: Option<&AssetStore>,
) -> Result<(), StoreError> {
    if let Some(((sheet, hash), info)) = scan(conn, true, source_assets)?.into_iter().next() {
        return Err(StoreError::IntegrityFailed(format!(
            "missing asset reference {hash} for sheet {sheet} {}",
            info.origin
        )));
    }
    if conn
        .prepare(
            "SELECT 1 FROM asset_refs r LEFT JOIN assets a ON a.sha256=r.sha256
         LEFT JOIN sheets s ON r.owner_kind='sheet' AND r.owner_id=s.id
         WHERE a.sha256 IS NULL OR a.byte_len<0 OR (r.owner_kind='sheet' AND s.id IS NULL)",
        )?
        .exists([])?
    {
        return Err(StoreError::IntegrityFailed(
            "asset metadata or owner missing".into(),
        ));
    }
    Ok(())
}

/// Include explicit attachments and lost bindings derived from the content.
/// File paths must never be taken from the note text or backup manifest.
pub(crate) fn recovery_keys(conn: &Connection) -> Result<BTreeSet<String>, StoreError> {
    let mut hashes = conn
        .prepare("SELECT DISTINCT sha256 FROM asset_refs")?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<BTreeSet<_>, _>>()?;
    if hashes.iter().any(|hash| !valid_hash(hash)) {
        return Err(StoreError::IntegrityFailed("invalid asset key".into()));
    }
    hashes.extend(scan(conn, true, None)?.into_keys().map(|(_, hash)| hash));
    Ok(hashes)
}

pub(crate) fn needs_recovery(conn: &Connection, assets: &AssetStore) -> Result<bool, StoreError> {
    Ok(!scan(conn, false, Some(assets))?.is_empty() || assets.verify_files(conn).is_err())
}

/// Only add missing records for existing, verified local bytes. No deletion,
/// revision rewrite or schema marker. Reopening a healthy library is a no-op.
pub(crate) fn repair_references(conn: &Connection, assets: &AssetStore) -> Result<(), StoreError> {
    if scan(conn, false, Some(assets))?.is_empty() {
        return Ok(());
    }
    let tx = schema::write_transaction(conn)?;
    repair_in_transaction(&tx, assets)?;
    tx.commit()?;
    Ok(())
}

pub(crate) fn repair_in_transaction(
    tx: &Connection,
    assets: &AssetStore,
) -> Result<(), StoreError> {
    let mut verified = BTreeSet::new();
    for ((sheet, hash), info) in scan(tx, false, Some(assets))? {
        if verified.insert(hash.clone()) {
            let len = assets.checked_len(&hash)?.ok_or_else(|| {
                StoreError::IntegrityFailed(format!(
                    "missing or damaged asset {hash} for sheet {sheet} {}",
                    info.origin
                ))
            })?;
            // A prior GC may have lost metadata but left the real file behind.
            // Use deterministic neutral metadata rather than guessing its name.
            tx.execute(
                "INSERT OR IGNORE INTO assets(sha256,mime,byte_len,original_name,created_at)
                 VALUES(?1,'application/octet-stream',?2,?1,0)",
                params![hash, len],
            )?;
            check_length(tx, &hash, len)?;
        }
        insert_ref(tx, &sheet, &hash, info.role)?;
    }
    Ok(())
}

fn check_length(conn: &Connection, hash: &str, len: u64) -> Result<(), StoreError> {
    if !conn
        .prepare_cached("SELECT 1 FROM assets WHERE sha256=?1 AND byte_len=?2")?
        .exists(params![hash, len])?
    {
        return Err(StoreError::IntegrityFailed(format!(
            "missing or incorrect asset metadata {hash}"
        )));
    }
    Ok(())
}

/// Restore operations must not advance the visible revision to a snapshot
/// whose images the user cannot actually open.
pub(crate) fn verify_sheet_blobs(
    conn: &Connection,
    sheet: &SheetSnapshot,
) -> Result<(), StoreError> {
    verify_blobs(conn, sheet, true, &[])
}

pub(crate) fn verify_version_blobs(
    conn: &Connection,
    sheet: &SheetSnapshot,
) -> Result<(), StoreError> {
    verify_blobs(conn, sheet, false, &[])
}

pub(crate) fn verify_merged_blobs(
    conn: &Connection,
    sheet: &SheetSnapshot,
    inherited: &[String],
) -> Result<(), StoreError> {
    verify_blobs(conn, sheet, true, inherited)
}

fn verify_blobs(
    conn: &Connection,
    sheet: &SheetSnapshot,
    allow_literal: bool,
    inherited: &[String],
) -> Result<(), StoreError> {
    let refs = collect(&sheet.text_string(), &sheet.objects);
    if refs.is_empty() {
        return Ok(());
    }
    let assets = local_assets(conn)?;
    for hash in refs.keys() {
        if inherited.contains(hash) || literal(conn, &sheet.id.0, sheet.rev.0, hash)? {
            if allow_literal && !collect("", &sheet.objects).contains_key(hash) {
                continue;
            }
            return Err(StoreError::IntegrityFailed(format!(
                "unresolved asset {hash} for sheet {} revision {}",
                sheet.id.0, sheet.rev.0
            )));
        }
        let len = assets.checked_len(hash)?.ok_or_else(|| {
            StoreError::IntegrityFailed(format!(
                "missing or damaged asset {hash} for sheet {}",
                sheet.id.0
            ))
        })?;
        check_length(conn, hash, len)?;
    }
    Ok(())
}

pub(super) fn current_objects(
    conn: &Connection,
    sheet: &str,
) -> Result<Vec<InlineObject>, StoreError> {
    let json: Option<String> = conn.query_row(
        "SELECT c.objects_json FROM checkpoints c JOIN sheets s ON c.sheet_id=s.id AND c.rev=s.checkpoint_rev WHERE s.id=?1",
        [sheet], |r| r.get(0),
    ).optional()?;
    Ok(serde_json::from_str(json.as_deref().unwrap_or("[]"))?)
}
