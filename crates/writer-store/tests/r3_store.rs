//! R3 storage regressions. Every case uses a fresh, isolated temporary vault.
use rusqlite::Connection;
use tempfile::TempDir;
use writer_core::{
    ByteOffset, EditTransaction, GroupId, InlineObject, ObjectId, ObjectKind, Revision, Selection,
    SheetId, SheetSnapshot, SubDocument, TextEdit,
};
use writer_store::{
    assets::AssetStore,
    backup::BackupManager,
    library::LibraryRepository,
    writer_queue::{FaultInjector, WriterStore},
};

fn setup() -> (TempDir, WriterStore, LibraryRepository) {
    let dir = TempDir::new().unwrap();
    let store = WriterStore::open(dir.path()).unwrap();
    let repo = LibraryRepository::new(store.db_path());
    (dir, store, repo)
}
fn add(store: &WriterStore, group: &str, name: &str, body: &str, ts: i64) -> SheetId {
    let id = SheetId(name.into());
    let mut s = SheetSnapshot::new(id.clone(), GroupId(group.into()), body);
    if let Some(i) = body.find("(fn)") {
        s.objects.push(InlineObject {
            id: ObjectId::generate(),
            start: ByteOffset(i),
            end: ByteOffset(i + 4),
            kind: ObjectKind::Footnote {
                body: SubDocument::new("海图"),
            },
        });
    }
    store.create_sheet(s, ts).unwrap();
    id
}
fn insert(sheet: &SheetSnapshot, text: &str) -> EditTransaction {
    EditTransaction::simple_text(
        sheet,
        TextEdit::insert(ByteOffset(0), text),
        Selection::caret(ByteOffset(0)),
        Selection::caret(ByteOffset(text.len())),
        false,
        "prepend",
    )
}

#[test]
fn disk_full_blocks_following_writes_until_idempotent_retry() {
    let (dir, store, _) = setup();
    let id = add(&store, "inbox", "a", "ab", 1);
    let other = add(&store, "inbox", "b", "ok", 1);
    let initial = store.load_sheet(&id).unwrap();
    let x = insert(&initial, "X");
    let expected = writer_core::apply_transaction(&initial, &x).unwrap().0;
    let y = insert(&expected, "Y");
    store.set_faults(FaultInjector {
        simulate_disk_full: true,
        ..Default::default()
    });
    let first = store
        .commit_transaction_async(id.clone(), x.clone(), 2)
        .unwrap();
    assert_eq!(first.sheet_id, id);
    assert_eq!(first.tx_id, x.id.0);
    assert!(
        first
            .wait()
            .unwrap_err()
            .to_string()
            .contains("simulated_disk_full")
    );
    store.set_faults(FaultInjector::default());
    let dependent = store
        .commit_transaction_async(id.clone(), y.clone(), 3)
        .unwrap();
    let gap = store
        .commit_transaction_async(id.clone(), insert(&initial, "Z"), 4)
        .unwrap();
    assert!(dependent.wait().is_err());
    assert!(gap.wait().is_err());
    assert!(store.flush().is_err());
    assert!(store.merge_sheets(&id, &other, " ", 5).is_err());
    assert_eq!(store.load_sheet(&id).unwrap().text_string(), "ab");
    let success = store
        .commit_transaction_async(
            other.clone(),
            insert(&store.load_sheet(&other).unwrap(), "!"),
            6,
        )
        .unwrap();
    assert_eq!(success.wait().unwrap().rev, Revision(1));
    let first = store
        .commit_transaction_async(id.clone(), x.clone(), 7)
        .unwrap();
    let second = store.commit_transaction_async(id.clone(), y, 8).unwrap();
    store.flush().unwrap();
    assert_eq!(first.try_result().unwrap().unwrap().rev, Revision(1));
    assert_eq!(second.wait().unwrap().rev, Revision(2));
    assert_eq!(
        store.commit_transaction(id.clone(), x, 9).unwrap().rev,
        Revision(1)
    );
    drop(store);
    let reopened = WriterStore::open(dir.path()).unwrap();
    assert_eq!(reopened.load_sheet(&id).unwrap().text_string(), "YXab");
}

#[test]
fn backup_and_export_wait_for_queued_transactions() {
    let (dir, store, repo) = setup();
    let id = add(&store, "inbox", "a", "original", 1);
    let mgr = BackupManager::new(dir.path().join("snapshots")).unwrap();
    let lock = Connection::open(store.db_path()).unwrap();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    let pending = store
        .commit_transaction_async(id.clone(), insert(&store.load_sheet(&id).unwrap(), "X"), 2)
        .unwrap();
    assert!(pending.try_result().is_none());
    let (backup_id, body) = std::thread::scope(|s| {
        let job = s.spawn(|| {
            let backup = mgr.create_backup(&store, 3, true).unwrap();
            store.flush().unwrap();
            let body = repo.load_for_export(std::slice::from_ref(&id)).unwrap();
            (backup.id, body[0].text_string())
        });
        lock.execute_batch("ROLLBACK").unwrap();
        job.join().unwrap()
    });
    assert_eq!(pending.wait().unwrap().rev, Revision(1));
    assert_eq!(body, "Xoriginal");
    assert_eq!(
        mgr.restore_sheet_as_copy(&backup_id, &id, GroupId("inbox".into()))
            .unwrap()
            .text_string(),
        body
    );
}

