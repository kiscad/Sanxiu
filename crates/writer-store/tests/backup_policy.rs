use std::fs;
use writer_store::{
    backup::{BackupManager, BackupSource},
    writer_queue::WriterStore,
};

#[test]
fn lock_compatibility_is_conservative_across_upgrades_and_retries() {
    let tmp = tempfile::tempdir().unwrap();
    let store = WriterStore::open(tmp.path().join("vault")).unwrap();
    let root = tmp.path().join("backups");
    let backups = BackupManager::new(&root).unwrap();
    for (source, locked) in [
        (None, true),
        (Some("future_policy"), false),
        (Some("sync"), true),
    ] {
        let saved = backups.create_backup(&store, 10, true).unwrap();
        assert_eq!(saved.source, BackupSource::Manual);
        let path = root.join(&saved.id).join("manifest.json");
        let mut json = serde_json::to_value(&saved).unwrap();
        json.as_object_mut().unwrap().remove("source");
        if let Some(source) = source {
            json["source"] = source.into();
        }
        json["manual_locked"] = locked.into();
        fs::write(path, serde_json::to_vec(&json).unwrap()).unwrap();
        assert!(backups.verify_backup(&saved.id).unwrap().is_protected());
    }
    let auto = backups.create_backup(&store, 11, false).unwrap();
    assert_eq!(auto.source, BackupSource::Scheduled);
    backups.create_backup(&store, 12, false).unwrap();
    assert_eq!(backups.rotate_backups().unwrap(), 0);
    let all = backups.list_backups().unwrap();
    assert_eq!(all.len(), 4);
    assert_eq!(all.iter().filter(|m| m.is_protected()).count(), 3);
    let old_reader = BackupManager::for_vault(&root, true).unwrap();
    assert!(old_reader.rotate_backups().is_err());
    assert_eq!(old_reader.list_backups().unwrap().len(), 4);
}

#[test]
fn shared_blobs_are_verified_on_both_sides_and_manual_archives_stay_independent() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use writer_core::{GroupId, SheetId, SheetSnapshot};
    use writer_store::backup::BackupAssets;
    let tmp = tempfile::tempdir().unwrap();
    let live = tmp.path().join("vault");
    let store = WriterStore::open(&live).unwrap();
    let root = tmp.path().join("backups");
    let backups = BackupManager::new(&root).unwrap();
    assert_eq!(root.metadata().unwrap().permissions().mode() & 0o077, 0);
    let id = SheetId("note".into());
    let inbox = GroupId("inbox".into());
    store
        .create_sheet(SheetSnapshot::new(id.clone(), inbox.clone(), "稿"), 1)
        .unwrap();
    let src = tmp.path().join("attachment");
    fs::write(&src, b"bytes").unwrap();
    let hash = store
        .import_asset_for_sheet(&id, &src, "image/png", "attachment", 1)
        .unwrap()
        .0;
    let manual = backups.create_backup(&store, 1, true).unwrap();
    let auto = backups.create_backup(&store, 2, false).unwrap();
    assert_eq!(manual.layout, BackupAssets::Embedded);
    assert_eq!(auto.layout, BackupAssets::SharedV1);
    let shared = root.join("objects-v1").join(&hash[..2]).join(&hash);
    let original = store.assets().path_for(&hash);
    assert_ne!(
        shared.metadata().unwrap().ino(),
        original.metadata().unwrap().ino()
    );
    fs::write(&original, b"broken live bytes").unwrap();
    assert!(backups.create_backup(&store, 3, false).is_err());
    assert_eq!(backups.list_backups().unwrap().len(), 2);
    assert_eq!(backups.recover_vault_assets(&auto.id, &live).unwrap(), 1);
    let target = WriterStore::open(tmp.path().join("copy")).unwrap();
    backups
        .import_sheet_copy(&target, &auto.id, &id, inbox.clone(), 4)
        .unwrap();
    assert!(target.assets().verify_blob(&hash).unwrap());
    fs::write(shared, b"broken backup").unwrap();
    assert!(backups.verify_backup(&auto.id).is_err());
    assert!(backups.verify_backup(&manual.id).is_ok());
    assert!(store.assets().verify_blob(&hash).unwrap());
    assert!(target.assets().verify_blob(&hash).unwrap());
    assert!(
        backups
            .restore_full_library(&auto.id, tmp.path().join("broken"))
            .is_err()
    );
    assert!(!tmp.path().join("broken").exists());
}

