use tempfile::TempDir;
use writer_core::{
    ByteOffset, EditTransaction, GroupId, InlineObject, ObjectId, ObjectKind, Revision, Selection,
    SheetId, SheetSnapshot, SubDocument, TextEdit,
};
use writer_store::{
    assets::AssetStore,
    backup::BackupManager,
    library::LibraryRepository,
    schema::StoreError,
    writer_queue::{FaultInjector, WriterStore},
};

#[test]
fn orphan_asset_gc_removes_blob_and_metadata_on_reopen() {
    let dir = TempDir::new().unwrap();
    let store = WriterStore::open(dir.path()).unwrap();
    let orphan = store.assets().write_blob(b"orphan-dotlottie").unwrap();
    let path = store.assets().path_for(&orphan.0);
    assert!(path.exists());
    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    assert_eq!(store.assets().gc_orphans(&conn).unwrap(), 1);
    assert!(!path.exists());
    assert!(
        !conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM assets WHERE sha256=?1)",
                [&orphan.0],
                |row| row.get::<_, bool>(0),
            )
            .unwrap()
    );
}

#[test]
fn removed_image_reference_is_reconciled_and_gc_removes_blob() {
    let dir = TempDir::new().unwrap();
    let store = WriterStore::open(dir.path()).unwrap();
    let sheet_id = SheetId("sheet-image-reconcile".into());
    store
        .create_sheet(
            SheetSnapshot::new(
                sheet_id.clone(),
                GroupId("inbox".into()),
                "![image](asset://hash.png)",
            ),
            10,
        )
        .unwrap();
    let blob = store.assets().write_blob(b"image-bytes").unwrap();
    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    AssetStore::register_asset_ref(
        &conn,
        &blob,
        "image/png",
        11,
        "image.png",
        "sheet",
        &sheet_id.0,
        "image",
        10,
    )
    .unwrap();
    assert_eq!(
        AssetStore::reconcile_sheet_refs(&conn, &sheet_id.0, "").unwrap(),
        1
    );
    assert_eq!(store.assets().gc_orphans(&conn).unwrap(), 1);
    assert!(!store.assets().path_for(&blob.0).exists());
}

#[test]
fn referenced_dotlottie_preview_sidecars_survive_gc() {
    let dir = TempDir::new().unwrap();
    let store = WriterStore::open(dir.path()).unwrap();
    let sheet_id = SheetId("sheet-dotlottie-sidecars".into());
    store
        .create_sheet(
            SheetSnapshot::new(sheet_id.clone(), GroupId("inbox".into()), "animation"),
            10,
        )
        .unwrap();
    let blob = store.assets().write_blob(b"dotlottie-archive").unwrap();
    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    AssetStore::register_asset_ref(
        &conn,
        &blob,
        "application/zip+dotlottie",
        17,
        "animation.lottie",
        "sheet",
        &sheet_id.0,
        "dotlottie",
        10,
    )
    .unwrap();
    let asset_path = store.assets().path_for(&blob.0);
    let poster = asset_path.with_extension("poster.png");
    let frame = asset_path.with_file_name(format!("{}.frame-00000.png", blob.0));
    let gif = asset_path.with_extension("preview.gif");
    let marker = asset_path.with_extension("preview.thorvg");
    for sidecar in [&poster, &frame, &gif, &marker] {
        std::fs::write(sidecar, b"cache").unwrap();
    }
    assert_eq!(store.assets().gc_orphans(&conn).unwrap(), 0);
    for sidecar in [&poster, &frame, &gif, &marker] {
        assert!(sidecar.exists(), "GC removed {}", sidecar.display());
    }
}

#[test]
fn purging_old_trash_releases_sheet_asset_references() {
    let dir = TempDir::new().unwrap();
    let store = WriterStore::open(dir.path()).unwrap();
    let sheet_id = SheetId("sheet-purge-assets".into());
    store
        .create_sheet(
            SheetSnapshot::new(sheet_id.clone(), GroupId("inbox".into()), "asset"),
            10,
        )
        .unwrap();
    let blob = store.assets().write_blob(b"purge-me").unwrap();
    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    AssetStore::register_asset_ref(
        &conn,
        &blob,
        "application/zip+dotlottie",
        8,
        "demo.lottie",
        "sheet",
        &sheet_id.0,
        "dotlottie",
        10,
    )
    .unwrap();
    LibraryRepository::new(store.db_path())
        .trash_sheet(&sheet_id, 20)
        .unwrap();
    assert_eq!(store.purge_trashed_sheets(20).unwrap(), 1);
    assert!(!store.assets().path_for(&blob.0).exists());
    assert!(store.load_sheet(&sheet_id).is_err());
}

