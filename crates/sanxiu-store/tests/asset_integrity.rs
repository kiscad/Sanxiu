//! Exercise editor URIs, structured images, recoverable history and discarded
//! legacy bindings using independent disposable vaults only.
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};
use std::fs;
use tempfile::TempDir;
use sanxiu_core::{
    ByteOffset, EditTransaction, GroupId, Selection, SheetId, SheetSnapshot, TextEdit,
};
use sanxiu_store::{library::LibraryRepository, writer_queue::WriterStore};

fn inbox() -> GroupId {
    GroupId("inbox".into())
}

fn note() -> SheetId {
    SheetId("note".into())
}

fn fixture() -> (TempDir, WriterStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = WriterStore::open(dir.path().join("vault")).unwrap();
    store
        .create_sheet(SheetSnapshot::new(note(), inbox(), "第一段\n"), 1)
        .unwrap();
    (dir, store)
}

fn import(store: &WriterStore, bytes: &[u8], role: &str) -> String {
    let path = store.db_path().with_file_name("import");
    fs::write(&path, bytes).unwrap();
    let hash = store
        .import_asset_for_sheet(&note(), &path, "image/png", role, 2)
        .unwrap();
    fs::remove_file(&path).unwrap();
    hash.0
}

fn replace(store: &WriterStore, id: &SheetId, text: &str) {
    let sheet = store.load_sheet(id).unwrap();
    let tx = EditTransaction::simple_text(
        &sheet,
        TextEdit::replace(ByteOffset(0), ByteOffset(sheet.len_bytes()), text),
        Selection::caret(ByteOffset(0)),
        Selection::caret(ByteOffset(text.len())),
        false,
        "fixture",
    );
    store.commit_transaction(id.clone(), tx, 10).unwrap();
}

fn roles(store: &WriterStore, id: &SheetId, hash: &str) -> Vec<String> {
    let db = Connection::open(store.db_path()).unwrap();
    db.prepare("SELECT role FROM asset_refs WHERE owner_kind='sheet' AND owner_id=?1 AND sha256=?2 ORDER BY role")
        .unwrap().query_map(params![id.0,hash], |r| r.get::<_, String>(0)).unwrap()
        .collect::<Result<_, _>>().unwrap()
}

#[test]
fn preflight_upgrade_recovers_verified_bindings_in_legacy_safety_copy() {
    let (dir, store) = fixture();
    let root = dir.path().join("vault");
    let hash = import(&store, b"legacy", "image");
    replace(&store, &note(), &format!("![](asset://{hash}.png)"));
    let db = Connection::open(store.db_path()).unwrap();
    drop(store);
    db.execute_batch(
        "DELETE FROM asset_refs;
        UPDATE schema_meta SET value=1 WHERE key='schema_version';
        DROP TABLE note_documents;",
    )
    .unwrap();
    drop(db);
    let reopened = WriterStore::open(&root).unwrap();
    assert_eq!(reopened.verify_integrity().unwrap(), 1);
}

#[test]
fn wrong_owner_and_invalid_length_fail_integrity_check() {
    let (_dir, store) = fixture();
    let hash = import(&store, b"image", "image");
    replace(&store, &note(), &format!("![](asset://{hash}.png)"));
    store
        .create_sheet(
            SheetSnapshot::new(SheetId("wrong".into()), inbox(), "other"),
            15,
        )
        .unwrap();
    let live = Connection::open(store.db_path()).unwrap();
    for damage in [
        "UPDATE assets SET byte_len=999",
        "UPDATE assets SET byte_len=5; UPDATE asset_refs SET owner_id='wrong'",
        "UPDATE asset_refs SET owner_id='absent'",
    ] {
        live.execute_batch(damage).unwrap();
        assert!(store.verify_integrity().is_err());
    }
}

#[test]
fn examples_and_external_paths_are_not_assets_and_unrelated_files_are_not_garbage() {
    let (_dir, store) = fixture();
    let example = "a".repeat(64);
    let uri = format!("asset://{example}.png");
    replace(
        &store,
        &note(),
        &format!(
            "{example}\n![remote](https://example.org/?url={uri})\n![local](file:///tmp/{example}.png)\n`![example]({uri})`\n```md\n![sample]({uri})\n```\n~~~md\n![sample]({uri})\n~~~\n\n    ![sample]({uri})\n"
        ),
    );
    assert_eq!(store.verify_integrity().unwrap(), 0);
    assert!(
        sanxiu_store::assets::referenced_hashes(&store.load_sheet(&note()).unwrap()).is_empty()
    );
    let orphan = store.assets().write_blob(b"orphan").unwrap();
    let prefix = store
        .assets()
        .path_for(&orphan.0)
        .parent()
        .unwrap()
        .to_path_buf();
    let extra = prefix.join(format!("{}个人备份", "x".repeat(63)));
    fs::write(&extra, b"keep").unwrap();
    let poster = prefix.join(format!("{}.frame-intro.poster.png", orphan.0));
    fs::write(&poster, b"not a frame").unwrap();
    let guard = store.assets().acquire_lease("in-flight");
    assert_eq!(store.gc_orphan_assets().unwrap(), 0);
    assert!(store.assets().verify_blob(&orphan.0).unwrap());
    drop(guard);
    assert_eq!(store.gc_orphan_assets().unwrap(), 1);
    assert_eq!(fs::read(&extra).unwrap(), b"keep");
    assert_eq!(fs::read(&poster).unwrap(), b"not a frame");
}

