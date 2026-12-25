//! Read-only inventory of registered assets and GC cleanup preview/apply on Plan B.
use super::*;
use crate::file_library::fast::FastView;
use crate::writer_queue::WriterStore;
use std::{
    collections::BTreeMap,
    os::unix::fs::MetadataExt,
    time::SystemTime,
};
use writer_core::{SheetId, model::AssetMetadata};

#[path = "dotlottie_cleanup.rs"]
mod dotlottie_cleanup;

impl AssetStore {
    /// Separate explicit staged imports and managed files from literal URLs.
    pub fn recovery_assets(
        &self,
        draft: &writer_core::SheetSnapshot,
        _base: Option<(writer_core::Revision, [u8; 32])>,
        pending: &[PendingAsset],
    ) -> Result<(BTreeMap<String, AssetMetadata>, Vec<String>), StoreError> {
        let source = draft.text_string();
        let refs = references::collect(&source, &draft.objects);
        let mut files = BTreeMap::new();
        let mut literals = Vec::new();
        if refs.is_empty() {
            return Ok((files, literals));
        }
        let objects = references::collect("", &draft.objects);
        let pending_map: BTreeMap<&str, &PendingAsset> =
            pending.iter().map(|p| (p.hash(), p)).collect();
        let vault_root = self.root.parent().filter(|p| p.join("FORMAT").is_file());
        let saved_bound = vault_root
            .and_then(|root| FastView::open(root).ok())
            .and_then(|view| {
                let row = view.note_row(&draft.id.0).ok()??;
                let doc = view.load_note_doc(&row).ok()?;
                FastView::snapshot_from_doc(&row, &doc).ok()
            })
            .map(|s| s.bound_assets)
            .unwrap_or_default();

        for (hash, _) in refs {
            if let Some(p) = pending_map.get(hash.as_str()) {
                p.check_vault(self)?;
                files.insert(hash, p.metadata.clone());
                continue;
            }
            if saved_bound.contains(&hash) || draft.bound_assets.contains(&hash) || objects.contains_key(&hash) {
                files.insert(
                    hash.clone(),
                    AssetMetadata {
                        name: hash,
                        mime: "application/octet-stream".into(),
                    },
                );
            } else {
                literals.push(hash);
            }
        }
        Ok((files, literals))
    }
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct AssetFile {
    pub path: PathBuf,
    pub bytes: u64,
    modified: SystemTime,
    inode: u64,
}

impl AssetFile {
    pub(super) fn remove(&self, root: &File) -> Result<(), StoreError> {
        use rustix::fs::{AtFlags, statat, unlinkat};
        let changed = || StoreError::IntegrityFailed("attachment changed during cleanup".into());
        let dir = self
            .path
            .parent()
            .and_then(Path::file_name)
            .and_then(|s| s.to_str())
            .ok_or_else(changed)?;
        let name = self.path.file_name().ok_or_else(changed)?;
        let bucket = named::open_bucket(root, dir)?;
        let stat =
            statat(&bucket, name, AtFlags::SYMLINK_NOFOLLOW).map_err(std::io::Error::from)?;
        if stat.st_ino != self.inode || stat.st_size as u64 != self.bytes {
            return Err(changed());
        }
        unlinkat(&bucket, name, AtFlags::empty()).map_err(std::io::Error::from)?;
        if named::named_bucket(dir) {
            let _ = unlinkat(root, dir, AtFlags::REMOVEDIR);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct AssetCleanup {
    root: PathBuf,
    pub files: Vec<AssetFile>,
    pub metadata: Vec<String>,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct AssetLocation {
    pub sheet: Option<SheetId>,
    pub title: String,
    pub history: bool,
    pub trash: bool,
}

#[derive(Debug, Clone)]
pub struct AssetRecord {
    pub hash: String,
    pub name: String,
    pub mime: String,
    pub bytes: u64,
    pub locations: Vec<AssetLocation>,
    /// None until the user requests a full byte check.
    pub verified: Option<bool>,
}

impl WriterStore {
    pub fn asset_inventory(&self, verify: bool) -> Result<Vec<AssetRecord>, StoreError> {
        self.flush()?;
        let _lease = self.assets().acquire_lease("attachment inventory");
        let snap = self.writer().snapshot()?;
        let state = snap.state();
        let mut records = BTreeMap::new();

        for row in state.media["assets"].as_array().into_iter().flatten() {
            let Some(hash) = row["sha256"].as_str() else {
                continue;
            };
            if !valid_hash(hash) {
                return Err(StoreError::IntegrityFailed("invalid asset key".into()));
            }
            records.insert(
                hash.to_owned(),
                AssetRecord {
                    hash: hash.to_owned(),
                    name: row["original_name"].as_str().unwrap_or(hash).to_owned(),
                    mime: row["mime"]
                        .as_str()
                        .unwrap_or("application/octet-stream")
                        .to_owned(),
                    bytes: row["byte_len"].as_u64().unwrap_or(0),
                    locations: Vec::new(),
                    verified: None,
                },
            );
        }

        for r in state.media["asset_refs"].as_array().into_iter().flatten() {
            let Some(hash) = r["sha256"].as_str() else {
                continue;
            };
            let Some(entry) = records.get_mut(hash) else {
                continue;
            };
            let owner_kind = r["owner_kind"].as_str().unwrap_or_default();
            let owner_id = r["owner_id"].as_str().unwrap_or_default().to_owned();
            let history = r["role"].as_str() == Some("history");
            let trash = state
                .notes
                .get(&owner_id)
                .is_some_and(|n| n["deleted"] != 0);
            let title = state
                .docs
                .get(&owner_id)
                .and_then(|d| d["source"].as_str())
                .and_then(|s| s.lines().find(|l| !l.trim().is_empty()))
                .map(str::to_owned)
                .unwrap_or_else(|| owner_id.clone());
            let location = AssetLocation {
                sheet: (owner_kind == "sheet").then_some(SheetId(owner_id)),
                title,
                history,
                trash,
            };
            if !entry.locations.contains(&location) {
                entry.locations.push(location);
            }
        }

        let mut rows: Vec<_> = records.into_values().collect();
        if verify {
            for record in &mut rows {
                record.verified = Some(snap.asset(&record.hash).is_ok_and(|b| b.len() as u64 == record.bytes));
            }
        }
        rows.sort_by_key(|r| std::cmp::Reverse(r.bytes));
        Ok(rows)
    }

    pub fn preview_asset_cleanup(&self) -> Result<AssetCleanup, StoreError> {
        self.flush()?;
        if self.is_read_only() {
            return Err(StoreError::ReadOnly);
        }
        let preview = self.writer().preview()?;
        let mut files = Vec::with_capacity(preview.candidates.len() + preview.attachments.len());
        for rel in preview.candidates.keys().chain(preview.attachments.keys()) {
            let abs = self.vault_root().join(rel);
            if let Ok(meta) = abs.symlink_metadata() {
                files.push(AssetFile {
                    path: abs,
                    bytes: meta.len(),
                    modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                    inode: meta.ino(),
                });
            }
        }
        Ok(AssetCleanup {
            root: self.vault_root().to_path_buf(),
            files,
            metadata: Vec::new(),
        })
    }

    pub fn apply_asset_cleanup(&self, _plan: &AssetCleanup) -> Result<usize, StoreError> {
        self.flush()?;
        if self.is_read_only() {
            return Err(StoreError::ReadOnly);
        }
        let preview = self.writer().preview()?;
        let count = preview.candidates.len() + preview.attachments.len();
        if count > 0 {
            self.writer().collect(&preview, true)?;
        }
        Ok(count)
    }
}