#[test]
fn put_back_after_merge_must_be_editable() {
    let (_dir, store, repo) = setup();
    let a = add(&store, "chapter", "a", "A", 1);
    let b = add(&store, "chapter", "b", "B(fn)", 2);
    let merged = store.merge_sheets(&a, &b, "\n\n", 3).unwrap();
    let gid = repo.restore_trashed_sheet(&b, 4).unwrap();
    let edit = store.commit_transaction(b.clone(), insert(&store.load_sheet(&b).unwrap(), "X"), 5);
    eprintln!("put back to {gid:?}, edit: {edit:?}");
    edit.unwrap();
    assert_eq!(gid.0, "chapter");
    assert_eq!(store.load_sheet(&b).unwrap().text_string(), "XB(fn)");
    assert_eq!(
        store.load_sheet(&a).unwrap().text_string(),
        merged.text_string()
    );
}
#[test]
fn version_restore_after_split_must_not_conflict_with_moved_object() {
    let (_dir, store, _) = setup();
    let a = add(&store, "inbox", "a", "A(fn)", 1);
    let v = store.create_version(&a, "before", 2).unwrap();
    let (_, right, _) = store.split_sheet(&a, 1, true, 3).unwrap();
    // Preserve the existing version without generating a second one on split.
    assert_eq!(
        LibraryRepository::new(store.db_path())
            .list_versions(&a)
            .unwrap()
            .len(),
        1
    );
    let before = store.restore_version(&a, &v, 4).unwrap();
    assert_eq!(before.text_string(), "A(fn)");
    assert_ne!(
        before.objects[0].id,
        store.load_sheet(&right.id).unwrap().objects[0].id
    );
}
#[test]
fn copy_to_templates_must_be_editable() {
    let (_dir, store, repo) = setup();
    let p = repo.create_project(GroupId("p".into()), "P").unwrap();
    let a = add(&store, &p.main_group_id.0, "a", "A(fn)", 1);
    let b = repo
        .transfer_sheet_between_groups(&a, &p.templates_group_id, 2)
        .unwrap();
    store
        .commit_transaction(b.clone(), insert(&store.load_sheet(&b).unwrap(), "X"), 3)
        .unwrap();
    assert_eq!(store.load_sheet(&b).unwrap().text_string(), "XA(fn)");
    assert_eq!(store.load_sheet(&a).unwrap().text_string(), "A(fn)");
}

#[test]
fn split_in_manual_order_must_keep_halves_adjacent() {
    let (_dir, store, repo) = setup();
    let a = add(&store, "inbox", "a", "AB", 1);
    let _c = add(&store, "inbox", "c", "C", 2);
    store.split_sheet(&a, 1, true, 3).unwrap();
    let rows = repo.list_sheets_in_group(&GroupId("inbox".into())).unwrap();
    let titles: Vec<_> = rows.iter().map(|r| r.title.as_str()).collect();
    assert_eq!(titles, ["A", "B", "C"]);
}
#[test]
fn split_again_must_extend_the_chain() {
    let (_dir, store, _) = setup();
    let a = add(&store, "inbox", "a", "ABC", 1);
    let (_, bc, chain) = store.split_sheet(&a, 1, true, 2).unwrap();
    let (_, c, _) = store.split_sheet(&bc.id, 1, true, 3).unwrap();
    assert_eq!(
        store.list_glued_sheets(&chain.unwrap()).unwrap(),
        vec![a, bc.id, c.id]
    );
}
#[test]
fn archived_group_must_reject_merge() {
    let (_dir, store, repo) = setup();
    let a = add(&store, "chapter", "a", "A", 1);
    let b = add(&store, "chapter", "b", "B", 2);
    repo.set_node_archived(&GroupId("chapter".into()), true)
        .unwrap();
    let result = store.merge_sheets(&a, &b, "\n\n", 3);
    assert!(
        result.is_err(),
        "merged in archive: {:?}",
        result.map(|s| s.text_string())
    );
}
#[test]
fn newer_schema_must_prevent_repository_writes() {
    let (dir, store, repo) = setup();
    let a = add(&store, "inbox", "a", "A", 1);
    drop(store);
    let conn = Connection::open(repo.db_path()).unwrap();
    conn.execute(
        "UPDATE schema_meta SET value='9999' WHERE key='schema_version'",
        [],
    )
    .unwrap();
    drop(conn);
    let reopened = WriterStore::open(dir.path()).unwrap();
    assert!(reopened.is_read_only());
    let fresh_repo = LibraryRepository::new(reopened.db_path());
    assert!(
        fresh_repo.trash_sheet(&a, 2).is_err(),
        "read-only store allowed trash via repository"
    );
}
#[test]
fn corrupted_asset_must_fail_before_backup_is_published() {
    let (dir, store, _) = setup();
    let a = add(&store, "inbox", "a", "A", 1);
    let blob = store.assets().write_blob(b"test").unwrap();
    let conn = Connection::open(store.db_path()).unwrap();
    AssetStore::register_asset_ref(
        &conn,
        &blob,
        "text/plain",
        4,
        "test.txt",
        "sheet",
        &a.0,
        "media",
        2,
    )
    .unwrap();
    drop(conn);
    std::fs::write(store.assets().path_for(&blob.0), b"oops").unwrap();
    let mgr = BackupManager::new(dir.path().join("backups")).unwrap();
    if let Ok(snap) = mgr.create_backup(&store, 3, true) {
        panic!(
            "published corrupt backup, verification: {:?}",
            mgr.verify_backup(&snap.id)
        );
    }
    assert!(mgr.list_backups().unwrap().is_empty());
}
#[test]
fn duplicate_project_must_include_nested_groups() {
    let (_dir, store, repo) = setup();
    let p = repo.create_project(GroupId("p".into()), "P").unwrap();
    let nested = repo
        .create_group(GroupId("nested".into()), "child", Some(p.main_group_id))
        .unwrap();
    let a = add(&store, &nested.id.0, "a", "A(fn)", 1);
    let (_, map) = repo.duplicate_project(&p.project_id, "P2", 2).unwrap();
    assert!(
        map.contains_key(&a),
        "missing sheet, copied {} sheets",
        map.len()
    );
}