/// T05: Transaction durability, fault injection before/after commit, idempotent tx replay,
/// read-only & simulated disk-full protection, and restart recovery.
#[test]
fn t05_durability_fault_injection_and_idempotent_replay() {
    let dir = TempDir::new().unwrap();
    let store = WriterStore::open(dir.path()).unwrap();

    let sheet_id = SheetId("sheet-t05".into());
    let snap0 = SheetSnapshot::new(sheet_id.clone(), GroupId("inbox".into()), "雨中写信");
    let r0 = store.create_sheet(snap0, 1_700_000_000).unwrap();
    assert_eq!(r0.rev, Revision(0));

    // 1. Fault BEFORE commit -> rolled back cleanly, head_rev stays 0
    store.set_faults(FaultInjector {
        fail_before_commit: true,
        ..Default::default()
    });
    let tx1 = EditTransaction::simple_text(
        &store.load_sheet(&sheet_id).unwrap(),
        TextEdit::insert(ByteOffset(0), "大"),
        Selection::caret(ByteOffset(0)),
        Selection::caret(ByteOffset(3)),
        false,
        "insert before commit fault",
    );
    assert!(matches!(
        store.commit_transaction(sheet_id.clone(), tx1.clone(), 1_700_000_010),
        Err(StoreError::InjectedFault(_))
    ));
    assert_eq!(store.load_sheet(&sheet_id).unwrap().rev, Revision(0));
    assert_eq!(
        store.load_sheet(&sheet_id).unwrap().text_string(),
        "雨中写信"
    );

    // 2. Fault AFTER commit BEFORE ack -> committed on disk; replaying same tx_id is idempotent
    store.set_faults(FaultInjector {
        fail_after_commit_before_ack: true,
        ..Default::default()
    });
    assert!(matches!(
        store.commit_transaction(sheet_id.clone(), tx1.clone(), 1_700_000_020),
        Err(StoreError::InjectedFault(_))
    ));
    store.set_faults(FaultInjector::default());

    let replay_receipt = store
        .commit_transaction(sheet_id.clone(), tx1, 1_700_000_030)
        .unwrap();
    assert_eq!(replay_receipt.rev, Revision(1));
    assert_eq!(
        store.load_sheet(&sheet_id).unwrap().text_string(),
        "大雨中写信"
    );

    // 3. Simulated disk full & read-only must reject writes without corrupting committed state
    store.set_faults(FaultInjector {
        simulate_disk_full: true,
        ..Default::default()
    });
    let tx2 = EditTransaction::simple_text(
        &store.load_sheet(&sheet_id).unwrap(),
        TextEdit::insert(ByteOffset(0), "X"),
        Selection::caret(ByteOffset(0)),
        Selection::caret(ByteOffset(1)),
        false,
        "disk full",
    );
    assert!(matches!(
        store.commit_transaction(sheet_id.clone(), tx2.clone(), 1_700_000_040),
        Err(StoreError::InjectedFault(_))
    ));

    store.set_faults(FaultInjector {
        force_read_only: true,
        ..Default::default()
    });
    assert!(matches!(
        store.commit_transaction(sheet_id.clone(), tx2, 1_700_000_050),
        Err(StoreError::ReadOnly)
    ));
    drop(store);

    // 4. Reopen from disk: confirmed revision 1 survives restart intact
    let reopened = WriterStore::open(dir.path()).unwrap();
    let loaded = reopened.load_sheet(&sheet_id).unwrap();
    assert_eq!(loaded.rev, Revision(1));
    assert_eq!(loaded.text_string(), "大雨中写信");
}

