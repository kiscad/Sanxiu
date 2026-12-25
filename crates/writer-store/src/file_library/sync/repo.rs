//! B05.02: Incremental content-addressed local file repository and offline packaging.
//! Refuses mixing with legacy SQLite/v1/v2 sync repositories, deduplicates
//! objects by SHA-256, verifies every object before publishing or applying,
//! and supports standalone offline bundle export & direct restoration to a new library.
use super::{REMOTE_FORMAT_VERSION, RemoteVersion, StagedVersion};
use crate::{
    file_library::{
        Result, Source,
        format::{Output, canonical, digest},
        invalid, output_parent,
    },
    profile::create_private_dir,
    space::publish_directory,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoHeader {
    pub kind: String,
    pub format: u32,
    pub min_reader: u32,
    pub min_writer: u32,
    pub required: Vec<String>,
    pub repo_id: String,
    pub library_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferStats {
    pub objects_uploaded: usize,
    pub object_bytes_uploaded: u64,
    pub manifest_bytes_uploaded: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PublishOutcome {
    Published {
        version_id: String,
        stats: TransferStats,
    },
    AlreadyPublished {
        version_id: String,
    },
    Diverged {
        current_head: String,
    },
}

#[derive(Clone, Debug)]
pub struct LocalRepo {
    root: PathBuf,
    header: RepoHeader,
}

fn reject_legacy_repo_or_vault(dir: &Path) -> Result<()> {
    if !dir.try_exists()? {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let name = entry?.file_name().to_string_lossy().to_ascii_lowercase();
        if matches!(
            name.as_str(),
            "library.sqlite" | "format" | "current" | "previous" | "backup.json"
        ) || matches!(
            name.split_once('-'),
            Some(("01" | "02" | "04" | "05" | "06", rest))
                if rest.split_once('-').is_some_and(|(ns, _)| ns.len() == 16 && ns.bytes().all(|c| c.is_ascii_hexdigit()))
        ) {
            return Err(invalid("refusing to mix B file repository with legacy vault or sync repository"));
        }
    }
    Ok(())
}

impl LocalRepo {
    /// Create a brand-new independent B file repository at `path`.
    pub fn create(path: &Path, library_id: &str) -> Result<Self> {
        if uuid::Uuid::parse_str(library_id).map_or(true, |u| u.is_nil()) {
            return Err(invalid("invalid library_id for repository"));
        }
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .canonicalize()?;
        output_parent(&parent, path, Source::Vault)?;
        if path.try_exists()? {
            return Err(invalid("repository destination already exists"));
        }
        let stage = tempfile::Builder::new()
            .prefix(".sanxiu-repo-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(&parent)?;
        create_private_dir(&stage.path().join("objects"))?;
        create_private_dir(&stage.path().join("versions"))?;
        create_private_dir(&stage.path().join("heads"))?;
        let header = RepoHeader {
            kind: "sanxiu-file-repo".into(),
            format: REMOTE_FORMAT_VERSION,
            min_reader: 1,
            min_writer: 1,
            required: vec![],
            repo_id: Uuid::new_v4().to_string(),
            library_id: library_id.to_owned(),
        };
        let mut v = serde_json::to_value(&header)?;
        let bytes = canonical(&mut v)?;
        let mut f = File::options()
            .create_new(true)
            .write(true)
            .open(stage.path().join("REPO_FORMAT"))?;
        f.write_all(&bytes)?;
        f.sync_all()?;
        publish_directory(stage, path)?;
        Self::open(path)
    }

    pub fn open(path: &Path) -> Result<Self> {
        let root = path.canonicalize()?;
        reject_legacy_repo_or_vault(&root)?;
        let bytes = fs::read(root.join("REPO_FORMAT"))?;
        let header: RepoHeader = serde_json::from_slice(&bytes)?;
        if header.kind != "sanxiu-file-repo"
            || header.format != REMOTE_FORMAT_VERSION
            || header.min_reader != 1
            || header.min_writer != 1
            || !header.required.is_empty()
        {
            return Err(invalid("unsupported B file repository format"));
        }
        Ok(Self { root, header })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn header(&self) -> &RepoHeader {
        &self.header
    }
    pub fn repo_id(&self) -> &str {
        &self.header.repo_id
    }
    pub fn library_id(&self) -> &str {
        &self.header.library_id
    }

    fn lock_repo(&self) -> Result<File> {
        let file = File::open(&self.root)?;
        file.lock()?;
        Ok(file)
    }

    pub fn object_path(&self, sha: &str) -> Result<PathBuf> {
        if !crate::assets::valid_hash(sha) || sha.to_ascii_lowercase() != sha {
            return Err(invalid("invalid object sha256"));
        }
        Ok(self.root.join("objects").join(&sha[..2]).join(sha))
    }

    pub fn has_object(&self, sha: &str) -> Result<bool> {
        Ok(self.object_path(sha)?.is_file())
    }

    /// Return only the object hashes not yet present in the repository.
    pub fn missing_objects(&self, hashes: &[String]) -> Result<Vec<String>> {
        let mut missing = Vec::new();
        for h in hashes {
            if !self.has_object(h)? {
                missing.push(h.clone());
            }
        }
        Ok(missing)
    }

    pub fn put_object(&self, data: &[u8]) -> Result<(String, bool)> {
        let sha = digest(data);
        let target = self.object_path(&sha)?;
        if target.try_exists()? {
            let existing = fs::read(&target)?;
            if digest(&existing) != sha {
                return Err(invalid("corrupt existing repository object"));
            }
            return Ok((sha, false));
        }
        let parent = target.parent().unwrap();
        create_private_dir(parent)?;
        let mut tmp = tempfile::Builder::new().prefix(".obj-").tempfile_in(parent)?;
        tmp.write_all(data)?;
        tmp.as_file().sync_all()?;
        match tmp.persist_noclobber(&target) {
            Ok(_) => {
                File::open(parent)?.sync_all()?;
                Ok((sha, true))
            }
            Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => Ok((sha, false)),
            Err(e) => Err(e.error.into()),
        }
    }

    pub fn get_object(&self, sha: &str, expected_len: Option<u64>) -> Result<Vec<u8>> {
        let path = self.object_path(sha)?;
        let meta = path.symlink_metadata()?;
        if !meta.is_file() {
            return Err(invalid("unsafe repository object entry"));
        }
        let data = fs::read(&path)?;
        if expected_len.is_some_and(|len| data.len() as u64 != len) || digest(&data) != sha {
            return Err(invalid("corrupt or mismatched repository object"));
        }
        Ok(data)
    }

    pub fn head(&self) -> Result<Option<String>> {
        let p = self.root.join("HEAD");
        if !p.try_exists()? {
            return Ok(None);
        }
        let v: Value = serde_json::from_slice(&fs::read(p)?)?;
        Ok(v["version_id"].as_str().map(str::to_owned))
    }

    pub fn enumerate_versions(&self) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for entry in fs::read_dir(self.root.join("versions"))? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(id) = name.strip_suffix(".json") {
                out.push(id.to_owned());
            }
        }
        out.sort();
        Ok(out)
    }

    pub fn read_version(&self, version_id: &str) -> Result<RemoteVersion> {
        if !crate::assets::valid_hash(version_id) || version_id.to_ascii_lowercase() != version_id {
            return Err(invalid("invalid version_id"));
        }
        let bytes = fs::read(self.root.join("versions").join(format!("{version_id}.json")))?;
        let version: RemoteVersion = serde_json::from_slice(&bytes)?;
        version.validate()?;
        if version.version_id != version_id || version.library_id != self.header.library_id {
            return Err(invalid("version identity mismatch in repository"));
        }
        Ok(version)
    }

    /// Verify a version manifest AND every single referenced note & asset object.
    pub fn verify_version(&self, version_id: &str) -> Result<RemoteVersion> {
        let version = self.read_version(version_id)?;
        for note in version.notes.values() {
            let _ = self.get_object(&note.blob_sha256, Some(note.byte_len))?;
        }
        for asset in version.assets.values() {
            let _ = self.get_object(&asset.sha256, Some(asset.byte_len))?;
        }
        Ok(version)
    }

    /// Upload only missing objects and publish `staged.version` with atomic CAS
    /// against `expected_head`. Never overwrites a concurrent publisher's head.
    pub fn publish_staged(
        &self,
        staged: &StagedVersion,
        expected_head: Option<&str>,
    ) -> Result<PublishOutcome> {
        staged.version.validate()?;
        if staged.version.library_id != self.header.library_id {
            return Err(invalid("library_id mismatch with repository"));
        }
        let _lock = self.lock_repo()?;

        // Check if already published (idempotent retry after lost ack!).
        let ver_path = self
            .root
            .join("versions")
            .join(format!("{}.json", staged.version.version_id));
        if ver_path.try_exists()? {
            let existing = self.verify_version(&staged.version.version_id)?;
            if existing == staged.version {
                return Ok(PublishOutcome::AlreadyPublished {
                    version_id: staged.version.version_id.clone(),
                });
            }
            return Err(invalid("conflicting existing version with same ID"));
        }

        // Compare-and-swap head check BEFORE committing manifest.
        let current_head = self.head()?;
        if current_head.as_deref() != expected_head {
            if let Some(cur) = current_head {
                return Ok(PublishOutcome::Diverged { current_head: cur });
            }
            return Err(invalid("repository HEAD missing for expected base version"));
        }

        // Upload only missing blobs.
        let mut objects_uploaded = 0usize;
        let mut object_bytes_uploaded = 0u64;
        for (sha, data) in &staged.blobs {
            let (actual, wrote) = self.put_object(data)?;
            if &actual != sha {
                return Err(invalid("staged blob digest mismatch"));
            }
            if wrote {
                objects_uploaded += 1;
                object_bytes_uploaded += data.len() as u64;
            }
        }

        // Write version manifest atomically.
        let mut val = serde_json::to_value(&staged.version)?;
        let manifest_bytes = canonical(&mut val)?;
        let mut tmp = tempfile::Builder::new()
            .prefix(".ver-")
            .tempfile_in(self.root.join("versions"))?;
        tmp.write_all(&manifest_bytes)?;
        tmp.as_file().sync_all()?;
        tmp.persist_noclobber(&ver_path).map_err(|e| e.error)?;
        File::open(self.root.join("versions"))?.sync_all()?;

        // Verify full version before moving HEAD.
        self.verify_version(&staged.version.version_id)?;

        // Update HEAD atomically.
        let mut head_val = json!({
            "format": REMOTE_FORMAT_VERSION,
            "version_id": staged.version.version_id,
            "updated_at": staged.version.created_at,
        });
        let head_bytes = canonical(&mut head_val)?;
        let mut htmp = tempfile::Builder::new()
            .prefix(".head-")
            .tempfile_in(&self.root)?;
        htmp.write_all(&head_bytes)?;
        htmp.as_file().sync_all()?;
        htmp.persist(self.root.join("HEAD")).map_err(|e| e.error)?;
        File::open(&self.root)?.sync_all()?;

        Ok(PublishOutcome::Published {
            version_id: staged.version.version_id.clone(),
            stats: TransferStats {
                objects_uploaded,
                object_bytes_uploaded,
                manifest_bytes_uploaded: manifest_bytes.len() as u64,
            },
        })
    }

    /// Export a self-contained offline bundle for `version_id` that can be
    /// verified and restored to a brand-new B library without the repo or any
    /// ancestor versions.
    pub fn export_offline_bundle(&self, version_id: &str, destination: &Path) -> Result<()> {
        let version = self.verify_version(version_id)?;
        let parent = destination
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .canonicalize()?;
        output_parent(&parent, &self.root, Source::Vault)?;
        if destination.try_exists()? {
            return Err(invalid("offline bundle destination already exists"));
        }
        let stage = tempfile::Builder::new()
            .prefix(".sanxiu-bundle-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(&parent)?;
        let objs_dir = stage.path().join("objects");
        create_private_dir(&objs_dir)?;

        let mut needed = BTreeSet::new();
        for n in version.notes.values() {
            needed.insert((n.blob_sha256.clone(), n.byte_len));
        }
        for a in version.assets.values() {
            needed.insert((a.sha256.clone(), a.byte_len));
        }
        let mut sums = BTreeMap::new();
        for (sha, len) in needed {
            let data = self.get_object(&sha, Some(len))?;
            let rel = format!("objects/{}/{sha}", &sha[..2]);
            let dst = stage.path().join(&rel);
            create_private_dir(dst.parent().unwrap())?;
            let mut f = File::options().create_new(true).write(true).open(&dst)?;
            f.write_all(&data)?;
            f.sync_all()?;
            sums.insert(rel, sha);
        }
        let mut v = serde_json::to_value(&version)?;
        let ver_bytes = canonical(&mut v)?;
        sums.insert("VERSION.json".into(), digest(&ver_bytes));
        let mut vf = File::options()
            .create_new(true)
            .write(true)
            .open(stage.path().join("VERSION.json"))?;
        vf.write_all(&ver_bytes)?;
        vf.sync_all()?;

        let mut sum_text = String::new();
        for (rel, sha) in &sums {
            sum_text.push_str(&format!("{sha}  {rel}\n"));
        }
        let mut sf = File::options()
            .create_new(true)
            .write(true)
            .open(stage.path().join("SHA256SUMS"))?;
        sf.write_all(sum_text.as_bytes())?;
        sf.sync_all()?;
        publish_directory(stage, destination)?;
        Ok(())
    }

    /// Restore a version directly from this repository into a brand-new B library directory.
    pub fn restore_version_to_library(&self, version_id: &str, destination: &Path) -> Result<()> {
        let version = self.verify_version(version_id)?;
        materialize_remote_version(&version, |sha, len| self.get_object(sha, Some(len)), destination)
    }
}

/// Verify and restore a standalone offline bundle into a brand-new B library
/// directory (works with the repository and all other devices completely removed!).
pub fn restore_offline_bundle(bundle_dir: &Path, destination: &Path) -> Result<RemoteVersion> {
    let dir = bundle_dir.canonicalize()?;
    let sums_text = fs::read_to_string(dir.join("SHA256SUMS"))?;
    let mut expected = BTreeMap::new();
    for line in sums_text.lines() {
        let Some((sha, rel)) = line.split_once("  ") else {
            return Err(invalid("malformed bundle SHA256SUMS"));
        };
        expected.insert(rel.to_owned(), sha.to_owned());
    }
    for (rel, sha) in &expected {
        let data = fs::read(dir.join(rel))?;
        if digest(&data) != *sha {
            return Err(invalid("corrupt file in offline sync bundle"));
        }
    }
    let version: RemoteVersion = serde_json::from_slice(&fs::read(dir.join("VERSION.json"))?)?;
    version.validate()?;
    materialize_remote_version(
        &version,
        |sha, len| {
            let p = dir.join("objects").join(&sha[..2]).join(sha);
            let data = fs::read(&p)?;
            if data.len() as u64 != len || digest(&data) != sha {
                return Err(invalid("missing or corrupt object in offline sync bundle"));
            }
            Ok(data)
        },
        destination,
    )?;
    Ok(version)
}

pub(crate) fn materialize_remote_version(
    version: &RemoteVersion,
    get_blob: impl Fn(&str, u64) -> Result<Vec<u8>>,
    destination: &Path,
) -> Result<()> {
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()?;
    output_parent(&parent, destination, Source::Vault)?;
    if destination.try_exists()? {
        return Err(invalid("restore library destination already exists"));
    }
    let stage = tempfile::Builder::new()
        .prefix(".sanxiu-sync-restore-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(&parent)?;
    let mut out = Output::new(stage.path())?;
    out.section("directory", version.directory.clone())?;
    out.section("relations", version.relations.clone())?;
    out.section("media", version.media.clone())?;

    create_private_dir(&stage.path().join("assets"))?;
    let mut resource_files = Vec::new();
    for asset in version.assets.values() {
        let data = get_blob(&asset.sha256, asset.byte_len)?;
        let rel = format!("assets/{}/{}", &asset.sha256[..2], asset.sha256);
        let dst = stage.path().join(&rel);
        create_private_dir(dst.parent().unwrap())?;
        let mut f = File::options().create_new(true).write(true).open(&dst)?;
        f.write_all(&data)?;
        f.sync_all()?;
        resource_files.push(json!({
            "path": rel,
            "byte_len": asset.byte_len,
            "sha256": asset.sha256,
        }));
    }

    for note in version.notes.values() {
        let data = get_blob(&note.blob_sha256, note.byte_len)?;
        let mut doc: Value = serde_json::from_slice(&data)?;
        doc.as_object_mut()
            .ok_or_else(|| invalid("invalid note document in remote version"))?
            .remove("content_sha256");
        let row = json!({
            "id": note.id,
            "group_id": note.group_id,
            "head_rev": note.head_rev,
            "created_at": note.created_at,
            "updated_at": note.updated_at,
            "manual_order": note.manual_order,
            "order_key": note.order_key,
            "favorite": i64::from(note.favorite),
            "material": i64::from(note.material),
            "deleted": i64::from(note.deleted),
            "markup": doc["markup"].clone(),
        });
        out.document(row, doc, false)?;
    }

    let new_instance = Uuid::new_v4().to_string();
    let local = json!({
        "instance_id": new_instance,
        "workspace_state": [],
        "resources": {
            "instance_id": new_instance,
            "asset_count": version.assets.len(),
            "files": resource_files,
            "capture_image_count": 0,
            "capture_present": false,
            "capture_counts": null,
            "pending": [],
            "external_review": [],
            "name_conflicts": [],
        }
    });
    let report = json!({
        "format": 1,
        "origin": "remote-restore",
        "version_id": version.version_id,
        "counts": {"sheets": version.notes.len(), "versions": 0},
    });
    out.finish(local, report)?;
    // Align library_id across FORMAT, CURRENT, and root manifest with version.library_id.
    let mut fmt_val: Value = serde_json::from_slice(&fs::read(stage.path().join("FORMAT"))?)?;
    fmt_val["library_id"] = json!(version.library_id);
    fs::write(stage.path().join("FORMAT"), canonical(&mut fmt_val)?)?;
    let mut ptr: Value = serde_json::from_slice(&fs::read(stage.path().join("CURRENT"))?)?;
    let old_root_rel = ptr["root"]["path"]
        .as_str()
        .ok_or_else(|| invalid("missing root path in CURRENT"))?
        .to_owned();
    let mut root_val: Value = serde_json::from_slice(&fs::read(stage.path().join(&old_root_rel))?)?;
    root_val["library_id"] = json!(version.library_id);
    let new_root_bytes = canonical(&mut root_val)?;
    let new_root_sha = digest(&new_root_bytes);
    let new_root_rel = format!("manifests/{new_root_sha}.json");
    fs::write(stage.path().join(&new_root_rel), &new_root_bytes)?;
    if new_root_rel != old_root_rel {
        let _ = fs::remove_file(stage.path().join(&old_root_rel));
    }
    ptr["library_id"] = json!(version.library_id);
    ptr["root"] = json!({
        "path": new_root_rel,
        "byte_len": new_root_bytes.len(),
        "sha256": new_root_sha,
    });
    fs::write(stage.path().join("CURRENT"), canonical(&mut ptr)?)?;
    publish_directory(stage, destination)?;
    Ok(())
}
