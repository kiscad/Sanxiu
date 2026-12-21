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
