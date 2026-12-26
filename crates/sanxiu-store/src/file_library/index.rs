//! B04.02–05: Disposable local SQLite search index (`cache/index.sqlite`).
//! Never stores historical full text, raw object trees, per-edit transactions,
//! or attachments. Never participates in backup or sync.
pub mod query;

pub use query::{
    Coverage, QueryScope, SearchHit, SearchPage, SearchRequest, backlinks, quick_open, search,
};

use super::{
    Result,
    fast::{FastView, NoteCard},
    format::digest,
    invalid,
    model::{number, string},
};
use crate::{
    library::{append_object_text, derive_clean_title_and_preview},
    note_links::{self, NoteLink},
    profile::create_private_dir,
    schema::StoreError,
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    ops::Range,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::UNIX_EPOCH,
};
use sanxiu_core::NoteSnapshot;

pub const INDEX_VERSION: u32 = 2;
pub const PARSER_VERSION: u32 = 1;

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS index_meta (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    library_id TEXT NOT NULL,
    instance_id TEXT NOT NULL,
    root_sha256 TEXT NOT NULL,
    sequence INTEGER NOT NULL,
    index_version INTEGER NOT NULL,
    parser_version INTEGER NOT NULL,
    complete INTEGER NOT NULL DEFAULT 0,
    indexed_notes INTEGER NOT NULL DEFAULT 0,
    total_notes INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS index_parts (
    part_name TEXT PRIMARY KEY,
    sha256 TEXT NOT NULL,
    sequence INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS index_notes (
    sheet_id TEXT PRIMARY KEY,
    bucket TEXT NOT NULL,
    group_id TEXT NOT NULL,
    deleted INTEGER NOT NULL,
    favorite INTEGER NOT NULL,
    material INTEGER NOT NULL,
    rev INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    manual_order INTEGER NOT NULL,
    order_key INTEGER NOT NULL,
    file_sha256 TEXT NOT NULL,
    sequence INTEGER NOT NULL,
    title TEXT NOT NULL,
    preview TEXT NOT NULL,
    title_folded TEXT NOT NULL,
    word_count INTEGER NOT NULL,
    char_count INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS index_bodies (
    sheet_id TEXT PRIMARY KEY,
    body_folded TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_notes_group_active
    ON index_notes (group_id, deleted, manual_order, created_at, order_key, sheet_id);
CREATE INDEX IF NOT EXISTS idx_notes_bucket
    ON index_notes (bucket);
CREATE TABLE IF NOT EXISTS index_links (
    source_id TEXT NOT NULL,
    target_id TEXT NOT NULL,
    target_created INTEGER,
    PRIMARY KEY (source_id, target_id)
);
CREATE INDEX IF NOT EXISTS idx_links_target
    ON index_links (target_id);
"#;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexMeta {
    pub library_id: String,
    pub instance_id: String,
    pub root_sha256: String,
    pub sequence: u64,
    pub index_version: u32,
    pub parser_version: u32,
    pub complete: bool,
    pub indexed_notes: usize,
    pub total_notes: usize,
}

#[derive(Clone, Debug)]
pub struct IndexTask {
    pub sheet_id: String,
    pub rev: u64,
    pub sequence: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct ExtractedNote {
    pub sheet_id: String,
    pub bucket: String,
    pub group_id: String,
    pub deleted: i64,
    pub favorite: i64,
    pub material: i64,
    pub rev: u64,
    pub created_at: i64,
    pub updated_at: i64,
    pub manual_order: i64,
    pub order_key: i64,
    pub file_sha256: String,
    pub title: String,
    pub preview: String,
    pub title_folded: String,
    pub body_folded: String,
    pub word_count: usize,
    pub char_count: usize,
    pub links: Vec<NoteLink>,
}

pub(crate) fn extract_note(row: &Value, sheet: &NoteSnapshot) -> Result<ExtractedNote> {
    let sheet_id = string(&row["id"])?.to_owned();
    let bucket = digest(&sheet_id)[..2].to_owned();
    let group_id = string(&row["group_id"])?.to_owned();
    let file_sha256 = string(&row["file"]["sha256"])?.to_owned();
    let (title, preview) = derive_clean_title_and_preview(sheet);
    let raw_text = sheet.text_string();
    let word_count = raw_text.split_whitespace().count();
    let char_count = raw_text.chars().count();
    let mut searchable = raw_text;
    append_object_text(&mut searchable, &sheet.objects);
    let links = note_links::collect(&sheet.text_string(), &sheet.objects);
    Ok(ExtractedNote {
        sheet_id,
        bucket,
        group_id,
        deleted: row["deleted"].as_i64().unwrap_or(0),
        favorite: row["favorite"].as_i64().unwrap_or(0),
        material: row["material"].as_i64().unwrap_or(0),
        rev: sheet.rev.0,
        created_at: row["created_at"].as_i64().unwrap_or(0),
        updated_at: row["updated_at"].as_i64().unwrap_or(0),
        manual_order: row["manual_order"].as_i64().unwrap_or(0),
        order_key: row["order_key"].as_i64().unwrap_or(0),
        file_sha256,
        title_folded: title.to_lowercase(),
        title,
        preview,
        body_folded: searchable.to_lowercase(),
        word_count,
        char_count,
        links,
    })
}

pub fn index_path(library_root: &Path) -> PathBuf {
    library_root.join("cache").join("index.sqlite")
}

pub(crate) fn enforce_private_db_files(db_path: &Path) {
    for suffix in ["", "-wal", "-shm"] {
        let p = PathBuf::from(format!("{}{suffix}", db_path.display()));
        if let Ok(meta) = p.symlink_metadata()
            && meta.is_file()
        {
            let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o600));
        }
    }
}

pub(crate) fn init_db(db_path: &Path, view: &FastView) -> Result<Connection> {
    if let Some(parent) = db_path.parent() {
        create_private_dir(parent)?;
    }
    let conn = Connection::open(db_path)?;
    conn.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    conn.pragma_update(None, "wal_autocheckpoint", 64)?;
    conn.pragma_update(None, "journal_size_limit", 512 * 1024)?;
    conn.execute_batch(SCHEMA_SQL)?;
    conn.execute(
        "INSERT OR REPLACE INTO index_meta
         (id, library_id, instance_id, root_sha256, sequence, index_version, parser_version, complete, indexed_notes, total_notes)
         VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, 0, 0, 0)",
        params![
            view.library_id(),
            view.instance_id(),
            view.root_sha256(),
            view.sequence() as i64,
            INDEX_VERSION,
            PARSER_VERSION,
        ],
    )?;
    enforce_private_db_files(db_path);
    Ok(conn)
}

/// Cache of index files that have already passed `PRAGMA quick_check`, keyed by
/// canonical path -> `(byte_len, modified_nanos)` so `IndexReader::open_for` does
/// not re-run `PRAGMA quick_check` on every search keystroke.
static VERIFIED_INDEX_CACHE: LazyLock<Mutex<HashMap<PathBuf, (u64, u128)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn index_file_identity(path: &Path, meta: &fs::Metadata) -> (PathBuf, (u64, u128)) {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let modified_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    (canonical, (meta.len(), modified_nanos))
}

fn read_meta(conn: &Connection, check_integrity: bool) -> Result<IndexMeta> {
    if check_integrity {
        let check: String = conn.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
        if check != "ok" {
            return Err(invalid("index quick_check failed"));
        }
    }
    let row = conn
        .query_row(
            "SELECT library_id, instance_id, root_sha256, sequence, index_version, parser_version, complete, indexed_notes, total_notes
             FROM index_meta WHERE id = 1",
            [],
            |r| {
                Ok(IndexMeta {
                    library_id: r.get(0)?,
                    instance_id: r.get(1)?,
                    root_sha256: r.get(2)?,
                    sequence: r.get::<_, i64>(3)?.max(0) as u64,
                    index_version: r.get(4)?,
                    parser_version: r.get(5)?,
                    complete: r.get::<_, i64>(6)? != 0,
                    indexed_notes: r.get::<_, i64>(7)?.max(0) as usize,
                    total_notes: r.get::<_, i64>(8)?.max(0) as usize,
                })
            },
        )
        .optional()?
        .ok_or_else(|| invalid("missing index metadata"))?;
    Ok(row)
}

fn verify_meta_for(meta: &IndexMeta, view: &FastView) -> Result<()> {
    if meta.index_version != INDEX_VERSION || meta.parser_version != PARSER_VERSION {
        return Err(invalid("incompatible index version"));
    }
    if meta.library_id != view.library_id() || meta.instance_id != view.instance_id() {
        return Err(invalid("index belongs to a different library or instance"));
    }
    Ok(())
}

/// Read-only handle to a verified local SQLite index (`cache/index.sqlite` or staging DB).
pub struct IndexReader {
    path: PathBuf,
    conn: Connection,
    meta: IndexMeta,
}

impl IndexReader {
    /// Open and validate `cache/index.sqlite` for `view`.
    /// Returns `Ok(None)` if no index file exists yet.
    /// Returns `Err` if the index belongs to another library/instance, has an
    /// incompatible version, or is corrupt — callers should fall back cleanly
    /// without blocking writes.
    pub fn open_for(view: &FastView) -> Result<Option<Self>> {
        let path = index_path(view.path());
        Self::open_at(&path, view)
    }

    pub fn open_at(path: &Path, view: &FastView) -> Result<Option<Self>> {
        let meta_fs = match path.symlink_metadata() {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        if !meta_fs.is_file() {
            return Err(invalid("unsafe index path"));
        }
        let (canonical, stamp) = index_file_identity(path, &meta_fs);
        let already_verified = VERIFIED_INDEX_CACHE
            .lock()
            .ok()
            .and_then(|cache| cache.get(&canonical).copied())
            == Some(stamp);
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let meta = read_meta(&conn, !already_verified)?;
        verify_meta_for(&meta, view)?;
        if !already_verified && let Ok(mut cache) = VERIFIED_INDEX_CACHE.lock() {
            cache.insert(canonical, stamp);
        }
        Ok(Some(Self {
            path: path.to_owned(),
            conn,
            meta,
        }))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn meta(&self) -> &IndexMeta {
        &self.meta
    }
    pub(crate) fn conn(&self) -> &Connection {
        &self.conn
    }

    pub fn recorded_parts(&self) -> Result<BTreeMap<String, String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT part_name, sha256 FROM index_parts")?;
        let mut rows = stmt.query([])?;
        let mut out = BTreeMap::new();
        while let Some(r) = rows.next()? {
            out.insert(r.get(0)?, r.get(1)?);
        }
        Ok(out)
    }

    /// Return the set of note bucket names (`"00"`..`"ff"`) whose recorded part
    /// SHA-256 differs from `view`, plus buckets present in one and absent in the other.
    pub fn dirty_buckets(&self, view: &FastView) -> Result<BTreeSet<String>> {
        let recorded = self.recorded_parts()?;
        let mut dirty = BTreeSet::new();
        for bucket in view.bucket_names() {
            let key = format!("notes-{bucket}");
            let current_sha = view.part_sha256(&key).unwrap_or("");
            if recorded.get(&key).map(String::as_str) != Some(current_sha) {
                dirty.insert(bucket);
            }
        }
        for key in recorded.keys() {
            if let Some(bucket) = key.strip_prefix("notes-")
                && !view.parts().contains_key(key)
            {
                dirty.insert(bucket.to_owned());
            }
        }
        Ok(dirty)
    }

    pub fn is_clean_for(&self, view: &FastView) -> Result<bool> {
        if !self.meta.complete {
            return Ok(false);
        }
        Ok(self.dirty_buckets(view)?.is_empty())
    }

    pub(crate) fn sidebar_page(
        &self,
        group_id: &str,
        sort_mode: &str,
        pinned: &BTreeSet<String>,
        tags_map: &BTreeMap<String, Vec<String>>,
        range: Range<usize>,
    ) -> Result<(Vec<NoteCard>, usize)> {
        let total: usize = self.conn.query_row(
            "SELECT COUNT(*) FROM index_notes WHERE group_id = ?1 AND deleted = 0",
            [group_id],
            |r| r.get::<_, i64>(0),
        )? as usize;
        let order_clause = match sort_mode {
            "updated_desc" | "updated" => {
                "updated_at DESC, manual_order ASC, created_at ASC, order_key ASC, sheet_id ASC"
            }
            "updated_asc" => {
                "updated_at ASC, manual_order ASC, created_at ASC, order_key ASC, sheet_id ASC"
            }
            "created_desc" | "created" => {
                "created_at DESC, manual_order ASC, order_key ASC, sheet_id ASC"
            }
            "created_asc" => "created_at ASC, manual_order ASC, order_key ASC, sheet_id ASC",
            "title_asc" | "title" => "title_folded ASC, sheet_id ASC",
            "title_desc" => "title_folded DESC, sheet_id ASC",
            _ => "manual_order ASC, created_at ASC, order_key ASC, sheet_id ASC",
        };
        let start = range.start.min(total);
        let limit = range.end.min(total).saturating_sub(start);
        if limit == 0 {
            return Ok((Vec::new(), total));
        }
        if pinned.is_empty() {
            let mut stmt = self.conn.prepare(&format!(
                "SELECT sheet_id, title, preview, rev, created_at, updated_at, favorite, material, word_count, char_count
                 FROM index_notes
                 WHERE group_id = ?1 AND deleted = 0
                 ORDER BY {order_clause}
                 LIMIT ?2 OFFSET ?3"
            ))?;
            let mut rows = stmt.query(params![group_id, limit as i64, start as i64])?;
            let mut page = Vec::with_capacity(limit);
            while let Some(r) = rows.next()? {
                let id: String = r.get(0)?;
                page.push(NoteCard {
                    pinned: false,
                    tags: tags_map.get(&id).cloned().unwrap_or_default(),
                    id,
                    group_id: group_id.to_owned(),
                    title: r.get(1)?,
                    preview: r.get(2)?,
                    rev: r.get::<_, i64>(3)?.max(0) as u64,
                    created_at: r.get(4)?,
                    updated_at: r.get(5)?,
                    favorite: r.get::<_, i64>(6)? != 0,
                    material: r.get::<_, i64>(7)? != 0,
                    word_count: r.get::<_, i64>(8)?.max(0) as usize,
                    char_count: r.get::<_, i64>(9)?.max(0) as usize,
                });
            }
            return Ok((page, total));
        }
        let mut stmt = self.conn.prepare(&format!(
            "SELECT sheet_id, title, preview, rev, created_at, updated_at, favorite, material, word_count, char_count
             FROM index_notes
             WHERE group_id = ?1 AND deleted = 0
             ORDER BY {order_clause}"
        ))?;
        let mut rows = stmt.query([group_id])?;
        let mut all = Vec::with_capacity(total);
        while let Some(r) = rows.next()? {
            let id: String = r.get(0)?;
            all.push(NoteCard {
                pinned: pinned.contains(&id),
                tags: tags_map.get(&id).cloned().unwrap_or_default(),
                id,
                group_id: group_id.to_owned(),
                title: r.get(1)?,
                preview: r.get(2)?,
                rev: r.get::<_, i64>(3)?.max(0) as u64,
                created_at: r.get(4)?,
                updated_at: r.get(5)?,
                favorite: r.get::<_, i64>(6)? != 0,
                material: r.get::<_, i64>(7)? != 0,
                word_count: r.get::<_, i64>(8)?.max(0) as usize,
                char_count: r.get::<_, i64>(9)?.max(0) as usize,
            });
        }
        all.sort_by_key(|c| !c.pinned);
        let end = (start + limit).min(all.len());
        Ok((all[start..end].to_vec(), total))
    }
}

/// Read-write incremental index updater (`B04.02` & `B04.03`).
/// Index failures return `Err` and never block or roll back `Writer`/`Editor` commits.
pub struct IndexUpdater {
    path: PathBuf,
    conn: Connection,
}

impl IndexUpdater {
    /// Open existing valid index or create a fresh one for `view`.
    pub fn open_or_create(view: &FastView) -> Result<Self> {
        let path = index_path(view.path());
        if path.symlink_metadata().is_ok() {
            match Connection::open(&path).map(|conn| {
                let meta = read_meta(&conn, true);
                (conn, meta)
            }) {
                Ok((conn, Ok(meta))) if verify_meta_for(&meta, view).is_ok() => {
                    let _ = conn.pragma_update(None, "wal_autocheckpoint", 64);
                    let _ = conn.pragma_update(None, "journal_size_limit", 512 * 1024);
                    enforce_private_db_files(&path);
                    return Ok(Self { path, conn });
                }
                _ => {
                    if let Ok(mut cache) = VERIFIED_INDEX_CACHE.lock() {
                        let canonical =
                            fs::canonicalize(&path).unwrap_or_else(|_| path.to_path_buf());
                        cache.remove(&canonical);
                    }
                    let _ = fs::remove_file(&path);
                    let _ = fs::remove_file(format!("{}-wal", path.display()));
                    let _ = fs::remove_file(format!("{}-shm", path.display()));
                }
            }
        }
        let conn = init_db(&path, view)?;
        Ok(Self { path, conn })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Coalesce per-note tasks and apply them in a single transaction, rejecting
    /// stale/out-of-order tasks whose revision or sequence is older than what is
    /// already indexed.
    pub fn apply_tasks(&mut self, view: &FastView, tasks: &[IndexTask]) -> Result<usize> {
        // Coalesce by sheet_id, keeping highest (rev, sequence).
        let mut coalesced = BTreeMap::<String, (u64, u64)>::new();
        for t in tasks {
            coalesced
                .entry(t.sheet_id.clone())
                .and_modify(|cur| {
                    if (t.rev, t.sequence) > *cur {
                        *cur = (t.rev, t.sequence);
                    }
                })
                .or_insert((t.rev, t.sequence));
        }

        let tx = self.conn.transaction()?;
        let mut applied = 0usize;
        for (sheet_id, (task_rev, task_seq)) in coalesced {
            let existing: Option<(i64, i64, String)> = tx
                .query_row(
                    "SELECT rev, sequence, file_sha256 FROM index_notes WHERE sheet_id = ?1",
                    [&sheet_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            if let Some((cur_rev, cur_seq, _)) = &existing
                && (task_rev, task_seq) < (*cur_rev as u64, *cur_seq as u64)
            {
                continue;
            }
            let Some(row) = view.note_row(&sheet_id)? else {
                tx.execute("DELETE FROM index_notes WHERE sheet_id = ?1", [&sheet_id])?;
                tx.execute("DELETE FROM index_bodies WHERE sheet_id = ?1", [&sheet_id])?;
                tx.execute("DELETE FROM index_links WHERE source_id = ?1", [&sheet_id])?;
                applied += 1;
                continue;
            };
            let current_rev = number(&row["head_rev"])?;
            if let Some((cur_rev, cur_seq, _)) = &existing
                && (current_rev, view.sequence()) < (*cur_rev as u64, *cur_seq as u64)
            {
                continue;
            }
            let doc = view.load_note_doc(&row)?;
            let sheet = FastView::snapshot_from_doc(&row, &doc)?;
            let extracted = extract_note(&row, &sheet)?;
            upsert_extracted(&tx, &extracted, view.sequence())?;
            applied += 1;
        }
        tx.commit()?;
        enforce_private_db_files(&self.path);
        Ok(applied)
    }

    /// Compare `view.parts()` SHA-256 digests against `index_parts` and
    /// incrementally catch up every changed, added, or removed bucket in one
    /// atomic transaction per catch-up pass.
    pub fn catch_up(&mut self, view: &FastView) -> Result<usize> {
        let recorded: BTreeMap<String, String> = {
            let mut stmt = self
                .conn
                .prepare("SELECT part_name, sha256 FROM index_parts")?;
            let mut rows = stmt.query([])?;
            let mut map = BTreeMap::new();
            while let Some(r) = rows.next()? {
                map.insert(r.get(0)?, r.get(1)?);
            }
            map
        };

        let mut dirty_buckets = BTreeSet::new();
        let mut removed_buckets = BTreeSet::new();
        for bucket in view.bucket_names() {
            let key = format!("notes-{bucket}");
            let sha = view.part_sha256(&key).unwrap_or("");
            if recorded.get(&key).map(String::as_str) != Some(sha) {
                dirty_buckets.insert(bucket);
            }
        }
        for key in recorded.keys() {
            if let Some(bucket) = key.strip_prefix("notes-")
                && !view.parts().contains_key(key)
            {
                removed_buckets.insert(bucket.to_owned());
            }
        }

        let tx = self.conn.transaction()?;
        let mut updated = 0usize;

        for bucket in &removed_buckets {
            tx.execute(
                "DELETE FROM index_links WHERE source_id IN (SELECT sheet_id FROM index_notes WHERE bucket = ?1)",
                [bucket],
            )?;
            tx.execute(
                "DELETE FROM index_bodies WHERE sheet_id IN (SELECT sheet_id FROM index_notes WHERE bucket = ?1)",
                [bucket],
            )?;
            tx.execute("DELETE FROM index_notes WHERE bucket = ?1", [bucket])?;
            tx.execute(
                "DELETE FROM index_parts WHERE part_name = ?1",
                [format!("notes-{bucket}")],
            )?;
            updated += 1;
        }

        for bucket in &dirty_buckets {
            let rows_in_bucket = view.bucket_rows(bucket)?;
            let mut seen_ids = BTreeSet::new();
            let mut existing = BTreeMap::<String, (String, u64, u64)>::new();
            {
                let mut stmt = tx.prepare(
                    "SELECT sheet_id, file_sha256, rev, sequence FROM index_notes WHERE bucket = ?1",
                )?;
                let mut q = stmt.query([bucket])?;
                while let Some(r) = q.next()? {
                    existing.insert(
                        r.get(0)?,
                        (
                            r.get(1)?,
                            r.get::<_, i64>(2)?.max(0) as u64,
                            r.get::<_, i64>(3)?.max(0) as u64,
                        ),
                    );
                }
            }
            for row in &rows_in_bucket {
                let id = string(&row["id"])?.to_owned();
                seen_ids.insert(id.clone());
                let file_sha = string(&row["file"]["sha256"])?;
                let rev = number(&row["head_rev"])?;
                if let Some((old_sha, old_rev, old_seq)) = existing.get(&id) {
                    if *old_rev > rev || (*old_rev == rev && *old_seq > view.sequence()) {
                        continue;
                    }
                    if old_sha == file_sha && *old_rev == rev {
                        // Metadata-only change (group move, favorite, trash, order):
                        // update metadata without re-reading the manuscript JSON!
                        tx.execute(
                            "UPDATE index_notes
                             SET group_id = ?2, deleted = ?3, favorite = ?4, material = ?5,
                                 updated_at = ?6, manual_order = ?7, order_key = ?8, sequence = ?9
                             WHERE sheet_id = ?1",
                            params![
                                id,
                                string(&row["group_id"])?,
                                row["deleted"].as_i64().unwrap_or(0),
                                row["favorite"].as_i64().unwrap_or(0),
                                row["material"].as_i64().unwrap_or(0),
                                row["updated_at"].as_i64().unwrap_or(0),
                                row["manual_order"].as_i64().unwrap_or(0),
                                row["order_key"].as_i64().unwrap_or(0),
                                view.sequence() as i64,
                            ],
                        )?;
                        updated += 1;
                        continue;
                    }
                }
                let doc = view.load_note_doc(row)?;
                let sheet = FastView::snapshot_from_doc(row, &doc)?;
                let extracted = extract_note(row, &sheet)?;
                upsert_extracted(&tx, &extracted, view.sequence())?;
                updated += 1;
            }
            for old_id in existing.keys() {
                if !seen_ids.contains(old_id) {
                    tx.execute("DELETE FROM index_notes WHERE sheet_id = ?1", [old_id])?;
                    tx.execute("DELETE FROM index_bodies WHERE sheet_id = ?1", [old_id])?;
                    tx.execute("DELETE FROM index_links WHERE source_id = ?1", [old_id])?;
                    updated += 1;
                }
            }
            let part_name = format!("notes-{bucket}");
            if let Some(sha) = view.part_sha256(&part_name) {
                tx.execute(
                    "INSERT OR REPLACE INTO index_parts (part_name, sha256, sequence) VALUES (?1, ?2, ?3)",
                    params![part_name, sha, view.sequence() as i64],
                )?;
            }
        }

        for part_name in ["directory", "relations", "media"] {
            if let Some(sha) = view.part_sha256(part_name) {
                tx.execute(
                    "INSERT OR REPLACE INTO index_parts (part_name, sha256, sequence) VALUES (?1, ?2, ?3)",
                    params![part_name, sha, view.sequence() as i64],
                )?;
            }
        }

        let total_notes: i64 =
            tx.query_row("SELECT COUNT(*) FROM index_notes", [], |r| r.get(0))?;
        tx.execute(
            "UPDATE index_meta
             SET root_sha256 = ?1, sequence = ?2, complete = 1, indexed_notes = ?3, total_notes = ?3
             WHERE id = 1",
            params![view.root_sha256(), view.sequence() as i64, total_notes],
        )?;
        tx.commit()?;
        enforce_private_db_files(&self.path);
        Ok(updated)
    }
}

pub(crate) fn upsert_extracted(
    tx: &rusqlite::Transaction<'_>,
    e: &ExtractedNote,
    sequence: u64,
) -> Result<()> {
    tx.execute(
        "INSERT OR REPLACE INTO index_notes
         (sheet_id, bucket, group_id, deleted, favorite, material, rev, created_at, updated_at,
          manual_order, order_key, file_sha256, sequence, title, preview, title_folded,
          word_count, char_count)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18)",
        params![
            e.sheet_id,
            e.bucket,
            e.group_id,
            e.deleted,
            e.favorite,
            e.material,
            e.rev as i64,
            e.created_at,
            e.updated_at,
            e.manual_order,
            e.order_key,
            e.file_sha256,
            sequence as i64,
            e.title,
            e.preview,
            e.title_folded,
            e.word_count as i64,
            e.char_count as i64,
        ],
    )?;
    tx.execute(
        "INSERT OR REPLACE INTO index_bodies (sheet_id, body_folded) VALUES (?1, ?2)",
        params![e.sheet_id, e.body_folded],
    )?;
    tx.execute("DELETE FROM index_links WHERE source_id = ?1", [&e.sheet_id])?;
    for link in &e.links {
        tx.execute(
            "INSERT OR REPLACE INTO index_links (source_id, target_id, target_created) VALUES (?1, ?2, ?3)",
            params![e.sheet_id, link.id.0, link.created],
        )?;
    }
    Ok(())
}

/// Reclaim free pages and truncate the WAL of `cache/index.sqlite`.
/// Best-effort: silently skips if the index does not exist or is busy.
pub fn compact_index(library_root: &Path) {
    let db = index_path(library_root);
    if !db.is_file() {
        return;
    }
    let Ok(conn) = Connection::open(&db) else {
        return;
    };
    let _ = conn.busy_timeout(std::time::Duration::from_millis(200));
    let _ = conn.execute_batch("PRAGMA incremental_vacuum;");
    let page_count: i64 = conn
        .query_row("PRAGMA page_count;", [], |r| r.get(0))
        .unwrap_or(0);
    let page_size: i64 = conn
        .query_row("PRAGMA page_size;", [], |r| r.get(0))
        .unwrap_or(4096);
    let freelist: i64 = conn
        .query_row("PRAGMA freelist_count;", [], |r| r.get(0))
        .unwrap_or(0);
    let free_bytes = freelist.saturating_mul(page_size);
    let total_bytes = page_count.saturating_mul(page_size);
    if free_bytes >= 512 * 1024 || (total_bytes >= 1024 * 1024 && freelist * 4 >= page_count) {
        let _ = conn.execute_batch("PRAGMA auto_vacuum = INCREMENTAL; VACUUM;");
    }
    let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
    enforce_private_db_files(&db);
}

/// Remove the disposable local index and its WAL/SHM files.
/// Never touches manuscripts, manifests, receipts, history, assets, or capture data.
pub fn remove_index(library_root: &Path) -> Result<()> {
    let base = index_path(library_root);
    for suffix in ["", "-wal", "-shm"] {
        let p = PathBuf::from(format!("{}{suffix}", base.display()));
        match fs::remove_file(&p) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(StoreError::Io(e)),
        }
    }
    Ok(())
}
