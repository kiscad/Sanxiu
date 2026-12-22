//! A rejected edit belongs to the draft shown in the editor. Never apply it
//! again to a different base. Save an independent exchange bundle first.
use super::*;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::{fs, io::Read, os::unix::fs::PermissionsExt, path::Path};
use writer_io::exchange::{
    export_native_exchange_bundle_with_metadata, import_native_exchange_bundle,
};
use writer_store::assets::{AssetStore, PendingAsset, referenced_hashes};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Default)]
pub(super) struct PendingDraft {
    pub base: Option<(writer_core::Revision, [u8; 32])>,
    pub assets: Vec<PendingAsset>,
}

// Loaded snapshots already carry their identity, even when the underlying
// vault has been replaced. A freshly inserted, detached draft may not. Only
// fill that gap from a matching revision and body. A failed identity lookup
// must never block the independent recovery copy.
fn with_identities<'a>(
    drafts: &'a [SheetSnapshot],
    repo: Option<&LibraryRepository>,
) -> Cow<'a, [SheetSnapshot]> {
    let mut result = Cow::Borrowed(drafts);
    let Some(repo) = repo else {
        return result;
    };
    for (i, draft) in drafts.iter().enumerate() {
        if draft.created_at.is_none()
            && let Ok(saved) = repo.load_for_export(std::slice::from_ref(&draft.id))
            && let Some(original) = saved.first()
            && original.rev == draft.rev
            && original.content_id() == draft.content_id()
        {
            result.to_mut()[i].created_at = original.created_at;
        }
    }
    result
}

#[cfg(test)]
pub(super) fn save(
    parent: &Path,
    drafts: &[SheetSnapshot],
    assets: &AssetStore,
) -> Result<PathBuf> {
    save_with_pending(parent, drafts, assets, &BTreeMap::new())
}

pub(super) fn save_with_pending(
    parent: &Path,
    drafts: &[SheetSnapshot],
    assets: &AssetStore,
    pending: &BTreeMap<SheetId, PendingDraft>,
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
    let repo = assets
        .root()
        .parent()
        .filter(|_| assets.root().ends_with("assets"))
        .map(|root| LibraryRepository::read_only(root.join("library.sqlite")));
    let drafts = with_identities(drafts, repo.as_ref());
    let mut metadata = BTreeMap::new();
    let mut unbound = BTreeMap::new();
    for draft in drafts.iter() {
        let staged = pending.get(&draft.id);
        let (files, literals) = assets.recovery_assets(
            draft,
            staged.and_then(|p| p.base),
            staged.map_or(&[], |p| p.assets.as_slice()),
        )?;
        metadata.extend(files);
        if !literals.is_empty() {
            unbound.insert(draft.id.clone(), literals);
        }
    }
    let mut blobs = HashMap::new();
    for hash in metadata.keys() {
        if !assets.verify_blob(hash)? {
            return Err("Missing or damaged draft attachment · 草稿附件缺失或损坏".into());
        }
        let path = assets.path_for(hash);
        let mut bytes = Vec::new();
        writer_store::markdown::open_source(assets.root(), path.strip_prefix(assets.root())?)?
            .read_to_end(&mut bytes)?;
        blobs.insert(hash.clone(), bytes);
    }
    let saved = export_native_exchange_bundle_with_metadata(
        root, "recovery", &drafts, &blobs, metadata, unbound,
    )?;
    drop(blobs);
    let (manifest, read, _) = import_native_exchange_bundle(root)?;
    if manifest.asset_metadata != saved.asset_metadata
        || manifest.unbound_asset_uris != saved.unbound_asset_uris
        || read.len() != drafts.len()
        || read.iter().zip(drafts.iter()).any(|(a, b)| {
            a.content_id() != b.content_id() || a.rev != b.rev || a.created_at != b.created_at
        })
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
pub(super) fn restore(root: &Path, target: &Path) -> Result<&'static str> {
    if target.try_exists()? || target.symlink_metadata().is_ok() {
        return Err("Choose a new destination · 请指定尚不存在的新文库目录".into());
    }
    let (mut manifest, drafts, blobs) = import_native_exchange_bundle(root)?;
    if manifest.source_library_id != "recovery" || drafts.is_empty() {
        return Err("Expected a Sanxiu draft recovery copy".into());
    }
    let link_warning = if drafts.iter().any(|d| d.created_at.is_none()) {
        " · Original creation time missing, some note links may be unresolved · 部分笔记缺少原创建时间，相关链接可能失效"
    } else {
        ""
    };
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
        let mut staged_assets = HashMap::new();
        for mut draft in drafts {
            let expected = draft.content_id();
            let id = draft.id.clone();
            draft.group_id = GroupId("inbox".into());
            draft.rev = writer_core::Revision(0);
            let created = draft.created_at.unwrap_or_else(now_secs);
            let mut assets = Vec::new();
            let mut literals = manifest.unbound_asset_uris.remove(&id).unwrap_or_default();
            literals.sort_unstable();
            for hash in referenced_hashes(&draft) {
                if literals.binary_search(&hash).is_ok() {
                    continue;
                }
                let entry = staged_assets.entry(hash.clone());
                let asset = match entry {
                    std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                    std::collections::hash_map::Entry::Vacant(e) => {
                        let bytes = blobs
                            .get(&hash)
                            .ok_or("Recovery copy is missing a referenced attachment")?;
                        let (mime, name) = manifest
                            .asset_metadata
                            .get(&hash)
                            .map(|meta| (meta.mime.as_str(), meta.name.as_str()))
                            .unwrap_or(("application/octet-stream", &hash));
                        let pending = store.stage_editor_asset(bytes, mime, name)?;
                        if pending.hash() != hash {
                            return Err("Attachment changed during recovery".into());
                        }
                        e.insert(pending)
                    }
                };
                assets.push(asset.clone());
            }
            store.create_recovery_sheet(draft, assets, literals, created)?;
            let restored = store.load_sheet(&id)?;
            if restored.content_id() != expected || restored.created_at != Some(created) {
                return Err("Recovered text or inline content does not match".into());
            }
        }
        store.verify_integrity()?;
    }
    writer_store::space::publish_directory(staged, target)?;
    Ok(link_warning)
}

