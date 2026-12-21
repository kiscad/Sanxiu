use std::fs;
use writer_core::{
    ByteOffset, EditTransaction, GroupId, Selection, SheetId, SheetSnapshot, TextEdit,
};
use writer_store::{
    backup::{BackupManager, NOTES_PER_PAGE},
    library::LibraryRepository,
    writer_queue::WriterStore,
};

#[test]
fn find_a_renamed_then_purged_note_and_restore_its_trash_snapshot_with_assets() {
    let tmp = tempfile::tempdir().unwrap();
    let store = WriterStore::open(tmp.path().join("vault")).unwrap();
    let mgr = BackupManager::new(tmp.path().join("backups")).unwrap();
    let repo = LibraryRepository::new(store.db_path());
    let id = SheetId("original".into());
    let old = "# 旅行 Plans\n\n旧稿";
    let new = "# 已改名\n\n现在的内容";
    store
        .create_sheet(
            SheetSnapshot::new(id.clone(), GroupId("inbox".into()), old),
            1,
        )
        .unwrap();
    let file = tmp.path().join("地图.bin");
    fs::write(&file, "old asset").unwrap();
    let hash = store
        .import_asset_for_sheet(&id, &file, "application/octet-stream", "attachment", 2)
        .unwrap()
        .0;
    mgr.create_backup(&store, 10, true).unwrap();
    let snap = store.load_sheet(&id).unwrap();
    store
        .commit_transaction(
            id.clone(),
            EditTransaction::simple_text(
                &snap,
                TextEdit::replace(ByteOffset(0), ByteOffset(old.len()), new),
                Selection::caret(ByteOffset(0)),
                Selection::caret(ByteOffset(new.len())),
                false,
                "fixture",
            ),
            12,
        )
        .unwrap();
    fs::write(&file, "another asset").unwrap();
    store
        .import_asset_for_sheet(&id, &file, "application/octet-stream", "attachment", 13)
        .unwrap();
    mgr.create_backup(&store, 20, true).unwrap();
    let hits = mgr.find_notes("旅行 plans", 0, |_| true).unwrap();
    assert_eq!(hits.items.len(), 1);
    let hit = &hits.items[0];
    let preview = mgr.preview_note(&store, hit).unwrap();
    assert_eq!(preview.saved.text_string(), old);
    assert_eq!(preview.current.unwrap().text_string(), new);
    assert_eq!(preview.saved_assets.len(), 1);
    assert_eq!(preview.current_assets.len(), 2);
    assert_eq!(preview.saved_assets[0].name, "地图.bin");
    assert_eq!(preview.saved_assets[0].sha256, hash);
    repo.trash_sheet(&id, 25).unwrap();
    mgr.create_backup(&store, 30, true).unwrap();
    assert!(store.load_sheet(&id).is_err());
    assert!(mgr.preview_note(&store, hit).unwrap().current_trashed);
    let trashed = mgr.find_notes("改名", 0, |time| time > 20).unwrap();
    assert_eq!(trashed.items.len(), 1);
    assert!(trashed.items[0].trashed);
    assert_eq!(store.purge_trashed_sheets(31).unwrap(), 1);
    assert!(mgr.preview_note(&store, hit).unwrap().current.is_none());
    assert!(repo.list_all_sheet_summaries().unwrap().is_empty());
    let copy = mgr.import_note(&store, &trashed.items[0], 40).unwrap();
    assert_ne!(id, copy.id);
    assert_eq!(copy.text_string(), new);
    assert_eq!(store.verify_integrity().unwrap(), 2);
    assert_eq!(
        fs::read(store.assets().path_for(&hash)).unwrap(),
        b"old asset"
    );
    assert!(store.load_sheet(&id).is_err());
    let mut stale = hit.clone();
    stale.db_sha256 = "a".repeat(64);
    assert!(mgr.import_note(&store, &stale, 42).is_err());
    assert!(mgr.preview_note(&store, &stale).is_err());
    assert_eq!(repo.list_all_sheet_summaries().unwrap().len(), 1);
}

#[test]
fn title_results_page_across_backups_and_report_corrupt_databases() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("backups");
    let store = WriterStore::open(tmp.path().join("vault")).unwrap();
    let mgr = BackupManager::new(&root).unwrap();
    for i in 0..NOTES_PER_PAGE + 1 {
        store
            .create_sheet(
                SheetSnapshot::new(
                    SheetId(format!("s{i}")),
                    GroupId("inbox".into()),
                    &format!("# 第{i}篇\n正文"),
                ),
                1,
            )
            .unwrap();
    }
    mgr.create_backup(&store, 10, true).unwrap();
    let damaged = mgr.create_backup(&store, 20, true).unwrap();
    let first = mgr.find_notes("第", 0, |_| true).unwrap();
    assert!(first.more);
    assert!(first.items.iter().all(|hit| hit.time == 20));
    let next = mgr.find_notes("第", NOTES_PER_PAGE, |_| true).unwrap();
    assert_eq!(next.items[0].time, 20);
    assert_eq!(next.items[1].time, 10);
    let last = mgr.find_notes("第", 2 * NOTES_PER_PAGE, |_| true).unwrap();
    assert_eq!(last.items.len(), 2);
    assert!(!last.more);
    fs::write(root.join(&damaged.id).join("library.sqlite"), b"broken").unwrap();
    let page = mgr.find_notes("第1篇", 0, |_| true).unwrap();
    assert_eq!(page.unreadable, 1);
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].time, 10);
}
