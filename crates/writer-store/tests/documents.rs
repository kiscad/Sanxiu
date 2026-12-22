//! Use only disposable vaults, including when exercising the v1 upgrader.
use rusqlite::{Connection, OpenFlags};
use std::{fs, path::Path};
use tempfile::TempDir;
use writer_core::{
    ByteOffset, EditTransaction, GroupId, InlineObject, ObjectId, ObjectKind, Selection, SheetId,
    SheetSnapshot, SubDocument, TableCell, TextEdit,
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

fn insert(sheet: &SheetSnapshot, text: &str) -> EditTransaction {
    EditTransaction::simple_text(
        sheet,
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
    let tx = insert(&store.load_sheet(&id).unwrap(), "前言\n");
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
    assert_eq!(
        old.source,
        writer_store::backup::BackupSource::BeforeUpgrade
    );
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
    assert_eq!(doc.title, "电路🙂");
    assert!(doc.markdown.contains("脚注内容"));
    assert!(!doc.markdown.contains("私人评论"));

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
    Connection::open(repo.db_path())
        .unwrap()
        .execute_batch("PRAGMA journal_mode=DELETE")
        .unwrap();
    let old_bytes = fs::read(repo.db_path()).unwrap();
    let blocked = dir.path().join("backups");
    fs::write(&blocked, "not a directory").unwrap();
    assert!(WriterStore::open(dir.path()).is_err());
    assert_eq!(fs::read(repo.db_path()).unwrap(), old_bytes);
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
fn migration_rolls_back_ddl_and_projection_if_backfill_fails_after_backup() {
    let (dir, store, repo) = setup();
    let id = add(&store, "a", "# 初稿");
    drop(store);
    as_v1(repo.db_path());
    // Simulate an inconsistent head left by an external utility. This
    // failure happens after publication of a valid SQLite snapshot.
    Connection::open(repo.db_path())
        .unwrap()
        .execute("UPDATE sheets SET head_rev=1 WHERE id='a'", [])
        .unwrap();
    assert!(WriterStore::open(dir.path()).is_err());
    assert_eq!(schema_at(repo.db_path()), 1);
    let backups = BackupManager::new(dir.path().join("backups")).unwrap();
    let list = backups.list_backups().unwrap();
    assert_eq!(list.len(), 1);
    backups.verify_backup(&list[0].id).unwrap();
    let conn = Connection::open(repo.db_path()).unwrap();
    assert!(
        !conn
            .prepare("SELECT 1 FROM sqlite_master WHERE name='note_documents'")
            .unwrap()
            .exists([])
            .unwrap()
    );
    conn.execute("UPDATE sheets SET head_rev=0 WHERE id='a'", [])
        .unwrap();
    let upgraded = WriterStore::open(dir.path()).unwrap();
    assert_eq!(backups.rotate_backups().unwrap(), 0);
    assert_eq!(backups.list_backups().unwrap().len(), 2);
    assert!(backups.verify_backup(&list[0].id).unwrap().is_protected());
    assert_eq!(
        read_document(upgraded.db_path(), &id).unwrap().title,
        "初稿"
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
    let tx = insert(&store.load_sheet(&id).unwrap(), "更新");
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
        "UPDATE sheets SET markup='future' WHERE id='a'",
        "INSERT INTO trash (entity_id,entity_kind,batch_id,deleted_at) VALUES ('a','sheet','batch',1)",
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

#[test]
fn trash_never_retriggers_upgrade_and_restore_recreates_only_final_copies() {
    for stale in [false, true] {
        let (dir, store, repo) = setup();
        let id = add(&store, "gone", "# 留下++私密++");
        if stale {
            // Simulate a legacy copy imported without the cleanup trigger.
            Connection::open(repo.db_path())
                .unwrap()
                .execute_batch(
                    "DROP TRIGGER remove_trashed_note_document;
                 UPDATE note_documents SET format_version=1,markdown='私密';",
                )
                .unwrap();
        }
        repo.trash_sheet(&id, 2).unwrap();
        drop(store);
        if !stale {
            as_v1(repo.db_path());
        }
        let backups = BackupManager::new(dir.path().join("backups")).unwrap();
        for _ in 0..2 {
            let editor = WriterStore::open(dir.path()).unwrap();
            assert_eq!(backups.list_backups().unwrap().len(), 1);
            assert!(read_document(editor.db_path(), &id).is_err());
            assert_eq!(
                Connection::open(repo.db_path())
                    .unwrap()
                    .query_row("SELECT COUNT(*) FROM note_documents", [], |r| r
                        .get::<_, i64>(0))
                    .unwrap(),
                0
            );
        }
        repo.restore_trashed_sheet(&id, 3).unwrap();
        let restored = read_document(repo.db_path(), &id).unwrap();
        assert_eq!(restored.format_version, 3);
        assert_eq!(restored.markdown, "# 留下");
        let editor = WriterStore::open(dir.path()).unwrap();
        assert_eq!(
            editor.load_sheet(&id).unwrap().text_string(),
            "# 留下++私密++"
        );
        assert_eq!(backups.list_backups().unwrap().len(), 1);
    }
}

/// Mimic the first review-mode projection on a v2 vault. It must never be
/// visible to a reader, even while an editor has the write lock for upgrade.
#[test]
fn old_projection_is_rebuilt_from_source_once_even_with_two_editors() {
    let (dir, store, repo) = setup();
    let id = add(&store, "a", "# 公开++隐藏++\n正文");
    let original = store.load_sheet(&id).unwrap();
    drop(store);
    Connection::open(repo.db_path())
        .unwrap()
        .execute(
            "UPDATE note_documents SET format_version=1,markdown='隐藏' WHERE sheet_id='a'",
            [],
        )
        .unwrap();
    assert!(read_document(repo.db_path(), &id).is_err());
    assert!(!dir.path().join("backups").exists());

    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                barrier.wait();
                let editor = WriterStore::open(dir.path()).unwrap();
                let doc = read_document(editor.db_path(), &id).unwrap();
                assert_eq!(doc.format_version, 3);
                assert_eq!(doc.title, "公开");
                assert_eq!(doc.markdown, "# 公开\n正文");
                assert_eq!(
                    original.text_string(),
                    editor.load_sheet(&id).unwrap().text_string()
                );
            });
        }
    });
    let manager = BackupManager::new(dir.path().join("backups")).unwrap();
    let backups = manager.list_backups().unwrap();
    assert_eq!(backups.len(), 1);
    let old = manager.verify_backup(&backups[0].id).unwrap();
    assert!(old.manual_locked);
    assert_eq!(
        old.source,
        writer_store::backup::BackupSource::BeforeUpgrade
    );
    let path = dir
        .path()
        .join("backups")
        .join(old.id)
        .join("library.sqlite");
    assert!(read_document(&path, &id).is_err());
    assert_eq!(
        Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap()
            .query_row(
                "SELECT format_version FROM note_documents WHERE sheet_id='a'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        1
    );
}

#[test]
fn v2_link_comment_leak_is_rebuilt_before_reading() {
    let (dir, store, repo) = setup();
    let source = "# [Example](https://host/a_b) ++private_data++\n_正文 ||private_data||_";
    let id = add(&store, "a", source);
    drop(store);
    Connection::open(repo.db_path())
        .unwrap()
        .execute(
            "UPDATE note_documents SET format_version=2,markdown=?1 WHERE sheet_id='a'",
            [source],
        )
        .unwrap();
    assert!(read_document(repo.db_path(), &id).is_err());
    for _ in 0..2 {
        let editor = WriterStore::open(dir.path()).unwrap();
        let doc = read_document(editor.db_path(), &id).unwrap();
        assert_eq!(doc.format_version, 3);
        assert_eq!(doc.title, "[Example](https://host/a_b)");
        assert_eq!(doc.markdown, "# [Example](https://host/a_b) \n_正文 _");
        assert_eq!(editor.load_sheet(&id).unwrap().text_string(), source);
    }
    let backups = BackupManager::new(dir.path().join("backups")).unwrap();
    let before = backups.list_backups().unwrap();
    assert_eq!(before.len(), 1);
    assert!(backups.verify_backup(&before[0].id).unwrap().is_protected());
}

#[test]
fn reader_sees_one_committed_revision_during_writes() {
    let (_dir, store, repo) = setup();
    let id = add(&store, "a", "读");
    let mut competing = Connection::open(repo.db_path()).unwrap();
    let uncommitted = competing.transaction().unwrap();
    uncommitted
        .execute("UPDATE note_documents SET markdown='未提交'", [])
        .unwrap();
    assert_eq!(read_document(repo.db_path(), &id).unwrap().markdown, "读");
    uncommitted.rollback().unwrap();

    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            barrier.wait();
            for rev in 0..32 {
                let tx = insert(&store.load_sheet(&id).unwrap(), "测");
                store
                    .commit_transaction(id.clone(), tx, rev as i64 + 2)
                    .unwrap();
            }
        });
        barrier.wait();
        for _ in 0..32 {
            let doc = read_document(repo.db_path(), &id).unwrap();
            assert_eq!(
                doc.markdown,
                format!("{}读", "测".repeat(doc.revision as usize))
            );
            assert_eq!(doc.title, doc.markdown);
        }
    });
    assert_eq!(read_document(repo.db_path(), &id).unwrap().revision, 32);
}

