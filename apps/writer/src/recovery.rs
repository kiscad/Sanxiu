//! A rejected edit belongs to the draft shown in the editor. Never apply it
//! again to a different base. Save an independent exchange bundle first.
use super::*;
use std::{fs, os::unix::fs::PermissionsExt, path::Path};
use writer_io::exchange::{export_native_exchange_bundle, import_native_exchange_bundle};
use writer_store::assets::{AssetStore, referenced_hashes};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub(super) fn save(
    parent: &Path,
    drafts: &[SheetSnapshot],
    assets: &AssetStore,
) -> Result<PathBuf> {
    if drafts.is_empty() {
        return Err("No unsaved drafts".into());
    }
    let directory = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .prefix("Sanxiu-Recovery-")
        .tempdir_in(parent)?;
    let root = directory.path();
    let _lease = assets.acquire_lease("draft recovery");
    let mut blobs = HashMap::new();
    for hash in drafts.iter().flat_map(referenced_hashes) {
        if blobs.contains_key(&hash) {
            continue;
        }
        if !assets.verify_blob(&hash)? {
            return Err("Missing or damaged draft attachment · 草稿附件缺失或损坏".into());
        }
        blobs.insert(hash.clone(), fs::read(assets.path_for(&hash))?);
    }
    export_native_exchange_bundle(root, "recovery", drafts, &blobs)?;
    drop(blobs);
    let (_, read, _) = import_native_exchange_bundle(root)?;
    if read.len() != drafts.len()
        || read
            .iter()
            .zip(drafts)
            .any(|(a, b)| a.content_id() != b.content_id() || a.rev != b.rev)
    {
        return Err("Draft verification failed".into());
    }
    for child in ["sheets", "assets"] {
        let dir = root.join(child);
        for file in fs::read_dir(&dir)? {
            fs::File::open(file?.path())?.sync_all()?;
        }
        fs::File::open(&dir)?.sync_all()?;
    }
    fs::File::open(root.join("manifest.json"))?.sync_all()?;
    fs::File::open(root)?.sync_all()?;
    fs::File::open(parent)?.sync_all()?;
    Ok(directory.keep())
}

/// Rehydrate a recovery copy without opening or changing the active library.
/// Publish only after the staged vault and all its referenced files verify.
pub(super) fn restore(root: &Path, target: &Path) -> Result<()> {
    if target.try_exists()? || target.symlink_metadata().is_ok() {
        return Err("Choose a new destination · 请指定尚不存在的新文库目录".into());
    }
    let (manifest, drafts, blobs) = import_native_exchange_bundle(root)?;
    if manifest.source_library_id != "recovery" || drafts.is_empty() {
        return Err("Expected a Sanxiu draft recovery copy".into());
    }
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let staged = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .prefix(".restore-drafts-")
        .tempdir_in(parent)?;
    {
        let store = WriterStore::open_exclusive(staged.path())?;
        for mut draft in drafts {
            let expected = draft.content_id();
            let hashes = referenced_hashes(&draft);
            let id = draft.id.clone();
            draft.group_id = GroupId("inbox".into());
            draft.rev = writer_core::Revision(0);
            store.create_sheet(draft, now_secs())?;
            for hash in hashes {
                if !blobs.contains_key(&hash) {
                    return Err("Recovery copy is missing a referenced attachment".into());
                }
                let installed = store.import_asset_for_sheet(
                    &id,
                    root.join("assets").join(&hash),
                    "application/octet-stream",
                    "image",
                    now_secs(),
                )?;
                if installed.0 != hash {
                    return Err("Attachment changed during recovery".into());
                }
            }
            if store.load_sheet(&id)?.content_id() != expected {
                return Err("Recovered text or inline content does not match".into());
            }
        }
        store.verify_integrity()?;
    }
    fs::File::open(staged.path())?.sync_all()?;
    if target.symlink_metadata().is_ok() {
        return Err("Destination appeared during recovery".into());
    }
    fs::rename(staged.path(), target)?;
    let _ = staged.keep();
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

pub(super) struct Ready {
    pub store: Arc<WriterStore>,
    pub repo: LibraryRepository,
    pub backups: BackupManager,
    pub sheets: Vec<SheetSnapshot>,
    pub target: PathBuf,
}

pub(super) fn prepare(root: &Path, target: PathBuf) -> Result<Ready> {
    restore(root, &target)?;
    let store = Arc::new(WriterStore::open_exclusive(&target)?);
    let repo = LibraryRepository::new(store.db_path());
    let backups = BackupManager::new(target.join("backups"))?;
    let sheets = repo
        .list_all_sheet_summaries()?
        .into_iter()
        .map(|row| store.load_sheet(&row.id))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(Ready {
        store,
        repo,
        backups,
        sheets,
        target,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use writer_core::TableCell;

    #[test]
    fn independent_recovery_retains_nested_notes_tables_and_both_kinds_of_images() {
        let dir = tempfile::tempdir().unwrap();
        let assets = AssetStore::new(dir.path().join("original")).unwrap();
        let structured = assets.write_blob(b"structured").unwrap();
        let markdown = assets.write_blob(b"Markdown").unwrap();
        let cell = assets.write_blob(b"cell").unwrap();
        let mut note = SheetSnapshot::new(
            SheetId("sheet".into()),
            GroupId("unavailable".into()),
            &format!("123中文 ![图片](asset://{}.png)", markdown.0),
        );
        let mut footnote = SubDocument::new("1脚注");
        footnote.objects.push(InlineObject {
            id: ObjectId::generate(),
            start: ByteOffset(0),
            end: ByteOffset(1),
            kind: ObjectKind::Image {
                asset: Some(structured.clone()),
                caption: "图片".into(),
            },
        });
        for (i, kind) in [
            ObjectKind::Footnote { body: footnote },
            ObjectKind::Annotation {
                note: SubDocument::new("批注🙂"),
            },
            ObjectKind::Table {
                caption: "表格".into(),
                rows: vec![vec![TableCell::value(format!(
                    "![图](asset://{}.png)",
                    cell.0
                ))]],
            },
        ]
        .into_iter()
        .enumerate()
        {
            note.objects.push(InlineObject {
                id: ObjectId::generate(),
                start: ByteOffset(i),
                end: ByteOffset(i + 1),
                kind,
            });
        }
        let copy = save(dir.path(), std::slice::from_ref(&note), &assets).unwrap();
        fs::remove_dir_all(assets.root()).unwrap();
        let vault = dir.path().join("restored");
        restore(&copy, &vault).unwrap();
        assert!(restore(&copy, &vault).is_err());
        let store = WriterStore::open_exclusive(&vault).unwrap();
        assert_eq!(
            store.load_sheet(&note.id).unwrap().content_id(),
            note.content_id()
        );
        assert_eq!(store.verify_integrity().unwrap(), 3);
        for hash in [structured, markdown, cell] {
            assert!(store.assets().verify_blob(&hash.0).unwrap());
        }
        let path = copy.join("sheets/sheet.json");
        fs::write(
            &path,
            fs::read_to_string(&path).unwrap().replace("中文", "替换"),
        )
        .unwrap();
        let target = dir.path().join("invalid");
        assert!(restore(&copy, &target).is_err());
        assert!(!target.exists());
        assert!(save(dir.path(), &[note], &assets).is_err());
    }
}
