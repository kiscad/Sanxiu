use std::fs;
use writer_core::{
    ByteOffset, EditTransaction, GroupId, Selection, SheetId, SheetSnapshot, TextEdit,
};
use writer_store::{backup::BackupManager, library::LibraryRepository, writer_queue::WriterStore};

fn vault() -> (tempfile::TempDir, WriterStore, SheetId) {
    let root = tempfile::tempdir().unwrap();
    let store = WriterStore::open(root.path()).unwrap();
    let id = SheetId("main".into());
    store
        .create_sheet(
            SheetSnapshot::new(id.clone(), GroupId("inbox".into()), "Example"),
            1,
        )
        .unwrap();
    (root, store, id)
}

fn attach(store: &WriterStore, id: &SheetId, bytes: &[u8], name: &str) -> String {
    let asset = store.stage_editor_asset(bytes, "text/plain", name).unwrap();
    let hash = asset.hash().to_string();
    let snap = store.load_sheet(id).unwrap();
    let tx = EditTransaction::simple_text(
        &snap,
        TextEdit::insert(
            ByteOffset(snap.len_bytes()),
            format!("\n[{name}](asset://{hash}.txt)"),
        ),
        Selection::default(),
        Selection::default(),
        false,
        "attach",
    );
    store
        .commit_transaction_with_assets_async(id.clone(), tx, 2, vec![asset])
        .unwrap()
        .wait()
        .unwrap();
    hash
}

#[test]
fn history_trash_and_lease_protection_survive_cleanup_preview_and_expiry() {
    let (_dir, store, id) = vault();
    let repo = LibraryRepository::new(store.db_path());
    let large = attach(&store, &id, b"this is longer", "b.txt");
    let small = attach(&store, &id, b"small", "a.txt");
    let records = store.asset_inventory(true).unwrap();
    assert_eq!(records[0].hash, large);
    assert_eq!(records[1].hash, small);
    assert!(
        records
            .iter()
            .all(|r| r.locations.len() == 1 && !r.locations[0].history && r.verified == Some(true))
    );
    let snap = store.load_sheet(&id).unwrap();
    let tx = EditTransaction::simple_text(
        &snap,
        TextEdit::replace(ByteOffset(0), ByteOffset(snap.len_bytes()), "New title"),
        Selection::default(),
        Selection::default(),
        false,
        "replace",
    );
    store.commit_transaction(id.clone(), tx, 3).unwrap();
    repo.trash_sheet(&id, 4).unwrap();
    let records = store.asset_inventory(false).unwrap();
    assert!(records.iter().all(|r| r.locations[0].history
        && r.locations[0].trash
        && r.locations[0].title == "New title"
        && r.verified.is_none()));
    assert!(store.preview_asset_cleanup().unwrap().files.is_empty());
    store.expire_trash(4).unwrap();
    assert!(store.assets().verify_blob(&large).unwrap());
    let plan = store.preview_asset_cleanup().unwrap();
    assert_eq!(plan.files.len(), 2);
    assert_eq!(plan.metadata.len(), 2);
    let lease = store.assets().acquire_lease("draft");
    assert!(store.apply_asset_cleanup(&plan).is_err());
    drop(lease);
    let another = store.assets().write_blob(b"new file").unwrap();
    assert!(store.apply_asset_cleanup(&plan).is_err());
    for h in [&large, &small, &another.0] {
        assert!(store.assets().verify_blob(h).unwrap());
    }
    assert_eq!(
        store
            .apply_asset_cleanup(&store.preview_asset_cleanup().unwrap())
            .unwrap(),
        3
    );
    assert!(store.asset_inventory(false).unwrap().is_empty());
}

#[test]
fn newly_bound_hash_invalidates_preview_and_a_verified_backup_repairs_one_file() {
    let (dir, store, id) = vault();
    let bytes = b"sample";
    let hash = store.assets().write_blob(bytes).unwrap().0;
    let stale = store.preview_asset_cleanup().unwrap();
    assert_eq!(stale.files.len(), 1);
    assert_eq!(attach(&store, &id, bytes, "sample.txt"), hash);
    assert!(store.apply_asset_cleanup(&stale).is_err());
    let manager = BackupManager::new(dir.path().join("backups")).unwrap();
    let good = manager.create_backup(&store, 5, false).unwrap();
    let bad = manager.create_backup(&store, 6, true).unwrap();
    fs::write(
        dir.path()
            .join("backups")
            .join(&bad.id)
            .join("assets")
            .join(&hash[..2])
            .join(&hash),
        b"damaged backup",
    )
    .unwrap();
    let note = store.load_sheet(&id).unwrap();
    let path = store.assets().path_for(&hash);
    fs::write(&path, b"damaged vault").unwrap();
    assert_eq!(
        store.asset_inventory(true).unwrap()[0].verified,
        Some(false)
    );
    assert_eq!(
        manager.recover_attachment(&store, &hash).unwrap(),
        Some(good.id.clone())
    );
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert!(manager.recover_attachment(&store, &hash).unwrap().is_none());
    assert_eq!(
        store.load_sheet(&id).unwrap().content_id(),
        note.content_id()
    );
    assert_eq!(store.verify_integrity().unwrap(), 1);
    assert!(manager.verify_backup(&good.id).is_ok());
    fs::remove_file(&path).unwrap();
    assert!(manager.recover_attachment(&store, &hash).unwrap().is_some());
    // Once the old file is missing, a restore publishes its registered name.
    let restored = store.assets().path_for(&hash);
    assert_eq!(
        restored,
        store.assets().root().join(&hash[..12]).join("sample.txt")
    );
    assert_eq!(fs::read(restored).unwrap(), bytes);
}