/// T06: Split before footnote -> auto-glued chain -> unglue -> merge -> restore/restart consistency.
#[test]
fn t06_split_glue_unglue_merge_and_persistence() {
    let dir = TempDir::new().unwrap();
    let store = WriterStore::open(dir.path()).unwrap();

    let sheet_a_id = SheetId("A".into());
    let mut snap_a = SheetSnapshot::new(sheet_a_id.clone(), GroupId("G".into()), "潮起(fn)潮落");
    let fn_id = ObjectId("fn-a".into());
    snap_a.objects.push(InlineObject {
        id: fn_id.clone(),
        start: ByteOffset(6),
        end: ByteOffset(10),
        kind: ObjectKind::Footnote {
            body: SubDocument::new("海图"),
        },
    });
    let original_backup = snap_a.clone();
    store.create_sheet(snap_a, 1_700_000_100).unwrap();

    // Split right before (fn) at byte 6 in manual order group -> auto-glued
    let (left, right, chain_id) = store
        .split_sheet(&sheet_a_id, 6, true, 1_700_000_110)
        .unwrap();
    let cid = chain_id.expect("manual order split must auto-glue");
    assert_eq!(left.id, sheet_a_id);
    assert_eq!(left.text_string(), "潮起");
    assert_eq!(right.text_string(), "(fn)潮落");
    assert_eq!(right.objects.len(), 1);
    assert_eq!(right.objects[0].id, fn_id);
    assert_eq!(
        store.list_glued_sheets(&cid).unwrap(),
        vec![left.id.clone(), right.id.clone()]
    );

    // Unglue chain
    store.unglue_chain(&cid).unwrap();
    assert!(store.list_glued_sheets(&cid).unwrap().is_empty());

    // Merge back into left
    let merged = store
        .merge_sheets(&left.id, &right.id, "", 1_700_000_120)
        .unwrap();
    assert_eq!(merged.id, sheet_a_id);
    assert_eq!(merged.text_string(), "潮起(fn)潮落");
    assert_eq!(merged.objects[0].id, fn_id);
    assert_eq!(merged.objects[0].start, ByteOffset(6));
    assert_eq!(merged.objects[0].end, ByteOffset(10));

    // Restore original snapshot revision + verify across restart
    let mut restored_target = original_backup;
    restored_target.rev = merged.rev.next();
    store
        .restore_snapshot(restored_target, 1_700_000_130)
        .unwrap();
    drop(store);

    let reopened = WriterStore::open(dir.path()).unwrap();
    let final_a = reopened.load_sheet(&sheet_a_id).unwrap();
    assert_eq!(final_a.text_string(), "潮起(fn)潮落");
    assert_eq!(final_a.objects[0].id, fn_id);
}

