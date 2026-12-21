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

pub(crate) fn acquire(root: &Path, independent: bool) -> Result<Arc<File>, StoreError> {
    static HELD: OnceLock<Mutex<HashMap<Key, Weak<File>>>> = OnceLock::new();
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
    file.try_lock().map_err(|e| match e {
        TryLockError::WouldBlock => StoreError::VaultBusy,
        TryLockError::Error(e) => StoreError::Io(e),
    })?;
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
    let lease = Arc::new(file);
    held.retain(|_, file| file.strong_count() > 0);
    held.insert(key, Arc::downgrade(&lease));
    Ok(lease)
}
