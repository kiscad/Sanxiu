//! Recovery from a copied directory must work without SSH, tokens, the
//! current vault, a matching machine name, or access to settings.
pub(in crate::sync) mod archive;
pub(crate) mod browser;
use super::*;
use std::io::{Read, Write};
use writer_store::drive::repository::{self, MAX_INDEX, object_name};

fn regular(path: &Path, max: u64) -> Result<File> {
    let m = path.symlink_metadata().map_err(err)?;
    if !m.is_file() || m.len() == 0 || m.len() > max {
        return Err(DAMAGED.into());
    }
    File::open(path).map_err(err)
}

// A standalone export may be renamed freely. The repository's reserved
// prefix, namespace and suffix assert a specific commit, including its format.
fn repository_tip(file: &Path) -> Result<Option<(&str, Tip)>> {
    let Some(name) = file.file_name().and_then(|s| s.to_str()) else {
        return Ok(None);
    };
    let Some((version, ns)) = bundle_namespace(name) else {
        return Ok(None);
    };
    if version != "01" {
        return Err(FUTURE_FORMAT.into());
    }
    Ok(Some((ns, Tip::parse(name, ns)?)))
}

fn materialize(file: &Path, output: &Path) -> Result<BundleManifest> {
    let expected = repository_tip(file)?;
    let mut source = regular(file, MAX_BUNDLE_BYTES)?;
    let mut magic = [0; 13];
    source.read_exact(&mut magic).map_err(err)?;
    if &magic == b"SANXIU-VAULT\x01" {
        if expected.as_ref().is_some_and(|(_, tip)| tip.indexed) {
            return Err(DAMAGED.into());
        }
        // Verify the exact bytes we will export or restore. Reopening a
        // mutable source after verification could pick up a different file.
        let mut target =
            tempfile::NamedTempFile::new_in(output.parent().ok_or(DAMAGED)?).map_err(err)?;
        target.write_all(&magic).map_err(err)?;
        std::io::copy(
            &mut source.take(MAX_BUNDLE_BYTES + 1 - magic.len() as u64),
            &mut target,
        )
        .map_err(err)?;
        target.flush().map_err(err)?;
        let meta = VaultBundle::verify(target.path(), MAX_BUNDLE_BYTES).map_err(err)?;
        if let Some((_, tip)) = expected {
            transfer::check_meta(&tip, &meta)?;
        }
        target.as_file().sync_all().map_err(err)?;
        target.persist_noclobber(output).map_err(err)?;
        return Ok(meta);
    }
    let (ns, tip) = expected.ok_or(DAMAGED)?;
    if !tip.indexed {
        return Err(DAMAGED.into());
    }
    let mut raw = Vec::from(magic);
    source
        .take(MAX_INDEX + 1 - magic.len() as u64)
        .read_to_end(&mut raw)
        .map_err(err)?;
    if raw.len() as u64 > MAX_INDEX || hash(&raw) != tip.sha {
        return Err(DAMAGED.into());
    }
    let dir = file.parent().ok_or(DAMAGED)?;
    let meta = repository::assemble(&raw, ns, &tip.parents, output, |block| {
        let mut data = Vec::with_capacity(block.bytes);
        regular(&dir.join(object_name(ns, block.sha256)), block.bytes as u64)
            .map_err(|_| "Missing or invalid block · 所需数据块缺失或损坏，请复制完整仓库，包括 .object 文件")?
            .take(block.bytes as u64 + 1)
            .read_to_end(&mut data)
            .map_err(err)?;
        Ok(data)
    })?;
    transfer::check_meta(&tip, &meta)?;
    Ok(meta)
}

pub(in crate::sync) fn restore(file: &Path, target: &Path) -> Result<PathBuf> {
    let temp = tempfile::tempdir().map_err(err)?;
    let full = temp.path().join("verified");
    let payload = if repository_tip(file)?.is_some() {
        materialize(file, &full)?;
        &full
    } else {
        // Standalone v1 exports are verified and staged by restore itself.
        regular(file, MAX_BUNDLE_BYTES)?;
        file
    };
    let store = VaultBundle::restore(payload, target, MAX_BUNDLE_BYTES).map_err(err)?;
    Ok(store.db_path().to_owned())
}

pub(in crate::sync) fn export(file: &Path, output: &Path) -> Result<()> {
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let stage = tempfile::tempdir_in(parent).map_err(err)?;
    let tmp = stage.path().join("snapshot");
    materialize(file, &tmp)?;
    fs::hard_link(&tmp, output).map_err(err)?;
    File::open(parent).and_then(|p| p.sync_all()).map_err(err)
}

struct Directory<'a>(&'a Path);
impl Remote for Directory<'_> {
    fn list(&self) -> Result<Vec<String>> {
        let mut names = vec![];
        for entry in fs::read_dir(self.0).map_err(err)? {
            let entry = entry.map_err(err)?;
            if let Ok(name) = entry.file_name().into_string() {
                names.push(name);
            }
        }
        Ok(names)
    }
    fn upload(&self, _: &Path, _: &str) -> Result<()> {
        Err("read-only".into())
    }
    fn download(&self, _: &str, _: &Path, _: u64) -> Result<()> {
        Err("read-only".into())
    }
}

