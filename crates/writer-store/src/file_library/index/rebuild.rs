//! B04.05: Interruptible, isolated index rebuild.
//! Builds into `cache/.rebuild-<id>.sqlite` in priority order (current group &
//! recent notes first, then remaining buckets), supports cancellation and
//! concurrent edits, and swaps atomically into `cache/index.sqlite` after
//! catching up and verifying integrity.
use super::{
    IndexReader, enforce_private_db_files, extract_note, index_path, init_db, read_meta,
    upsert_extracted,
};
use crate::file_library::{
    Result,
    fast::FastView,
    invalid,
    model::string,
};
use rusqlite::{Connection, params};
use std::{
    collections::{BTreeSet, VecDeque},
    fs::{self, File},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RebuildProgress {
    pub indexed_notes: usize,
    pub total_notes: usize,
    pub complete: bool,
    pub cancelled: bool,
}

pub struct RebuildJob {
    library_root: PathBuf,
    staging_path: PathBuf,
    conn: Connection,
    queue: VecDeque<(String, String)>, // (bucket, sheet_id)
    indexed: BTreeSet<String>,
    total_notes: usize,
    started_sequence: u64,
}

impl RebuildJob {
    /// Start a new isolated rebuild job in `cache/.rebuild-<uuid>.sqlite`.
    /// Prioritizes notes in `priority_group` and `recent_ids` before all others.
    pub fn start(
        view: &FastView,
        priority_group: Option<&str>,
        recent_ids: &[String],
    ) -> Result<Self> {
        let cache_dir = view.path().join("cache");
        let staging_path = cache_dir.join(format!(".rebuild-{}.sqlite", Uuid::new_v4()));
        let conn = init_db(&staging_path, view)?;

        let recent_set: BTreeSet<&str> = recent_ids.iter().map(String::as_str).collect();
        let mut high = Vec::new();
        let mut normal = Vec::new();

        for bucket in view.bucket_names() {
            for row in view.bucket_rows(&bucket)? {
                let id = string(&row["id"])?.to_owned();
                let in_group = priority_group.is_some_and(|g| row["group_id"] == g);
                let is_recent = recent_set.contains(id.as_str());
                if in_group || is_recent {
                    high.push((bucket.clone(), id));
                } else {
                    normal.push((bucket.clone(), id));
                }
            }
        }

        let total_notes = high.len() + normal.len();
        conn.execute(
            "UPDATE index_meta SET total_notes = ?1, indexed_notes = 0, complete = 0 WHERE id = 1",
            params![total_notes as i64],
        )?;
        enforce_private_db_files(&staging_path);

        let mut queue = VecDeque::with_capacity(total_notes);
        queue.extend(high);
        queue.extend(normal);

        Ok(Self {
            library_root: view.path().to_owned(),
            staging_path,
            conn,
            queue,
            indexed: BTreeSet::new(),
            total_notes,
            started_sequence: view.sequence(),
        })
    }

    pub fn staging_path(&self) -> &Path {
        &self.staging_path
    }

    pub fn progress(&self) -> RebuildProgress {
        RebuildProgress {
            indexed_notes: self.indexed.len(),
            total_notes: self.total_notes,
            complete: self.queue.is_empty(),
            cancelled: false,
        }
    }

    /// Open a read-only handle on the in-progress staging DB (for coverage-aware
    /// search while rebuilding).
    pub fn partial_reader(&self, view: &FastView) -> Result<IndexReader> {
        IndexReader::open_at(&self.staging_path, view)?
            .ok_or_else(|| invalid("missing staging index"))
    }

    /// Process up to `batch_size` queued notes against `view`.
    /// If `cancel` is set, stops immediately and returns `cancelled: true`
    /// without corrupting the live `cache/index.sqlite`.
    pub fn step(
        &mut self,
        view: &FastView,
        batch_size: usize,
        cancel: &AtomicBool,
    ) -> Result<RebuildProgress> {
        if cancel.load(Ordering::Relaxed) {
            return Ok(RebuildProgress {
                indexed_notes: self.indexed.len(),
                total_notes: self.total_notes,
                complete: false,
                cancelled: true,
            });
        }
        let tx = self.conn.transaction()?;
        let mut done = 0usize;
        while done < batch_size {
            if cancel.load(Ordering::Relaxed) {
                tx.commit()?;
                enforce_private_db_files(&self.staging_path);
                return Ok(RebuildProgress {
                    indexed_notes: self.indexed.len(),
                    total_notes: self.total_notes,
                    complete: false,
                    cancelled: true,
                });
            }
            let Some((_, sheet_id)) = self.queue.pop_front() else {
                break;
            };
            if let Some(row) = view.note_row(&sheet_id)? {
                let doc = view.load_note_doc(&row)?;
                let sheet = FastView::snapshot_from_doc(&row, &doc)?;
                let extracted = extract_note(&row, &sheet)?;
                upsert_extracted(&tx, &extracted, view.sequence())?;
            }
            self.indexed.insert(sheet_id);
            done += 1;
        }
        tx.execute(
            "UPDATE index_meta SET indexed_notes = ?1, sequence = ?2, root_sha256 = ?3 WHERE id = 1",
            params![
                self.indexed.len() as i64,
                view.sequence() as i64,
                view.root_sha256(),
            ],
        )?;
        tx.commit()?;
        enforce_private_db_files(&self.staging_path);
        Ok(self.progress())
    }

    /// Catch up any edits saved since rebuild started, verify integrity,
    /// checkpoint WAL, and atomically swap into `cache/index.sqlite`.
    pub fn finish(mut self, latest_view: &FastView) -> Result<PathBuf> {
        let no_cancel = AtomicBool::new(false);
        while !self.queue.is_empty() {
            self.step(latest_view, 256, &no_cancel)?;
        }

        // Catch up any new/changed/deleted notes if the library advanced while rebuilding.
        let tx = self.conn.transaction()?;
        let mut final_count = 0usize;
        for bucket in latest_view.bucket_names() {
            let rows_in_bucket = latest_view.bucket_rows(&bucket)?;
            if latest_view.sequence() > self.started_sequence {
                let mut seen = BTreeSet::new();
                for row in &rows_in_bucket {
                    let id = string(&row["id"])?.to_owned();
                    seen.insert(id.clone());
                    let file_sha = string(&row["file"]["sha256"])?;
                    let unchanged: bool = tx
                        .query_row(
                            "SELECT EXISTS(SELECT 1 FROM index_notes WHERE sheet_id = ?1 AND file_sha256 = ?2)",
                            params![&id, file_sha],
                            |r| r.get(0),
                        )?;
                    if !unchanged {
                        let doc = latest_view.load_note_doc(row)?;
                        let sheet = FastView::snapshot_from_doc(row, &doc)?;
                        let extracted = extract_note(row, &sheet)?;
                        upsert_extracted(&tx, &extracted, latest_view.sequence())?;
                    } else {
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
                                latest_view.sequence() as i64,
                            ],
                        )?;
                    }
                }
                // Remove any notes in this bucket that disappeared.
                let mut stmt =
                    tx.prepare("SELECT sheet_id FROM index_notes WHERE bucket = ?1")?;
                let existing_ids: Vec<String> = stmt
                    .query_map([&bucket], |r| r.get(0))?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                drop(stmt);
                for old_id in existing_ids {
                    if !seen.contains(&old_id) {
                        tx.execute("DELETE FROM index_notes WHERE sheet_id = ?1", [&old_id])?;
                        tx.execute("DELETE FROM index_bodies WHERE sheet_id = ?1", [&old_id])?;
                        tx.execute("DELETE FROM index_links WHERE source_id = ?1", [&old_id])?;
                    }
                }
            }
            final_count += rows_in_bucket.len();
            let part_name = format!("notes-{bucket}");
            if let Some(sha) = latest_view.part_sha256(&part_name) {
                tx.execute(
                    "INSERT OR REPLACE INTO index_parts (part_name, sha256, sequence) VALUES (?1, ?2, ?3)",
                    params![part_name, sha, latest_view.sequence() as i64],
                )?;
            }
        }
        for part_name in ["directory", "relations", "media"] {
            if let Some(sha) = latest_view.part_sha256(part_name) {
                tx.execute(
                    "INSERT OR REPLACE INTO index_parts (part_name, sha256, sequence) VALUES (?1, ?2, ?3)",
                    params![part_name, sha, latest_view.sequence() as i64],
                )?;
            }
        }
        tx.execute(
            "UPDATE index_meta
             SET root_sha256 = ?1, sequence = ?2, complete = 1, indexed_notes = ?3, total_notes = ?3
             WHERE id = 1",
            params![
                latest_view.root_sha256(),
                latest_view.sequence() as i64,
                final_count as i64,
            ],
        )?;
        tx.commit()?;

        // Verify integrity and fold WAL into the main staging DB before atomic rename.
        let _ = read_meta(&self.conn)?;
        self.conn.pragma_update(None, "wal_checkpoint", "TRUNCATE")?;
        self.conn.pragma_update(None, "journal_mode", "DELETE")?;
        drop(self.conn);

        enforce_private_db_files(&self.staging_path);
        File::open(&self.staging_path)?.sync_all()?;

        let target = index_path(&self.library_root);
        let cache_dir = target.parent().unwrap();
        // Remove stale WAL/SHM sidecars of any previous live index after atomic replace.
        fs::rename(&self.staging_path, &target)?;
        for suffix in ["-wal", "-shm"] {
            let _ = fs::remove_file(format!("{}{suffix}", self.staging_path.display()));
            let _ = fs::remove_file(format!("{}{suffix}", target.display()));
        }
        File::open(cache_dir)?.sync_all()?;
        enforce_private_db_files(&target);
        Ok(target)
    }

    /// Abandon an interrupted rebuild, removing only its private staging files.
    pub fn abort(self) {
        let staging = self.staging_path.clone();
        drop(self.conn);
        for suffix in ["", "-wal", "-shm"] {
            let _ = fs::remove_file(format!("{}{suffix}", staging.display()));
        }
    }
}

/// Clean up any leftover `.rebuild-*` staging files in `cache/`.
pub fn cleanup_stale_rebuilds(library_root: &Path) -> Result<usize> {
    let cache_dir = library_root.join("cache");
    if !cache_dir.try_exists()? {
        return Ok(0);
    }
    let mut removed = 0usize;
    for entry in fs::read_dir(&cache_dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if let Some(s) = name.to_str()
            && s.starts_with(".rebuild-")
        {
            let _ = fs::remove_file(entry.path());
            removed += 1;
        }
    }
    Ok(removed)
}
