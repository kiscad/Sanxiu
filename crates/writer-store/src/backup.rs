//! Portable capture package export/import and vault integrity verification.
//! Local full-library backup has been removed in favor of Plan B native files + SSH sync.
use crate::assets::AssetStore;
use crate::schema::StoreError;
use crate::space::{self, Area};
use crate::writer_queue::WriterStore;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

mod captures;
pub use captures::{CapturePackage, CaptureSummary};

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, Eq, PartialEq, Ord, PartialOrd)]
#[serde(rename_all = "snake_case")]
pub enum BackupSource {
    Manual,
    BeforeUpgrade,
    BeforeJoin,
    BeforeConflict,
    Sync,
    Scheduled,
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum BackupAssets {
    #[default]
    Local,
    SharedPool,
}

impl BackupAssets {
    #[allow(dead_code)]
    pub(crate) fn includes_capture(self) -> bool {
        false
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Eq, PartialEq)]
#[allow(dead_code)]
pub(crate) struct BackupManifest {
    pub id: String,
    pub layout: BackupAssets,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture: Option<CaptureSummary>,
}

mod objects {
    use super::*;
    #[allow(dead_code)]
    pub(super) fn capture_root(root: &Path, create: bool) -> Result<PathBuf, StoreError> {
        let dir = root.join(".sanxiu-capture-objects");
        if create {
            crate::profile::create_private_dir(&dir)?;
        }
        Ok(dir)
    }
}

fn sync_dir(path: &Path) -> Result<(), StoreError> {
    File::open(path)?.sync_all()?;
    Ok(())
}

/// Reject opening any backup directory (`bk-*`) as a live writable vault.
pub fn reject_snapshot_as_vault(root: &Path) -> Result<(), StoreError> {
    let abs = std::path::absolute(root).unwrap_or_else(|_| root.to_path_buf());
    for ancestor in abs.ancestors() {
        if ancestor.join("BACKUP.json").is_file()
            || ancestor.join("manifest.json").is_file()
            || ancestor
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("bk-"))
        {
            return Err(StoreError::BackupSnapshot);
        }
    }
    Ok(())
}

pub(crate) fn sha256_file(path: &Path) -> Result<String, StoreError> {
    let mut f = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

pub(crate) fn copy_blob(
    source: &Path,
    dest: &Path,
    expected_sha256: &str,
) -> Result<u64, StoreError> {
    let mut src = File::open(source)?;
    let mut dst = File::create(dest)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = src.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        dst.write_all(&buf[..n])?;
        total += n as u64;
    }
    dst.sync_all()?;
    let actual = format!("{:x}", hasher.finalize());
    if actual != expected_sha256 {
        let _ = fs::remove_file(dest);
        return Err(StoreError::IntegrityFailed(format!(
            "blob digest mismatch: expected {expected_sha256}, got {actual}"
        )));
    }
    Ok(total)
}

impl WriterStore {
    pub fn verify_integrity(&self) -> Result<usize, StoreError> {
        self.flush()?;
        Self::verify_integrity_at(self.vault_root())
    }

    pub fn verify_integrity_at(root_dir: impl AsRef<Path>) -> Result<usize, StoreError> {
        let root = root_dir.as_ref();
        let snap = crate::file_library::Snapshot::open(root)?;
        let count = snap.state().media["assets"].as_array().map_or(0, Vec::len);
        Ok(count)
    }
}