#[test]
fn do_not_publish_through_an_unmanaged_or_symlinked_backup_pool() {
    use std::os::unix::fs::symlink;
    use writer_core::{GroupId, SheetId, SheetSnapshot};
    let tmp = tempfile::tempdir().unwrap();
    let store = WriterStore::open(tmp.path().join("vault")).unwrap();
    let root = tmp.path().join("backups");
    let backups = BackupManager::new(&root).unwrap();
    let id = SheetId("note".into());
    store
        .create_sheet(
            SheetSnapshot::new(id.clone(), GroupId("inbox".into()), "稿"),
            1,
        )
        .unwrap();
    let path = tmp.path().join("file");
    fs::write(&path, b"test").unwrap();
    store
        .import_asset_for_sheet(&id, &path, "image/png", "attachment", 1)
        .unwrap();
    let objects = root.join("objects-v1");
    symlink(store.assets().root(), &objects).unwrap();
    assert!(backups.create_backup(&store, 2, false).is_err());
    fs::remove_file(&objects).unwrap();
    fs::create_dir(&objects).unwrap();
    assert!(backups.create_backup(&store, 2, false).is_err());
    assert!(backups.list_backups().unwrap().is_empty());
    assert!(fs::read_dir(objects).unwrap().next().is_none());
}

#[test]
fn budget_preview_rechecks_the_catalog_reclaims_only_orphans_and_recovers_retirement() {
    use writer_core::{GroupId, SheetId, SheetSnapshot};
    use writer_store::backup::BackupPolicy;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("backups");
    let backups = BackupManager::new(&root).unwrap();
    let cache = tmp
        .path()
        .join(writer_store::profile::Profile::current().cache_name());
    fs::create_dir(&cache).unwrap();
    fs::write(cache.join("sanxiu-v2.cache"), b"").unwrap();
    fs::write(cache.join("0".repeat(64)), b"cached").unwrap();

    // A common pool with two objects. Only the second will have surviving references.
    let mut ids = Vec::new();
    let mut hashes = Vec::new();
    for i in 0..2 {
        let vault = tmp.path().join(i.to_string());
        let store = WriterStore::open(vault).unwrap();
        let id = SheetId("a".into());
        store
            .create_sheet(
                SheetSnapshot::new(id.clone(), GroupId("inbox".into()), "稿"),
                1,
            )
            .unwrap();
        let file = tmp.path().join("payload");
        fs::write(&file, [i as u8; 64]).unwrap();
        let sha = store
            .import_asset_for_sheet(&id, &file, "image/png", "attachment", 1)
            .unwrap()
            .0;
        hashes.push(root.join("objects-v1").join(&sha[..2]).join(&sha));
        ids.push(backups.create_backup(&store, i * 3600, false).unwrap().id);
        if i == 1 {
            ids.push(backups.create_backup(&store, 7200, false).unwrap().id);
        }
    }
    let policy = BackupPolicy {
        max_auto_bytes: 0,
        recent_sync: 0,
    };
    let plan = backups.preview_cleanup(policy).unwrap();
    assert_eq!(plan.remove.len(), 2);
    assert_eq!((plan.cache_bytes, plan.shared_bytes), (6, 128));
    assert!(plan.kept_auto_bytes > policy.max_auto_bytes);
    let live = WriterStore::open(tmp.path().join("1")).unwrap();
    let manual = backups.create_backup(&live, 7400, true).unwrap();
    assert!(backups.apply_cleanup(&plan).is_err(), "changed inventory");
    let next = backups.preview_cleanup(policy).unwrap();
    assert!(next.reclaim_bytes > 64);
    assert!(next.by_source[&BackupSource::Manual] > 64);
    // Simulate a crash immediately after one point was atomically retired.
    let trash = root.join(".retired-v1");
    fs::create_dir(&trash).unwrap();
    fs::write(trash.join(".sanxiu-backup-retired"), b"").unwrap();
    fs::rename(root.join(&ids[0]), trash.join(&ids[0])).unwrap();
    assert!(backups.apply_cleanup(&next).is_err());
    let retry = backups.preview_cleanup(policy).unwrap();
    assert_eq!(next.reclaim_bytes, retry.reclaim_bytes);
    assert_eq!(backups.apply_cleanup(&retry).unwrap(), 1);
    assert!(!hashes[0].exists());
    assert!(hashes[1].exists());
    assert!(!trash.join(&ids[0]).exists());
    assert!(backups.verify_backup(&manual.id).unwrap().is_protected());
    assert!(backups.verify_backup(&ids[2]).is_ok());
    assert_eq!(backups.preview_cleanup(policy).unwrap().reclaim_bytes, 0);
    assert_eq!(backups.rotate_backups().unwrap(), 0);
    assert_eq!(backups.list_backups().unwrap().len(), 2);
    assert_eq!(fs::read(cache.join("0".repeat(64))).unwrap(), b"cached");
}