pub(super) struct Ready {
    pub store: Arc<WriterStore>,
    pub repo: LibraryRepository,
    pub backups: BackupManager,
    pub sheets: Vec<SheetSnapshot>,
    pub target: PathBuf,
    pub link_warning: &'static str,
}

pub(super) fn prepare(root: &Path, target: PathBuf) -> Result<Ready> {
    let link_warning = restore(root, &target)?;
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
        link_warning,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use writer_core::TableCell;

    #[test]
    fn literal_links_never_claim_local_files_or_another_drafts_attachments() {
        let dir = tempfile::tempdir().unwrap();
        let store = WriterStore::open_exclusive(dir.path().join("source")).unwrap();
        let orphan = store.assets().write_blob(b"not in this note").unwrap().0;
        let body = format!("[literal](asset://{orphan}.txt)");
        let id = SheetId("literal".into());
        store
            .create_sheet(
                SheetSnapshot::new(id.clone(), GroupId("inbox".into()), &body),
                10,
            )
            .unwrap();
        let literal = store.load_sheet(&id).unwrap();
        let copy = save(dir.path(), std::slice::from_ref(&literal), store.assets()).unwrap();
        let (manifest, _, blobs) = import_native_exchange_bundle(&copy).unwrap();
        assert!(blobs.is_empty() && manifest.asset_metadata.is_empty());
        assert_eq!(
            manifest.unbound_asset_uris[&id],
            std::slice::from_ref(&orphan)
        );

        let owner = SheetId("owner".into());
        let staged = store
            .stage_editor_asset(b"not in this note", "text/plain", "chosen.txt")
            .unwrap();
        store
            .create_sheet_with_assets(
                SheetSnapshot::new(owner.clone(), GroupId("inbox".into()), &body),
                vec![staged],
                11,
            )
            .unwrap();
        let managed = store.load_sheet(&owner).unwrap();
        for drafts in [[&managed, &literal], [&literal, &managed]] {
            let copy = save(dir.path(), &drafts.map(Clone::clone), store.assets()).unwrap();
            let target = dir.path().join(format!("out-{}", drafts[0].id.0));
            restore(&copy, &target).unwrap();
            let restored = WriterStore::open_exclusive(&target).unwrap();
            assert_eq!(restored.verify_integrity().unwrap(), 1);
            assert_eq!(restored.load_sheet(&id).unwrap().text_string(), body);
            let files = restored.asset_inventory(true).unwrap();
            assert_eq!(files[0].locations.len(), 1);
            assert_eq!(files[0].locations[0].sheet.as_ref(), Some(&owner));
            assert_eq!(files[0].name, "chosen.txt");
        }
        let mut ahead = literal.clone();
        ahead.rev = ahead.rev.next();
        ahead.rope.insert(0, "edit ");
        let base = Some((literal.rev, literal.content_id()));
        let (files, marks) = store.assets().recovery_assets(&ahead, base, &[]).unwrap();
        assert!(files.is_empty());
        assert_eq!(marks, std::slice::from_ref(&orphan));
        let edit = |s: &SheetSnapshot, text: &str| {
            EditTransaction::simple_text(
                s,
                writer_core::TextEdit::insert(ByteOffset(0), text),
                Selection::default(),
                Selection::default(),
                false,
                "edit",
            )
        };
        store
            .commit_transaction(id.clone(), edit(&literal, "edit "), 12)
            .unwrap();
        let edited = store.load_sheet(&id).unwrap();
        assert!(
            store
                .assets()
                .recovery_assets(&edited, None, &[])
                .unwrap()
                .0
                .is_empty()
        );
        let attach = store
            .stage_editor_asset(b"not in this note", "text/plain", "chosen.txt")
            .unwrap();
        store
            .commit_transaction_with_assets_async(
                id.clone(),
                edit(&edited, &body),
                13,
                vec![attach],
            )
            .unwrap()
            .wait()
            .unwrap();
        let relinked = store.load_sheet(&id).unwrap();
        let (files, marks) = store
            .assets()
            .recovery_assets(&relinked, None, &[])
            .unwrap();
        assert!(marks.is_empty() && files.contains_key(&orphan));
        assert_eq!(store.asset_inventory(true).unwrap()[0].locations.len(), 2);
        assert_eq!(store.verify_integrity().unwrap(), 1);
        // A different body with the same ID and revision must not inherit
        // the mark. The now registered resource is required in that case.
        let mut changed = edited.clone();
        changed.rope.insert(0, "edit ");
        fs::remove_file(store.assets().path_for(&orphan)).unwrap();
        assert!(save(dir.path(), &[changed], store.assets()).is_err());
        assert!(save(dir.path(), &[managed], store.assets()).is_err());
        assert!(save(dir.path(), &[edited], store.assets()).is_ok());
    }

    #[test]
    fn ahead_of_storage_draft_keeps_staged_bytes_and_unresolved_text_separate() {
        let dir = tempfile::tempdir().unwrap();
        let store = WriterStore::open_exclusive(dir.path().join("source")).unwrap();
        let staged = store
            .stage_editor_asset(b"staged", "text/plain", "notes.txt")
            .unwrap();
        let hash = staged.hash().to_owned();
        let missing = "a".repeat(64);
        let id = SheetId("draft".into());
        store
            .create_sheet(
                SheetSnapshot::new(id.clone(), GroupId("inbox".into()), ""),
                12,
            )
            .unwrap();
        let mut draft = store.load_sheet(&id).unwrap();
        draft.rev = draft.rev.next();
        let body = format!("[file](asset://{hash}.txt) ![](asset://{missing}.png)");
        draft.rope.insert(0, &body);
        let pending = BTreeMap::from([(
            id.clone(),
            PendingDraft {
                base: None,
                assets: vec![staged],
            },
        )]);
        let save_draft = || {
            save_with_pending(
                dir.path(),
                std::slice::from_ref(&draft),
                store.assets(),
                &pending,
            )
        };
        let copy = save_draft().unwrap();
        fs::write(store.assets().path_for(&hash), "damaged").unwrap();
        assert!(save_draft().is_err());
        let target = dir.path().join("out");
        restore(&copy, &target).unwrap();
        let restored = WriterStore::open_exclusive(&target).unwrap();
        assert_eq!(restored.load_sheet(&id).unwrap().text_string(), body);
        assert_eq!(restored.asset_inventory(true).unwrap()[0].name, "notes.txt");
        assert_eq!(restored.verify_integrity().unwrap(), 1);
        fs::remove_file(copy.join("assets").join(hash)).unwrap();
        let invalid = dir.path().join("invalid");
        assert!(restore(&copy, &invalid).is_err());
        assert!(!invalid.exists());
    }

    #[test]
    fn a_literal_marker_cannot_excuse_a_missing_inline_object_or_legacy_attachment() {
        let dir = tempfile::tempdir().unwrap();
        let hash = "a".repeat(64);
        let mut draft = SheetSnapshot::new(
            SheetId("sheet".into()),
            GroupId("inbox".into()),
            &format!("X [file](asset://{hash}.txt)"),
        );
        let legacy = dir.path().join("legacy");
        writer_io::exchange::export_native_exchange_bundle(
            &legacy,
            "recovery",
            std::slice::from_ref(&draft),
            &HashMap::new(),
        )
        .unwrap();
        let target = dir.path().join("out");
        assert!(restore(&legacy, &target).is_err());
        draft.objects.push(InlineObject {
            id: ObjectId::generate(),
            start: ByteOffset(0),
            end: ByteOffset(1),
            kind: ObjectKind::Image {
                asset: Some(writer_core::AssetHash(hash.clone())),
                caption: "image".into(),
            },
        });
        let invalid = dir.path().join("invalid");
        export_native_exchange_bundle_with_metadata(
            &invalid,
            "recovery",
            std::slice::from_ref(&draft),
            &HashMap::new(),
            BTreeMap::new(),
            BTreeMap::from([(draft.id.clone(), vec![hash])]),
        )
        .unwrap();
        assert!(restore(&invalid, &target).is_err());
        assert!(!target.exists());
    }

    #[test]
    fn recovery_keeps_mutual_note_links_without_accepting_reused_ids() {
        use writer_store::note_links::NoteLink;

        let dir = tempfile::tempdir().unwrap();
        let store = WriterStore::open_exclusive(dir.path().join("original")).unwrap();
        let first = NoteLink {
            id: SheetId("first".into()),
            created: Some(1000),
        };
        let second = NoteLink {
            id: SheetId("second".into()),
            created: Some(1001),
        };
        let note = |from: &NoteLink, to: &NoteLink| {
            let draft = SheetSnapshot::new(
                from.id.clone(),
                GroupId("inbox".into()),
                &format!("[link]({}) [self]({})", to.uri(), from.uri()),
            );
            store
                .create_sheet(draft.clone(), from.created.unwrap())
                .unwrap();
            draft
        };
        let a = note(&first, &second);
        note(&second, &first);
        let mut b = store.load_sheet(&second.id).unwrap();
        assert_eq!(b.created_at, second.created);
        // The first snapshot predates insertion. The second contains an
        // uncommitted edit and must use the identity carried by the editor.
        b.rope.insert(0, "中文");
        let copy = save(dir.path(), &[a, b], store.assets()).unwrap();
        drop(store);
        let vault = dir.path().join("restored");
        assert!(restore(&copy, &vault).unwrap().is_empty());
        let restored = WriterStore::open_exclusive(&vault).unwrap();
        let repo = LibraryRepository::new(restored.db_path());
        for (from, to) in [(&first, &second), (&second, &first)] {
            assert_eq!(repo.resolve_note_link(to).unwrap().id, to.id);
            let relations = repo.note_relations(&to.id).unwrap();
            assert_eq!(relations.incoming[0].link, *from);
            assert_eq!(relations.outgoing.len(), 2);
            assert!(relations.outgoing.iter().all(|d| d.title.is_some()));
            assert!(relations.outgoing.iter().any(|d| d.link == *to));
            let wrong = NoteLink {
                created: Some(999),
                ..to.clone()
            };
            assert!(repo.resolve_note_link(&wrong).is_err());
        }
        let (left, right, _) = restored
            .split_sheet(&second.id, "中文".len(), true, 2000)
            .unwrap();
        assert_eq!(left.created_at, second.created);
        assert_eq!(right.created_at, Some(2000));
        assert_eq!(
            restored.load_sheet(&right.id).unwrap().created_at,
            right.created_at
        );
    }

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