#[test]
fn group_merge_succeeds_or_leaves_all_rows_untouched() {
    let (_dir, store, repo) = setup();
    let a = add(&store, "inbox", "a", "aa", 1);
    let b = add(&store, "inbox", "b", "bb", 2);
    let c = add(&store, "other", "c", "cc", 3);
    let ids = [a.clone(), b.clone(), c.clone()];
    assert!(store.merge_many(&ids, "\n\n", 4).is_err());
    assert!(repo.list_trashed_sheets().unwrap().is_empty());
    assert_eq!(store.load_sheet(&a).unwrap().rev, Revision(0));
    repo.transfer_sheet_between_groups(&c, &GroupId("inbox".into()), 5)
        .unwrap();
    store.set_faults(FaultInjector {
        fail_before_commit: true,
        ..Default::default()
    });
    assert!(store.merge_many(&ids, "\n\n", 6).is_err());
    assert!(repo.list_trashed_sheets().unwrap().is_empty());
    assert_eq!(store.load_sheet(&a).unwrap().rev, Revision(0));
    store.set_faults(FaultInjector::default());
    let merged = store.merge_many(&ids, "\n\n", 7).unwrap();
    assert_eq!(merged.text_string(), "aa\n\nbb\n\ncc");
    assert_eq!(merged.rev, Revision(1));
    assert!(repo.list_versions(&a).unwrap().is_empty());
    assert_eq!(repo.list_trashed_sheets().unwrap().len(), 2);
}

#[test]
fn project_seed_rolls_back_and_duplicate_preserves_layout() {
    let (_dir, store, repo) = setup();
    let pid = GroupId("p".into());
    let seeds = [
        ("main", "text"),
        ("pending", "idea"),
        ("templates", "model"),
    ];
    store.set_faults(FaultInjector {
        fail_before_commit: true,
        ..Default::default()
    });
    assert!(
        store
            .create_seeded_project(pid.clone(), "P", &seeds, 1)
            .is_err()
    );
    assert!(repo.list_projects().unwrap().is_empty());
    assert!(repo.list_all_sheet_summaries().unwrap().is_empty());
    store.set_faults(FaultInjector::default());
    let layout = store
        .create_seeded_project(pid.clone(), "P", &seeds, 1)
        .unwrap();
    assert_eq!(repo.project_layout(&pid).unwrap(), layout);
    let (copy, map) = repo.duplicate_project(&pid, "P2", 2).unwrap();
    assert_eq!(map.len(), 3);
    let newer = repo.project_layout(&copy).unwrap();
    assert_ne!(layout.main_group_id, newer.main_group_id);
    assert_eq!(
        repo.list_sheets_in_group(&newer.pending_group_id).unwrap()[0].title,
        "idea"
    );
}

#[test]
fn reordering_filtered_rows_keeps_hidden_positions_and_glue_members_survive() {
    let (_dir, store, repo) = setup();
    let group = GroupId("inbox".into());
    let a = add(&store, "inbox", "a", "redapple", 1);
    let b = add(&store, "inbox", "b", "secret", 2);
    let c = add(&store, "inbox", "c", "redwood", 3);
    let order = || {
        repo.list_sheets_in_group(&group)
            .unwrap()
            .into_iter()
            .map(|s| s.id)
            .collect::<Vec<_>>()
    };
    repo.reorder_sheets(&group, &[c.clone(), a.clone()])
        .unwrap();
    assert_eq!(order(), [c.clone(), b.clone(), a.clone()]);
    let chain = store.glue_sheets(&[c.clone(), a.clone()]).unwrap();
    assert_eq!(order(), [c.clone(), a.clone(), b.clone()]);
    assert!(store.glue_sheets(&[c.clone(), b.clone()]).is_err());
    assert_eq!(store.list_glued_sheets(&chain).unwrap(), vec![c.clone(), a]);
    store.unglue_sheet(&c).unwrap();
    assert!(repo.list_all_glued_chains().unwrap().is_empty());
    assert!(repo.trash_sheets(&[b.clone(), b.clone()], 4).is_err());
    assert!(repo.list_trashed_sheets().unwrap().is_empty());
}