#[test]
fn damaged_last_point_or_unknown_manifest_prevents_destructive_rotation() {
    use writer_store::backup::BackupPolicy;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("backups");
    let backups = BackupManager::new(&root).unwrap();
    let store = WriterStore::open(tmp.path().join("vault")).unwrap();
    let good = backups.create_backup(&store, 1, false).unwrap();
    let bad = backups.create_backup(&store, 3601, false).unwrap();
    let policy = BackupPolicy {
        max_auto_bytes: 0,
        recent_sync: 0,
    };
    let plan = backups.preview_cleanup(policy).unwrap();
    let db = root.join(&bad.id).join("library.sqlite");
    let mut bytes = fs::read(&db).unwrap();
    bytes[0] ^= 1;
    fs::write(&db, bytes).unwrap();
    assert!(backups.apply_cleanup(&plan).is_err());
    backups.verify_backup(&good.id).unwrap();
    fs::write(root.join(&bad.id).join("manifest.json"), b"{}").unwrap();
    assert!(backups.preview_cleanup(policy).is_err());
    assert!(backups.rotate_backups().is_err());
    backups.verify_backup(&good.id).unwrap();
}

#[test]
fn reopening_a_rotated_snapshot_does_not_recreate_it_or_block_cleanup() {
    use writer_store::schema::StoreError;
    let tmp = tempfile::tempdir().unwrap();
    let catalog = tmp.path().join("backups");
    let backups = BackupManager::new(&catalog).unwrap();
    let store = WriterStore::open(tmp.path().join("new/nested/vault")).unwrap();
    let first = backups.create_backup(&store, 1, false).unwrap();
    let second = backups.create_backup(&store, 2, false).unwrap();
    let alias = tmp.path().join("catalog-alias");
    std::os::unix::fs::symlink(&catalog, &alias).unwrap();
    for path in [catalog.join(&first.id), alias.join(&first.id)] {
        assert!(!path.exists());
        assert!(matches!(
            WriterStore::open(&path),
            Err(StoreError::BackupSnapshot)
        ));
        assert!(matches!(
            WriterStore::open_exclusive(&path),
            Err(StoreError::BackupSnapshot)
        ));
        assert!(matches!(
            backups.restore_full_library(&second.id, &path),
            Err(StoreError::BackupSnapshot)
        ));
        assert!(!path.exists());
    }
    backups.create_backup(&store, 3, false).unwrap();
    assert!(!catalog.join(second.id).exists());
}

#[test]
fn restoring_to_a_previous_path_always_revokes_the_old_sync_identity() {
    use writer_store::drive::VaultBundle;
    let tmp = tempfile::tempdir().unwrap();
    let vault = tmp.path().join("vault");
    let store = WriterStore::open(&vault).unwrap();
    let backups = BackupManager::new(tmp.path().join("backups")).unwrap();
    let original = VaultBundle::local_id(&vault).unwrap();
    rusqlite::Connection::open(store.db_path())
        .unwrap()
        .execute(
            "INSERT INTO schema_meta(key,value) VALUES ('sync_origin_id',?1)",
            [&original],
        )
        .unwrap();
    let manifest = backups.create_backup(&store, 1, true).unwrap();
    drop(store);
    fs::rename(&vault, tmp.path().join("old")).unwrap();
    let copy = backups.restore_full_library(&manifest.id, &vault).unwrap();
    let restored = VaultBundle::local_id(&vault).unwrap();
    assert_ne!(restored, original);
    assert!(
        !rusqlite::Connection::open(copy.db_path())
            .unwrap()
            .prepare("SELECT 1 FROM schema_meta WHERE key='sync_origin_id'")
            .unwrap()
            .exists([])
            .unwrap()
    );
    drop(copy);
    let _reopened = WriterStore::open_exclusive(&vault).unwrap();
    assert_eq!(VaultBundle::local_id(&vault).unwrap(), restored);
    assert_eq!(backups.verify_backup(&manifest.id).unwrap(), manifest);
}

#[test]
fn a_failed_identity_reset_cannot_publish_the_restore() {
    let tmp = tempfile::tempdir().unwrap();
    let store = WriterStore::open(tmp.path().join("vault")).unwrap();
    let backups = BackupManager::new(tmp.path().join("backups")).unwrap();
    rusqlite::Connection::open(store.db_path())
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER refuse_reset BEFORE INSERT ON schema_meta
             WHEN NEW.key='local_id' BEGIN SELECT RAISE(IGNORE); END;",
        )
        .unwrap();
    let manifest = backups.create_backup(&store, 1, true).unwrap();
    let target = tmp.path().join("restored");
    assert!(backups.restore_full_library(&manifest.id, &target).is_err());
    assert!(!target.exists());
    assert_eq!(backups.verify_backup(&manifest.id).unwrap(), manifest);
}

