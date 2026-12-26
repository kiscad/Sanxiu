//! Pins are group metadata and must not mutate the content, flags or ordering.
use std::sync::{Arc, Barrier};

use rusqlite::Connection;
use sanxiu_core::{FolderId, NoteId, NoteSnapshot};
use sanxiu_store::{library::LibraryRepository, schema::StoreError, writer_queue::WriterStore};

fn seed(store: &WriterStore, group: &FolderId, names: &[&str]) -> Vec<NoteId> {
    names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let id = NoteId((*name).into());
            store
                .create_sheet(
                    NoteSnapshot::new(id.clone(), group.clone(), name),
                    i as i64 + 1,
                )
                .unwrap();
            id
        })
        .collect()
}

fn order(repo: &LibraryRepository, group: &FolderId) -> Vec<String> {
    repo.list_sheets_in_group(group)
        .unwrap()
        .into_iter()
        .map(|row| row.id.0)
        .collect()
}

#[test]
fn pins_are_persistent_stable_and_independent_of_favorites() {
    let root = tempfile::tempdir().unwrap();
    let inbox = FolderId("inbox".into());
    let ids = {
        let store = WriterStore::open(root.path()).unwrap();
        let repo = LibraryRepository::new(store.db_path());
        let ids = seed(&store, &inbox, &["a", "b", "c", "d"]);
        repo.set_sheet_flags(&ids[1], Some(true), None).unwrap();
        for i in [3, 2, 0, 0] {
            repo.set_sheet_pinned(&inbox, &ids[i], true).unwrap();
        }
        assert!(matches!(
            repo.set_sheet_pinned(&inbox, &ids[1], true),
            Err(StoreError::SheetPinLimit)
        ));
        store
            .create_sheet_at_start(
                NoteSnapshot::new(NoteId("new".into()), inbox.clone(), "Fresh"),
                9,
            )
            .unwrap();
        assert_eq!(order(&repo, &inbox), ["a", "c", "d", "new", "b"]);
        ids
    };
    let store = WriterStore::open(root.path()).unwrap();
    let repo = LibraryRepository::new(store.db_path());
    let rows = repo.list_sheets_in_group(&inbox).unwrap();
    assert_eq!(
        rows.iter().map(|r| r.pinned).collect::<Vec<_>>(),
        [true, true, true, false, false]
    );
    assert_eq!(
        rows.iter().map(|r| r.manual_order).collect::<Vec<_>>(),
        [0, 2, 3, -1, 1]
    );
    assert!(
        rows.iter()
            .all(|r| r.head_rev == 0 && r.favorite == (r.id == ids[1]))
    );
    assert_eq!(rows[1].updated_at, 3);
    for i in [0, 2, 3, 3] {
        repo.set_sheet_pinned(&inbox, &ids[i], false).unwrap();
    }
    assert_eq!(order(&repo, &inbox), ["new", "a", "b", "c", "d"]);
    repo.set_sheet_pinned(&inbox, &ids[1], true).unwrap();
    let row = repo.sheet_summary(&ids[1]).unwrap();
    assert!(row.favorite && row.pinned);
    assert_eq!(order(&repo, &inbox), ["b", "new", "a", "c", "d"]);
}

#[test]
fn a_pin_leaves_with_its_sheet_but_is_not_transferred_or_duplicated() {
    let root = tempfile::tempdir().unwrap();
    let store = WriterStore::open(root.path()).unwrap();
    let repo = LibraryRepository::new(store.db_path());
    let inbox = FolderId("inbox".into());
    let other = repo
        .create_group(FolderId("books".into()), "Books", None)
        .unwrap()
        .id;
    let a = seed(&store, &inbox, &["a", "b", "c", "d"]);
    let b = seed(&store, &other, &["e", "f", "g", "h"]);
    for i in 0..3 {
        repo.set_sheet_pinned(&inbox, &a[i], true).unwrap();
        repo.set_sheet_pinned(&other, &b[i], true).unwrap();
    }
    let copy = repo.duplicate_sheet(&a[0], 15).unwrap();
    assert!(!repo.sheet_summary(&copy).unwrap().pinned);
    repo.transfer_sheet_between_groups(&a[0], &other, 16)
        .unwrap();
    assert!(!repo.sheet_summary(&a[0]).unwrap().pinned);
    assert!(repo.set_sheet_pinned(&inbox, &a[0], true).is_err());
    assert!(matches!(
        repo.set_sheet_pinned(&other, &a[0], true),
        Err(StoreError::SheetPinLimit)
    ));
    repo.set_sheet_pinned(&inbox, &a[3], true).unwrap();
    repo.trash_sheet(&a[1], 17).unwrap();
    assert!(!repo.list_trashed_sheets().unwrap()[0].pinned);
    assert!(repo.set_sheet_pinned(&inbox, &a[1], true).is_err());
    repo.set_sheet_pinned(&inbox, &copy, true).unwrap();
    repo.restore_trashed_sheet(&a[1], 18).unwrap();
    assert!(!repo.sheet_summary(&a[1]).unwrap().pinned);
    repo.set_node_archived(&other, true).unwrap();
    assert!(matches!(
        repo.set_sheet_pinned(&other, &b[1], false),
        Err(StoreError::ReadOnly)
    ));
    assert!(repo.sheet_summary(&b[1]).unwrap().pinned);
}

#[test]
fn old_vault_is_readable_before_upgrading_and_gains_empty_pin_slots() {
    let root = tempfile::tempdir().unwrap();
    let inbox = FolderId("inbox".into());
    let db = {
        let store = WriterStore::open(root.path()).unwrap();
        seed(&store, &inbox, &["a", "b"]);
        store.db_path().to_owned()
    };
    Connection::open(&db)
        .unwrap()
        .execute_batch("DROP TRIGGER clear_departing_sheet_pin; DROP TABLE sheet_pins;")
        .unwrap();
    let old = LibraryRepository::new(&db);
    assert_eq!(order(&old, &inbox), ["a", "b"]);
    let b = NoteId("b".into());
    let store = WriterStore::open(root.path()).unwrap();
    let repo = LibraryRepository::new(store.db_path());
    repo.set_sheet_pinned(&inbox, &b, true).unwrap();
    assert_eq!(order(&old, &inbox), ["b", "a"]);
}

#[test]
fn concurrent_connections_cannot_overbook_a_group() {
    let root = tempfile::tempdir().unwrap();
    let store = WriterStore::open(root.path()).unwrap();
    let repo = LibraryRepository::new(store.db_path());
    let inbox = FolderId("inbox".into());
    let ids = seed(&store, &inbox, &["a", "b", "c", "d", "e", "f"]);
    let barrier = Arc::new(Barrier::new(ids.len()));
    let handles: Vec<_> = ids
        .into_iter()
        .map(|id| {
            let sync = barrier.clone();
            let repo = repo.clone();
            let group = inbox.clone();
            std::thread::spawn(move || {
                sync.wait();
                match repo.set_sheet_pinned(&group, &id, true) {
                    Ok(()) => true,
                    Err(StoreError::SheetPinLimit) => false,
                    Err(e) => panic!("pinning failed: {e}"),
                }
            })
        })
        .collect();
    assert_eq!(
        handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .filter(|&v| v)
            .count(),
        3
    );
    let rows = repo.list_sheets_in_group(&inbox).unwrap();
    assert_eq!(
        rows.iter().map(|r| r.pinned).collect::<Vec<_>>(),
        [true, true, true, false, false, false]
    );
}
