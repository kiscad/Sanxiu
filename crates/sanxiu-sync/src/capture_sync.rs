//! Logical export and conflict-free merge of `capture-v1/catalog.sqlite` + `blobs/`.
//! Never transfers raw `.sqlite` database files across machines; merges individual
//! sources, revisions, events, images, projects, related links, and citation anchors.
use super::model::CaptureSyncState;
use sanxiu_store::capture::{CaptureStore, directory_lock};
use sanxiu_store::schema::StoreError;
use rusqlite::{Connection, OpenFlags, params};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;

const CAPTURE_DIR: &str = "capture-v1";
const CATALOG: &str = "catalog.sqlite";

fn open_catalog(dir: &Path, write: bool) -> Result<Connection, StoreError> {
    let flags = if write {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let conn = Connection::open_with_flags(dir.join(CATALOG), flags)?;
    conn.execute_batch(
        "PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL; PRAGMA busy_timeout=3000;",
    )?;
    if !write {
        conn.execute_batch("PRAGMA query_only=ON;")?;
    }
    Ok(conn)
}

/// Export all logical records and referenced blob hashes from `<vault>/capture-v1`.
pub fn export_capture_state(vault_root: &Path) -> Result<CaptureSyncState, StoreError> {
    let dir = vault_root.join(CAPTURE_DIR);
    if !dir.join(CATALOG).is_file() {
        return Ok(CaptureSyncState::default());
    }
    let _lock = directory_lock(&dir, false)?;
    let conn = open_catalog(&dir, false)?;

    let sources = conn
        .prepare(
            "SELECT id, identity, title, last_event, archived, trashed, state, reading, block, pos
             FROM sources ORDER BY id",
        )?
        .query_map([], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "identity": r.get::<_, String>(1)?,
                "title": r.get::<_, String>(2)?,
                "last_event": r.get::<_, i64>(3)?,
                "archived": r.get::<_, i64>(4)?,
                "trashed": r.get::<_, i64>(5)?,
                "state": r.get::<_, String>(6)?,
                "reading": r.get::<_, Option<String>>(7)?,
                "block": r.get::<_, i64>(8)?,
                "pos": r.get::<_, i64>(9)?,
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let revisions = conn
        .prepare(
            "SELECT id, source, digest, title, author, published, platform, url, scope,
                    preview, created, score, missing, saved, folded, payload
             FROM revisions ORDER BY seq",
        )?
        .query_map([], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "source": r.get::<_, String>(1)?,
                "digest": r.get::<_, String>(2)?,
                "title": r.get::<_, String>(3)?,
                "author": r.get::<_, String>(4)?,
                "published": r.get::<_, String>(5)?,
                "platform": r.get::<_, String>(6)?,
                "url": r.get::<_, String>(7)?,
                "scope": r.get::<_, String>(8)?,
                "preview": r.get::<_, String>(9)?,
                "created": r.get::<_, i64>(10)?,
                "score": r.get::<_, i64>(11)?,
                "missing": r.get::<_, i64>(12)?,
                "saved": r.get::<_, i64>(13)?,
                "folded": r.get::<_, String>(14)?,
                "payload": r.get::<_, String>(15)?,
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let events = conn
        .prepare(
            "SELECT request, digest, source, revision, created, note, duplicate, undone
             FROM events ORDER BY seq",
        )?
        .query_map([], |r| {
            Ok(json!({
                "request": r.get::<_, String>(0)?,
                "digest": r.get::<_, String>(1)?,
                "source": r.get::<_, String>(2)?,
                "revision": r.get::<_, String>(3)?,
                "created": r.get::<_, i64>(4)?,
                "note": r.get::<_, String>(5)?,
                "duplicate": r.get::<_, i64>(6)?,
                "undone": r.get::<_, i64>(7)?,
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let retired = conn
        .prepare("SELECT request FROM retired ORDER BY request")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;

    let event_history = conn
        .prepare("SELECT request, revision FROM event_history ORDER BY revision, request")?
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;

    let images = conn
        .prepare("SELECT revision, slot, hash FROM images ORDER BY revision, slot")?
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let projects = conn
        .prepare("SELECT source, project FROM projects ORDER BY source, project")?
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;

    let related = conn
        .prepare("SELECT left_id, right_id FROM related ORDER BY left_id, right_id")?
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;

    let anchors = conn
        .prepare(
            "SELECT id, revision, ranges, quote, comment, citation, confirmed
             FROM anchors ORDER BY id",
        )?
        .query_map([], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "revision": r.get::<_, String>(1)?,
                "ranges": r.get::<_, String>(2)?,
                "quote": r.get::<_, String>(3)?,
                "comment": r.get::<_, String>(4)?,
                "citation": r.get::<_, i64>(5)?,
                "confirmed": r.get::<_, i64>(6)?,
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut blob_set = BTreeSet::new();
    for (_, _, h) in &images {
        let p = dir.join("blobs").join(&h[..2.min(h.len())]).join(h);
        if p.is_file() {
            blob_set.insert(h.clone());
        }
    }

    Ok(CaptureSyncState {
        sources,
        revisions,
        events,
        retired,
        event_history,
        images,
        projects,
        related,
        anchors,
        blob_hashes: blob_set.into_iter().collect(),
    })
}

/// Read a single content-addressed capture blob from `<vault>/capture-v1/blobs/`.
pub fn read_capture_blob(vault_root: &Path, sha256: &str) -> Result<Vec<u8>, StoreError> {
    if !sanxiu_store::assets::valid_hash(sha256) {
        return Err(StoreError::IntegrityFailed("invalid capture blob hash".into()));
    }
    let path = vault_root
        .join(CAPTURE_DIR)
        .join("blobs")
        .join(&sha256[..2])
        .join(sha256);
    let data = fs::read(&path)?;
    let actual = format!("{:x}", Sha256::digest(&data));
    if actual != sha256 {
        return Err(StoreError::IntegrityFailed("capture blob checksum mismatch".into()));
    }
    Ok(data)
}

/// Merge remote logical capture records and blobs into the local `capture-v1/catalog.sqlite`.
/// Returns `true` if any local capture row or blob was added or updated.
pub fn merge_capture_state(
    vault_root: &Path,
    remote: &CaptureSyncState,
    blobs: &BTreeMap<String, Vec<u8>>,
) -> Result<bool, StoreError> {
    if remote.is_empty() {
        return Ok(false);
    }
    // Ensure local capture store exists and is bound to this vault's instance_id.
    let _store = CaptureStore::open(vault_root)?;
    let dir = vault_root.join(CAPTURE_DIR);
    let _lock = directory_lock(&dir, true)?;

    // 1. Persist any missing image blobs atomically before touching SQLite.
    let mut changed = false;
    for hash in &remote.blob_hashes {
        if !sanxiu_store::assets::valid_hash(hash) {
            continue;
        }
        let bucket = dir.join("blobs").join(&hash[..2]);
        let target = bucket.join(hash);
        if target.is_file() {
            continue;
        }
        let Some(data) = blobs.get(hash) else {
            continue;
        };
        let actual = format!("{:x}", Sha256::digest(data));
        if actual != *hash {
            return Err(StoreError::IntegrityFailed("incoming capture blob hash mismatch".into()));
        }
        sanxiu_store::profile::create_private_dir(&bucket)?;
        let mut tmp = tempfile::Builder::new().prefix(".cap-").tempfile_in(&bucket)?;
        tmp.write_all(data)?;
        tmp.as_file().sync_all()?;
        tmp.persist(&target).map_err(|e| e.error)?;
        let _ = File::open(&bucket).and_then(|f| f.sync_all());
        changed = true;
    }

    // 2. Merge logical SQLite rows in one atomic transaction.
    let mut conn = open_catalog(&dir, true)?;
    let tx = conn.transaction()?;

    // Track remote source_id -> local source_id (handles same `identity` captured offline on 2 devices).
    let mut source_remap: BTreeMap<String, String> = BTreeMap::new();
    for s in &remote.sources {
        let Some(id) = s["id"].as_str() else { continue };
        let Some(identity) = s["identity"].as_str() else { continue };
        let title = s["title"].as_str().unwrap_or("");
        let last_event = s["last_event"].as_i64().unwrap_or(0);
        let archived = s["archived"].as_i64().unwrap_or(0);
        let trashed = s["trashed"].as_i64().unwrap_or(0);
        let state = s["state"].as_str().unwrap_or("unread");
        let reading = s["reading"].as_str();
        let block = s["block"].as_i64().unwrap_or(0);
        let pos = s["pos"].as_i64().unwrap_or(0);

        let existing: Option<(String, i64)> = tx
            .query_row(
                "SELECT id, last_event FROM sources WHERE id = ?1 OR identity = ?2 LIMIT 1",
                params![id, identity],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .ok();

        if let Some((local_id, local_last)) = existing {
            source_remap.insert(id.to_owned(), local_id.clone());
            if last_event > local_last {
                tx.execute(
                    "UPDATE sources SET title=?1, last_event=?2, archived=?3, trashed=?4,
                     state=?5, reading=?6, block=?7, pos=?8 WHERE id=?9",
                    params![title, last_event, archived, trashed, state, reading, block, pos, local_id],
                )?;
                changed = true;
            }
        } else {
            tx.execute(
                "INSERT INTO sources (id, identity, title, last_event, archived, trashed, state, reading, block, pos)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
                params![id, identity, title, last_event, archived, trashed, state, reading, block, pos],
            )?;
            source_remap.insert(id.to_owned(), id.to_owned());
            changed = true;
        }
    }

    let mut rev_remap: BTreeMap<String, String> = BTreeMap::new();
    for r in &remote.revisions {
        let Some(id) = r["id"].as_str() else { continue };
        let Some(orig_src) = r["source"].as_str() else { continue };
        let src = source_remap
            .get(orig_src)
            .map(String::as_str)
            .unwrap_or(orig_src);
        let digest = r["digest"].as_str().unwrap_or("");
        let existing: Option<String> = tx
            .query_row(
                "SELECT id FROM revisions WHERE id = ?1 OR (source = ?2 AND digest = ?3) LIMIT 1",
                params![id, src, digest],
                |row| row.get(0),
            )
            .ok();
        if let Some(local_rev) = existing {
            rev_remap.insert(id.to_owned(), local_rev);
            continue;
        }
        tx.execute(
            "INSERT INTO revisions (id, source, digest, title, author, published, platform, url, scope,
                                    preview, created, score, missing, saved, folded, payload)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)",
            params![
                id,
                src,
                digest,
                r["title"].as_str().unwrap_or(""),
                r["author"].as_str().unwrap_or(""),
                r["published"].as_str().unwrap_or(""),
                r["platform"].as_str().unwrap_or(""),
                r["url"].as_str().unwrap_or(""),
                r["scope"].as_str().unwrap_or(""),
                r["preview"].as_str().unwrap_or(""),
                r["created"].as_i64().unwrap_or(0),
                r["score"].as_i64().unwrap_or(0),
                r["missing"].as_i64().unwrap_or(0),
                r["saved"].as_i64().unwrap_or(0),
                r["folded"].as_str().unwrap_or(""),
                r["payload"].as_str().unwrap_or(""),
            ],
        )?;
        rev_remap.insert(id.to_owned(), id.to_owned());
        changed = true;
    }

    for e in &remote.events {
        let Some(req) = e["request"].as_str() else { continue };
        let Some(orig_src) = e["source"].as_str() else { continue };
        let Some(orig_rev) = e["revision"].as_str() else { continue };
        let src = source_remap.get(orig_src).map(String::as_str).unwrap_or(orig_src);
        let rev = rev_remap.get(orig_rev).map(String::as_str).unwrap_or(orig_rev);
        let inserted = tx.execute(
            "INSERT OR IGNORE INTO events (request, digest, source, revision, created, note, duplicate, undone)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
            params![
                req,
                e["digest"].as_str().unwrap_or(""),
                src,
                rev,
                e["created"].as_i64().unwrap_or(0),
                e["note"].as_str().unwrap_or(""),
                e["duplicate"].as_i64().unwrap_or(0),
                e["undone"].as_i64().unwrap_or(0),
            ],
        )?;
        if inserted > 0 {
            changed = true;
        }
    }

    for req in &remote.retired {
        if tx.execute("INSERT OR IGNORE INTO retired (request) VALUES (?1)", [req])? > 0 {
            changed = true;
        }
    }

    for (req, orig_rev) in &remote.event_history {
        let rev = rev_remap.get(orig_rev).map(String::as_str).unwrap_or(orig_rev);
        if tx.execute(
            "INSERT OR IGNORE INTO event_history (request, revision) VALUES (?1, ?2)",
            params![req, rev],
        )? > 0
        {
            changed = true;
        }
    }

    for (orig_rev, slot, hash) in &remote.images {
        let rev = rev_remap.get(orig_rev).map(String::as_str).unwrap_or(orig_rev);
        if tx.execute(
            "INSERT OR IGNORE INTO images (revision, slot, hash) VALUES (?1, ?2, ?3)",
            params![rev, slot, hash],
        )? > 0
        {
            changed = true;
        }
    }

    for (orig_src, proj) in &remote.projects {
        let src = source_remap.get(orig_src).map(String::as_str).unwrap_or(orig_src);
        if tx.execute(
            "INSERT OR IGNORE INTO projects (source, project) VALUES (?1, ?2)",
            params![src, proj],
        )? > 0
        {
            changed = true;
        }
    }

    for (l, r) in &remote.related {
        let a = source_remap.get(l).map(String::as_str).unwrap_or(l);
        let b = source_remap.get(r).map(String::as_str).unwrap_or(r);
        let (left, right) = if a < b { (a, b) } else if b < a { (b, a) } else { continue };
        if tx.execute(
            "INSERT OR IGNORE INTO related (left_id, right_id) VALUES (?1, ?2)",
            params![left, right],
        )? > 0
        {
            changed = true;
        }
    }

    for a in &remote.anchors {
        let Some(id) = a["id"].as_str() else { continue };
        let Some(orig_rev) = a["revision"].as_str() else { continue };
        let rev = rev_remap.get(orig_rev).map(String::as_str).unwrap_or(orig_rev);
        let inserted = tx.execute(
            "INSERT OR IGNORE INTO anchors (id, revision, ranges, quote, comment, citation, confirmed)
             VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![
                id,
                rev,
                a["ranges"].as_str().unwrap_or(""),
                a["quote"].as_str().unwrap_or(""),
                a["comment"].as_str().unwrap_or(""),
                a["citation"].as_i64().unwrap_or(0),
                a["confirmed"].as_i64().unwrap_or(0),
            ],
        )?;
        if inserted > 0 {
            changed = true;
        }
    }

    // Recompute device-local `sources.last_event` from local `events.seq` so `capture::verify()`
    // always passes after P2P capture sync.
    tx.execute(
        "UPDATE sources
         SET last_event = COALESCE((SELECT MAX(e.seq) FROM events e WHERE e.source = sources.id AND e.undone = 0), 0)",
        [],
    )?;

    if changed {
        tx.execute("UPDATE metadata SET serial = serial + 1 WHERE singleton = 1", [])?;
    }
    tx.commit()?;
    Ok(changed)
}
