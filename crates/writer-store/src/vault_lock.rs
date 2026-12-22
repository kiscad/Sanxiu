//! A local vault is a directory, not a single sqlite file. Lock the directory
//! inode so aliases and a crash cannot leave a stale lock file. SQLite's own
//! short write transactions do not protect a long-lived editor snapshot.
use crate::schema::StoreError;
use std::collections::HashMap;
use std::fs::{File, TryLockError};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, Weak};

#[cfg(unix)]
type Key = (u64, u64);
#[cfg(not(unix))]
type Key = std::path::PathBuf;

/// An exclusive directory lock. Only the shared writer lease participates in
/// HELD. A cleaner must never share its lock with an in-process writer.
pub(crate) struct Lease(File);

impl Lease {
    pub(crate) fn lock(file: File) -> Result<Self, StoreError> {
        file.try_lock().map_err(|e| match e {
            TryLockError::WouldBlock => StoreError::VaultBusy,
            TryLockError::Error(e) => StoreError::Io(e),
        })?;
        Ok(Self(file))
    }

    pub(crate) fn matches(&self, path: &Path) -> Result<bool, StoreError> {
        use std::os::unix::fs::MetadataExt;
        let current = path.symlink_metadata()?;
        let locked = self.0.metadata()?;
        Ok(current.is_dir() && (current.dev(), current.ino()) == (locked.dev(), locked.ino()))
    }

    pub(crate) fn directory(&self) -> &File {
        &self.0
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        // A child between fork and exec may still have a descriptor for this
        // open file description. Release it when the last local owner exits.
        let _ = self.0.unlock();
    }
}

pub(crate) fn acquire(root: &Path, independent: bool) -> Result<Arc<Lease>, StoreError> {
    static HELD: OnceLock<Mutex<HashMap<Key, Weak<Lease>>>> = OnceLock::new();
    let file = File::open(root)?;
    #[cfg(unix)]
    let key = {
        use std::os::unix::fs::MetadataExt;
        let meta = file.metadata()?;
        (meta.dev(), meta.ino())
    };
    #[cfg(not(unix))]
    let key = root.canonicalize()?;
    let mut held = HELD.get_or_init(Default::default).lock().unwrap();
    if let Some(lease) = held.get(&key).and_then(Weak::upgrade) {
        // Short repository connections and secondary internal handles may
        // participate in this process's lease, but never a new desktop owner.
        return if independent {
            Err(StoreError::VaultBusy)
        } else {
            Ok(lease)
        };
    }
    // Classify backups even when busy. The desktop's ordinary busy-vault
    // preview would otherwise bypass backup verification.
    crate::backup::reject_snapshot_as_vault(root)?;
    let lease = Arc::new(Lease::lock(file)?);
    let db = root.join("library.sqlite");
    if let Ok(meta) = db.symlink_metadata() {
        if !meta.is_file() {
            return Err(StoreError::IntegrityFailed(
                "unsafe vault database path".into(),
            ));
        }
        #[cfg(unix)]
        if std::os::unix::fs::MetadataExt::nlink(&meta) != 1 {
            return Err(StoreError::IntegrityFailed(
                "database has multiple hard links".into(),
            ));
        }
    }
    held.retain(|_, file| file.strong_count() > 0);
    held.insert(key, Arc::downgrade(&lease));
    Ok(lease)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inherited_descriptor_cannot_extend_the_last_writer_lease() {
        let root = tempfile::tempdir().unwrap();
        let writer = acquire(root.path(), true).unwrap();
        let connection = acquire(root.path(), false).unwrap();
        let inherited = writer.0.try_clone().unwrap();
        drop(writer);
        assert!(matches!(
            acquire(root.path(), true),
            Err(StoreError::VaultBusy)
        ));
        let competing = File::open(root.path()).unwrap();
        assert!(matches!(
            competing.try_lock(),
            Err(TryLockError::WouldBlock)
        ));
        drop(connection);
        let reopened = acquire(root.path(), true).unwrap();
        drop(inherited);
        assert!(matches!(
            competing.try_lock(),
            Err(TryLockError::WouldBlock)
        ));
        drop(reopened);
        competing.try_lock().unwrap();
    }
}