#[test]
fn index_is_live_and_rebuilt_for_older_vaults() {
    use writer_store::library::SearchScope;
    let (dir, store, repo) = setup();
    let a = add(
        &store,
        "inbox",
        "a",
        "# 彩虹\n\nFirst\n\nSecond\n\nThe Road",
        1,
    );
    let b = add(&store, "inbox", "b", "The road", 2);
    assert_eq!(repo.quick_open("The Road", 1).unwrap()[0].sheet_id, b);
    assert_eq!(
        repo.search_sheets("road", SearchScope::All).unwrap().len(),
        2
    );
    assert_eq!(
        repo.search_sheets("ROAD", SearchScope::Title)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        repo.search_sheets("彩", SearchScope::Title).unwrap().len(),
        1
    );
    repo.add_keyword_to_sheet("notes", &a, "Draft", "gray")
        .unwrap();
    assert_eq!(
        repo.search_sheets("draft", SearchScope::Keywords)
            .unwrap()
            .len(),
        1
    );
    repo.remove_keyword_from_sheet(&a, "Draft").unwrap();
    assert!(
        repo.search_sheets("draft", SearchScope::Keywords)
            .unwrap()
            .is_empty()
    );
    store
        .commit_transaction(
            a.clone(),
            insert(&store.load_sheet(&a).unwrap(), "# New Title\n"),
            3,
        )
        .unwrap();
    assert_eq!(repo.sheet_summary(&a).unwrap().title, "New Title");
    drop(store);
    let conn = Connection::open(repo.db_path()).unwrap();
    conn.execute_batch("DROP TABLE sheet_index").unwrap();
    drop(conn);
    let store = WriterStore::open(dir.path()).unwrap();
    assert_eq!(repo.sheet_summary(&a).unwrap().title, "New Title");
    assert_eq!(repo.quick_open("The Road", 50).unwrap().len(), 2);
    assert_eq!(store.load_sheet(&a).unwrap().rev, Revision(1));
}

#[test]
fn corrupt_checkpoint_does_not_publish_or_overwrite_last_backup() {
    let (dir, store, repo) = setup();
    let a = add(&store, "inbox", "a", "Good", 1);
    let b = add(&store, "inbox", "b", "Damaged", 2);
    let root = dir.path().join("backups");
    let mgr = BackupManager::new(&root).unwrap();
    let original = mgr.create_backup(&store, 1, false).unwrap();
    let conn = Connection::open(repo.db_path()).unwrap();
    conn.execute(
        "UPDATE checkpoints SET checksum='broken' WHERE sheet_id=?1",
        [&b.0],
    )
    .unwrap();
    assert!(mgr.create_backup(&store, 2, false).is_err());
    mgr.verify_backup(&original.id).unwrap();
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
    assert_eq!(repo.load_for_export(&[a]).unwrap()[0].text_string(), "Good");
    assert!(repo.load_for_export(&[b]).is_err());
    assert!(mgr.restore_full_library(&original.id, dir.path()).is_err());
}

#[test]
fn recovery_does_not_overwrite_incompatible_settings() {
    use writer_store::preferences::WriterPreferences;
    let root = TempDir::new().unwrap();
    let f = WriterPreferences::file_path(root.path());
    for invalid in [
        r#"{"schema_version":99,"unknown":true}"#,
        r#"{"theme":"dark""#,
    ] {
        std::fs::write(&f, invalid).unwrap();
        assert!(WriterPreferences::try_load_from_vault(root.path()).is_err());
        assert!(
            WriterPreferences::default()
                .save_to_vault(root.path())
                .is_err()
        );
        assert_eq!(std::fs::read_to_string(&f).unwrap(), invalid);
    }
    std::fs::write(&f, r#"{"schema_version":1,"unknown":true}"#).unwrap();
    WriterPreferences::default()
        .save_to_vault(root.path())
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(f).unwrap()).unwrap();
    assert_eq!(v["unknown"], true);
}

#[test]
fn emptied_library_is_not_seeded_and_inspection_is_read_only() {
    let (dir, store, repo) = setup();
    assert!(store.is_new_library());
    assert_eq!(repo.inspect_sheet_count().unwrap(), 0);
    let a = add(&store, "inbox", "a", "A", 1);
    repo.trash_sheet(&a, 2).unwrap();
    assert_eq!(repo.inspect_sheet_count().unwrap(), 1);
    drop(store);
    let conn = Connection::open(repo.db_path()).unwrap();
    conn.execute_batch("PRAGMA foreign_keys=ON; DELETE FROM sheets; DELETE FROM trash; PRAGMA journal_mode=DELETE;").unwrap();
    drop(conn);
    let original = std::fs::read(repo.db_path()).unwrap();
    assert_eq!(repo.inspect_sheet_count().unwrap(), 0);
    assert_eq!(std::fs::read(repo.db_path()).unwrap(), original);
    let missing = dir.path().join("missing.sqlite");
    assert!(
        LibraryRepository::new(&missing)
            .inspect_sheet_count()
            .is_err()
    );
    assert!(!missing.exists());
    let store = WriterStore::open(dir.path()).unwrap();
    assert!(!store.is_new_library());
}

