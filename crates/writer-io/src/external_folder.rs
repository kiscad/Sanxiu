//! I07 External Folders adapter: disk directory is the source of truth.
//! Features: baseline hash tracking, never rewrites untouched files, atomic temp+rename save,
//! external modification conflict detection (preserves both versions), and unmount safety (T15).

use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ExternalFolderError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("external root directory is unavailable or unmounted: {0}")]
    RootUnavailable(String),
    #[error("file conflict detected on {path}: external file changed since baseline")]
    Conflict {
        path: PathBuf,
        disk_content: String,
        local_content: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalFileState {
    pub relative_path: PathBuf,
    pub baseline_sha256: String,
    pub content: String,
    pub dirty: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalSyncEvent {
    Unchanged,
    ReloadedClean(String),
    ConflictDetected {
        disk_content: String,
        local_content: String,
    },
    RootUnavailable,
}

/// Manages a mounted External Folder (`I07`) without ever silently overwriting external edits.
pub struct ExternalFolderMount {
    root: PathBuf,
    extension: String,
    tracked: BTreeMap<PathBuf, ExternalFileState>,
}

impl ExternalFolderMount {
    pub fn open(
        root: impl AsRef<Path>,
        extension: impl Into<String>,
    ) -> Result<Self, ExternalFolderError> {
        let root_path = root.as_ref().to_path_buf();
        if !root_path.is_dir() {
            return Err(ExternalFolderError::RootUnavailable(
                root_path.display().to_string(),
            ));
        }
        let mut mount = Self {
            root: root_path,
            extension: extension.into(),
            tracked: BTreeMap::new(),
        };
        mount.scan()?;
        Ok(mount)
    }

    /// Scan mounted directory for files matching `extension`.
    /// If root disappeared (e.g. unmounted drive), returns `RootUnavailable` instead of deleting tracked state.
    pub fn scan(&mut self) -> Result<Vec<PathBuf>, ExternalFolderError> {
        if !self.root.is_dir() {
            return Err(ExternalFolderError::RootUnavailable(
                self.root.display().to_string(),
            ));
        }
        let mut found = Vec::new();
        let mut additions = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_file()
                && path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e == self.extension)
            {
                let rel = path.strip_prefix(&self.root).unwrap().to_path_buf();
                found.push(rel.clone());
                if !self.tracked.contains_key(&rel) {
                    let content = fs::read_to_string(&path)?;
                    let hash = sha256_str(&content);
                    additions.push((
                        rel.clone(),
                        ExternalFileState {
                            relative_path: rel,
                            baseline_sha256: hash,
                            content,
                            dirty: false,
                        },
                    ));
                }
            }
        }
        found.sort();
        // Only replace the listing after the complete scan succeeds. Keep
        // dirty orphaned buffers recoverable, but never recreate a deleted file.
        self.tracked
            .retain(|path, state| state.dirty || found.binary_search(path).is_ok());
        self.tracked.extend(additions);
        Ok(found)
    }

    pub fn get(&self, rel: &Path) -> Option<&ExternalFileState> {
        self.tracked.get(rel)
    }

    /// Mark an in-memory edit on a tracked external file (dirty until saved).
    pub fn edit_in_memory(&mut self, rel: &Path, new_content: impl Into<String>) -> bool {
        if let Some(st) = self.tracked.get_mut(rel) {
            st.content = new_content.into();
            st.dirty = true;
            true
        } else {
            false
        }
    }

    /// Reconcile an external disk change:
    /// - Clean buffer -> reload seamlessly & update baseline.
    /// - Dirty buffer -> report `ConflictDetected` with BOTH disk & local contents (never overwrite).
    pub fn poll_external_change(
        &mut self,
        rel: &Path,
    ) -> Result<ExternalSyncEvent, ExternalFolderError> {
        if !self.root.is_dir() {
            return Ok(ExternalSyncEvent::RootUnavailable);
        }
        let Some(st) = self.tracked.get_mut(rel) else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "File is no longer mounted",
            )
            .into());
        };
        let abs = self.root.join(rel);
        let disk_content = read_regular(&abs)?;
        let disk_hash = sha256_str(&disk_content);
        if disk_hash == st.baseline_sha256 {
            return Ok(ExternalSyncEvent::Unchanged);
        }
        if !st.dirty {
            st.content = disk_content.clone();
            st.baseline_sha256 = disk_hash;
            Ok(ExternalSyncEvent::ReloadedClean(disk_content))
        } else {
            Ok(ExternalSyncEvent::ConflictDetected {
                disk_content,
                local_content: st.content.clone(),
            })
        }
    }

    /// Save dirty buffer atomically (temp file -> fsync -> rename) ONLY if disk baseline still matches.
    /// Untouched (clean) files are NEVER rewritten.
    pub fn save_if_dirty(&mut self, rel: &Path) -> Result<bool, ExternalFolderError> {
        if !self.root.is_dir() {
            return Err(ExternalFolderError::RootUnavailable(
                self.root.display().to_string(),
            ));
        }
        let Some(st) = self.tracked.get_mut(rel) else {
            return Ok(false);
        };
        if !st.dirty {
            return Ok(false);
        }

        let abs = self.root.join(rel);
        let mut tmp = tempfile::NamedTempFile::new_in(&self.root)?;
        tmp.as_file()
            .set_permissions(fs::symlink_metadata(&abs)?.permissions())?;
        tmp.write_all(st.content.as_bytes())?;
        tmp.as_file().sync_all()?;
        let disk_content = read_regular(&abs)?;
        if sha256_str(&disk_content) != st.baseline_sha256 {
            return Err(ExternalFolderError::Conflict {
                path: abs,
                disk_content,
                local_content: st.content.clone(),
            });
        }
        tmp.persist(&abs).map_err(|e| e.error)?;
        if let Ok(dir) = File::open(&self.root) {
            let _ = dir.sync_all();
        }
        st.baseline_sha256 = sha256_str(&st.content);
        st.dirty = false;
        Ok(true)
    }
}

fn read_regular(path: &Path) -> Result<String, ExternalFolderError> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Expected a regular file in the mounted folder",
        )
        .into());
    }
    Ok(fs::read_to_string(path)?)
}

fn sha256_str(s: &str) -> String {
    let mut h = Sha256::new();
    h.update(s.as_bytes());
    format!("{:x}", h.finalize())
}