#[test]
fn open_backup_for_reading_or_restore_only_including_via_aliases() {
    use writer_store::{library::LibraryRepository, schema::StoreError};
    let tmp = tempfile::tempdir().unwrap();
    let vault = tmp.path().join("vault");
    let store = WriterStore::open_exclusive(&vault).unwrap();
    let root = vault.join("backups");
    let backups = BackupManager::new(&root).unwrap();
    for manual in [false, true] {
        let m = backups.create_backup(&store, 1, manual).unwrap();
        let path = root.join(&m.id);
        let alias = tmp.path().join(format!("alias-{manual}"));
        std::os::unix::fs::symlink(&path, &alias).unwrap();
        for p in [&path, &alias] {
            assert!(matches!(
                WriterStore::open_exclusive(p),
                Err(StoreError::BackupSnapshot)
            ));
            assert!(matches!(
                WriterStore::open(p),
                Err(StoreError::BackupSnapshot)
            ));
            let db = p.join("library.sqlite");
            assert!(matches!(
                LibraryRepository::new(&db).list_groups(),
                Err(StoreError::BackupSnapshot)
            ));
            assert!(
                !LibraryRepository::read_only(db)
                    .list_groups()
                    .unwrap()
                    .is_empty()
            );
        }
        assert_eq!(backups.verify_backup(&m.id).unwrap(), m);
        let restored = backups
            .restore_full_library(&m.id, tmp.path().join(format!("copy-{manual}")))
            .unwrap();
        assert!(!restored.is_read_only());
    }
}

#[test]
fn preview_refuses_incomplete_or_replaced_snapshots_and_unsafe_destinations() {
    use writer_store::{backup::OpenBackup, schema::StoreError};
    let tmp = tempfile::tempdir().unwrap();
    let vault = tmp.path().join("vault");
    let store = WriterStore::open_exclusive(&vault).unwrap();
    let root = vault.join("backups");
    let backups = BackupManager::new(&root).unwrap();
    let mut m = backups.create_backup(&store, 1, false).unwrap();
    let path = root.join(&m.id);
    let file = path.join("manifest.json");
    let missing = || {
        assert!(matches!(
            WriterStore::open(&path),
            Err(StoreError::BackupSnapshot)
        ));
        assert!(OpenBackup::open(&path).is_err());
    };
    fs::remove_file(&file).unwrap();
    missing();
    fs::write(&file, "not a manifest").unwrap();
    missing();
    fs::write(&file, serde_json::to_vec(&m).unwrap()).unwrap();
    let renamed = tmp.path().join("renamed");
    fs::rename(&path, &renamed).unwrap();
    assert!(matches!(
        WriterStore::open(&renamed),
        Err(StoreError::BackupSnapshot)
    ));
    assert!(OpenBackup::open(&renamed).is_err());
    fs::rename(&renamed, &path).unwrap();
    let preview = OpenBackup::open(&path).unwrap();
    assert!(preview.restore_to_new(&root.join("nested")).is_err());
    assert!(preview.restore_to_new(&path.join("nested")).is_err());
    let restored = tmp.path().join("out");
    m.created_at_secs += 1;
    fs::write(&file, serde_json::to_vec(&m).unwrap()).unwrap();
    assert!(preview.restore_to_new(&restored).is_err());
    assert!(!restored.exists());
    drop(preview);
    fs::write(path.join("library.sqlite-wal"), "uncommitted").unwrap();
    missing();
}

