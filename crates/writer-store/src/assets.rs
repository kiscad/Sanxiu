use crate::schema::StoreError;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tempfile::NamedTempFile;
use writer_core::AssetHash;

mod catalog;
pub use catalog::{AssetCleanup, AssetFile, AssetLocation, AssetRecord};
mod named;
pub use named::{cached_blob_path, resolve_blob_path};
mod pending;
mod references;
pub use pending::{PendingAsset, open_regular};
pub use references::referenced_hashes;
pub(crate) use references::collect as file_bindings;

pub(crate) fn valid_hash(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Content-addressed immutable binary asset store with atomic write-temp-fsync-rename
/// and lease protection against premature garbage collection during backup/export.
#[derive(Debug, Clone)]
pub struct AssetStore {
    root: PathBuf,
    named: bool,
    read_only: bool,
    leases: Arc<Mutex<usize>>,
}

impl AssetStore {
    pub fn new(root: impl AsRef<Path>) -> Result<Self, StoreError> {
        Self::for_pool(root, false)
    }

    pub(crate) fn for_vault(root: impl AsRef<Path>, read_only: bool) -> Result<Self, StoreError> {
        let mut store = Self::for_pool(root, read_only)?;
        store.named = true;
        Ok(store)
    }

    pub(crate) fn for_pool(root: impl AsRef<Path>, read_only: bool) -> Result<Self, StoreError> {
        if !read_only {
            crate::profile::create_private_dir(root.as_ref())?;
        }
        Ok(Self {
            named: false,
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
        if self.named
            && let Some(path) = resolve_blob_path(&self.root, sha256)
        {
            return path;
        }
        self.root.join(&sha256[..2]).join(sha256)
    }

    fn open_root(&self) -> Result<File, StoreError> {
        // Inspect before opening. A FIFO would wait for its writer, and a
        // symlink would lock a directory outside the vault.
        if !self.root.symlink_metadata()?.is_dir() {
            return Err(StoreError::IntegrityFailed("unsafe asset root".into()));
        }
        use rustix::fs::{Mode, OFlags, open};
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
        Ok(File::from(
            open(&self.root, flags, Mode::empty()).map_err(std::io::Error::from)?,
        ))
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
        self.publish_at(staged, hash, &self.path_for(hash))
    }

    fn publish_at(
        &self,
        staged: NamedTempFile,
        hash: &str,
        target: &Path,
    ) -> Result<(), StoreError> {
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
            fs::hard_link(target, saved.join(hash))?;
            File::open(&saved)?.sync_all()?;
            File::open(prefix)?.sync_all()?;
            staged.persist(target).map_err(|e| e.error)?;
        } else {
            staged.persist_noclobber(target).map_err(|e| e.error)?;
        }
        File::open(prefix)?.sync_all()?;
        self.open_root()?.sync_all()?;
        Ok(())
    }

    /// Verify that a stored blob exists and matches its SHA-256 hash.
    pub fn verify_blob(&self, sha256: &str) -> Result<bool, StoreError> {
        Ok(self.checked_len(sha256)?.is_some())
    }

    pub(crate) fn existing_blob(&self, hash: &str) -> Result<Option<PathBuf>, StoreError> {
        Ok(named::locate(&self.root, hash, self.named)?)
    }

    fn checked_len(&self, hash: &str) -> Result<Option<u64>, StoreError> {
        let Some(path) = self.existing_blob(hash)? else {
            return Ok(None);
        };
        let (digest, len) = named::file_digest(&self.root, &path)?;
        Ok((digest == hash).then_some(len))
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