#[test]
fn final_copy_preserves_math_tables_and_footnotes_without_review_payloads() {
    let (_dir, store, repo) = setup();
    let id = SheetId("a".into());
    let text = concat!(
        "%%私密行\n",
        "#电路🙂++私密短评++\n",
        "- **电压++私密重叠++** ||私密已删|| ::重点::\n",
        "{标注}(fn) [资料] ![旧描述]\n",
        "$$x$$\n",
        "(tbl)\n",
        "++(fn)++\n",
        "```rust\n++代码++\n```\n",
        "'''text\n```\n'''\n",
        "'' 代码\n",
        "行内 `||字面代码||`",
    );
    let mut note = SheetSnapshot::new(id.clone(), GroupId("inbox".into()), text);
    let object = |anchor: &str, kind| {
        let start = text.find(anchor).unwrap();
        InlineObject {
            id: ObjectId::generate(),
            start: ByteOffset(start),
            end: ByteOffset(start + anchor.len()),
            kind,
        }
    };
    note.objects = vec![
        object(
            "{标注}",
            ObjectKind::Annotation {
                note: SubDocument::new("私密批注"),
            },
        ),
        object(
            "(fn)",
            ObjectKind::Footnote {
                body: SubDocument::new("脚注++私密短评++\n%%私密行"),
            },
        ),
        object(
            "[资料]",
            ObjectKind::Link {
                url: Some("https://example.org/".into()),
                target_heading: None,
                fallback_label: "私密旧数据".into(),
            },
        ),
        object(
            "![旧描述]",
            ObjectKind::Image {
                asset: Some(writer_core::AssetHash("私密资源ID".into())),
                caption: "图片说明||私密旧图||".into(),
            },
        ),
        object(
            "$$x$$",
            ObjectKind::Equation {
                latex: "U=IR".into(),
                is_block: true,
            },
        ),
        object(
            "(tbl)",
            ObjectKind::Table {
                caption: "标题++私密标题++".into(),
                rows: vec![
                    vec![TableCell::value("量"), TableCell::value("单位")],
                    vec![
                        TableCell::value("a|b++私密表格++"),
                        TableCell::placeholder("私密示例"),
                    ],
                    vec![TableCell::placeholder("私密占位")],
                ],
            },
        ),
    ];
    let start = text.rfind("(fn)").unwrap();
    note.objects.push(InlineObject {
        id: ObjectId::generate(),
        start: ByteOffset(start),
        end: ByteOffset(start + 4),
        kind: ObjectKind::Footnote {
            body: SubDocument::new("私密脚注"),
        },
    });
    store.create_sheet(note, 1).unwrap();
    let doc = read_document(repo.db_path(), &id).unwrap();
    assert_eq!(doc.title, "电路🙂");
    assert!(!serde_json::to_string(&doc).unwrap().contains("私密"));
    assert!(doc.markdown.starts_with("# 电路🙂\n- **电压**  ==重点=="));
    for expected in [
        "标注[^1]",
        "[^1]: 脚注",
        "[资料](https://example.org/)",
        "〔图片〕图片说明",
        "$$U=IR$$",
        "| 量 | 单位 |\n| --- | --- |\n| a\\|b |  |\n\n标题",
        "```rust\n++代码++\n```",
        "\n````text\n```\n````\n",
        "\n```\n代码\n```\n",
        "行内 `||字面代码||`",
    ] {
        assert!(
            doc.markdown.contains(expected),
            "missing {expected:?} in {:?}",
            doc.markdown
        );
    }
    assert_eq!(store.load_sheet(&id).unwrap().text_string(), text);
    assert!(!doc.markdown.contains("旧描述"));
    assert!(!doc.markdown.contains("[^2]"));
}
