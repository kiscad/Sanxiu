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
