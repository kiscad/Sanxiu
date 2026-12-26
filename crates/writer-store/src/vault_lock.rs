//! A local vault is a directory, not a single sqlite file. Lock the directory
//! inode so aliases and a crash cannot leave a stale lock file. SQLite's own
//! short write transactions do not protect a long-lived editor snapshot.
use crate::schema::StoreError;
use std::fs::{self, File, TryLockError};
use std::path::Path;

/// An exclusive directory lock.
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
}

impl Drop for Lease {
    fn drop(&mut self) {
        // A child between fork and exec may still have a descriptor for this
        // open file description. Release it when the last local owner exits.
        let _ = self.0.unlock();
    }
}

/// Return the machine-local vault identity for a Plan B library.
pub fn vault_local_id(vault_root: &Path) -> Result<String, StoreError> {
    if let Some(w) = crate::file_library::Writer::active_for(vault_root) {
        return Ok(w.snapshot()?.sync_local_id().to_owned());
    }
    if let Ok(snap) = crate::file_library::Snapshot::open(vault_root) {
        return Ok(snap.sync_local_id().to_owned());
    }
    Ok(crate::file_library::fast::FastView::open(vault_root)?
        .instance_id()
        .to_owned())
}

fn is_lower_hex(s: &str, n: usize) -> bool {
    s.len() == n
        && s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

/// Opening a repository in the vault picker must not initialize an empty
/// library beside its commits. Only examine names on first creation.
pub fn contains_repository_files(path: &Path) -> bool {
    let Ok(entries) = fs::read_dir(path) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some((version, rest)) = name.split_once('-') else {
            continue;
        };
        let Some((namespace, payload)) = rest.split_once('-') else {
            continue;
        };
        if !is_lower_hex(namespace, 16) {
            continue;
        }
        match version {
            "01" | "04" if payload.ends_with(".bundle") => return true,
            "02" if payload
                .strip_suffix(".object")
                .is_some_and(|s| is_lower_hex(s, 64)) =>
            {
                return true;
            }
            _ => (),
        }
    }
    false
}
