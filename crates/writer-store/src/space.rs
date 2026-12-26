//! Estimate peak local demand before writing, without relying on filesystem
//! reservations. Every write, sync and commit still has to handle ENOSPC.
use crate::schema::StoreError;
use rusqlite::Connection;
use std::{collections::BTreeMap, fs, io, os::unix::fs::MetadataExt, path::Path};

const MARGIN: u64 = 4 << 20;

#[derive(Clone, Copy)]
pub(crate) enum Area {
    Temp,
    Vault,
    Output,
}
impl Area {
    fn name(self) -> &'static str {
        match self {
            Self::Temp => "temporary files / 临时文件",
            Self::Vault => "vault / 文库",
            Self::Output => "destination / 目标目录",
        }
    }
}

pub(crate) fn database_bytes(db: &Connection) -> Result<u64, StoreError> {
    let bytes: u64 = db.query_row("PRAGMA page_size", [], |r| r.get(0))?;
    let pages: u64 = db.query_row("PRAGMA page_count", [], |r| r.get(0))?;
    Ok(bytes.saturating_mul(pages))
}

fn inspect(path: &Path) -> Result<(u64, u64), StoreError> {
    let mut directory = path;
    while !directory.try_exists()? {
        directory = directory
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
    }
    let volume = fs::metadata(directory)?.dev();
    let stat = rustix::fs::statvfs(directory).map_err(io::Error::from)?;
    let block = if stat.f_frsize == 0 {
        stat.f_bsize
    } else {
        stat.f_frsize
    };
    Ok((volume, stat.f_bavail.saturating_mul(block)))
}

fn check_volumes(
    areas: &[(Area, &Path, u64)],
    mut available: impl FnMut(&Path) -> Result<(u64, u64), StoreError>,
) -> Result<(), StoreError> {
    let mut volumes: BTreeMap<u64, (u64, u64, Vec<&str>)> = BTreeMap::new();
    for &(area, path, bytes) in areas {
        let (id, free) = available(path)?;
        let (needed, remaining, labels) = volumes.entry(id).or_insert((MARGIN, free, vec![]));
        *needed = needed.saturating_add(bytes);
        *remaining = (*remaining).min(free);
        labels.push(area.name());
    }
    for (needed, free, labels) in volumes.into_values() {
        if free < needed {
            return Err(StoreError::Io(io::Error::new(
                io::ErrorKind::StorageFull,
                format!(
                    "Insufficient disk space · 空间不足 · {} · need / 预计需 {needed} B · available / 可用 {free} B",
                    labels.join(" + ")
                ),
            )));
        }
    }
    Ok(())
}

pub(crate) fn require(areas: &[(Area, &Path, u64)]) -> Result<(), StoreError> {
    check_volumes(areas, inspect)
}

pub fn require_output(path: &Path, bytes: u64) -> Result<(), StoreError> {
    require(&[(Area::Output, path, bytes)])
}

/// Publish a fully populated, private staging directory in the same parent.
/// A competing creator must win, even if their new directory is empty.
pub fn publish_directory(stage: tempfile::TempDir, target: &Path) -> Result<(), StoreError> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    fs::File::open(stage.path())?.sync_all()?;
    renameat_with(CWD, stage.path(), CWD, target, RenameFlags::NOREPLACE)
        .map_err(io::Error::from)?;
    let _ = stage.keep();
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
pub(crate) fn fault(stage: &str) -> Result<(), StoreError> {
    // Enabled only in this crate's unit-test executable. The crash tests use
    // a separate child process per phase so other parallel tests are isolated.
    if let Ok(point) = std::env::var("SANXIU_UNIT_TEST_WRITE_FAILURE")
        && point == stage
    {
        if std::env::var_os("SANXIU_UNIT_TEST_CRASH").is_some() {
            std::process::exit(87);
        }
        return Err(StoreError::Io(io::ErrorKind::StorageFull.into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
