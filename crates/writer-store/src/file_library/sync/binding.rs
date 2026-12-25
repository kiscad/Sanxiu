//! B05.03: Device-local sync identity & repository binding.
//! Stored in `local/sync-binding.json` (0600). Survives saves and index rebuilds,
//! never copied or inherited across copies, restores, path replacements, or
//! environment switches, and refuses nested vaults/repos/backups.
use super::repo::LocalRepo;
use crate::file_library::{Result, fast::FastView, format::canonical, invalid};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::Write,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InFlightPublish {
    pub version_id: String,
    pub expected_head: Option<String>,
    pub confirmed_sequence: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncBinding {
    pub format: u32,
    pub device_id: String,
    pub environment_id: String,
    pub library_id: String,
    pub instance_id: String,
    pub canonical_path: String,
    pub root_dev: u64,
    pub root_ino: u64,
    pub repo_id: String,
    pub repo_path: String,
    pub base_version: Option<String>,
    pub in_flight: Option<InFlightPublish>,
}

pub fn binding_path(library_root: &Path) -> PathBuf {
    library_root.join("local").join("sync-binding.json")
}

fn check_non_nested(a: &Path, b: &Path) -> Result<()> {
    let ca = a.canonicalize()?;
    let cb = b.canonicalize()?;
    if ca.starts_with(&cb) || cb.starts_with(&ca) {
        return Err(invalid("work library and sync repository must not be nested"));
    }
    Ok(())
}

/// Bind a B file library to a `LocalRepo` for the given `environment_id`.
pub fn bind(
    view: &FastView,
    repo: &LocalRepo,
    environment_id: &str,
    base_version: Option<String>,
) -> Result<SyncBinding> {
    check_non_nested(view.path(), repo.root())?;
    let meta = view.path().metadata()?;
    let binding = SyncBinding {
        format: 1,
        device_id: Uuid::new_v4().to_string(),
        environment_id: environment_id.to_owned(),
        library_id: view.library_id().to_owned(),
        instance_id: view.instance_id().to_owned(),
        canonical_path: view.path().to_string_lossy().into_owned(),
        root_dev: meta.dev(),
        root_ino: meta.ino(),
        repo_id: repo.repo_id().to_owned(),
        repo_path: repo.root().to_string_lossy().into_owned(),
        base_version,
        in_flight: None,
    };
    save_binding(view.path(), &binding)?;
    Ok(binding)
}

pub fn save_binding(library_root: &Path, binding: &SyncBinding) -> Result<()> {
    let path = binding_path(library_root);
    let parent = path.parent().unwrap();
    let mut val = serde_json::to_value(binding)?;
    let bytes = canonical(&mut val)?;
    let mut tmp = tempfile::Builder::new().prefix(".bind-").tempfile_in(parent)?;
    fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o600))?;
    tmp.write_all(&bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(&path).map_err(|e| e.error)?;
    File::open(parent)?.sync_all()?;
    Ok(())
}

/// Load and strictly verify the binding for `view` and `environment_id`.
/// Returns `Ok(None)` if unbound; returns `Err` if the library was copied,
/// restored, moved/replaced, or opened under a different environment.
pub fn load_verified_binding(
    view: &FastView,
    environment_id: &str,
) -> Result<Option<SyncBinding>> {
    let path = binding_path(view.path());
    if !path.try_exists()? {
        return Ok(None);
    }
    let binding: SyncBinding = serde_json::from_slice(&fs::read(&path)?)?;
    let meta = view.path().metadata()?;
    if binding.format != 1
        || binding.environment_id != environment_id
        || binding.library_id != view.library_id()
        || binding.instance_id != view.instance_id()
        || binding.canonical_path != view.path().to_string_lossy()
        || binding.root_dev != meta.dev()
        || binding.root_ino != meta.ino()
    {
        return Err(invalid(
            "sync binding invalidated by copy, restore, path change, or environment switch; reauthorize explicitly",
        ));
    }
    Ok(Some(binding))
}

/// Explicitly leave the repository binding without touching user notes.
pub fn leave(library_root: &Path) -> Result<()> {
    let path = binding_path(library_root);
    if path.try_exists()? {
        fs::remove_file(&path)?;
        File::open(path.parent().unwrap())?.sync_all()?;
    }
    Ok(())
}