#[test]
fn batch_transfer_and_glue_changes_commit_as_one() {
    let (_dir, store, repo) = setup();
    let a = add(&store, "inbox", "a", "A", 1);
    let b = add(&store, "inbox", "b", "B", 2);
    let c = add(&store, "inbox", "c", "C", 3);
    let d = add(&store, "other", "d", "D", 4);
    let chain = store.glue_sheets(&[a.clone(), b.clone()]).unwrap();
    assert!(store.extend_glue_chain(&chain, &[c.clone(), d]).is_err());
    assert_eq!(
        store.list_glued_sheets(&chain).unwrap(),
        [a.clone(), b.clone()]
    );
    store
        .extend_glue_chain(&chain, &[b.clone(), c.clone()])
        .unwrap();
    store.unglue_sheet(&b).unwrap();
    let ids = [a.clone(), c.clone()];
    assert_eq!(store.list_glued_sheets(&chain).unwrap(), ids);
    let target = GroupId("other".into());
    assert!(
        repo.transfer_many(&[a.clone(), SheetId("missing".into())], &target, 5)
            .is_err()
    );
    assert_eq!(store.list_glued_sheets(&chain).unwrap(), ids);
    assert_eq!(store.load_sheet(&a).unwrap().group_id.0, "inbox");
    assert_eq!(repo.transfer_many(&ids, &target, 6).unwrap(), ids);
    assert_eq!(store.list_glued_sheets(&chain).unwrap(), ids);
    assert_eq!(store.load_sheet(&a).unwrap().group_id, target);
    let dest = repo.create_project(GroupId("p".into()), "Test").unwrap();
    let copies = repo
        .transfer_many(&ids, &dest.templates_group_id, 7)
        .unwrap();
    assert_ne!(copies, ids);
    assert_eq!(repo.list_all_glued_chains().unwrap().len(), 2);
    assert!(repo.list_all_glued_chains().unwrap().contains(&copies));
}

#[test]
fn metadata_is_local_to_each_sheet_and_persists() {
    use writer_core::GoalDirection;
    let (dir, store, repo) = setup();
    let a = add(&store, "inbox", "a", "A", 1);
    let b = add(&store, "inbox", "b", "B", 2);
    for id in [&a, &b] {
        repo.add_keyword_to_sheet("notes", id, "Draft", "blue")
            .unwrap();
    }
    repo.set_sheet_goal(&b, 800, GoalDirection::AtMost).unwrap();
    repo.rename_sheet_keyword("notes", &b, "draft", "Revised")
        .unwrap();
    assert!(
        repo.rename_sheet_keyword("notes", &b, "Revised", " ")
            .is_err()
    );
    drop(store);
    let store = WriterStore::open(dir.path()).unwrap();
    let repo = LibraryRepository::new(store.db_path());
    let goals = repo.load_goals().unwrap();
    assert_eq!(goals.len(), 1);
    assert_eq!(goals[&b], (800, GoalDirection::AtMost));
    assert_eq!(repo.keywords_for_sheet(&a).unwrap(), ["Draft"]);
    assert_eq!(repo.keywords_for_sheet(&b).unwrap(), ["Revised"]);
    repo.clear_sheet_goal(&b).unwrap();
    assert!(repo.load_goals().unwrap().is_empty());
    repo.set_node_archived(&GroupId("inbox".into()), true)
        .unwrap();
    assert!(repo.set_sheet_goal(&b, 500, GoalDirection::About).is_err());
    assert!(repo.remove_keyword_from_sheet(&b, "Revised").is_err());
}

