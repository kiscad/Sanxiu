//! Keep an offline repository independently verifiable, even when a missing
//! leaf would otherwise leave a perfectly valid, shorter commit graph.
use super::*;
use crate::drive::transport::object_digest;
use std::{
    ffi::OsString,
    io,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
};
use writer_store::space;

pub(in crate::sync::protocol) const SEAL: &str = "SANXIU-ARCHIVE-v1.sha256";
const MISMATCH: &str = "Archive inventory mismatch · 归档记录不符，请检查是否漏复制了版本或数据块";
const UNEXPECTED: &str = "Unexpected repository entry · 仓库文件名或类型异常，请检查目录";

#[derive(PartialEq, Eq)]
pub(in crate::sync::protocol) struct Inventory {
    pub(in crate::sync::protocol) files: BTreeMap<String, u64>,
    snapshots: usize,
    channels: usize,
    heads: usize,
}

impl Inventory {
    fn read(dir: &Path) -> Result<Self> {
        if !dir.symlink_metadata().map_err(err)?.is_dir() {
            return Err(UNEXPECTED.into());
        }
        let mut files = BTreeMap::new();
        let mut groups = BTreeMap::<String, Vec<String>>::new();
        for entry in fs::read_dir(dir).map_err(err)? {
            let entry = entry.map_err(err)?;
            let name = entry.file_name();
            let ext = Path::new(&name).extension().and_then(|e| e.to_str());
            if !matches!(ext, Some("bundle" | "object" | "origin")) {
                continue;
            }
            let name = name.into_string().map_err(|_| UNEXPECTED)?;
            let meta = entry.path().symlink_metadata().map_err(err)?;
            if !meta.is_file() || !(1..=MAX_BUNDLE_BYTES).contains(&meta.len()) {
                return Err(UNEXPECTED.into());
            }
            if name.ends_with(".bundle") {
                let (_, namespace) = bundle_namespace(&name).ok_or(UNEXPECTED)?;
                groups
                    .entry(namespace.to_owned())
                    .or_default()
                    .push(name.clone());
            } else if name.ends_with(".origin") {
                if origin::parse(&name).is_none() || meta.len() != name.len() as u64 {
                    return Err(UNEXPECTED.into());
                }
            } else {
                object_digest(&name, meta.len())?;
            }
            files.insert(name, meta.len());
        }
        if groups.is_empty() {
            return Err("No snapshots found · 目录中没有已发布的版本".into());
        }
        let snapshots = groups.values().map(Vec::len).sum();
        let channels = groups.len();
        let mut heads = 0;
        for (namespace, names) in groups {
            heads += History::from_names(names, &namespace)?.heads.len();
        }
        Ok(Self {
            files,
            snapshots,
            channels,
            heads,
        })
    }

    fn bytes(&self) -> u64 {
        self.files.values().copied().fold(0, u64::saturating_add)
    }

    // Wire names already bind payload SHA-256 hashes. Hashing the ordered,
    // unambiguous names and sizes seals the *set*, including every head and
    // even valid objects left by an interrupted publisher.
    pub(in crate::sync::protocol) fn seal(&self) -> String {
        let mut digest = Sha256::new();
        for (name, size) in &self.files {
            digest.update(format!("{size} {name}\n"));
        }
        format!("{:x}\n", digest.finalize())
    }

    fn check_seal(&self, dir: &Path) -> Result<()> {
        let mut buf = Vec::new();
        regular(&dir.join(SEAL), 65)
            .map_err(|_| MISMATCH)?
            .take(66)
            .read_to_end(&mut buf)
            .map_err(err)?;
        if buf != self.seal().as_bytes() {
            return Err(MISMATCH.into());
        }
        Ok(())
    }

    fn verify_payloads(&self, dir: &Path) -> Result<()> {
        for (name, size) in &self.files {
            let path = dir.join(name);
            if name.ends_with(".origin") {
                let mut data = Vec::new();
                regular(&path, *size)?
                    .take(size + 1)
                    .read_to_end(&mut data)
                    .map_err(err)?;
                if data != name.as_bytes() {
                    return Err(MISMATCH.into());
                }
            } else if name.ends_with(".object") {
                let mut digest = Sha256::new();
                let len = io::copy(&mut regular(&path, *size)?.take(size + 1), &mut digest)
                    .map_err(err)?;
                if len != *size || format!("{:x}", digest.finalize()) != object_digest(name, *size)?
                {
                    return Err("Corrupt repository object · 仓库数据块校验失败".into());
                }
            } else {
                let temp = tempfile::tempdir().map_err(err)?;
                materialize(&path, &temp.path().join("snapshot"))?;
            }
        }
        Ok(())
    }

