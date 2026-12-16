//! Use only disposable vaults, including when exercising the v1 upgrader.
use rusqlite::{Connection, OpenFlags};
use std::{fs, path::Path};
use tempfile::TempDir;
use writer_core::{
    ByteOffset, EditTransaction, GroupId, InlineObject, ObjectId, ObjectKind, Revision, Selection,
    SheetId, SheetSnapshot, SubDocument, TextEdit,
};
use writer_store::{
    assets::AssetStore,
    backup::BackupManager,
    documents::read_document,
    library::LibraryRepository,
    schema::CURRENT_SCHEMA_VERSION,
    writer_queue::{FaultInjector, WriterStore},
};

fn setup() -> (TempDir, WriterStore, LibraryRepository) {
    let dir = TempDir::new().unwrap();
    let store = WriterStore::open(dir.path()).unwrap();
    let repo = LibraryRepository::new(store.db_path());
    (dir, store, repo)
}

fn add(store: &WriterStore, name: &str, text: &str) -> SheetId {
    let id = SheetId(name.to_owned());
    let mut note = SheetSnapshot::new(id.clone(), GroupId("inbox".into()), text);
    if let Some(start) = text.find("(fn)") {
        note.objects.push(InlineObject {
            id: ObjectId::generate(),
            start: ByteOffset(start),
            end: ByteOffset(start + 4),
            kind: ObjectKind::Footnote {
                body: SubDocument::new("脚注内容"),
            },
        });
    }
    store.create_sheet(note, 1).unwrap();
    id
}

fn insert(text: &str) -> EditTransaction {
    EditTransaction::simple_text(
        Revision(0),
        TextEdit::insert(ByteOffset(0), text),
        Selection::caret(ByteOffset(0)),
        Selection::caret(ByteOffset(text.len())),
        false,
        "insert",
    )
}

fn as_v1(path: &Path) {
    Connection::open(path)
        .unwrap()
        .execute_batch(
            "DROP TRIGGER remove_trashed_note_document;
             DROP TABLE note_documents;
             UPDATE schema_meta SET value='1' WHERE key='schema_version';",
        )
        .unwrap();
}

fn schema_at(path: &Path) -> i64 {
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .unwrap()
        .query_row(
            "SELECT CAST(value AS INTEGER) FROM schema_meta WHERE key='schema_version'",
            [],
            |r| r.get(0),
        )
        .unwrap()
}