#[test]
fn scoped_quick_open_keeps_case_paths_and_child_text() {
    use writer_store::library::SearchScope;
    let (_dir, store, repo) = setup();
    repo.create_group(
        GroupId("child".into()),
        "纸船",
        Some(GroupId("inbox".into())),
    )
    .unwrap();
    let a = add(&store, "child", "a", "# 开篇\nThe Road Ahead (fn)", 1);
    repo.add_keyword_to_sheet("notes", &a, "Draft", "blue")
        .unwrap();
    let result = repo.quick_open_scoped("road", SearchScope::All, 5).unwrap();
    assert_eq!(result[0].0.group_name, "Inbox / 纸船");
    assert!(result[0].1.contains("Road"));
    assert!(
        repo.quick_open_scoped("road", SearchScope::Title, 5)
            .unwrap()
            .is_empty()
    );
    let footnote = repo.quick_open_scoped("海图", SearchScope::All, 5).unwrap();
    assert!(footnote[0].1.contains("海图"));
    assert_eq!(
        repo.quick_open_scoped("draft", SearchScope::Keywords, 1)
            .unwrap()[0]
            .1,
        "Draft"
    );
    assert!(
        repo.quick_open_scoped("draft", SearchScope::Keywords, 0)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn language_contrast_and_list_settings_persist() {
    use writer_store::preferences::WriterPreferences;
    let dir = tempfile::tempdir().unwrap();
    let mut prefs = WriterPreferences::try_load_from_vault(dir.path()).unwrap();
    assert_eq!(prefs.chinese, None);
    assert_eq!(prefs.preview_lines, 2);
    prefs.chinese = Some(true);
    prefs.high_contrast = true;
    prefs.preview_lines = 8;
    prefs.show_sheet_details = true;
    prefs.save_to_vault(dir.path()).unwrap();
    prefs.preview_lines = 4;
    assert_eq!(
        WriterPreferences::try_load_from_vault(dir.path()).unwrap(),
        prefs
    );
}

#[test]
fn stale_comparison_cannot_replace_newer_work_and_restore_is_reversible() {
    let (_dir, store, repo) = setup();
    let a = add(&store, "inbox", "a", "A", 1);
    let v = store.create_version(&a, "Original", 2).unwrap();
    store
        .commit_transaction(a.clone(), insert(&store.load_sheet(&a).unwrap(), "X"), 3)
        .unwrap();
    assert!(store.restore_if_current(&a, &v, Revision(0), 4).is_err());
    assert_eq!(repo.list_versions(&a).unwrap().len(), 1);
    let restored = store.restore_if_current(&a, &v, Revision(1), 5).unwrap();
    assert_eq!(restored.rev, Revision(2));
    assert_eq!(restored.text_string(), "A");
    let prior = repo.list_versions(&a).unwrap().remove(0);
    assert_eq!(prior.2, "Before restore");
    let reversed = store
        .restore_if_current(&a, &prior.0, Revision(2), 6)
        .unwrap();
    assert_eq!(reversed.text_string(), "XA");
    assert_eq!(reversed.rev, Revision(3));
}

#[test]
fn backup_copy_recovers_missing_asset_and_is_independently_editable() {
    let (dir, store, repo) = setup();
    let a = add(&store, "inbox", "a", "A(fn)", 1);
    let blob = store.assets().write_blob(b"sample").unwrap();
    let conn = Connection::open(repo.db_path()).unwrap();
    AssetStore::register_asset_ref(
        &conn,
        &blob,
        "text/plain",
        6,
        "sample.txt",
        "sheet",
        &a.0,
        "media",
        2,
    )
    .unwrap();
    let manager = BackupManager::new(dir.path().join("backups")).unwrap();
    let backup = manager.create_backup(&store, 3, true).unwrap();
    let path = store.assets().path_for(&blob.0);
    std::fs::remove_file(&path).unwrap();
    let copy = manager
        .import_sheet_copy(&store, &backup.id, &a, GroupId("inbox".into()), 4)
        .unwrap();
    assert_ne!(copy.id, a);
    assert_ne!(
        copy.objects[0].id,
        store.load_sheet(&a).unwrap().objects[0].id
    );
    assert_eq!(
        std::fs::read(store.assets().path_for(&blob.0)).unwrap(),
        b"sample"
    );
    assert!(
        conn.prepare("SELECT 1 FROM asset_refs WHERE owner_kind='sheet' AND owner_id=?1")
            .unwrap()
            .exists([&copy.id.0])
            .unwrap()
    );
    store
        .commit_transaction(
            copy.id.clone(),
            insert(&store.load_sheet(&copy.id).unwrap(), "X"),
            5,
        )
        .unwrap();
    assert_eq!(store.load_sheet(&a).unwrap().text_string(), "A(fn)");
    assert_eq!(store.load_sheet(&copy.id).unwrap().text_string(), "XA(fn)");
}

#[test]
fn structural_commands_reject_stale_revisions_including_queued_edits() {
    use writer_store::schema::StoreError;
    let (_dir, store, repo) = setup();
    let a = add(&store, "inbox", "a", "A", 1);
    let b = add(&store, "inbox", "b", "BB", 2);
    let c = add(&store, "inbox", "c", "C", 3);
    let ids = [a.clone(), b.clone(), c.clone()];
    let mismatch = |err| {
        assert!(matches!(
            err,
            StoreError::Core(writer_core::CoreError::RevisionMismatch {
                expected: Revision(0),
                actual: Revision(1),
            })
        ))
    };
    let chain = store.glue_sheets(&ids).unwrap();
    // The writer must compare after draining the earlier submission.
    let edit = store
        .commit_transaction_async(b.clone(), insert(&store.load_sheet(&b).unwrap(), "X"), 4)
        .unwrap();
    mismatch(store.split_if_current(&b, 0, 1, true, 5).unwrap_err());
    assert_eq!(edit.wait().unwrap().rev, Revision(1));
    mismatch(
        store
            .merge_many_if_current(&ids, &[0, 0, 0], " ", 6)
            .unwrap_err(),
    );
    mismatch(repo.trash_if_current(&ids, &[0, 0, 0], 7).unwrap_err());
    for bad in [&[][..], &[0, 1], &[0, 1, 0, 1]] {
        assert!(store.merge_many_if_current(&ids, bad, " ", 8).is_err());
        assert!(repo.trash_if_current(&ids, bad, 8).is_err());
    }
    assert!(
        repo.trash_if_current(&[a.clone(), a.clone()], &[0, 0], 8)
            .is_err()
    );
    assert!(repo.list_versions(&a).unwrap().is_empty());
    assert!(repo.list_trashed_sheets().unwrap().is_empty());
    assert_eq!(store.list_glued_sheets(&chain).unwrap(), ids);
    assert_eq!(repo.list_all_sheet_summaries().unwrap().len(), 3);
    let (_, right, _) = store.split_if_current(&b, 1, 2, true, 9).unwrap();
    assert_eq!(right.text_string(), "B");
    let merged = store
        .merge_many_if_current(&ids, &[0, 2, 0], " ", 10)
        .unwrap();
    assert_eq!(merged.text_string(), "A XB C");
    assert_eq!(repo.list_trashed_sheets().unwrap().len(), 2);
    repo.trash_if_current(&[a, right.id], &[merged.rev.0, right.rev.0], 11)
        .unwrap();
    assert_eq!(repo.list_trashed_sheets().unwrap().len(), 4);
}

#[test]
fn workspace_extras_are_optional_and_layout_failure_never_blocks_content() {
    use writer_store::library::{WorkspaceExtras, WorkspaceState};
    let (dir, store, repo) = setup();
    let a = add(&store, "inbox", "a", "abc", 1);
    let b = add(&store, "inbox", "b", "こんにちは", 2);
    let state = WorkspaceState {
        active_sheet_id: Some(a.clone()),
        caret_byte: 1,
        ..Default::default()
    };
    repo.save_workspace_state(&state).unwrap();
    assert_eq!(
        repo.load_workspace_with_extras().unwrap(),
        (state.clone(), None)
    );
    let extras = WorkspaceExtras {
        anchors: std::collections::HashMap::from([
            (a.clone(), Selection::range(ByteOffset(2), ByteOffset(1))),
            (b.clone(), Selection::caret(ByteOffset(3))),
        ]),
        scroll: std::collections::HashMap::from([(a.clone(), -180.25)]),
        recent: vec![a.clone(), b.clone()],
        recent_captures: vec!["e41c7c8e-bee7-47f4-a1a9-09187360d1b7".into()],
        nav_history: vec![b.clone(), a.clone()],
        nav_history_index: 1,
        split_ratio: 0.68,
        library_width: 187.,
        sheet_list_width: 312.,
        dashboard_width: 235.,
    };
    repo.save_workspace_with_extras(&state, &extras).unwrap();
    assert_eq!(repo.load_workspace_state().unwrap(), state);
    let conn = Connection::open(repo.db_path()).unwrap();
    conn.execute_batch("CREATE TRIGGER reject_workspace BEFORE INSERT ON workspace_state BEGIN SELECT RAISE(ABORT,'test'); END;").unwrap();
    store
        .enqueue_workspace(WorkspaceState::default(), WorkspaceExtras::default())
        .unwrap();
    store.flush().unwrap();
    assert_eq!(
        repo.load_workspace_with_extras().unwrap(),
        (state.clone(), Some(extras.clone()))
    );
    let pending = store
        .commit_transaction_async(a.clone(), insert(&store.load_sheet(&a).unwrap(), "!"), 3)
        .unwrap();
    assert_eq!(pending.wait().unwrap().rev, Revision(1));
    conn.execute_batch("DROP TRIGGER reject_workspace").unwrap();
    drop(conn);
    let invalid = WorkspaceExtras {
        library_width: 0.,
        sheet_list_width: f32::NAN,
        split_ratio: 0.,
        dashboard_width: 0.,
        nav_history_index: 99,
        ..Default::default()
    };
    store.enqueue_workspace(state.clone(), invalid).unwrap();
    store.flush().unwrap();
    assert_eq!(
        repo.load_workspace_with_extras().unwrap().1,
        Some(WorkspaceExtras::default())
    );
    store
        .enqueue_workspace(WorkspaceState::default(), WorkspaceExtras::default())
        .unwrap();
    store
        .enqueue_workspace(state.clone(), extras.clone())
        .unwrap();
    drop(store);
    let reopened = WriterStore::open(dir.path()).unwrap();
    assert_eq!(
        repo.load_workspace_with_extras().unwrap(),
        (state, Some(extras))
    );
    assert_eq!(reopened.load_sheet(&a).unwrap().text_string(), "!abc");
}

#[test]
fn future_vault_neither_creates_backup_folder_nor_imports_a_snapshot() {
    use writer_store::library::{WorkspaceExtras, WorkspaceState};
    let (src, source, _) = setup();
    let a = add(&source, "inbox", "a", "original", 1);
    let backups = BackupManager::new(src.path().join("backups")).unwrap();
    let snapshot = backups.create_backup(&source, 2, true).unwrap();
    let (dir, store, repo) = setup();
    // A second connection can upgrade a vault between preview and restore.
    add(&store, "inbox", "untouched", "keep", 3);
    let conn = Connection::open(repo.db_path()).unwrap();
    conn.execute(
        "UPDATE schema_meta SET value='9999' WHERE key='schema_version'",
        [],
    )
    .unwrap();
    drop(conn);
    assert!(
        backups
            .import_sheet_copy(&store, &snapshot.id, &a, GroupId("inbox".into()), 4)
            .is_err()
    );
    assert!(backups.create_backup(&store, 5, false).is_err());
    assert!(
        repo.save_workspace_with_extras(&WorkspaceState::default(), &WorkspaceExtras::default())
            .is_err()
    );
    drop(store);
    let new_vault = WriterStore::open(dir.path()).unwrap();
    assert!(new_vault.is_read_only());
    let root = dir.path().join("backups");
    let manager = BackupManager::for_vault(&root, new_vault.is_read_only()).unwrap();
    assert!(manager.list_backups().unwrap().is_empty());
    assert!(manager.rotate_backups().is_err());
    assert!(manager.create_backup(&new_vault, 6, true).is_err());
    assert!(!root.exists());
    assert!(
        new_vault
            .enqueue_workspace(WorkspaceState::default(), WorkspaceExtras::default())
            .is_err()
    );
    assert_eq!(repo.inspect_sheet_count().unwrap(), 1);
    assert_eq!(backups.list_backups().unwrap().len(), 1);
    backups.verify_backup(&snapshot.id).unwrap();
}

#[test]
#[cfg(unix)]
fn restore_refuses_unwritable_parent_and_preserves_verified_snapshot() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, store, _) = setup();
    let sheet = add(&store, "inbox", "history", "Original(fn)", 1);
    store.create_version(&sheet, "before", 2).unwrap();
    let backups = BackupManager::new(dir.path().join("backups")).unwrap();
    let backup = backups.create_backup(&store, 3, true).unwrap();
    store
        .commit_transaction(
            sheet.clone(),
            insert(&store.load_sheet(&sheet).unwrap(), "X"),
            4,
        )
        .unwrap();
    let parent = dir.path().join("protected");
    std::fs::create_dir(&parent).unwrap();
    std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o500)).unwrap();
    // Privileged CI can bypass mode bits. A file blocking a required parent
    // path still exercises the same early refusal without touching the host.
    let target = if std::fs::create_dir(parent.join("probe")).is_ok() {
        let file = parent.join("non-directory");
        std::fs::write(&file, "keep").unwrap();
        file.join("restore")
    } else {
        parent.join("restore")
    };
    let failure = backups.restore_full_library(&backup.id, &target);
    std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(matches!(
        failure,
        Err(writer_store::schema::StoreError::Io(_))
    ));
    assert!(!target.exists());
    assert!(!std::fs::read_dir(&parent).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".restore-")
    }));
    assert_eq!(
        backups.verify_backup(&backup.id).unwrap().db_sha256,
        backup.db_sha256
    );
    let restored = backups
        .restore_full_library(&backup.id, parent.join("retry"))
        .unwrap();
    let repo = LibraryRepository::new(restored.db_path());
    assert_eq!(repo.list_versions(&sheet).unwrap().len(), 1);
    assert_eq!(repo.total_sheet_count_including_trash().unwrap(), 1);
    assert_eq!(restored.load_sheet(&sheet).unwrap().objects.len(), 1);
    restored
        .commit_transaction(
            sheet.clone(),
            insert(&restored.load_sheet(&sheet).unwrap(), "Y"),
            5,
        )
        .unwrap();
    assert_eq!(
        restored.load_sheet(&sheet).unwrap().text_string(),
        "YOriginal(fn)"
    );
    assert_eq!(
        store.load_sheet(&sheet).unwrap().text_string(),
        "XOriginal(fn)"
    );
}