#[test]
fn rotation_leaves_occupied_and_modified_snapshots_and_rechecks_before_deletion() {
    use writer_store::backup::BackupPolicy;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("backups");
    let backups = BackupManager::new(&root).unwrap();
    let store = WriterStore::open(tmp.path().join("vault")).unwrap();
    let m = backups.create_backup(&store, 1, false).unwrap();
    let dir = root.join(&m.id);
    // An older editor already holds its own independent directory lease.
    let legacy = fs::File::open(&dir).unwrap();
    legacy.try_lock().unwrap();
    let next = backups.create_backup(&store, 2, false).unwrap();
    assert!(dir.is_dir());
    let check_skipped = || {
        let plan = backups.preview_cleanup(BackupPolicy::default()).unwrap();
        assert_eq!(plan.skipped, std::slice::from_ref(&m.id));
        assert!(!plan.can_clean());
        assert_eq!(plan.reclaim_bytes, 0);
        assert_eq!(backups.rotate_backups().unwrap(), 0);
        assert!(dir.is_dir());
    };
    check_skipped();
    legacy.unlock().unwrap();
    let removable = backups.preview_cleanup(BackupPolicy::default()).unwrap();
    assert_eq!(removable.remove, std::slice::from_ref(&m));
    legacy.try_lock().unwrap();
    assert!(backups.apply_cleanup(&removable).is_err());
    legacy.unlock().unwrap();

    fs::write(dir.join("extra.txt"), "keep me").unwrap();
    check_skipped();
    fs::remove_file(dir.join("extra.txt")).unwrap();
    fs::write(dir.join("assets/new"), "keep this too").unwrap();
    check_skipped();
    fs::remove_file(dir.join("assets/new")).unwrap();
    let db = dir.join("library.sqlite");
    let before = fs::read(&db).unwrap();
    let connection = rusqlite::Connection::open(&db).unwrap();
    connection
        .execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE extra(body TEXT)")
        .unwrap();
    assert_eq!(fs::read(&db).unwrap(), before);
    assert!(dir.join("library.sqlite-wal").metadata().unwrap().len() > 0);
    check_skipped();
    drop(connection);
    assert_ne!(fs::read(&db).unwrap(), before);
    check_skipped();
    assert_eq!(backups.verify_backup(&next.id).unwrap(), next);
}

#[test]
fn skipped_backup_keeps_its_shared_objects_even_after_interrupted_retirement() {
    use writer_core::{GroupId, SheetId, SheetSnapshot};
    use writer_store::backup::BackupPolicy;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("backups");
    let backups = BackupManager::new(&root).unwrap();
    let store = WriterStore::open(tmp.path().join("vault")).unwrap();
    let id = SheetId("one".into());
    store
        .create_sheet(
            SheetSnapshot::new(id.clone(), GroupId("inbox".into()), "A"),
            1,
        )
        .unwrap();
    let attachment = tmp.path().join("attachment");
    fs::write(&attachment, "test").unwrap();
    let hash = store
        .import_asset_for_sheet(&id, &attachment, "text/plain", "attachment", 1)
        .unwrap()
        .0;
    let blob = root.join("objects-v1").join(&hash[..2]).join(&hash);
    let first = backups.create_backup(&store, 1, false).unwrap();
    let empty = WriterStore::open(tmp.path().join("empty")).unwrap();
    let dir = root.join(&first.id);
    let legacy = fs::File::open(&dir).unwrap();
    legacy.try_lock().unwrap();
    backups.create_backup(&empty, 2, false).unwrap();
    assert!(dir.exists() && blob.exists());
    let trash = root.join(".retired-v1");
    fs::create_dir(&trash).unwrap();
    fs::write(trash.join(".sanxiu-backup-retired"), b"").unwrap();
    let retired = trash.join(&first.id);
    fs::rename(dir, &retired).unwrap();
    let preview = backups.preview_cleanup(BackupPolicy::default()).unwrap();
    assert_eq!(preview.skipped, [first.id]);
    backups.apply_cleanup(&preview).unwrap();
    assert!(retired.exists() && blob.exists());
    legacy.unlock().unwrap();
    backups.rotate_backups().unwrap();
    assert!(!retired.exists() && !blob.exists());
}

#[test]
fn cache_usage_counts_only_the_active_profile_with_a_valid_marker() {
    use writer_store::profile::Profile;
    let tmp = tempfile::tempdir().unwrap();
    let backups = BackupManager::new(tmp.path().join("backups")).unwrap();
    let usage = || {
        backups
            .preview_cleanup(Default::default())
            .unwrap()
            .cache_bytes
    };
    for profile in [Profile::Dev, Profile::Daily] {
        let path = tmp.path().join(profile.cache_name());
        fs::create_dir(&path).unwrap();
        fs::write(
            path.join("0".repeat(64)),
            vec![1; if profile.is_dev() { 4096 } else { 2048 }],
        )
        .unwrap();
    }
    assert_eq!(usage(), 0);
    for profile in [Profile::Dev, Profile::Daily] {
        fs::write(
            tmp.path()
                .join(profile.cache_name())
                .join("sanxiu-v2.cache"),
            b"",
        )
        .unwrap();
    }
    assert_eq!(
        usage(),
        if Profile::current().is_dev() {
            4096
        } else {
            2048
        }
    );
}
