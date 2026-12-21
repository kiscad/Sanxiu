use writer_core::{
    ByteOffset, EditTransaction, GroupId, Selection, SheetId, SheetSnapshot, TextEdit,
};
use writer_store::{
    drive::{MAX_BUNDLE_BYTES, VaultBundle},
    writer_queue::{FaultInjector, WriterStore},
};
#[test]
fn abandoned_or_rejected_assets_do_not_change_the_synced_snapshot_and_retries_are_atomic() {
    let root = tempfile::tempdir().unwrap();
    let store = WriterStore::open(root.path().join("vault")).unwrap();
    let id = SheetId("a".into());
    let first = SheetSnapshot::new(id.clone(), GroupId("inbox".into()), "hello");
    store.create_sheet(first.clone(), 1).unwrap();
    let before = VaultBundle::logical_digest(&store).unwrap();
    let abandoned = store
        .stage_editor_asset(b"unused", "image/png", "never.png")
        .unwrap();
    assert_eq!(store.gc_orphan_assets().unwrap(), 0);
    drop(abandoned);
    assert_eq!(store.gc_orphan_assets().unwrap(), 1);
    let file = store
        .stage_editor_asset(b"payload", "image/png", "a.png")
        .unwrap();
    assert_eq!(VaultBundle::logical_digest(&store).unwrap(), before);
    let text = format!("![photo](asset://{}.png)\n", file.hash());
    let tx = EditTransaction::simple_text(
        &first,
        TextEdit::insert(ByteOffset(0), &text),
        Selection::default(),
        Selection::caret(ByteOffset(text.len())),
        false,
        "image",
    );
    let second = WriterStore::open(root.path().join("second")).unwrap();
    assert!(
        second
            .commit_transaction_with_assets_async(id.clone(), tx.clone(), 2, vec![file.clone()])
            .is_err()
    );
    let commit = || {
        store
            .commit_transaction_with_assets_async(id.clone(), tx.clone(), 2, vec![file.clone()])
            .unwrap()
            .wait()
    };
    store.set_faults(FaultInjector {
        fail_before_commit: true,
        ..Default::default()
    });
    assert!(commit().is_err());
    let db = rusqlite::Connection::open(store.db_path()).unwrap();
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM assets", [], |r| r.get::<_, u32>(0))
            .unwrap(),
        0
    );
    assert_eq!(store.load_sheet(&id).unwrap().text_string(), "hello");
    store.set_faults(Default::default());
    commit().unwrap();
    assert_eq!(store.verify_integrity().unwrap(), 1);
    let pack = root.path().join("handoff");
    VaultBundle::create(&store, &pack, 3).unwrap();
    let remote = VaultBundle::restore(&pack, root.path().join("third"), MAX_BUNDLE_BYTES).unwrap();
    assert!(remote.assets().verify_blob(file.hash()).unwrap());
    assert_eq!(
        remote.load_sheet(&id).unwrap().text_string(),
        format!("{text}hello")
    );
}
