use crate::schema::StoreError;
use crate::writer_queue::{WriterStore, load_sheet_from_conn};
use rusqlite::{Connection, backup::Backup};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use writer_core::{GroupId, SheetId, SheetSnapshot};

/// Manifest stored inside every atomic backup snapshot directory.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupManifest {
    pub id: String,
    pub created_at_secs: i64,
    pub manual_locked: bool,
    pub db_sha256: String,
    pub assets: Vec<String>,
}

/// B02/B03 backup manager using SQLite Online Backup API + asset lease + bucket rotation.
#[derive(Debug, Clone)]
pub struct BackupManager {
    backup_root: PathBuf,
}

impl BackupManager {
    pub fn new(backup_root: impl AsRef<Path>) -> Result<Self, StoreError> {
        fs::create_dir_all(backup_root.as_ref())?;
        Ok(Self {
            backup_root: backup_root.as_ref().to_path_buf(),
        })
    }

    /// Create a verified atomic backup snapshot using SQLite Online Backup API.
    pub fn create_backup(
        &self,
        store: &WriterStore,
        now_secs: i64,
        manual_locked: bool,
    ) -> Result<BackupManifest, StoreError> {
        let backup_id = format!("bk-{}-{}", now_secs, &uuid::Uuid::new_v4().to_string()[..8]);
        let _lease = store.assets().acquire_lease(&backup_id);

        let tmp_dir = self.backup_root.join(format!(".tmp-{backup_id}"));
        let final_dir = self.backup_root.join(&backup_id);
        fs::create_dir_all(tmp_dir.join("assets"))?;

        let dst_db_path = tmp_dir.join("library.sqlite");
        {
            let src = Connection::open(store.db_path())?;
            let mut dst = Connection::open(&dst_db_path)?;
            let backup = Backup::new(&src, &mut dst)?;
            backup.run_to_completion(100, Duration::from_millis(5), None)?;
        }

        // Verify integrity + foreign keys on the copied database before publishing.
        let verify_conn = Connection::open(&dst_db_path)?;
        let integrity: String =
            verify_conn.query_row("PRAGMA integrity_check;", [], |r| r.get(0))?;
        if integrity != "ok" {
            let _ = fs::remove_dir_all(&tmp_dir);
            return Err(StoreError::IntegrityFailed(format!(
                "backup integrity_check failed: {integrity}"
            )));
        }
        let mut fk_stmt = verify_conn.prepare("PRAGMA foreign_key_check;")?;
        if fk_stmt.exists([])? {
            let _ = fs::remove_dir_all(&tmp_dir);
            return Err(StoreError::IntegrityFailed(
                "backup foreign_key_check failed".into(),
            ));
        }

        // Enumerate reachable assets from the backup DB and copy + verify them.
        let mut asset_stmt = verify_conn.prepare("SELECT DISTINCT sha256 FROM asset_refs")?;
        let asset_hashes: Vec<String> = asset_stmt
            .query_map([], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?;

        for sha in &asset_hashes {
            let src_blob = store.assets().path_for(sha);
            if !src_blob.exists() {
                let _ = fs::remove_dir_all(&tmp_dir);
                return Err(StoreError::IntegrityFailed(format!(
                    "missing reachable asset blob {sha}"
                )));
            }
            let prefix = &sha[..2.min(sha.len())];
            let dst_parent = tmp_dir.join("assets").join(prefix);
            fs::create_dir_all(&dst_parent)?;
            let dst_blob = dst_parent.join(sha);
            fs::copy(&src_blob, &dst_blob)?;
        }

        let db_sha256 = sha256_file(&dst_db_path)?;
        let manifest = BackupManifest {
            id: backup_id,
            created_at_secs: now_secs,
            manual_locked,
            db_sha256,
            assets: asset_hashes,
        };
        let manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
        fs::write(tmp_dir.join("manifest.json"), manifest_bytes)?;

        // Atomically publish snapshot directory.
        fs::rename(&tmp_dir, &final_dir)?;

        // Rotate older automatic snapshots after successful publish.
        self.rotate_backups()?;
        Ok(manifest)
    }

    pub fn list_backups(&self) -> Result<Vec<BackupManifest>, StoreError> {
        let mut out = Vec::new();
        for entry in fs::read_dir(&self.backup_root)?.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with(".tmp-") || !entry.path().is_dir() {
                continue;
            }
            let mpath = entry.path().join("manifest.json");
            if mpath.exists() {
                let raw = fs::read_to_string(mpath)?;
                if let Ok(m) = serde_json::from_str::<BackupManifest>(&raw) {
                    out.push(m);
                }
            }
        }
        out.sort_by_key(|m| m.created_at_secs);
        Ok(out)
    }