pub(in crate::sync) fn inspect(dir: &Path, channel: &str, verify: bool) -> Result<Vec<String>> {
    let space = Settings {
        channel: channel.into(),
        ..Settings::default()
    }
    .namespace();
    let history = History::read(&Directory(dir), &space)?;
    if history.heads.is_empty() {
        return Err("No snapshots under this sync name · 此同步名下没有快照".into());
    }
    let mut result = Vec::new();
    for tip in history.revisions.values() {
        if verify {
            let tmp = tempfile::tempdir().map_err(err)?;
            let meta = materialize(&dir.join(&tip.name), &tmp.path().join("snapshot"))?;
            transfer::check_meta(tip, &meta)?;
        }
        result.push(format!(
            "{} {} {} {}",
            if history.heads.contains(tip) {
                "HEAD"
            } else {
                "    "
            },
            tip.id(),
            tip.when,
            tip.name
        ));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use writer_core::{GroupId, SheetId, SheetSnapshot};

    const SPACE: &str = "0123456789abcdef";

    fn snapshot(dir: &Path, key: &str, body: &str) -> (PathBuf, BundleManifest) {
        let store = WriterStore::open(dir.join(key)).unwrap();
        store
            .create_sheet(
                SheetSnapshot::new(SheetId("sheet".into()), GroupId("inbox".into()), body),
                42,
            )
            .unwrap();
        let file = dir.join(format!("{key}.bundle"));
        let meta = VaultBundle::create(&store, &file, 42).unwrap();
        (file, meta)
    }

    fn index(dir: &Path, file: &Path, meta: &BundleManifest) -> PathBuf {
        let raw = repository::split(file, meta, SPACE, &[], |sha, bytes, _| {
            fs::write(dir.join(object_name(SPACE, sha)), bytes).map_err(err)
        })
        .unwrap()
        .unwrap();
        let mut indexed = meta.clone();
        indexed.sha256 = hash(&raw);
        let path = dir.join(Tip::build(SPACE, &indexed, &[], true).unwrap().name);
        fs::write(&path, raw).unwrap();
        path
    }

    fn reject(file: &Path) {
        let tmp = tempfile::tempdir().unwrap();
        let output = tmp.path().join("out.bundle");
        let vault = tmp.path().join("restored");
        assert!(export(file, &output).is_err());
        assert!(restore(file, &vault).is_err());
        assert!(!vault.exists() && !output.exists());
    }

    #[test]
    fn standalone_exports_can_be_renamed_but_repository_v1_names_bind_their_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let (one, meta) = snapshot(dir, "one", "draft one");
        let (other, _) = snapshot(dir, "two", "draft two");
        let path = dir.join(Tip::build(SPACE, &meta, &[], false).unwrap().name);
        fs::copy(&one, &path).unwrap();
        let export_path = dir.join("export.bundle");
        export(&path, &export_path).unwrap();
        assert_eq!(fs::read(&export_path).unwrap(), fs::read(&one).unwrap());
        restore(&path, &dir.join("original")).unwrap();
        let renamed = dir.join("01-换机前的备份.bundle");
        fs::rename(&export_path, &renamed).unwrap();
        let target = dir.join("renamed");
        restore(&renamed, &target).unwrap();
        let store = WriterStore::open(&target).unwrap();
        assert_eq!(VaultBundle::logical_digest(&store).unwrap(), meta.digest);
        fs::copy(other, &path).unwrap();
        reject(&path);
    }

    #[test]
    fn repository_indexes_reject_other_indexes_and_full_snapshots_even_of_the_same_revision() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let (one, meta) = snapshot(dir, "one", &"a".repeat(70_000));
        let (two, second) = snapshot(dir, "two", &"b".repeat(70_000));
        let first_index = index(dir, &one, &meta);
        let second_index = index(dir, &two, &second);
        restore(&first_index, &dir.join("valid")).unwrap();
        let full_name = dir.join(Tip::build(SPACE, &meta, &[], false).unwrap().name);
        fs::copy(&first_index, &full_name).unwrap();
        reject(&full_name);
        fs::copy(second_index, &first_index).unwrap();
        reject(&first_index);
        fs::copy(one, &first_index).unwrap();
        reject(&first_index);
    }

    #[test]
    fn browser_keeps_each_branch_and_detects_missing_blocks_and_replaced_packages() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("repository");
        fs::create_dir(&dir).unwrap();
        let (one, meta) = snapshot(tmp.path(), "one", &"历史".repeat(20000));
        let a = index(&dir, &one, &meta);
        let (other, second) = snapshot(tmp.path(), "two", "另一份");
        let b = dir.join(Tip::build(SPACE, &second, &[], false).unwrap().name);
        fs::copy(&other, &b).unwrap();
        let catalog = browser::Catalog::open(&dir).unwrap();
        assert_eq!(catalog.versions.len(), 2);
        assert!(catalog.versions.iter().all(|v| v.head));
        catalog.verify().unwrap();
        let broken = catalog
            .versions
            .iter()
            .find(|v| v.digest == meta.digest)
            .unwrap();
        let object = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .find(|p| p.extension().is_some_and(|x| x == "object"))
            .unwrap();
        fs::remove_file(&object).unwrap();
        assert!(catalog.verify().unwrap_err().contains("数据块"));
        let target = tmp.path().join("new");
        assert!(
            broken
                .recover(&target, true)
                .unwrap_err()
                .contains("数据块")
        );
        assert!(!target.exists() && a.is_file());
        let healthy = catalog
            .versions
            .iter()
            .find(|v| v.digest == second.digest)
            .unwrap();
        healthy.recover(&target, true).unwrap();
        let file = browser::Catalog::open(&other).unwrap();
        fs::copy(&one, &other).unwrap();
        let missing = tmp.path().join("never");
        assert_eq!(
            file.versions[0].recover(&missing, true).unwrap_err(),
            CHANGED
        );
        assert!(!missing.exists());
    }
}
