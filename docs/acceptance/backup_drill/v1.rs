mod common;
use common::*;
use writer_core::{ByteOffset, EditTransaction, Selection, TextEdit};
use writer_core::{GroupId, SheetId, SheetSnapshot};
use writer_store::{
    assets::AssetStore, backup::BackupManager, library::LibraryRepository,
    writer_queue::WriterStore,
};
fn main() {
    let root = path();
    match action().as_str() {
        "create" => {
            let store = WriterStore::open(root.join("vault")).unwrap();
            assert!(store.is_new_library());
            let id = note();
            let deleted = SheetId("deleted".into());
            for (key, body) in [(id.clone(), original()), (deleted.clone(), "废纸篓".into())] {
                store
                    .create_sheet(SheetSnapshot::new(key, GroupId("inbox".into()), &body), 10)
                    .unwrap();
            }
            let hash = store.assets().write_blob(image()).unwrap();
            let db = rusqlite::Connection::open(store.db_path()).unwrap();
            AssetStore::register_asset_ref(
                &db,
                &hash,
                "image/png",
                image().len(),
                "pixel.png",
                "sheet",
                &id.0,
                "image",
                11,
            )
            .unwrap();
            let repo = LibraryRepository::new(store.db_path());
            repo.trash_sheet(&deleted, 12).unwrap();
            repo.add_keyword_to_sheet("notes", &id, "实验", "#ffffff")
                .unwrap();
            store.create_version(&id, "改前", 13).unwrap();
            verify(&store, 1, "");
            println!("old create · v1 · verified");
        }
        "check-downgrade" => {
            let store = WriterStore::open(root.join("vault")).unwrap();
            assert!(store.is_read_only());
            assert!(store.create_version(&note(), "must fail", 50).is_err());
            assert!(
                BackupManager::for_vault(root.join("vault/backups"), true)
                    .unwrap()
                    .rotate_backups()
                    .is_err()
            );
            println!("old reader · v2 · refused writes and cleanup");
        }
        "rollback" => {
            let manager = BackupManager::new(root.join("archive")).unwrap();
            let saved = only_file(&root, "archive/old-id");
            assert!(manager.verify_backup(&saved).unwrap().manual_locked);
            let copy = manager
                .restore_full_library(&saved, root.join("rollback"))
                .unwrap();
            assert!(!copy.is_read_only());
            verify(&copy, 1, "");
            edit(&copy, "回退后");
            drop(copy);
            verify(
                &WriterStore::open(root.join("rollback")).unwrap(),
                1,
                "回退后",
            );
            println!("old restore · v1 · edited and reopened");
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