#[test]
fn study_topics_preserve_roles_after_copy_and_move_notes_into_practice() {
    let (_temp, store, repo) = setup();
    let id = GroupId("study".into());
    let layout = store
        .create_study_project(id.clone(), "电路设计", 1)
        .unwrap();
    assert_eq!(repo.project_layout(&id).unwrap(), layout);
    let groups: Vec<_> = repo
        .list_groups()
        .unwrap()
        .into_iter()
        .filter(|g| g.parent_id.as_ref() == Some(&id))
        .map(|g| (g.name, g.sheet_count))
        .collect();
    assert_eq!(
        groups,
        [("资料".into(), 0), ("笔记".into(), 1), ("练习".into(), 0)]
    );
    let note = add(
        &store,
        &layout.pending_group_id.0,
        "source-note",
        "一条线索",
        2,
    );
    let practice = &layout.templates_group_id;
    assert_eq!(
        repo.transfer_sheet_between_groups(&note, practice, 3)
            .unwrap(),
        note
    );
    let (copy, map) = repo.duplicate_project(&id, "副本", 4).unwrap();
    assert_eq!(map.len(), 2);
    let copy_layout = repo.project_layout(&copy).unwrap();
    let copied = &map[&note];
    assert_eq!(
        &repo
            .transfer_sheet_between_groups(copied, &copy_layout.main_group_id, 5)
            .unwrap(),
        copied
    );
    let old = repo
        .create_project(GroupId("classic".into()), "旧项目")
        .unwrap();
    assert_ne!(
        repo.transfer_sheet_between_groups(&note, &old.templates_group_id, 6)
            .unwrap(),
        note
    );
}
