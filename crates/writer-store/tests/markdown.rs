use std::{fs, os::unix::fs::symlink, path::Path};
use writer_core::{GroupId, SheetId, SheetSnapshot};
use writer_store::{
    library::LibraryRepository,
    markdown::{Folder, Import, open_source},
    writer_queue::{FaultInjector, WriterStore},
};

#[test]
fn one_commit_covers_all_folders_notes_and_bindings() {
    let temp = tempfile::tempdir().unwrap();
    let store = WriterStore::open(temp.path()).unwrap();
    let repo = LibraryRepository::new(store.db_path());
    let file = store
        .stage_editor_asset(b"portable", "text/plain", "a.txt")
        .unwrap();
    let hash = file.hash().to_string();
    let batch = || Import {
        groups: vec![Folder {
            id: GroupId("folder".into()),
            parent: None,
            name: "A".into(),
        }],
        notes: ["md-1", "md-2"]
            .into_iter()
            .map(|id| {
                SheetSnapshot::new(
                    SheetId(id.into()),
                    GroupId("folder".into()),
                    &format!("# {id}\n\n[file](asset://{hash}.txt)"),
                )
            })
            .collect(),
        skipped: vec![],
        created: 42,
    };
    let pending = || [(hash.clone(), file.clone())].into_iter().collect();
    store.set_faults(FaultInjector {
        fail_before_commit: true,
        ..Default::default()
    });
    assert!(store.import_markdown(batch(), pending()).is_err());
    let snapshot = repo.markdown_snapshot().unwrap();
    assert_eq!(snapshot.groups.len(), 1);
    assert!(snapshot.notes.is_empty() && snapshot.assets.is_empty());
    store.set_faults(Default::default());
    store.import_markdown(batch(), pending()).unwrap();
    let snapshot = repo.markdown_snapshot().unwrap();
    assert_eq!(snapshot.notes.len(), 2);
    assert_eq!(snapshot.assets[&hash], "a.txt");
    assert_eq!(snapshot.groups.len(), 2);
    assert_eq!(repo.markdown_origins().unwrap().len(), 2);
    let id = SheetId("md-1".into());
    repo.trash_sheet(&id, 50).unwrap();
    let mut next = batch();
    next.skipped = vec![(id, 42)];
    next.notes.truncate(1);
    next.notes[0].id = SheetId::generate();
    assert!(store.import_markdown(next, pending()).is_err());
    assert_eq!(repo.markdown_snapshot().unwrap().notes.len(), 1);
}

#[test]
fn draft_asset_binding_requires_matching_bytes_and_rolls_back_with_note() {
    let temp = tempfile::tempdir().unwrap();
    let store = WriterStore::open(temp.path()).unwrap();
    let repo = LibraryRepository::new(store.db_path());
    let file = store
        .stage_editor_asset(b"portable", "text/plain", "a.txt")
        .unwrap();
    let id = SheetId("draft".into());
    let sheet = SheetSnapshot::new(
        id.clone(),
        GroupId("inbox".into()),
        &format!("[file](asset://{}.txt)", file.hash()),
    );
    assert!(
        store
            .create_sheet_with_assets(sheet.clone(), vec![], 1)
            .is_err()
    );
    store.set_faults(FaultInjector {
        fail_before_commit: true,
        ..Default::default()
    });
    assert!(
        store
            .create_sheet_with_assets(sheet.clone(), vec![file.clone()], 1)
            .is_err()
    );
    store.set_faults(Default::default());
    fs::write(store.assets().path_for(file.hash()), "damaged").unwrap();
    assert!(
        store
            .create_sheet_with_assets(sheet, vec![file], 1)
            .is_err()
    );
    let snapshot = repo.markdown_snapshot().unwrap();
    assert!(snapshot.notes.is_empty() && snapshot.assets.is_empty());
}

#[test]
fn refuses_swapped_parent_final_symlink_and_escaping_path() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("books");
    fs::create_dir(&root).unwrap();
    fs::write(temp.path().join("outside.txt"), "outside").unwrap();
    symlink("..", root.join("parent")).unwrap();
    symlink("../outside.txt", root.join("file")).unwrap();
    for name in [
        "parent/outside.txt",
        "file",
        "../outside.txt",
        "/outside.txt",
    ] {
        assert!(open_source(&root, Path::new(name)).is_err());
    }
}
