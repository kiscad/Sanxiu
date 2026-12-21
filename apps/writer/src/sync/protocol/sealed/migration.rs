//! Offline only. Treat the source as read-only. Stage every result in its
//! destination's parent and publish with RENAME_NOREPLACE after a complete
//! decrypt / verify pass, including disconnected tips and unused objects.
mod checkpoint;
use super::*;
use checkpoint::Checkpoint;
use offline::archive::{self, Inventory};
use std::{
    collections::BTreeSet,
    io,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
};
use tempfile::TempDir;
use writer_store::space;

pub(super) const SEAL: &str = "06-0000000000000000-01.bundle";
const ARCHIVE_ERROR: &str =
    "Missing or invalid encrypted archive seal · 加密归档清单缺失或不匹配，请从完整副本重新归档";
const NEW: &str = "Choose a new destination outside the repository and vault · 请在原仓库和文库之外选择不存在的新目录";
const SAME: &str = "Rotation requires a different recovery key · 轮换必须使用另一份恢复密钥";

type Files = BTreeMap<String, (u64, u64, i64, i64)>;

fn scan(dir: &Path) -> Result<Files> {
    if !dir.symlink_metadata().map_err(err)?.is_dir() {
        return Err(INVALID.into());
    }
    let mut files = BTreeMap::new();
    for entry in fs::read_dir(dir).map_err(err)? {
        let entry = entry.map_err(err)?;
        let name = entry.file_name().into_string().map_err(|_| INVALID)?;
        if name != archive::SEAL
            && !name.ends_with(".bundle")
            && !name.ends_with(".object")
            && !name.ends_with(".origin")
        {
            continue;
        }
        let m = entry.path().symlink_metadata().map_err(err)?;
        if !m.is_file() || !(1..=MAX_BUNDLE_BYTES).contains(&m.len()) {
            return Err(INVALID.into());
        }
        files.insert(name, (m.len(), m.ino(), m.mtime(), m.mtime_nsec()));
    }
    Ok(files)
}

fn bytes(files: &Files) -> u64 {
    files
        .values()
        .fold(0u64, |sum, value| sum.saturating_add(value.0))
}

fn open(path: &Path) -> Result<io::Take<File>> {
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(err)?;
    let meta = file.metadata().map_err(err)?;
    if !meta.is_file() || !(1..=MAX_BUNDLE_BYTES).contains(&meta.len()) {
        return Err(INVALID.into());
    }
    Ok(file.take(meta.len()))
}

fn output(dir: &Path, name: &str, write: impl FnOnce(&mut File) -> Result<()>) -> Result<()> {
    let mut file = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(dir.join(name))
        .map_err(err)?;
    write(&mut file)?;
    if !(1..=MAX_BUNDLE_BYTES).contains(&file.metadata().map_err(err)?.len()) {
        return Err(INVALID.into());
    }
    file.sync_all().map_err(err)
}

