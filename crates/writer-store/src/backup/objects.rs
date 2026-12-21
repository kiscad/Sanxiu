//! Routine snapshots share only verified backup-owned blobs. Protected
//! snapshots remain self-contained, even for older clients or manual copies.
use super::*;

pub(super) const OBJECTS: &str = "objects-v1";
const MARKER: &str = ".sanxiu-backup-objects";

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum BackupAssets {
    #[default]
    Embedded,
    SharedV1,
}

impl BackupManifest {
    pub(super) fn assets_root(&self, dir: &Path) -> Result<PathBuf, StoreError> {
        Ok(match self.layout {
            BackupAssets::Embedded => dir.join("assets"),
            BackupAssets::SharedV1 => {
                object_root(dir.parent().unwrap_or_else(|| Path::new(".")), false)?
            }
        })
    }
}

pub(super) fn object_root(root: &Path, create: bool) -> Result<PathBuf, StoreError> {
    let objects = root.join(OBJECTS);
    if create && !objects.try_exists()? {
        let tmp = tempfile::Builder::new()
            .prefix(".objects-")
            .tempdir_in(root)?;
        File::create_new(tmp.path().join(MARKER))?.sync_all()?;
        sync_dir(tmp.path())?;
        fs::rename(tmp.path(), &objects)?;
        let _ = tmp.keep();
        sync_dir(root)?;
    }
    if !objects.symlink_metadata()?.is_dir() || !objects.join(MARKER).symlink_metadata()?.is_file()
    {
        return Err(StoreError::IntegrityFailed(
            "invalid backup object directory".into(),
        ));
    }
    Ok(objects)
}

impl BackupManager {
    /// SQLite serializes writers, but a standalone rotation may run from
    /// another manager. Serialize publication and GC across both processes.
    pub(super) fn lock_catalog(&self) -> Result<File, StoreError> {
        if !self.backup_root.symlink_metadata()?.is_dir() {
            return Err(StoreError::IntegrityFailed("unsafe backup root".into()));
        }
        let dir = File::open(&self.backup_root)?;
        dir.lock()?;
        Ok(dir)
    }

    pub(super) fn snapshot_blobs(
        &self,
        assets: &AssetStore,
        dir: &Path,
        hashes: &[String],
        source: BackupSource,
    ) -> Result<BackupAssets, StoreError> {
        let shared = !source.protected() && !hashes.is_empty();
        let dst = if shared {
            AssetStore::new(object_root(&self.backup_root, true)?)?
        } else {
            AssetStore::new(dir.join("assets"))?
        };
        for sha in hashes {
            let path = assets.existing_blob(sha)?.ok_or_else(|| {
                StoreError::IntegrityFailed(format!("missing or unsafe source asset {sha}"))
            })?;
            if shared && dst.verify_blob(sha)? {
                // Do not conceal local corruption behind a healthy cached object.
                if !assets.verify_blob(sha)? {
                    return Err(StoreError::IntegrityFailed(format!(
                        "damaged source asset {sha}"
                    )));
                }
                continue;
            }
            let staged = dst.stage(sha)?;
            copy_blob(&path, staged.path(), sha)?;
            dst.publish(staged, sha)?;
        }
        sync_dir(dst.root())?;
        Ok(if shared {
            BackupAssets::SharedV1
        } else {
            BackupAssets::Embedded
        })
    }
}
