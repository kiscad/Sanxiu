use writer_core::{
    ByteOffset, EditTransaction, GroupId, Selection, SheetId, SheetSnapshot, TextEdit,
};
use writer_store::{
    drive::{MAX_BUNDLE_BYTES, VaultBundle},
    library::LibraryRepository,
    note_links::NoteLink,
    writer_queue::WriterStore,
};
fn make(store: &WriterStore, id: &str, text: &str, created: i64) -> SheetId {
    let id = SheetId(id.into());
    store
        .create_sheet(
            SheetSnapshot::new(id.clone(), GroupId("inbox".into()), text),
            created,
        )
        .unwrap();
    id
}

#[test]
fn links_and_backlinks_follow_current_identity_across_rename_move_trash_and_handoff() {
    let root = tempfile::tempdir().unwrap();
    let a = WriterStore::open(root.path().join("a")).unwrap();
    let repo = LibraryRepository::new(a.db_path());
    let target = make(&a, "old-id", "Original", 10);
    let keyed = NoteLink::for_sheet(&repo.sheet_summary(&target).unwrap());
    let link = keyed.uri();
    let source = make(
        &a,
        "source",
        &format!("Hello [note]({link}) [twice]({link})"),
        12,
    );
    make(
        &a,
        "ignored",
        &format!("`[example]({link})`\n```\n[code]({link})\n```"),
        13,
    );
    assert!(NoteLink::parse("writer-local://sheet/target?append=bad").is_none());
    assert_eq!(repo.note_relations(&target).unwrap().incoming.len(), 1);
    assert_eq!(repo.note_relations(&source).unwrap().outgoing.len(), 1);
    let snap = a.load_sheet(&target).unwrap();
    let tx = EditTransaction::simple_text(
        &snap,
        TextEdit::replace(ByteOffset(0), ByteOffset(snap.len_bytes()), "# Renamed"),
        Selection::default(),
        Selection::default(),
        false,
        "rename",
    );
    a.commit_transaction(target.clone(), tx, 15).unwrap();
    let group = repo
        .create_group(GroupId("test".into()), "Group", None)
        .unwrap();
    repo.transfer_sheet_between_groups(&target, &group.id, 17)
        .unwrap();
    assert_eq!(repo.resolve_note_link(&keyed).unwrap().group_id, group.id);
    assert_eq!(
        repo.note_relations(&source).unwrap().outgoing[0]
            .title
            .as_deref(),
        Some("Renamed")
    );
    repo.trash_sheet(&source, 19).unwrap();
    assert!(repo.note_relations(&target).unwrap().incoming.is_empty());
    repo.restore_trashed_sheet(&source, 21).unwrap();
    repo.trash_sheet(&target, 22).unwrap();
    assert!(repo.resolve_note_link(&keyed).is_err());
    assert!(
        repo.note_relations(&source).unwrap().outgoing[0]
            .title
            .is_none()
    );
    repo.restore_trashed_sheet(&target, 23).unwrap();
    let pack = root.path().join("handoff");
    VaultBundle::create(&a, &pack, 24).unwrap();
    let b = VaultBundle::restore(&pack, root.path().join("b"), MAX_BUNDLE_BYTES).unwrap();
    let other = LibraryRepository::new(b.db_path());
    assert_eq!(
        other.note_relations(&target).unwrap().incoming[0].link.id,
        source
    );
    assert_eq!(
        other.note_relations(&source).unwrap().outgoing[0].link,
        keyed
    );
    let c = WriterStore::open(root.path().join("c")).unwrap();
    let different = LibraryRepository::new(c.db_path());
    make(&c, "different", "# Renamed", 10);
    assert!(different.resolve_note_link(&keyed).is_err());
    make(&c, "old-id", "# Renamed", 26);
    assert!(different.resolve_note_link(&keyed).is_err());
}