    fn report(&self, dir: &Path) -> String {
        let listing: u64 = self.files.keys().map(|name| name.len() as u64 + 3).sum();
        let limit = crate::vps::MAX_LIST;
        let warning = if listing >= limit * 9 / 10 {
            " · SSH listing near or over limit · 目录列表接近或已超过上限，请归档后换新目录"
        } else {
            ""
        };
        let free = space::available_bytes(dir)
            .map(|bytes| format!("{bytes} B"))
            .unwrap_or_else(|_| "unknown / 未知".into());
        format!(
            "{} channels · {} snapshots · {} heads · {} objects · {} B\nSSH listing · {listing}/{limit} B{warning}\nLocal free · {free} · Remote free · unknown / 远端余量未知",
            self.channels,
            self.snapshots,
            self.heads,
            self.files
                .keys()
                .filter(|name| name.ends_with(".object"))
                .count(),
            self.bytes()
        )
    }
}

// The destination is published only once every staged byte has passed the
// same validation as an offline restore. Neither operation opens a vault.
fn copy(source: &Path, target: &Path, archive: bool) -> Result<Inventory> {
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent = parent.canonicalize().map_err(err)?;
    if target.symlink_metadata().is_ok()
        || parent.starts_with(source.canonicalize().map_err(err)?)
        || parent
            .ancestors()
            .any(|p| p.join("library.sqlite").symlink_metadata().is_ok())
    {
        return Err("Choose a new directory outside the vault and repository · 请在文库和原仓库以外选择不存在的新目录".into());
    }
    let inventory = Inventory::read(source)?;
    let sealed = !archive || source.join(SEAL).symlink_metadata().is_ok();
    if sealed {
        inventory.check_seal(source)?;
    }
    space::require_output(&parent, inventory.bytes()).map_err(err)?;
    let stage = tempfile::tempdir_in(&parent).map_err(err)?;
    fs::set_permissions(stage.path(), fs::Permissions::from_mode(0o700)).map_err(err)?;
    for (name, size) in &inventory.files {
        let mut input = regular(&source.join(name), *size)?.take(size + 1);
        let mut out = File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(stage.path().join(name))
            .map_err(err)?;
        if io::copy(&mut input, &mut out).map_err(err)? != *size {
            return Err(CHANGED.into());
        }
        out.sync_all().map_err(err)?;
    }
    inventory.verify_payloads(stage.path())?;
    if Inventory::read(source)? != inventory {
        return Err(CHANGED.into());
    }
    if sealed {
        inventory.check_seal(source)?;
    }
    if archive {
        let mut manifest = File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(stage.path().join(SEAL))
            .map_err(err)?;
        manifest
            .write_all(inventory.seal().as_bytes())
            .map_err(err)?;
        manifest.sync_all().map_err(err)?;
    }
    space::publish_directory(stage, target).map_err(err)?;
    Ok(inventory)
}

pub(in crate::sync) fn command(command: &str, args: &[OsString]) -> Result<()> {
    let path = Path::new(args.first().ok_or("Missing archive path")?);
    let inventory = match (command, args) {
        ("repository-usage", [_]) => Inventory::read(path)?,
        ("archive-repository" | "migrate-repository", [_, target]) => {
            copy(path, Path::new(target), command == "archive-repository")?
        }
        ("verify-archive", [_]) | ("compare-repository", [_, _]) => {
            let inventory = Inventory::read(path)?;
            inventory.check_seal(path)?;
            let dir = args.get(1).map(Path::new).unwrap_or(path);
            if Inventory::read(dir)? != inventory {
                return Err(MISMATCH.into());
            }
            inventory.verify_payloads(dir)?;
            if Inventory::read(dir)? != inventory {
                return Err(CHANGED.into());
            }
            inventory
        }
        _ => return Err("Invalid repository arguments".into()),
    };
    println!(
        "{}",
        inventory.report(args.get(1).map(Path::new).unwrap_or(path))
    );
    Ok(())
}

pub(super) fn verify_all(dir: &Path) -> Result<()> {
    verified(dir, false).map(|_| ())
}

pub(in crate::sync::protocol) fn verified(dir: &Path, require_seal: bool) -> Result<Inventory> {
    let inventory = Inventory::read(dir)?;
    if require_seal || dir.join(SEAL).symlink_metadata().is_ok() {
        inventory.check_seal(dir)?;
    }
    inventory.verify_payloads(dir)?;
    if Inventory::read(dir)? != inventory {
        return Err(CHANGED.into());
    }
    if require_seal {
        inventory.check_seal(dir)?;
    }
    Ok(inventory)
}