#[test]
fn legacy_missing_image_opens_read_only() {
    for old_schema in [false, true] {
        let (dir, store) = fixture();
        let root = dir.path().join("vault");
        let hash = import(&store, b"lost image", "image");
        let text = format!("![photo](asset://{hash}.png)");
        replace(&store, &note(), &text);
        let _version = store.create_version(&note(), "old image", 101).unwrap();
        replace(&store, &note(), "new text written after backup");
        fs::remove_file(store.assets().path_for(&hash)).unwrap();
        let db = Connection::open(store.db_path()).unwrap();
        drop(store);
        if old_schema {
            db.execute_batch(
                "DELETE FROM asset_refs; DELETE FROM assets;
                 DROP TRIGGER remove_trashed_note_document;
                 DROP TABLE note_documents;
                 UPDATE schema_meta SET value='1' WHERE key='schema_version';",
            )
            .unwrap();
        } else {
            db.execute_batch("UPDATE note_documents SET format_version=1;")
                .unwrap();
        }
        let generation = || {
            db.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
                .unwrap()
        };
        let before = generation();
        let ro = WriterStore::open(&root).unwrap();
        assert!(ro.is_read_only());
        assert_eq!(
            ro.load_sheet(&note()).unwrap().text_string(),
            "new text written after backup"
        );
        assert!(ro.verify_integrity().is_err());
        assert!(ro.gc_orphan_assets().is_err());
        let repo = LibraryRepository::new(ro.db_path());
        assert_eq!(repo.list_sheets_in_group(&inbox()).unwrap().len(), 1);
        assert!(repo.trash_sheet(&note(), 110).is_err());
        assert!(repo.set_node_archived(&inbox(), true).is_err());
        assert_eq!(generation(), before);
    }
}

#[cfg(unix)]
#[test]
fn invalid_fifo_asset_root_does_not_block_diagnosis_or_collection() {
    use std::{process::Command, sync::mpsc, thread, time::Duration};

    let (dir, store) = fixture();
    import(&store, b"must be present", "attachment");
    let root = store.assets().root();
    fs::rename(root, dir.path().join("displaced-assets")).unwrap();
    assert!(Command::new("mkfifo").arg(root).status().unwrap().success());
    // A blocking open of the pipe cannot complete without a writer. Bound
    // the regression test itself even if a future change reintroduces one.
    let (send, receive) = mpsc::channel();
    let worker = thread::spawn(move || {
        let diagnosed = store.verify_integrity().is_err();
        let refused = store.gc_orphan_assets().is_err();
        send.send((diagnosed, refused)).unwrap();
    });
    let status = receive
        .recv_timeout(Duration::from_secs(5))
        .expect("blocked on FIFO");
    worker.join().unwrap();
    assert_eq!(status, (true, true));
}

#[cfg(unix)]
#[test]
fn overlapping_leases_protect_files_across_independent_store_handles() {
    let (dir, store) = fixture();
    let other = WriterStore::open(dir.path().join("vault")).unwrap();
    let orphan = store.assets().write_blob(b"temporary").unwrap();
    let first = store.assets().acquire_lease("backup");
    let second = store.assets().acquire_lease("backup");
    drop(first);
    assert!(store.assets().has_active_leases());
    assert_eq!(other.gc_orphan_assets().unwrap(), 0);
    assert!(other.assets().verify_blob(&orphan.0).unwrap());
    drop(second);
    assert_eq!(other.gc_orphan_assets().unwrap(), 1);
}

#[test]
fn saving_cannot_reclassify_a_lost_managed_image_as_foreign_text() {
    let (_dir, store) = fixture();
    let hash = import(&store, b"managed", "image");
    replace(&store, &note(), &format!("![](asset://{hash}.png)"));
    let sheet = store.load_sheet(&note()).unwrap();
    Connection::open(store.db_path())
        .unwrap()
        .execute_batch("DELETE FROM asset_refs; DELETE FROM assets;")
        .unwrap();
    fs::remove_file(store.assets().path_for(&hash)).unwrap();
    let edit = EditTransaction::simple_text(
        &sheet,
        TextEdit::insert(ByteOffset(0), "edit"),
        Selection::default(),
        Selection::default(),
        false,
        "edit",
    );
    assert!(store.commit_transaction(note(), edit, 11).is_err());
    assert_eq!(store.load_sheet(&note()).unwrap().rev, sheet.rev);
    assert!(store.verify_integrity().is_err());
}

#[test]
fn duplicates_splits_merges_and_backup_copies_preserve_attachment_ownership() {
    let (dir, store) = fixture();
    let hash = format!("{:x}", Sha256::digest(b"other"));
    let uri = format!("![](asset://{hash}.png)");
    replace(&store, &note(), &format!("head\n{uri}"));
    let repo = LibraryRepository::new(store.db_path());
    let owner = repo.duplicate_sheet(&note(), 11).unwrap();
    let file = dir.path().join("other.png");
    fs::write(&file, b"other").unwrap();
    store
        .import_asset_for_sheet(&owner, &file, "image/png", "image", 12)
        .unwrap();
    replace(&store, &owner, &format!("bound\n{uri}"));
    let copy = repo.duplicate_sheet(&note(), 13).unwrap();
    assert!(roles(&store, &copy, &hash).is_empty());
    let (_, right, _) = store.split_sheet(&copy, 5, true, 14).unwrap();
    assert!(roles(&store, &right.id, &hash).is_empty());
    store.merge_sheets(&copy, &right.id, "", 15).unwrap();
    assert!(roles(&store, &copy, &hash).is_empty());
    assert!(store.create_version(&copy, "literal", 16).is_err());
    assert_eq!(roles(&store, &owner, &hash), ["image"]);
    store.create_version(&owner, "restorable", 17).unwrap();
    store.merge_sheets(&copy, &owner, "\n", 18).unwrap();
    store.create_version(&copy, "both", 19).unwrap();
    assert_eq!(store.verify_integrity().unwrap(), 1);
}
