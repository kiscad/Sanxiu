//! Separate the capture library's identity from any one physical vault grant.
//! Incoming note replacements never attach the old local files to a new vault.
use super::*;
use rusqlite::backup::Backup;
use std::collections::BTreeSet;

fn exists(dir: &Path) -> Result<bool> {
    match dir.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Ok(m) if m.is_dir() => Ok(true),
        Ok(_) => Err(invalid("invalid capture root")),
        Err(e) => Err(e.into()),
    }
}

pub(crate) fn quarantine_if_mismatched(root: &Path) -> Result<()> {
    let dir = root.join(DIRECTORY);
    if !exists(&dir)? {
        return Ok(());
    }
    let _lock = directory_lock(&dir, true)?;
    let owner = vault_identity(root)?;
    // Under the exclusive lock only, permit SQLite to roll back a hot
    // journal before checking ownership. A read-only connection cannot do it.
    let db = catalog(&dir, dir.join(format!("{DATABASE}-journal")).try_exists()?)?;
    if bound(&db, &owner)? {
        return Ok(());
    }
    drop(db);
    // A stale folder can follow a crash between a successful note join and
    // retiring the previous local capture binding. Keep it intact for recovery.
    let dest = root.join(format!(".capture-detached-{}", uuid()));
    fs::rename(&dir, dest)?;
    File::open(root)?.sync_all()?;
    Ok(())
}

pub(crate) fn authorize_renewal(vault: &Path, old_id: &str, next_id: &str) -> Result<()> {
    let dir = vault.join(DIRECTORY);
    if !exists(&dir)? {
        return Ok(());
    }
    let _lock = directory_lock(&dir, true)?;
    let db = catalog(&dir, true)?;
    if !bound(&db, old_id)? || vault_identity(vault)? != old_id || Uuid::parse_str(next_id).is_err()
    {
        return Err(invalid("capture vault changed"));
    }
    // The old ID is still valid until the note transaction commits. If it
    // never commits, no future user of this path can guess the pending UUID.
    db.execute(
        "UPDATE metadata SET vault=?,pending=? WHERE singleton=1",
        params![old_id, next_id],
    )?;
    Ok(())
}

pub(crate) fn rebind(dir: &Path, id: &str) -> Result<()> {
    if Uuid::parse_str(id).is_err() {
        return Err(invalid("invalid restored owner"));
    }
    let _lock = directory_lock(dir, true)?;
    let db = catalog(dir, true)?;
    db.execute(
        "UPDATE metadata SET vault=?,pending=NULL WHERE singleton=1",
        [id],
    )?;
    Ok(())
}
pub(crate) fn prepare_import(dir: &Path, id: &str, package: &str) -> Result<()> {
    if Uuid::parse_str(id).is_err() || !crate::assets::valid_hash(package) {
        return Err(invalid("invalid capture package owner"));
    }
    let _lock = directory_lock(dir, true)?;
    let mut db = catalog(dir, true)?;
    let tx = db.transaction()?;
    tx.execute_batch("DELETE FROM projects; DELETE FROM retired;")?;
    tx.execute(
        "UPDATE metadata SET vault=?,pending=NULL,package=? WHERE singleton=1",
        params![id, package],
    )?;
    tx.commit()?;
    Ok(())
}
pub(crate) fn imported_from(dir: &Path) -> Result<Option<String>> {
    let _lock = directory_lock(dir, false)?;
    let db = catalog(dir, false)?;
    Ok(
        db.query_row("SELECT package FROM metadata WHERE singleton=1", [], |r| {
            r.get(0)
        })?,
    )
}

fn references(db: &Connection) -> Result<BTreeSet<String>> {
    let mut stmt = db.prepare("SELECT DISTINCT hash FROM images")?;
    let keys = stmt
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<BTreeSet<String>>>()?;
    if keys.iter().any(|key| !crate::assets::valid_hash(key)) {
        return Err(invalid("invalid capture image key"));
    }
    Ok(keys)
}