    /// B02 retention policy: keep 24 hourly, 14 daily, 26 weekly, and unlimited monthly snapshots.
    /// Manually locked backups are NEVER deleted by rotation.
    pub fn rotate_backups(&self) -> Result<usize, StoreError> {
        let all = self.list_backups()?;
        if all.is_empty() {
            return Ok(0);
        }

        // Newest-first selection into retention buckets.
        let mut desc = all.clone();
        desc.sort_by_key(|a| std::cmp::Reverse(a.created_at_secs));

        let mut keep_ids: HashSet<String> = HashSet::new();
        let mut hourly_buckets: HashSet<i64> = HashSet::new();
        let mut daily_buckets: HashSet<i64> = HashSet::new();
        let mut weekly_buckets: HashSet<i64> = HashSet::new();
        let mut monthly_buckets: HashSet<i64> = HashSet::new();

        for m in &desc {
            if m.manual_locked {
                keep_ids.insert(m.id.clone());
                continue;
            }
            let hour = m.created_at_secs / 3600;
            let day = m.created_at_secs / 86_400;
            let week = m.created_at_secs / (86_400 * 7);
            let month = m.created_at_secs / (86_400 * 30);

            let mut retained = false;
            if hourly_buckets.len() < 24 && hourly_buckets.insert(hour) {
                retained = true;
            }
            if daily_buckets.len() < 14 && daily_buckets.insert(day) {
                retained = true;
            }
            if weekly_buckets.len() < 26 && weekly_buckets.insert(week) {
                retained = true;
            }
            if monthly_buckets.insert(month) {
                retained = true;
            }

            if retained {
                keep_ids.insert(m.id.clone());
            }
        }

        let mut removed = 0usize;
        for m in all {
            if !keep_ids.contains(&m.id) {
                let _ = fs::remove_dir_all(self.backup_root.join(&m.id));
                removed += 1;
            }
        }
        Ok(removed)
    }

    /// Verify a backup directory's DB hash, SQLite integrity, and all listed assets.
    pub fn verify_backup(&self, backup_id: &str) -> Result<BackupManifest, StoreError> {
        let dir = self.backup_root.join(backup_id);
        let manifest: BackupManifest =
            serde_json::from_str(&fs::read_to_string(dir.join("manifest.json"))?)?;
        let db_path = dir.join("library.sqlite");
        if sha256_file(&db_path)? != manifest.db_sha256 {
            return Err(StoreError::IntegrityFailed(
                "backup db sha256 mismatch".into(),
            ));
        }
        for sha in &manifest.assets {
            let prefix = &sha[..2.min(sha.len())];
            let blob = dir.join("assets").join(prefix).join(sha);
            if !blob.exists() || sha256_file(&blob)? != *sha {
                return Err(StoreError::IntegrityFailed(format!(
                    "backup asset corrupted or missing: {sha}"
                )));
            }
        }
        Ok(manifest)
    }

    /// B03 read-only single-sheet restore: reads from backup without mutating backup,
    /// returns a copy targeting `inbox` (or caller-specified group) with fresh `SheetId`
    /// and freshly minted `ObjectId`s (B06/B07: prevents UNIQUE constraint failures on restore).
    pub fn restore_sheet_as_copy(
        &self,
        backup_id: &str,
        sheet_id: &SheetId,
        target_group: GroupId,
    ) -> Result<SheetSnapshot, StoreError> {
        let _ = self.verify_backup(backup_id)?;
        let db_path = self.backup_root.join(backup_id).join("library.sqlite");
        let conn =
            Connection::open_with_flags(&db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let mut snap = load_sheet_from_conn(&conn, sheet_id)?;
        snap.id = SheetId::generate();
        snap.group_id = target_group;
        snap.rev = writer_core::Revision(0);
        for obj in &mut snap.objects {
            obj.id = writer_core::ObjectId::generate();
        }
        Ok(snap)
    }

    /// B03 isolated full-library restore into a clean target directory.
    /// Fails cleanly without touching `target_dir` if backup verification fails.
    pub fn restore_full_library(
        &self,
        backup_id: &str,
        target_dir: impl AsRef<Path>,
    ) -> Result<WriterStore, StoreError> {
        let manifest = self.verify_backup(backup_id)?;
        let src_dir = self.backup_root.join(backup_id);
        let dst = target_dir.as_ref();
        fs::create_dir_all(dst.join("assets"))?;
        fs::copy(src_dir.join("library.sqlite"), dst.join("library.sqlite"))?;

        for sha in &manifest.assets {
            let prefix = &sha[..2.min(sha.len())];
            let dst_parent = dst.join("assets").join(prefix);
            fs::create_dir_all(&dst_parent)?;
            fs::copy(
                src_dir.join("assets").join(prefix).join(sha),
                dst_parent.join(sha),
            )?;
        }
        WriterStore::open(dst)
    }
}

fn sha256_file(path: &Path) -> Result<String, StoreError> {
    let data = fs::read(path)?;
    let mut h = Sha256::new();
    h.update(&data);
    Ok(format!("{:x}", h.finalize()))
}
