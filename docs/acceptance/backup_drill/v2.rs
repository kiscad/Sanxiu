mod common;
use common::*;
use std::fs;
use writer_core::{ByteOffset, EditTransaction, Selection, TextEdit};
use writer_store::{
    backup::{BackupAssets, BackupManager, BackupSource},
    drive::VaultBundle,
    schema::CURRENT_SCHEMA_VERSION,
    writer_queue::WriterStore,
};
fn main() {
    let root = path();
    let archive = root.join("archive");
    let mgr = BackupManager::new(&archive).unwrap();
    match action().as_str() {
        "upgrade" => {
            let current = WriterStore::open(root.join("vault")).unwrap();
            assert!(!current.is_read_only());
            verify(&current, CURRENT_SCHEMA_VERSION, "");
            let old_digest = VaultBundle::logical_digest(&current).unwrap();
            let before = BackupManager::new(root.join("vault/backups")).unwrap();
            let snapshots = before.list_backups().unwrap();
            assert_eq!(snapshots.len(), 1);
            let old = before.verify_backup(&snapshots[0].id).unwrap();
            assert_eq!(old.source, BackupSource::BeforeUpgrade);
            assert_eq!(old.layout, BackupAssets::Embedded);
            assert!(old.is_protected());
            edit(&current, "升级后");
            verify(&current, CURRENT_SCHEMA_VERSION, "升级后");
            let digest = VaultBundle::logical_digest(&current).unwrap();
            assert_ne!(digest, old_digest);
            let latest = mgr.create_backup(&current, 200, true).unwrap();
            assert_eq!(latest.layout, BackupAssets::Embedded);
            fs::write(archive.join("old-id"), &old.id).unwrap();
            fs::write(archive.join("new-id"), &latest.id).unwrap();
            fs::write(archive.join("old-digest"), old_digest).unwrap();
            fs::write(archive.join("new-digest"), digest).unwrap();
            println!("current · protected upgrade and independent manual copy");
        }
        "verify-live" => {
            let current = WriterStore::open(root.join("vault")).unwrap();
            verify(&current, CURRENT_SCHEMA_VERSION, "升级后");
            assert_eq!(
                VaultBundle::logical_digest(&current).unwrap(),
                only_file(&archive, "new-digest")
            );
            assert!(
                mgr.verify_backup(&only_file(&archive, "old-id"))
                    .unwrap()
                    .is_protected()
            );
            println!("current · downgrade attempt preserved v2");
        }
        "restore" => {
            assert!(!root.join("vault").exists());
            assert_eq!(mgr.list_backups().unwrap().len(), 2);
            for (name, prefix) in [("old", ""), ("new", "升级后")] {
                let id = only_file(&archive, &format!("{name}-id"));
                let expected = only_file(&archive, &format!("{name}-digest"));
                let target = root.join(name);
                let restored = mgr.restore_full_library(&id, &target).unwrap();
                verify(&restored, CURRENT_SCHEMA_VERSION, prefix);
                assert_eq!(restored.verify_integrity().unwrap(), 1);
                assert_eq!(VaultBundle::logical_digest(&restored).unwrap(), expected);
                assert!(mgr.restore_full_library(&id, &target).is_err());
                println!("current · {name} · digest={expected} · history/image/tag/trash verified");
            }
        }
        _ => panic!("unsupported drill command"),
    }
}

fn edit(store: &WriterStore, prefix: &str) {
    let id = note();
    let initial = store.load_sheet(&id).unwrap();
    let tx = EditTransaction::simple_text(
        initial.rev,
        TextEdit::insert(ByteOffset(0), prefix),
        Selection::caret(ByteOffset(0)),
        Selection::caret(ByteOffset(prefix.len())),
        false,
        "recovery drill",
    );
    store.commit_transaction(id, tx, 100).unwrap();
}