/// Copies a consistent SQLite snapshot and only its referenced blobs into a
/// new, private directory. Returns false for a vault without local captures.
pub fn snapshot(root: &Path, target: &Path) -> Result<bool> {
    let dir = root.join(DIRECTORY);
    if !exists(&dir)? {
        return Ok(false);
    }
    let _lock = directory_lock(&dir, false)?;
    let db = catalog(&dir, false)?;
    let id = if root.join("FORMAT").is_file() {
        super::vault_identity(root)?
    } else {
        check_file(&root.join("library.sqlite"))?;
        crate::drive::VaultBundle::local_id(root)?
    };
    if !bound(&db, &id)? || target.try_exists()? {
        return Err(invalid("capture snapshot target changed"));
    }
    let source = AssetStore::for_pool(dir.join("blobs"), true)?;
    let keys = references(&db)?;
    let parent = target.parent().ok_or_else(absent)?;
    let mut size = space::database_bytes(&db)?;
    for hash in &keys {
        let path = source.existing_blob(hash)?.ok_or_else(absent)?;
        let bytes = path.metadata()?.len();
        if bytes > ingest::IMAGE_LIMIT as u64 {
            return Err(invalid("oversized image"));
        }
        size = size.saturating_add(bytes);
    }
    space::require_output(parent, size)?;
    let stage = tempfile::Builder::new()
        .prefix(".capture-snapshot-")
        .tempdir_in(parent)?;
    fs::set_permissions(stage.path(), fs::Permissions::from_mode(0o700))?;
    let path = stage.path().join(DATABASE);
    {
        let mut copy = Connection::open(&path)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        Backup::new(&db, &mut copy)?.run_to_completion(128, Duration::from_millis(2), None)?;
        copy.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA journal_mode=DELETE;")?;
    }
    File::open(&path)?.sync_all()?;
    let blobs = AssetStore::new(stage.path().join("blobs"))?;
    for hash in keys {
        let src = source.existing_blob(&hash)?.ok_or_else(absent)?;
        let tmp = blobs.stage(&hash)?;
        crate::backup::copy_blob(&src, tmp.path(), &hash)?;
        blobs.publish(tmp, &hash)?;
    }
    File::open(blobs.root())?.sync_all()?;
    let current_id = if root.join("FORMAT").is_file() {
        super::vault_identity(root)?
    } else {
        crate::drive::VaultBundle::local_id(root)?
    };
    if current_id != id {
        return Err(invalid("vault changed during capture backup"));
    }
    space::publish_directory(stage, target)?;
    Ok(true)
}

