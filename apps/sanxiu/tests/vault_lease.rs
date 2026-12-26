#![cfg(unix)]
use std::process::Command;
use sanxiu_core::{GroupId, SheetId, SheetSnapshot};
use sanxiu_store::{library::LibraryRepository, schema::StoreError, writer_queue::WriterStore};

#[test]
fn duplicate_writer_is_stopped_before_sqlite_and_readers_still_work() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("real");
    let alias = dir.path().join("alias");
    let store = WriterStore::open_exclusive(&root).unwrap();
    store
        .create_sheet(
            SheetSnapshot::new(SheetId("one".into()), GroupId("inbox".into()), "原稿"),
            1,
        )
        .unwrap();
    std::os::unix::fs::symlink(&root, &alias).unwrap();
    assert!(matches!(
        WriterStore::open_exclusive(&alias),
        Err(StoreError::VaultBusy)
    ));
    let cli = |vault: &std::path::Path, argv: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_sanxiu"))
            .env_clear()
            .env("HOME", dir.path())
            .env("WRITER_DATA_DIR", vault)
            .args(argv)
            .output()
            .unwrap()
    };
    let write = cli(&alias, &["new-sheet"]);
    assert!(!write.status.success());
    assert!(String::from_utf8_lossy(&write.stderr).contains("already open"));
    for args in [
        vec!["list-sheets"],
        vec!["read-note", "one"],
        vec!["export", "one"],
    ] {
        let read = cli(&alias, &args);
        assert!(read.status.success(), "{:?}", read);
        assert!(String::from_utf8_lossy(&read.stdout).contains("原稿"));
    }
    assert!(
        cli(&dir.path().join("other"), &["new-sheet"])
            .status
            .success()
    );
    let repo = LibraryRepository::read_only(store.db_path());
    assert!(repo.trash_sheet(&SheetId("one".into()), 2).is_err());
    assert_eq!(repo.list_all_sheet_summaries().unwrap().len(), 1);
    drop(store);
    assert!(cli(&alias, &["new-sheet"]).status.success());
    let empty = dir.path().join("locked");
    std::fs::create_dir(&empty).unwrap();
    let guard = std::fs::File::open(&empty).unwrap();
    guard.try_lock().unwrap();
    assert!(!cli(&empty, &["new-sheet"]).status.success());
    assert_eq!(std::fs::read_dir(&empty).unwrap().count(), 0);
}
