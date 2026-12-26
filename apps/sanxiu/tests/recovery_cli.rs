//! Exercise offline recovery through the real binary, isolated from the active profile.
use std::{fs, path::Path, process::Command};
use sanxiu_core::{GroupId, SheetId, SheetSnapshot};
use sanxiu_store::writer_queue::WriterStore;

fn cli(root: &Path, command: &str, args: &[&Path], code: i32) -> String {
    let active = root.join("unrelated-active-vault");
    let out = Command::new(env!("CARGO_BIN_EXE_sanxiu"))
        .current_dir(root)
        .env_clear()
        .env("HOME", root)
        .env("WRITER_DATA_DIR", &active)
        .arg(command)
        .args(args)
        .output()
        .unwrap();
    assert!(!active.exists(), "recovery opened the active vault");
    assert_eq!(out.status.code(), Some(code), "{out:?}");
    let (message, empty) = if code == 0 {
        (out.stdout, out.stderr)
    } else {
        (out.stderr, out.stdout)
    };
    assert!(empty.is_empty(), "{empty:?}");
    let message = String::from_utf8(message).unwrap();
    assert!(!message.trim().is_empty());
    message
}

fn note(store: &WriterStore, id: &str) -> SheetId {
    let sheet = SheetId(id.into());
    store
        .create_sheet(
            SheetSnapshot::new(sheet.clone(), GroupId("inbox".into()), id),
            1,
        )
        .unwrap();
    sheet
}

fn attachment(store: &WriterStore, bytes: &[u8]) -> (std::path::PathBuf, String) {
    let source = store.db_path().with_file_name("import.bin");
    fs::write(&source, bytes).unwrap();
    let hash = store
        .import_asset_for_sheet(
            &SheetId("first".into()),
            &source,
            "application/octet-stream",
            "attachment",
            2,
        )
        .unwrap();
    fs::remove_file(source).unwrap();
    (store.assets().path_for(&hash.0), hash.0)
}

#[test]
fn invalid_arguments_and_missing_paths_never_create_a_library() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let missing = root.join("missing");
    cli(root, "verify-vault", &[], 2);
    cli(root, "verify-vault", &[&missing, &missing], 2);
    cli(root, "verify-vault", &[&missing], 1);
    assert!(!missing.exists());
}

#[test]
fn verify_reports_a_missing_asset_without_auto_repairing_it() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let vault = root.join("vault");
    let store = WriterStore::open(&vault).unwrap();
    note(&store, "first");
    let (blob, hash) = attachment(&store, b"intact bytes");
    store
        .create_sheet(
            SheetSnapshot::new(
                SheetId("second".into()),
                GroupId("inbox".into()),
                &format!("![photo](asset://{hash}.png)"),
            ),
            3,
        )
        .unwrap();
    drop(store);
    assert!(cli(root, "verify-vault", &[&vault], 0).contains("1 assets"));
    fs::remove_file(&blob).unwrap();
    let before = fs::read(vault.join("FORMAT")).unwrap();
    let error = cli(root, "verify-vault", &[&vault], 1);
    assert!(error.contains(&hash) || error.contains("Verification failed"), "{error}");
    assert_eq!(fs::read(vault.join("FORMAT")).unwrap(), before);
    assert!(!blob.exists(), "diagnostic must not recreate files");
}

#[test]
fn recovery_copy_cli_never_uses_the_active_vault_or_overwrites_a_destination() {
    let dir = tempfile::tempdir().unwrap();
    let copy = dir.path().join("drafts");
    let target = dir.path().join("restored");
    let id = SheetId("draft".into());
    let draft = SheetSnapshot::new(id.clone(), GroupId("old".into()), "未提交的中文草稿");
    sanxiu_export::exchange::export_native_exchange_bundle(
        &copy,
        "recovery",
        &[draft],
        &Default::default(),
    )
    .unwrap();
    assert!(
        cli(dir.path(), "restore-drafts", &[&copy, &target], 0)
            .contains("Original creation time missing")
    );
    cli(dir.path(), "restore-drafts", &[&copy, &target], 1);
    let restored = WriterStore::open_exclusive(target).unwrap();
    assert_eq!(
        restored.load_sheet(&id).unwrap().text_string(),
        "未提交的中文草稿"
    );
    assert!(restored.verify_integrity().is_ok());
}