fn schema_rows(db: &Connection) -> Result<Vec<(String, String, String, String)>> {
    Ok(db
        .prepare(
            "SELECT type,name,tbl_name,coalesce(sql,'') FROM sqlite_schema ORDER BY type,name",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<rusqlite::Result<_>>()?)
}
fn verify_catalog(db: &Connection) -> Result<()> {
    let expected = Connection::open_in_memory()?;
    expected.execute_batch(DDL)?;
    if schema_rows(db)? != schema_rows(&expected)?
        || db.prepare("PRAGMA foreign_key_check")?.exists([])?
        || db.query_row("PRAGMA integrity_check(1)", [], |r| r.get::<_, String>(0))? != "ok"
    {
        return Err(invalid("invalid capture catalog schema or references"));
    }
    let (library, vault, pending, package): (String, String, Option<String>, Option<String>) = db
        .query_row(
        "SELECT library,vault,pending,package FROM metadata WHERE singleton=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    if [Some(library), Some(vault), pending]
        .into_iter()
        .flatten()
        .any(|s| Uuid::parse_str(&s).is_err())
        || package
            .as_deref()
            .is_some_and(|s| !crate::assets::valid_hash(s))
    {
        return Err(invalid("invalid capture metadata"));
    }
    if db
        .prepare(
            "SELECT 1 FROM event_history h JOIN events e ON h.request=e.request JOIN revisions r ON r.id=h.revision WHERE e.source<>r.source
        UNION ALL SELECT 1 FROM sources s WHERE NOT EXISTS (SELECT 1 FROM events e WHERE e.source=s.id)
          OR (s.reading IS NOT NULL AND NOT EXISTS(SELECT 1 FROM revisions r WHERE r.source=s.id AND r.id=s.reading))
        UNION ALL SELECT 1 FROM sources s WHERE s.last_event<>coalesce((SELECT max(e.seq) FROM events e WHERE e.source=s.id AND e.undone=0),0)
          OR (s.state='reading')<>(s.reading IS NOT NULL)
        UNION ALL SELECT 1 FROM events e WHERE e.duplicate NOT IN (0,1) OR NOT EXISTS (SELECT 1 FROM event_history h WHERE h.request=e.request AND h.revision=e.revision)
        UNION ALL SELECT 1 FROM revisions r WHERE length(payload)>4194304 OR NOT EXISTS (SELECT 1 FROM event_history h WHERE h.revision=r.id)
        UNION ALL SELECT 1 FROM retired t JOIN events e ON t.request=e.request",
        )?
        .exists([])?
    {
        return Err(invalid("broken capture event or history"));
    }
    for row in db
        .prepare("SELECT id FROM sources UNION ALL SELECT id FROM revisions UNION ALL SELECT id FROM anchors")?
        .query_map([], |r| r.get::<_, String>(0))?
    {
        if Uuid::parse_str(&row?).is_err() {
            return Err(invalid("invalid capture identifier"));
        }
    }
    for row in db
        .prepare("SELECT title FROM sources WHERE title<>''")?
        .query_map([], |r| r.get::<_, String>(0))?
    {
        let title = row?;
        if ingest::clean(&title, 4096)? != title {
            return Err(invalid("invalid capture title"));
        }
    }
    for row in db
        .prepare("SELECT request,digest,note FROM events")?
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
    {
        let (request, digest, note) = row?;
        if !ingest::key(&request)
            || !crate::assets::valid_hash(&digest)
            || ingest::clean(&note, 16384)? != note
        {
            return Err(invalid("invalid capture event"));
        }
    }
    let attached = ingest::verify_bindings(db)?;
    let mut refs = db.prepare("SELECT slot,hash FROM images WHERE revision=? ORDER BY slot")?;
    let mut metadata = db.prepare(
        "SELECT 1 FROM revisions WHERE id=? AND title=? AND author=? AND published=? AND platform=? AND url=? AND scope=?
        AND missing=? AND saved=? AND score=? AND preview=? AND folded=?",
    )?;
    for row in db
        .prepare("SELECT r.id,s.identity,s.reading=r.id,s.block,s.pos,s.id FROM revisions r JOIN sources s ON s.id=r.source")?
        .query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<bool>>(2)?, r.get::<_, usize>(3)?, r.get::<_, usize>(4)?, r.get::<_, String>(5)?))
        })?
    {
        let (id, identity, reading, block, pos, source) = row?;
        let doc = ingest::payload(db, &id)?;
        let matches_identity = if identity.starts_with("separate:") {
            identity == ingest::separate_identity(&source, &doc)?
        } else { match ingest::source_key(&doc) {
            // Older v1 writers used the cleaned URL for X's /i/web/status
            // alias. Accept that original binding without rewriting anchors.
            Some(expected) => expected == identity || (expected.starts_with("x:") && doc.platform == "x" && doc.url.contains("/i/web/status/") && identity == format!("x:{}", doc.url)),
            None => identity.strip_prefix("local:").is_some_and(|id| Uuid::parse_str(id).is_ok()),
        }};
        if !matches_identity && !attached.contains(&source) {
            return Err(invalid("capture source mismatch"));
        }
        if reading == Some(true) && !(doc.blocks.is_empty() && block == 0 && pos == 0 || doc.blocks.get(block).is_some_and(|b| writer_core::coords::is_grapheme_boundary(&b.text, pos))) {
            return Err(invalid("invalid capture position"));
        }
        let (missing, saved, score, preview, folded) = ingest::stats(&doc);
        if !metadata.exists(params![id, doc.title, doc.author, doc.published, doc.platform, doc.url, doc.scope, missing, saved, score, preview, folded])? {
            return Err(invalid("invalid capture metadata projection"));
        }
        let expected: Vec<_> = doc.blocks.iter().enumerate().filter(|(_, b)| !b.image.is_empty()).map(|(i, b)| (i, b.image.clone())).collect();
        let listed = refs.query_map([id], |r| Ok((r.get::<_, usize>(0)?, r.get::<_, String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        if listed != expected {
            return Err(invalid("broken capture image references"));
        }
        ingest::check_payload(doc)?;
    }
    for anchor in query::anchors(db, None, None)? {
        let doc = ingest::payload(db, &anchor.revision_id)?;
        if query::extract(&doc.blocks, &anchor.ranges)? != anchor.quote
            || ingest::clean(&anchor.comment, 16384)? != anchor.comment
        {
            return Err(invalid("invalid capture quote"));
        }
    }
    Ok(())
}

/// Validates a standalone capture directory before any trusted use. Extra
/// payloads, scripts in schema, broken links, and unowned images are rejected.
pub fn verify(dir: &Path) -> Result<()> {
    let _lock = directory_lock(dir, false)?;
    for name in fs::read_dir(dir)? {
        if !matches!(name?.file_name().to_str(), Some(DATABASE | "blobs")) {
            return Err(invalid("unexpected capture file"));
        }
    }
    let db = catalog(dir, false)?;
    verify_catalog(&db)?;
    let mut keys = references(&db)?;
    let blobs = dir.join("blobs");
    for sub in fs::read_dir(&blobs)? {
        let folder = sub?;
        if !folder.file_type()?.is_dir() || folder.file_name().len() != 2 {
            return Err(invalid("invalid capture blob directory"));
        }
        for entry in fs::read_dir(folder.path())? {
            let file = entry?;
            let hash = file
                .file_name()
                .into_string()
                .map_err(|_| invalid("invalid blob name"))?;
            if !keys.remove(&hash)
                || folder.file_name() != std::ffi::OsStr::new(&hash[..2])
                || !file.file_type()?.is_file()
                || file.metadata()?.len() > ingest::IMAGE_LIMIT as u64
            {
                return Err(invalid("unexpected capture image"));
            }
            check_file(&file.path())?;
            let bytes = fs::read(file.path())?;
            if digest(&bytes) != hash || !ingest::validate_image(&bytes) {
                return Err(invalid("damaged capture image"));
            }
        }
    }
    if !keys.is_empty() {
        return Err(invalid("missing capture image"));
    }
    Ok(())
}