fn private_temp(parent: &Path, estimate: u64) -> Result<TempDir> {
    space::require_output(parent, estimate).map_err(err)?;
    tempfile::Builder::new()
        .prefix(".sanxiu-convert-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)
        .map_err(err)
}

fn stage(source: &Path, target: &Path, estimate: u64) -> Result<TempDir> {
    let parent = parent_dir(target).canonicalize().map_err(err)?;
    if target.symlink_metadata().is_ok()
        || parent.starts_with(source.canonicalize().map_err(err)?)
        || parent
            .ancestors()
            .any(|p| p.join("library.sqlite").symlink_metadata().is_ok())
    {
        return Err(NEW.into());
    }
    private_temp(&parent, estimate)
}

fn unchanged(dir: &Path, expected: &Files) -> Result<()> {
    if &scan(dir)? != expected {
        return Err(CHANGED.into());
    }
    Ok(())
}

fn decode(key: &Key, source: &Path, plain: &Path, archive_required: bool) -> Result<Inventory> {
    let files = scan(source)?;
    if archive_required && !files.contains_key(SEAL) {
        return Err(ARCHIVE_ERROR.into());
    }
    let cancel = AtomicBool::default();
    let mut markers = BTreeSet::new();
    let mut spaces = BTreeSet::new();
    let mut required = BTreeSet::new();
    for wire in files.keys().filter(|n| n.as_str() != SEAL) {
        let input = open(&source.join(wire))?;
        if wire.starts_with("04-") {
            let (_, ns) = bundle_namespace(wire).ok_or(INVALID)?;
            if wire != &key.marker(ns) || !markers.insert(ns.to_owned()) {
                return Err(INVALID.into());
            }
            key.check_marker(wire, input, &cancel)?;
        } else {
            let name = key.logical_name(wire)?;
            let ns = names::validate(&name)?;
            spaces.insert(ns.to_owned());
            if !name.ends_with(".object") {
                required.insert(ns.to_owned());
            }
            output(plain, &name, |file| {
                key.decrypt(&name, input, file, MAX_BUNDLE_BYTES, &cancel)
            })?;
        }
    }
    // Previously issued archives can also contain authenticated markers
    // for object-only namespaces. Accept them without requiring them.
    if !required.is_subset(&markers) || !markers.is_subset(&spaces) || markers.is_empty() {
        return Err(MISSING.into());
    }
    let inventory = archive::verified(plain, false)?;
    if files.contains_key(SEAL) {
        let mut data = Vec::new();
        open(&source.join(SEAL))?
            .take(82)
            .read_to_end(&mut data)
            .map_err(err)?;
        let digest = key
            .siv()
            .decrypt([SEAL], &data)
            .map_err(|_| ARCHIVE_ERROR)?;
        if digest != inventory.seal().as_bytes() {
            return Err(ARCHIVE_ERROR.into());
        }
    }
    unchanged(source, &files)?;
    Ok(inventory)
}

fn verify(key: &Key, dir: &Path, archive_required: bool) -> Result<Inventory> {
    let plain = private_temp(&std::env::temp_dir(), bytes(&scan(dir)?))?;
    decode(key, dir, plain.path(), archive_required)
}

fn encode(
    key: &Key,
    plain: &Path,
    dir: &Path,
    inventory: &Inventory,
    cancel: &AtomicBool,
    checkpoint: &mut Checkpoint,
) -> Result<()> {
    let mut spaces = BTreeSet::new();
    for name in inventory.files.keys() {
        // Never disclose the five-minute timestamp embedded in the
        // preference object's namespace by making it a public marker.
        if !name.ends_with(".object") {
            spaces.insert(names::validate(name)?.to_owned());
        }
        checkpoint.put(key, name, &plain.join(name), dir, cancel)?;
    }
    for ns in spaces {
        let marker = key.marker(&ns);
        output(dir, &marker, |file| {
            key.encrypt(&marker, marker.as_bytes(), file, cancel)
        })?;
    }
    if &verify(key, dir, false)? != inventory {
        return Err(CHANGED.into());
    }
    Ok(())
}

fn convert(
    command: &str,
    key: &Key,
    new_key: Option<&Key>,
    source: &Path,
    target: &Path,
    cancel: &AtomicBool,
) -> Result<Inventory> {
    let before = scan(source)?;
    let mut checkpoint = None;
    let estimate = if matches!(command, "encrypt-repository" | "rotate-repository-key") {
        // Checkpoints use hard links. Reserve space per missing file.
        0
    } else {
        bytes(&before)
    };
    let dest = stage(source, target, estimate)?;
    let dir = dest.path();
    let inventory = match command {
        "encrypt-repository" => {
            if before.contains_key(SEAL) {
                return Err(INVALID.into());
            }
            let inventory = archive::verified(source, true)?;
            let cache = checkpoint.insert(Checkpoint::new(dir, target, key, &inventory)?);
            encode(key, source, dir, &inventory, cancel, cache)?;
            inventory
        }
        "archive-encrypted-repository" => {
            if before.contains_key(SEAL) {
                return Err("Already sealed · 源目录已是加密归档，请直接验证".into());
            }
            for (name, (len, ..)) in &before {
                check(cancel)?;
                output(dir, name, |file| {
                    let mut input = open(&source.join(name))?;
                    if io::copy(&mut input, file).map_err(err)? != *len {
                        return Err(CHANGED.into());
                    }
                    Ok(())
                })?;
            }
            let inventory = verify(key, dir, false)?;
            let seal = key
                .siv()
                .encrypt([SEAL], inventory.seal().as_bytes())
                .map_err(|_| INVALID)?;
            output(dir, SEAL, |file| file.write_all(&seal).map_err(err))?;
            if verify(key, dir, true)? != inventory {
                return Err(CHANGED.into());
            }
            inventory
        }
        "decrypt-repository" => {
            let inventory = decode(key, source, dir, true)?;
            output(dir, archive::SEAL, |file| {
                file.write_all(inventory.seal().as_bytes()).map_err(err)
            })?;
            if archive::verified(dir, true)? != inventory {
                return Err(CHANGED.into());
            }
            inventory
        }
        "rotate-repository-key" => {
            let next = new_key.filter(|k| k.id != key.id).ok_or(SAME)?;
            let plain = private_temp(&std::env::temp_dir(), bytes(&before))?;
            let inventory = decode(key, source, plain.path(), true)?;
            let cache = checkpoint.insert(Checkpoint::new(dir, target, next, &inventory)?);
            encode(next, plain.path(), dir, &inventory, cancel, cache)?;
            inventory
        }
        _ => return Err("Invalid migration command".into()),
    };
    check(cancel)?;
    unchanged(source, &before)?;
    space::publish_directory(dest, target).map_err(err)?;
    if let Some(cache) = checkpoint {
        cache.complete(target);
    }
    Ok(inventory)
}

pub(super) fn command(command: &str, args: &[OsString]) -> Result<()> {
    let (file, rest) = args.split_first().ok_or(INVALID)?;
    let key = Key::read(Path::new(file))?;
    let cancel = AtomicBool::default();
    let (dir, inventory) = match (command, rest) {
        ("verify-encrypted-repository" | "verify-encrypted-archive", [source]) => {
            let dir = Path::new(source);
            let archive = command == "verify-encrypted-archive";
            if !archive && dir.join(SEAL).symlink_metadata().is_ok() {
                return Err(
                    "Use verify-encrypted-archive · 此目录是加密归档，请使用相应的验证命令".into(),
                );
            }
            (dir, verify(&key, dir, archive)?)
        }
        (
            "encrypt-repository" | "archive-encrypted-repository" | "decrypt-repository",
            [source, dest],
        ) => {
            let dir = Path::new(dest);
            (
                dir,
                convert(command, &key, None, Path::new(source), dir, &cancel)?,
            )
        }
        ("rotate-repository-key", [next, source, dest]) => {
            let next = Key::read(Path::new(next))?;
            let dir = Path::new(dest);
            (
                dir,
                convert(command, &key, Some(&next), Path::new(source), dir, &cancel)?,
            )
        }
        _ => return Err("Invalid migration arguments".into()),
    };
    println!(
        "Verified history · 已校验全部历史 · {} logical entries · {} B on disk",
        inventory.files.len(),
        bytes(&scan(dir)?)
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interruption_reuses_only_verified_ciphertext_and_preserves_the_source() {
        let work = tempfile::tempdir().unwrap();
        let root = work.path();
        let store = WriterStore::open(root.join("vault")).unwrap();
        let repo = root.join("repo");
        fs::create_dir(&repo).unwrap();
        let mut names = vec![];
        for when in [1, 2] {
            let bundle = root.join("buffer");
            let manifest = VaultBundle::create(&store, &bundle, when).unwrap();
            let tip = Tip::build("1234567890abcdef", &manifest, &[], false).unwrap();
            fs::rename(bundle, repo.join(&tip.name)).unwrap();
            names.push(tip.name);
        }
        let plain = root.join("archive");
        archive::command(
            "archive-repository",
            &[repo.into(), plain.as_os_str().into()],
        )
        .unwrap();
        let key = Key::new(age::pq::Identity::generate());
        let inventory = archive::verified(&plain, true).unwrap();
        let target = root.join("encrypted");
        let cancel = AtomicBool::default();
        let wire = key.wire_name(&names[0]).unwrap();
        let partial = {
            let dest = stage(&plain, &target, 0).unwrap();
            let mut cache = Checkpoint::new(dest.path(), &target, &key, &inventory).unwrap();
            cache
                .put(
                    &key,
                    &names[0],
                    &plain.join(&names[0]),
                    dest.path(),
                    &cancel,
                )
                .unwrap();
            cancel.store(true, Ordering::Relaxed);
            assert!(
                cache
                    .put(
                        &key,
                        &names[1],
                        &plain.join(&names[1]),
                        dest.path(),
                        &cancel
                    )
                    .is_err()
            );
            fs::read(dest.path().join(&wire)).unwrap()
        };
        assert!(!target.exists());
        let cache = fs::read_dir(root)
            .unwrap()
            .flatten()
            .find(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(".sanxiu-resume-")
            })
            .unwrap()
            .path();
        assert_eq!(fs::read_dir(&cache).unwrap().count(), 1);
        cancel.store(false, Ordering::Relaxed);
        fs::write(cache.join(&wire), b"bad checkpoint").unwrap();
        assert!(convert("encrypt-repository", &key, None, &plain, &target, &cancel).is_err());
        assert!(!target.exists());
        fs::write(cache.join(&wire), &partial).unwrap();
        convert("encrypt-repository", &key, None, &plain, &target, &cancel).unwrap();
        assert_eq!(fs::read(target.join(&wire)).unwrap(), partial);
        assert!(!cache.exists());
        assert!(archive::verified(&plain, true).unwrap() == inventory);
        assert!(stage(&plain, &plain.join("nested"), 0).is_err());
        assert!(stage(&plain, &root.join("vault/dest"), 0).is_err());
    }
}