#[test]
fn v1_upgrades_once_with_verified_locked_backup_without_changing_editor_bytes() {
    let (dir, store, repo) = setup();
    let id = add(&store, "one", "# 电路🙂\n中文(fn)\n++私人评论++");
    let original = store.load_sheet(&id).unwrap();
    let version = store.create_version(&id, "original", 2).unwrap();
    let tx = insert("前言\n");
    store.commit_transaction(id.clone(), tx, 3).unwrap();
    let current = store.load_sheet(&id).unwrap();
    let image = store.assets().write_blob(b"test image").unwrap();
    AssetStore::register_asset_ref(
        &Connection::open(repo.db_path()).unwrap(),
        &image,
        "image/png",
        10,
        "sample.png",
        "sheet",
        &id.0,
        "inline",
        4,
    )
    .unwrap();
    drop(store);
    as_v1(repo.db_path());

    assert!(read_document(repo.db_path(), &id).is_err());
    assert_eq!(schema_at(repo.db_path()), 1);
    assert!(!dir.path().join("backups").exists());
    let upgraded = WriterStore::open(dir.path()).unwrap();
    assert!(!upgraded.is_new_library());
    assert_eq!(schema_at(repo.db_path()), CURRENT_SCHEMA_VERSION);
    let backups = BackupManager::new(dir.path().join("backups")).unwrap();
    let list = backups.list_backups().unwrap();
    assert_eq!(list.len(), 1);
    let old = backups.verify_backup(&list[0].id).unwrap();
    assert!(old.manual_locked);
    assert_eq!(old.assets, vec![image.0]);
    let backup_db = dir
        .path()
        .join("backups")
        .join(&old.id)
        .join("library.sqlite");
    assert_eq!(schema_at(&backup_db), 1);
    let copy = upgraded.load_sheet(&id).unwrap();
    assert_eq!(copy.rev, current.rev);
    assert_eq!(copy.objects, current.objects);
    assert_eq!(copy.text_string(), current.text_string());
    let doc = read_document(upgraded.db_path(), &id).unwrap();
    assert_eq!(doc.revision, 1);
    assert!(doc.markdown.contains("脚注内容"));
    assert!(doc.markdown.contains("**评论**　私人评论"));

    // Verify both that the original version restores and that its new reading
    // copy belongs to the newly assigned revision.
    let restored = upgraded.restore_version(&id, &version, 5).unwrap();
    assert_eq!(restored.text_string(), original.text_string());
    let restored_doc = read_document(repo.db_path(), &id).unwrap();
    assert_eq!(restored_doc.revision, 2);
    assert!(!restored_doc.markdown.contains("前言"));
    drop(upgraded);
    let reopened = WriterStore::open(dir.path()).unwrap();
    assert_eq!(
        read_document(reopened.db_path(), &id).unwrap(),
        restored_doc
    );
    assert_eq!(backups.list_backups().unwrap().len(), 1);

    // Restoring a v1 snapshot into a clean directory upgrades the copy only.
    let recovered = backups
        .restore_full_library(&old.id, dir.path().join("copy"))
        .unwrap();
    assert_eq!(read_document(recovered.db_path(), &id).unwrap(), doc);
    assert_eq!(schema_at(&backup_db), 1);
    backups.verify_backup(&old.id).unwrap();
}

#[test]
fn failed_preflight_never_advances_the_old_schema() {
    let (dir, store, repo) = setup();
    let id = add(&store, "a", "好");
    drop(store);
    as_v1(repo.db_path());
    let blocked = dir.path().join("backups");
    fs::write(&blocked, "not a directory").unwrap();
    assert!(WriterStore::open(dir.path()).is_err());
    assert_eq!(schema_at(repo.db_path()), 1);
    assert!(read_document(repo.db_path(), &id).is_err());
    fs::remove_file(blocked).unwrap();
    let store = WriterStore::open(dir.path()).unwrap();
    assert_eq!(
        read_document(store.db_path(), &id).unwrap().markdown.trim(),
        "好"
    );
}

#[test]
fn read_is_exact_per_vault_even_for_glued_notes_and_tag_only_changes() {
    let (_dir, store, repo) = setup();
    let left = add(&store, "same", "# 只读\n第一篇");
    let right = add(&store, "right", "不能展开相邻文稿");
    store.glue_sheets(&[left.clone(), right.clone()]).unwrap();
    let before = read_document(repo.db_path(), &left).unwrap();
    assert_eq!(before.title, "只读");
    assert_eq!(before.kind, "note");
    assert_eq!(before.id, left.0);
    assert!(!before.markdown.contains("相邻"));
    repo.add_keyword_to_sheet("notes", &right, "别篇标签", "#abcdef")
        .unwrap();
    repo.add_keyword_to_sheet("notes", &left, "电路", "#abcdef")
        .unwrap();
    let tagged = read_document(repo.db_path(), &left).unwrap();
    assert_eq!(tagged.tags, ["电路"]);
    assert_eq!(tagged.revision, before.revision);
    let (_other_dir, other, _) = setup();
    add(&other, "same", "# 另一文库");
    assert_eq!(
        read_document(other.db_path(), &left).unwrap().title,
        "另一文库"
    );
    repo.trash_sheet(&left, 2).unwrap();
    assert!(read_document(repo.db_path(), &left).is_err());
    repo.restore_trashed_sheet(&left, 3).unwrap();
    assert_eq!(read_document(repo.db_path(), &left).unwrap(), tagged);
    let (a, b, _) = store.split_sheet(&left, "# 只读\n".len(), true, 4).unwrap();
    assert!(
        !read_document(repo.db_path(), &a.id)
            .unwrap()
            .markdown
            .contains("第一篇")
    );
    assert_eq!(
        read_document(repo.db_path(), &b.id)
            .unwrap()
            .markdown
            .trim(),
        "第一篇"
    );
    store.merge_sheets(&a.id, &b.id, "", 5).unwrap();
    assert!(read_document(repo.db_path(), &b.id).is_err());
    assert_eq!(
        read_document(repo.db_path(), &left).unwrap().markdown,
        before.markdown
    );
}

