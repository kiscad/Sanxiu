//! New editor attachments are staged before inserting their URI. The owning
//! note and its metadata then become visible in one Plan B commit.
use super::{AssetStore, LeaseGuard, references};
use crate::{
    file_library::{Attachment, operations::Operation},
    schema::StoreError,
    writer_queue::{DurableReceipt, WriterStore},
};
use std::{path::PathBuf, sync::Arc};
use writer_core::{SheetSnapshot, model::AssetMetadata};

#[derive(Clone)]
pub struct PendingAsset {
    _lease: Arc<LeaseGuard>,
    root: PathBuf,
    hash: String,
    len: u64,
    bytes: Arc<Vec<u8>>,
    pub(super) metadata: AssetMetadata,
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

    pub(crate) fn to_attachment(&self) -> Result<Attachment, StoreError> {
        if self.bytes.len() as u64 != self.len {
            return Err(StoreError::IntegrityFailed(
                "staged attachment length mismatch".into(),
            ));
        }
        Ok(Attachment {
            name: self.metadata.name.clone(),
            mime: self.metadata.mime.clone(),
            bytes: (*self.bytes).clone(),
            attached: false,
        })
    }
}

impl WriterStore {
    /// Restoring a draft must bind all referenced bytes in the first
    /// Plan B commit, including inline objects and nested notes.
    pub fn create_sheet_with_assets(
        &self,
        sheet: SheetSnapshot,
        assets: Vec<PendingAsset>,
        created: i64,
    ) -> Result<DurableReceipt, StoreError> {
        self.create_recovery_sheet(sheet, assets, vec![], created)
    }

    pub fn create_recovery_sheet(
        &self,
        sheet: SheetSnapshot,
        assets: Vec<PendingAsset>,
        unbound: Vec<String>,
        created: i64,
    ) -> Result<DurableReceipt, StoreError> {
        let mut missing = references::collect(&sheet.text_string(), &sheet.objects);
        for asset in &assets {
            asset.check_vault(self.assets())?;
            missing.remove(asset.hash());
        }
        if missing.len() != unbound.len() || !unbound.iter().all(|h| missing.remove(h).is_some()) {
            return Err(StoreError::IntegrityFailed(
                "draft attachment missing".into(),
            ));
        }
        let attachments = assets
            .iter()
            .map(PendingAsset::to_attachment)
            .collect::<Result<Vec<_>, _>>()?;
        let id = sheet.id.clone();
        self.commit_operation(
            Operation::Create {
                id: sheet.id.0.clone(),
                group: sheet.group_id.0.clone(),
                source: sheet.text_string(),
                objects: sheet.objects.clone(),
            },
            created,
            attachments,
        )?;
        let saved = self.load_sheet(&id)?;
        Ok(DurableReceipt {
            sheet_id: saved.id,
            rev: saved.rev,
            bound_assets: saved.bound_assets,
        })
    }

    /// Stage an uncommitted editor attachment in memory + asset store with a GC lease.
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
            bytes: Arc::new(bytes.to_vec()),
            metadata: AssetMetadata {
                mime: mime.to_owned(),
                name: name.to_owned(),
            },
        })
    }
}
