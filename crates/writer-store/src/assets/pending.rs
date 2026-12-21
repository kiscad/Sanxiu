//! New editor attachments are staged before inserting their URI. The owning
//! note and its metadata then become visible in one SQLite transaction.
use super::{AssetStore, LeaseGuard, references};
use crate::{schema::StoreError, writer_queue::WriterStore};
use rusqlite::{Connection, params};
use std::{path::PathBuf, sync::Arc};
use writer_core::SheetSnapshot;

#[derive(Clone)]
pub struct PendingAsset {
    _lease: Arc<LeaseGuard>,
    root: PathBuf,
    hash: String,
    len: u64,
    name: String,
    mime: String,
}

/// Open an explicitly chosen file without following a swapped symlink or
/// blocking on a named pipe. Verify the opened descriptor, not just the path.
pub fn open_regular(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    use rustix::fs::{Mode, OFlags, open};
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let file = std::fs::File::from(open(path, flags, Mode::empty())?);
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    Ok(file)
}

impl PendingAsset {
    pub fn hash(&self) -> &str {
        &self.hash
    }
    /// Reject a batch before changing the editor if Markdown context would
    /// turn one of its links into a code sample rather than a real reference.
    pub fn all_referenced(sheet: &SheetSnapshot, assets: &[Self]) -> bool {
        let refs = references::collect(&sheet.text_string(), &sheet.objects);
        assets.iter().all(|a| refs.contains_key(a.hash()))
    }

    pub(crate) fn check_vault(&self, assets: &AssetStore) -> Result<(), StoreError> {
        if assets.root() != self.root {
            return Err(StoreError::IntegrityFailed(
                "attachment belongs to another vault".into(),
            ));
        }
        Ok(())
    }
}

impl WriterStore {
    /// Uncommitted imports own a GC lease. Cancelling the operation leaves no
    /// database rows and releases the unreferenced blob for ordinary cleanup.
    pub fn stage_editor_asset(
        &self,
        bytes: &[u8],
        mime: &str,
        name: &str,
    ) -> Result<PendingAsset, StoreError> {
        if self.is_read_only() {
            return Err(StoreError::ReadOnly);
        }
        let assets = self.assets();
        let lease = Arc::new(assets.acquire_lease("pending editor attachment"));
        let hash = assets.write_blob(bytes)?.0;
        Ok(PendingAsset {
            _lease: lease,
            root: assets.root().to_owned(),
            hash,
            len: bytes.len() as u64,
            mime: mime.to_owned(),
            name: name.to_owned(),
        })
    }
}

pub(crate) fn bind_pending(
    conn: &Connection,
    next: &SheetSnapshot,
    assets: &[PendingAsset],
    now: i64,
) -> Result<(), StoreError> {
    if assets.is_empty() {
        return Ok(());
    }
    let refs = references::collect(&next.text_string(), &next.objects);
    for asset in assets {
        if !refs.contains_key(&asset.hash)
            || AssetStore::for_vault(&asset.root, true)?.checked_len(&asset.hash)?
                != Some(asset.len)
        {
            return Err(StoreError::IntegrityFailed(
                "attachment damaged or missing from note".into(),
            ));
        }
        conn.execute(
            "INSERT OR IGNORE INTO assets (sha256,mime,byte_len,original_name,created_at)
            VALUES (?1,?2,?3,?4,?5)",
            params![asset.hash, asset.mime, asset.len, asset.name, now],
        )?;
        let bytes: u64 = conn.query_row(
            "SELECT byte_len FROM assets WHERE sha256=?1",
            [&asset.hash],
            |row| row.get(0),
        )?;
        if bytes != asset.len {
            return Err(StoreError::IntegrityFailed(
                "asset metadata length mismatch".into(),
            ));
        }
    }
    // save_revision records only references actually present in this new checkpoint.
    Ok(())
}