/// T16: B01 explicit versions, B02 online backup + 30-week bucket rotation + manual lock,
/// B03 corruption detection + single-sheet copy restore + isolated full-library restore.
#[test]
fn t16_versions_online_backup_rotation_and_isolated_restore() {
    let lib_dir = TempDir::new().unwrap();
    let backup_dir = TempDir::new().unwrap();
    let restore_dir = TempDir::new().unwrap();

    let store = WriterStore::open(lib_dir.path()).unwrap();
    let sheet_id = SheetId("sheet-b01".into());
    let snap = SheetSnapshot::new(sheet_id.clone(), GroupId("inbox".into()), "第一版正文");
    store.create_sheet(snap, 1_700_000_000).unwrap();

    // Write content-addressed asset & register reference
    let img_bytes = b"fake-png-payload-for-t16";
    let asset_hash = store.assets().write_blob(img_bytes).unwrap();
    {
        let conn = rusqlite::Connection::open(store.db_path()).unwrap();
        AssetStore::register_asset_ref(
            &conn,
            &asset_hash,
            "image/png",
            img_bytes.len(),
            "cover.png",
            "sheet",
            &sheet_id.0,
            "inline",
            1_700_000_000,
        )
        .unwrap();
    }

    // B01: Create explicit version, edit sheet, restore version -> monotonic revision increases
    let ver1 = store
        .create_version(&sheet_id, "v1", 1_700_000_010)
        .unwrap();
    let tx = EditTransaction::simple_text(
        &store.load_sheet(&sheet_id).unwrap(),
        TextEdit::replace(ByteOffset(0), ByteOffset("第一版正文".len()), "第二版正文"),
        Selection::caret(ByteOffset(0)),
        Selection::caret(ByteOffset("第二版正文".len())),
        false,
        "edit to v2",
    );
    store
        .commit_transaction(sheet_id.clone(), tx, 1_700_000_020)
        .unwrap();
    assert_eq!(
        store.load_sheet(&sheet_id).unwrap().text_string(),
        "第二版正文"
    );

    let restored_v1 = store
        .restore_version(&sheet_id, &ver1, 1_700_000_030)
        .unwrap();
    assert_eq!(restored_v1.text_string(), "第一版正文");
    assert_eq!(restored_v1.rev, Revision(2)); // strictly monotonic

    // B02: Advance synthetic clock across 30 weeks + 1 manually locked backup
    let backups = BackupManager::new(backup_dir.path()).unwrap();
    let base_ts = 1_700_000_000i64;
    let locked = backups.create_backup(&store, base_ts, true).unwrap();

    // Create 35 weekly-spaced automatic backups (spanning > 30 weeks)
    for w in 1..=35 {
        let ts = base_ts + w * 7 * 86_400;
        backups.create_backup(&store, ts, false).unwrap();
    }
    let remaining = backups.list_backups().unwrap();
    assert!(
        remaining.iter().any(|m| m.id == locked.id),
        "manually locked backup must never be rotated out"
    );
    // Rotation retains <= 26 weekly + monthly + locked, strictly fewer than all 36 created
    assert!(remaining.len() < 36);

    // B03: Single-sheet read-only restore as copy into inbox (and B06/B07: remaps ObjectIds & writes back cleanly)
    let latest_id = remaining.last().unwrap().id.clone();
    let copied = backups
        .restore_sheet_as_copy(&latest_id, &sheet_id, GroupId("inbox".into()))
        .unwrap();
    assert_ne!(copied.id, sheet_id);
    assert_eq!(copied.text_string(), "第一版正文");
    let copied_id = copied.id.clone();
    store.create_sheet(copied, 1_700_000_040).unwrap();
    // Edit the restored copy and verify both original and restored copy persist cleanly
    let copy_tx = EditTransaction::simple_text(
        &store.load_sheet(&copied_id).unwrap(),
        TextEdit::insert(ByteOffset(0), "副本:"),
        Selection::caret(ByteOffset(0)),
        Selection::caret(ByteOffset("副本:".len())),
        false,
        "edit restored copy",
    );
    store
        .commit_transaction(copied_id.clone(), copy_tx, 1_700_000_050)
        .unwrap();
    assert_eq!(
        store.load_sheet(&copied_id).unwrap().text_string(),
        "副本:第一版正文"
    );

    // B06: Duplicate a sheet WITH a footnote object, edit the duplicate, and verify zero UNIQUE constraint error
    let mut with_fn = SheetSnapshot::new(
        SheetId("b06-orig".into()),
        GroupId("inbox".into()),
        "原稿(fn)内容",
    );
    let fn_pos = "原稿".len();
    with_fn.objects.push(writer_core::InlineObject {
        id: writer_core::ObjectId("b06-fn-1".into()),
        start: ByteOffset(fn_pos),
        end: ByteOffset(fn_pos + 4),
        kind: writer_core::ObjectKind::Footnote {
            body: writer_core::SubDocument::new("脚注正文"),
        },
    });
    store.create_sheet(with_fn, 1_700_000_060).unwrap();
    let repo = writer_store::library::LibraryRepository::new(store.db_path());
    let dup_id = repo
        .duplicate_sheet(&SheetId("b06-orig".into()), 1_700_000_070)
        .unwrap();
    let dup_loaded = store.load_sheet(&dup_id).unwrap();
    assert_eq!(dup_loaded.objects.len(), 1);
    assert_ne!(dup_loaded.objects[0].id.0, "b06-fn-1");
    let dup_tx = EditTransaction::simple_text(
        &store.load_sheet(&dup_id).unwrap(),
        TextEdit::insert(ByteOffset(0), "a"),
        Selection::caret(ByteOffset(0)),
        Selection::caret(ByteOffset(1)),
        false,
        "edit duplicate before footnote",
    );
    store
        .commit_transaction(dup_id.clone(), dup_tx, 1_700_000_080)
        .unwrap();
    let dup_after = store.load_sheet(&dup_id).unwrap();
    assert_eq!(dup_after.text_string(), "a原稿(fn)内容");
    assert_eq!(dup_after.objects.len(), 1);
    assert_eq!(dup_after.objects[0].start, ByteOffset(fn_pos + 1));

    // B03: Isolated full-library restore into a clean directory, including assets
    let restored_store = backups
        .restore_full_library(&latest_id, restore_dir.path())
        .unwrap();
    assert_eq!(
        restored_store.load_sheet(&sheet_id).unwrap().text_string(),
        "第一版正文"
    );
    assert!(restored_store.assets().verify_blob(&asset_hash.0).unwrap());

    // Tamper with a backup asset -> verification MUST fail and refuse restore
    let prefix = &asset_hash.0[..2];
    let tampered_blob = backup_dir
        .path()
        .join(&locked.id)
        .join("assets")
        .join(prefix)
        .join(&asset_hash.0);
    std::fs::write(&tampered_blob, b"corrupted").unwrap();
    let bad_target = TempDir::new().unwrap();
    assert!(matches!(
        backups.restore_full_library(&locked.id, bad_target.path()),
        Err(StoreError::IntegrityFailed(_))
    ));
}

