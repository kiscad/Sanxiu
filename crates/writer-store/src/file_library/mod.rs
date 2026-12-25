//! Native Plan B file library: per-note lossless UTF-8 JSON originals, sharded
//! manifests, content-addressed assets, disposable local search index, joint backups,
//! and independent multi-device sync.
pub mod capture_bridge;
mod disk;
pub mod editor;
pub mod exchange;
pub mod fast;
mod format;
mod gc;
pub mod index;
mod live;
mod model;
pub mod navigation;
pub mod operations;
pub mod read_note;
pub mod receipts;
pub mod space;
pub mod sync;
#[cfg(test)]
mod durability;

pub use gc::Preview;
pub use live::{Snapshot, Writer};
pub use model::{Action, Attachment, Request, State};
pub use receipts::{Key, Receipt};
pub(crate) use model::set_bindings as set_bindings_pub;
use model::{load, set_bindings};

use crate::schema::StoreError;
use std::{
    fs::{self, File},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::Path,
};
use tempfile::TempDir;

type Result<T> = std::result::Result<T, StoreError>;

fn invalid(reason: &str) -> StoreError {
    StoreError::IntegrityFailed(reason.into())
}

/// Source kind for destination safety checks.
#[derive(Debug, Clone, Copy)]
pub enum Source<'a> {
    Vault,
    Backup(Option<&'a str>),
    Repository(Option<&'a str>),
}

fn stage(parent: &Path) -> Result<TempDir> {
    Ok(tempfile::Builder::new()
        .prefix(".sanxiu-b02-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)?)
}

fn same_dir(dir: &File, path: &Path) -> Result<()> {
    let a = dir.metadata()?;
    let b = path.symlink_metadata()?;
    if !b.is_dir() || (a.dev(), a.ino()) != (b.dev(), b.ino()) {
        return Err(invalid("directory changed during operation"));
    }
    Ok(())
}

fn output_parent(parent: &Path, source: &Path, kind: Source<'_>) -> Result<()> {
    let boundary = match kind {
        Source::Backup(_)
            if source
                .file_name()
                .is_some_and(|s| s.as_encoded_bytes().starts_with(b"bk-")) =>
        {
            source.parent().unwrap_or(source)
        }
        Source::Repository(_)
            if source.is_file()
                && source.file_name().is_some_and(|s| {
                    let name = s.as_encoded_bytes();
                    [b"01-", b"04-", b"05-", b"06-"]
                        .iter()
                        .any(|prefix| name.starts_with(*prefix))
                }) =>
        {
            source.parent().unwrap_or(source)
        }
        _ => source,
    };
    if parent.starts_with(boundary) {
        return Err(invalid("choose a destination outside the source"));
    }
    for dir in parent.ancestors() {
        for entry in fs::read_dir(dir)? {
            let name = entry?.file_name().to_string_lossy().to_ascii_lowercase();
            if matches!(
                name.as_str(),
                "format"
                    | "current"
                    | "previous"
                    | "pack.json"
                    | "sanxiu-archive-v1.sha256"
                    | ".sanxiu-backup-objects"
                    | ".sanxiu-capture-objects"
            ) || matches!(name.split_once('-'), Some(("01" | "02" | "04" | "05" | "06", rest))
                    if rest.split_once('-').is_some_and(|(ns, _)| ns.len()==16 && ns.bytes().all(|ch| ch.is_ascii_hexdigit())))
            {
                return Err(invalid(
                    "destination inside an existing library, package or archive",
                ));
            }
        }
    }
    Ok(())
}
