use crate::schema::StoreError;
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tempfile::NamedTempFile;
use writer_core::AssetHash;

mod catalog;
pub use catalog::{AssetCleanup, AssetFile, AssetLocation, AssetRecord};
mod pending;
mod references;
pub(crate) use pending::bind_pending;
pub use pending::{PendingAsset, open_regular};
pub use references::referenced_hashes;
pub(crate) use references::{
    backfill_unbound, bound_assets, current_unbound, mark_unbound, needs_recovery, record_current,
    recovery_keys, repair_in_transaction, repair_references, tracks_unbound, validate_references,
    validate_references_with_assets, verify_merged_blobs, verify_sheet_blobs, verify_version_blobs,
};

pub(crate) fn valid_hash(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Content-addressed immutable binary asset store with atomic write-temp-fsync-rename
/// and lease protection against premature garbage collection during backup/export.
#[derive(Debug, Clone)]
pub struct AssetStore {
    root: PathBuf,
    read_only: bool,
    leases: Arc<Mutex<usize>>,
}

impl AssetStore {
    pub fn new(root: impl AsRef<Path>) -> Result<Self, StoreError> {
        Self::for_vault(root, false)
    }

    pub(crate) fn for_vault(root: impl AsRef<Path>, read_only: bool) -> Result<Self, StoreError> {
        if !read_only {
            crate::profile::create_private_dir(root.as_ref())?;
        }
        Ok(Self {
            read_only,
            root: root.as_ref().to_path_buf(),
            leases: Arc::new(Mutex::new(0)),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn path_for(&self, sha256: &str) -> PathBuf {
        // Keep the infallible public path API while never joining untrusted
        // text as a relative or absolute path. A directory is not a blob.
        if !valid_hash(sha256) {
            return self.root.clone();
        }
        self.root.join(&sha256[..2]).join(sha256)
    }

    fn open_root(&self) -> Result<File, StoreError> {
        // Inspect before opening. A FIFO would wait for its writer, and a
        // symlink would lock a directory outside the vault.
        if !self.root.symlink_metadata()?.is_dir() {
            return Err(StoreError::IntegrityFailed("unsafe asset root".into()));
        }
        Ok(File::open(&self.root)?)
    }

    /// Acquire a lease preventing GC from deleting any asset while backup/export runs.
    pub fn acquire_lease(&self, _lease_id: impl Into<String>) -> LeaseGuard {
        // Each guard counts, even if two callers use the same label. The
        // shared directory lock also fences collectors in another process.
        let directory = self.open_root().ok().and_then(|dir| {
            dir.lock_shared().ok()?;
            Some(dir)
        });
        *self.leases.lock().unwrap() += 1;
        LeaseGuard {
            directory,
            leases: self.leases.clone(),
        }
    }

    pub fn has_active_leases(&self) -> bool {
        *self.leases.lock().unwrap() != 0
    }

    /// Write immutable asset bytes safely: temp file -> sha256 -> sync_all -> atomic rename -> sync dir.
    pub fn write_blob(&self, data: &[u8]) -> Result<AssetHash, StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        let hex = format!("{:x}", Sha256::digest(data));
        if !self.verify_blob(&hex)? {
            let mut staged = self.stage(&hex)?;
            staged.write_all(data)?;
            staged.as_file().sync_all()?;
            self.publish(staged, &hex)?;
        }
        Ok(AssetHash(hex))
    }

    pub(crate) fn stage(&self, hash: &str) -> Result<NamedTempFile, StoreError> {
        if !valid_hash(hash) {
            return Err(StoreError::IntegrityFailed("invalid asset key".into()));
        }
        let prefix = self.root.join(&hash[..2]);
        for dir in [&self.root, &prefix] {
            if !dir.try_exists()? {
                fs::create_dir(dir)?;
            }
            if !dir.symlink_metadata()?.is_dir() {
                return Err(StoreError::IntegrityFailed("unsafe asset directory".into()));
            }
        }
        Ok(NamedTempFile::new_in(prefix)?)
    }

    /// Publish synced and verified bytes. Keep a durable second name for a
    /// damaged inode before replacing it. GC ignores these private directories.
    pub(crate) fn publish(&self, staged: NamedTempFile, hash: &str) -> Result<(), StoreError> {
        let target = self.path_for(hash);
        let prefix = target.parent().expect("asset prefix");
        if target.try_exists()? {
            if !target.symlink_metadata()?.is_file() {
                return Err(StoreError::IntegrityFailed("unsafe asset target".into()));
            }
            if self.verify_blob(hash)? {
                return Ok(());
            }
            let saved = tempfile::Builder::new()
                .prefix(".damaged-")
                .tempdir_in(prefix)?
                .keep();
            fs::hard_link(&target, saved.join(hash))?;
            File::open(&saved)?.sync_all()?;
            File::open(prefix)?.sync_all()?;
            staged.persist(&target).map_err(|e| e.error)?;
        } else {
            staged.persist_noclobber(&target).map_err(|e| e.error)?;
        }
        File::open(prefix)?.sync_all()?;
        self.open_root()?.sync_all()?;
        Ok(())
    }

    /// Persist asset metadata + reference inside an open SQLite transaction AFTER blob is durable.
    #[allow(clippy::too_many_arguments)]
    pub fn register_asset_ref(
        conn: &Connection,
        hash: &AssetHash,
        mime: &str,
        byte_len: usize,
        original_name: &str,
        owner_kind: &str,
        owner_id: &str,
        role: &str,
        now_secs: i64,
    ) -> Result<(), StoreError> {
        if crate::schema::has_newer_schema(conn)? {
            return Err(StoreError::ReadOnly);
        }
        if !valid_hash(&hash.0) {
            return Err(StoreError::IntegrityFailed("invalid asset hash".into()));
        }
        conn.execute(
            "INSERT OR IGNORE INTO assets (sha256, mime, byte_len, original_name, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![hash.0, mime, byte_len as i64, original_name, now_secs],
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO asset_refs (sha256, owner_kind, owner_id, role)
             VALUES (?1, ?2, ?3, ?4)",
            params![hash.0, owner_kind, owner_id, role],
        )?;
        Ok(())
    }

    /// Reconcile embedded images without touching independent attachments or
    /// dropping files still used by older checkpoints and named versions.
    pub fn reconcile_sheet_refs(
        conn: &Connection,
        sheet_id: &str,
        source: &str,
    ) -> Result<usize, StoreError> {
        if crate::schema::has_newer_schema(conn)? {
            return Err(StoreError::ReadOnly);
        }
        let objects = references::current_objects(conn, sheet_id)?;
        record_current(conn, sheet_id, source, &objects, None)
    }

    /// Verify that a stored blob exists and matches its SHA-256 hash.
    pub fn verify_blob(&self, sha256: &str) -> Result<bool, StoreError> {
        Ok(self.checked_len(sha256)?.is_some())
    }

    pub(crate) fn existing_blob(&self, hash: &str) -> Result<Option<PathBuf>, StoreError> {
        if !valid_hash(hash) {
            return Ok(None);
        }
        let path = self.path_for(hash);
        let prefix = path.parent().expect("asset prefix");
        if !self.root.try_exists()?
            || !self.root.symlink_metadata()?.is_dir()
            || !prefix.try_exists()?
            || !prefix.symlink_metadata()?.is_dir()
            || !path.try_exists()?
            || !path.symlink_metadata()?.is_file()
        {
            return Ok(None);
        }
        Ok(Some(path))
    }

    fn checked_len(&self, hash: &str) -> Result<Option<u64>, StoreError> {
        let Some(path) = self.existing_blob(hash)? else {
            return Ok(None);
        };
        let mut hasher = Sha256::new();
        let len = std::io::copy(&mut File::open(path)?, &mut hasher)?;
        Ok((format!("{:x}", hasher.finalize()) == hash).then_some(len))
    }

    pub(crate) fn verify_files(&self, conn: &Connection) -> Result<usize, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT DISTINCT r.sha256,a.byte_len FROM asset_refs r
               LEFT JOIN assets a ON a.sha256=r.sha256 ORDER BY r.sha256",
        )?;
        let mut rows = stmt.query([])?;
        let mut count = 0;
        while let Some(row) = rows.next()? {
            let hash: String = row.get(0)?;
            let size: u64 = row.get(1)?;
            if self.checked_len(&hash)? != Some(size) {
                return Err(StoreError::IntegrityFailed(format!(
                    "missing, damaged or incorrectly sized asset {hash}"
                )));
            }
            count += 1;
        }
        Ok(count)
    }

    /// Never delete from a partial view of the graph. The writer lock covers
    /// both collecting candidates and unlinking them, including other handles
    /// importing assets into the same vault.
    pub fn gc_orphans(&self, conn: &Connection) -> Result<usize, StoreError> {
        self.run_cleanup(conn, None)
    }

    fn run_cleanup(
        &self,
        conn: &Connection,
        expected: Option<&AssetCleanup>,
    ) -> Result<usize, StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        let leased = || {
            if expected.is_some() {
                Err(StoreError::IntegrityFailed(
                    "Attachments in use · 附件正在使用中".into(),
                ))
            } else {
                Ok(0)
            }
        };
        let txn = crate::schema::write_transaction(conn)?;
        let leases = self.leases.lock().unwrap();
        if *leases != 0 {
            return leased();
        }
        let directory = self.open_root()?;
        match directory.try_lock() {
            Ok(()) => (),
            Err(std::fs::TryLockError::WouldBlock) => return leased(),
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        }
        let plan = self.cleanup_plan(&txn)?;
        if expected.is_some_and(|expected| expected != &plan) {
            return Err(StoreError::IntegrityFailed(
                "Attachment list changed. Preview cleanup again. · 附件已变化，请重新预览。".into(),
            ));
        }
        let candidates = &plan.files;
        const ORPHANS: &str = "DELETE FROM assets WHERE NOT EXISTS
            (SELECT 1 FROM asset_refs r WHERE r.sha256=assets.sha256)";
        // An empty cleanup still diagnoses lost links. Avoid rehashing the
        // entire media store on a healthy startup with nothing to reclaim.
        let metadata = txn.execute(ORPHANS, [])?;
        if !candidates.is_empty() || metadata > 0 {
            self.verify_files(&txn)?;
        }
        for file in candidates {
            fs::remove_file(&file.path)?;
        }
        txn.commit()?;
        Ok(candidates.len())
    }
}

pub struct LeaseGuard {
    directory: Option<File>,
    leases: Arc<Mutex<usize>>,
}

impl Drop for LeaseGuard {
    fn drop(&mut self) {
        // A concurrent child launch can temporarily inherit the descriptor.
        // Explicitly release this guard's lock before advertising a zero count.
        // Every guard opens its own directory, so other leases stay protected.
        if let Some(directory) = self.directory.take() {
            let _ = directory.unlock();
        }
        if let Ok(mut count) = self.leases.lock() {
            *count -= 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn child_descriptor_does_not_extend_an_expired_lease() {
        let dir = tempfile::tempdir().unwrap();
        let assets = AssetStore::new(dir.path()).unwrap();
        let collector = assets.open_root().unwrap();
        let first = assets.acquire_lease("first");
        let last = assets.acquire_lease("last");
        // Model a parallel process launch between fork and exec: the
        // inherited descriptor refers to the same open file description.
        let inherited = first.directory.as_ref().unwrap().try_clone().unwrap();
        drop(first);
        assert!(matches!(
            collector.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
        drop(last);
        collector.try_lock().expect("no live lease remains");
        drop(inherited);
    }
}