#[test]
fn automatic_checkpoints_are_bounded_and_retire_only_on_a_durable_revision() {
    use writer_store::drive::VaultBundle;
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("vault");
    let store = WriterStore::open(&root).unwrap();
    let id = SheetId("large".into());
    let original = "a".repeat(65536);
    let snap = SheetSnapshot::new(id.clone(), GroupId("inbox".into()), &original);
    store.create_sheet(snap.clone(), 1).unwrap();
    let version = store.create_version(&id, "manual", 2).unwrap();
    let make_edit = |snap: &SheetSnapshot| {
        EditTransaction::simple_text(
            snap,
            TextEdit::insert(ByteOffset(0), "x"),
            Selection::default(),
            Selection::default(),
            false,
            "type",
        )
    };
    let first = make_edit(&snap);
    store
        .commit_transaction(id.clone(), first.clone(), 3)
        .unwrap();
    let db = rusqlite::Connection::open(store.db_path()).unwrap();
    let stats = || {
        db.query_row(
        "SELECT count(*),sum(length(source)),min(rev),max(rev) FROM checkpoints WHERE sheet_id='large'",
        [], |r| Ok((r.get::<_,u64>(0)?,r.get::<_,u64>(1)?,r.get::<_,u64>(2)?,r.get::<_,u64>(3)?))
    ).unwrap()
    };
    // Emulate a previous writer retaining full copies for every commit.
    db.execute_batch("CREATE TEMP TABLE old AS SELECT * FROM checkpoints WHERE rev=0")
        .unwrap();
    let next = make_edit(&store.load_sheet(&id).unwrap());
    store.commit_transaction(id.clone(), next, 4).unwrap();
    db.execute("INSERT INTO checkpoints SELECT * FROM old", [])
        .unwrap();
    let digest = VaultBundle::logical_digest(&store).unwrap();
    drop(store);
    let store = WriterStore::open(&root).unwrap();
    assert_eq!(VaultBundle::logical_digest(&store).unwrap(), digest);
    assert_eq!(stats(), (3, 196611, 0, 2));
    store.set_faults(FaultInjector {
        fail_before_commit: true,
        ..Default::default()
    });
    let third = make_edit(&store.load_sheet(&id).unwrap());
    assert!(
        store
            .commit_transaction(id.clone(), third.clone(), 5)
            .is_err()
    );
    assert_eq!(stats(), (3, 196611, 0, 2));
    assert_eq!(VaultBundle::logical_digest(&store).unwrap(), digest);
    store.set_faults(FaultInjector {
        fail_after_commit_before_ack: true,
        ..Default::default()
    });
    assert!(
        store
            .commit_transaction(id.clone(), third.clone(), 5)
            .is_err()
    );
    assert_eq!(stats(), (2, 131077, 2, 3));
    store.set_faults(FaultInjector::default());
    assert_eq!(
        store.commit_transaction(id.clone(), third, 6).unwrap().rev,
        Revision(3)
    );
    for _ in 3..100 {
        let edit = make_edit(&store.load_sheet(&id).unwrap());
        store.commit_transaction(id.clone(), edit, 7).unwrap();
    }
    assert_eq!(stats(), (2, 131271, 99, 100));
    assert_eq!(
        db.query_row("SELECT count(*) FROM changes", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        100
    );
    drop(store);
    let store = WriterStore::open(&root).unwrap();
    // The original receipt still works after the checkpoint and process are gone.
    assert_eq!(
        store.commit_transaction(id.clone(), first, 8).unwrap().rev,
        Revision(1)
    );
    assert_eq!(store.load_sheet(&id).unwrap().rev, Revision(100));
    let current = format!("{}{original}", "x".repeat(100));
    assert_eq!(store.load_sheet(&id).unwrap().text_string(), current);
    let archive = dir.path().join("portable.bundle");
    let info = VaultBundle::create(&store, &archive, 9).unwrap();
    let backup = BackupManager::new(dir.path().join("backups")).unwrap();
    let saved = backup.create_backup(&store, 10, true).unwrap();
    let restored = backup
        .restore_full_library(&saved.id, dir.path().join("restored"))
        .unwrap();
    assert_eq!(VaultBundle::logical_digest(&restored).unwrap(), info.digest);
    assert_eq!(
        restored
            .restore_version(&id, &version, 11)
            .unwrap()
            .text_string(),
        original
    );
    let versions = LibraryRepository::new(restored.db_path())
        .list_versions(&id)
        .unwrap();
    let before = versions.iter().find(|v| v.2 == "Before restore").unwrap();
    assert_eq!(
        restored
            .restore_version(&id, &before.0, 12)
            .unwrap()
            .text_string(),
        current
    );
}