#[test]
fn rollback_and_retry_keep_document_and_editor_in_one_commit() {
    let (_dir, store, repo) = setup();
    let id = add(&store, "fault", "正文");
    let original = read_document(repo.db_path(), &id).unwrap();
    let tx = insert("更新");
    store.set_faults(FaultInjector {
        fail_before_commit: true,
        ..Default::default()
    });
    assert!(store.commit_transaction(id.clone(), tx.clone(), 2).is_err());
    assert_eq!(read_document(repo.db_path(), &id).unwrap(), original);
    store.set_faults(FaultInjector {
        fail_after_commit_before_ack: true,
        ..Default::default()
    });
    assert!(store.commit_transaction(id.clone(), tx.clone(), 3).is_err());
    let committed = read_document(repo.db_path(), &id).unwrap();
    assert_eq!(committed.markdown.trim(), "更新正文");
    assert_eq!(committed.revision, 1);
    store.set_faults(Default::default());
    store.commit_transaction(id.clone(), tx, 4).unwrap();
    assert_eq!(read_document(repo.db_path(), &id).unwrap(), committed);
}

#[test]
fn reader_never_creates_migrates_repairs_or_uses_a_stale_copy() {
    let dir = TempDir::new().unwrap();
    let missing = dir.path().join("missing.sqlite");
    assert!(read_document(&missing, &SheetId("a".into())).is_err());
    assert!(!missing.exists());
    for damage in [
        "UPDATE schema_meta SET value='99' WHERE key='schema_version'",
        "UPDATE schema_meta SET value='1' WHERE key='schema_version'",
        "UPDATE sheets SET head_rev=7 WHERE id='a'",
        "UPDATE checkpoints SET source='坏' WHERE sheet_id='a'",
        "UPDATE checkpoints SET objects_json='{}' WHERE sheet_id='a'",
        "UPDATE checkpoints SET checksum='坏' WHERE sheet_id='a'",
        "UPDATE note_documents SET format_version=99 WHERE sheet_id='a'",
        "UPDATE note_documents SET markdown='坏' WHERE sheet_id='a'",
        "UPDATE note_documents SET metadata_json='{}' WHERE sheet_id='a'",
        "UPDATE note_documents SET rev=7 WHERE sheet_id='a'",
        "DELETE FROM note_documents WHERE sheet_id='a'",
    ] {
        let (_dir, store, repo) = setup();
        let id = add(&store, "a", "# 原文");
        let other = add(&store, "b", "仍然可读");
        let conn = Connection::open(repo.db_path()).unwrap();
        conn.execute(damage, []).unwrap();
        let version = schema_at(repo.db_path());
        let changes: i64 = conn
            .query_row("PRAGMA data_version", [], |r| r.get(0))
            .unwrap();
        assert!(read_document(repo.db_path(), &id).is_err(), "{damage}");
        assert_eq!(schema_at(repo.db_path()), version);
        assert_eq!(
            conn.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            changes
        );
        if version == CURRENT_SCHEMA_VERSION {
            assert!(read_document(repo.db_path(), &other).is_ok());
        }
    }
}
