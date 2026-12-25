//! Exercise offline recovery through the real binary, isolated from the active profile.
use rusqlite::Connection;
use std::{fs, path::Path, process::Command};
use writer_core::{GroupId, SheetId, SheetSnapshot};
use writer_store::{backup::BackupManager, drive::VaultBundle, writer_queue::WriterStore};

fn cli(root: &Path, command: &str, args: &[&Path], code: i32) -> String {
    let active = root.join("unrelated-active-vault");
    let out = Command::new(env!("CARGO_BIN_EXE_writer"))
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
fn verify_recover_verify_preserves_newer_local_notes_and_is_idempotent() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let vault = root.join("本地 文库");
    let backups = root.join("离线 备份");
    let store = WriterStore::open(&vault).unwrap();
    note(&store, "first");
    let (blob, _) = attachment(&store, b"original");
    let manager = BackupManager::new(&backups).unwrap();
    let saved = manager.create_backup(&store, 10, true).unwrap();
    let backup = backups.join(&saved.id);
    let local = note(&store, "only on this computer");
    let digest = VaultBundle::logical_digest(&store).unwrap();
    drop(store);

    fs::remove_file(&blob).unwrap();
    let error = cli(root, "verify-vault", &[&vault], 1);
    assert!(error.contains(&saved.assets[0]), "{error}");
    assert!(!blob.exists(), "diagnosis must not recover files");
    cli(root, "recover-assets", &[&vault, &backups], 1);
    assert!(!blob.exists(), "must require an individual backup");
    assert!(cli(root, "recover-assets", &[&vault, &backup], 0).contains("1 asset"));
    assert_eq!(fs::read(&blob).unwrap(), b"original");
    assert!(cli(root, "verify-vault", &[&vault], 0).contains("1 asset"));
    assert!(cli(root, "recover-assets", &[&vault, &backup], 0).contains("0 assets"));

    let repaired = WriterStore::open(&vault).unwrap();
    assert_eq!(VaultBundle::logical_digest(&repaired).unwrap(), digest);
    assert_eq!(repaired.load_sheet(&local).unwrap().text_string(), local.0);
    assert_eq!(
        manager.verify_backup(&saved.id).unwrap().db_sha256,
        saved.db_sha256
    );
}

#[test]
fn incomplete_and_corrupt_backups_fail_without_discarding_local_bytes() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let vault = root.canonicalize().unwrap().join("vault");
    let backups = root.join("backups");
    let manager = BackupManager::new(&backups).unwrap();
    let store = WriterStore::open(&vault).unwrap();
    note(&store, "first");
    let (first, _) = attachment(&store, b"first asset");
    let partial = backups.join(manager.create_backup(&store, 10, true).unwrap().id);
    let (second, second_hash) = attachment(&store, b"second asset");
    let complete = backups.join(manager.create_backup(&store, 11, true).unwrap().id);
    let corrupt = backups.join(manager.create_backup(&store, 12, true).unwrap().id);
    drop(store);

    fs::remove_file(&first).unwrap();
    fs::write(&second, b"damaged local bytes").unwrap();
    // Protected snapshots retain full hash names regardless of the local display name.
    fs::write(
        corrupt
            .join("assets")
            .join(&second_hash[..2])
            .join(&second_hash),
        b"corrupt backup",
    )
    .unwrap();
    cli(root, "recover-assets", &[&vault, &corrupt], 1);
    assert!(
        !first.exists(),
        "verify the whole source before installing any files"
    );
    assert_eq!(fs::read(&second).unwrap(), b"damaged local bytes");

    let error = cli(root, "recover-assets", &[&vault, &partial], 1);
    assert!(error.contains("1 still missing"), "{error}");
    assert_eq!(fs::read(&first).unwrap(), b"first asset");
    assert_eq!(fs::read(&second).unwrap(), b"damaged local bytes");
    cli(root, "verify-vault", &[&vault], 1);
    assert!(cli(root, "recover-assets", &[&vault, &complete], 0).contains("1 asset"));
    assert!(cli(root, "verify-vault", &[&vault], 0).contains("2 assets"));
    assert_eq!(fs::read(&second).unwrap(), b"second asset");
    let preserved = fs::read_dir(second.parent().unwrap())
        .unwrap()
        .any(|entry| {
            let path = entry.unwrap().path().join(&second_hash);
            fs::read(path).is_ok_and(|bytes| bytes == b"damaged local bytes")
        });
    assert!(preserved, "damaged original must be retained locally");
}

#[test]
fn invalid_arguments_and_missing_paths_never_create_a_library() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let missing = root.join("missing");
    cli(root, "verify-vault", &[], 2);
    cli(root, "verify-vault", &[&missing, &missing], 2);
    cli(root, "recover-assets", &[&missing], 2);
    cli(root, "verify-vault", &[&missing], 1);
    cli(
        root,
        "recover-assets",
        &[&missing, &missing.join("bk-1")],
        1,
    );
    assert!(!missing.exists());
}

#[test]
fn verify_reports_a_missing_binding_without_auto_repairing_it() {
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
    let backups = root.join("backups");
    let manager = BackupManager::new(&backups).unwrap();
    let backup = backups.join(manager.create_backup(&store, 4, true).unwrap().id);
    let db = Connection::open(store.db_path()).unwrap();
    drop(store);
    assert_eq!(
        db.execute("DELETE FROM asset_refs WHERE owner_id='second'", [])
            .unwrap(),
        1
    );
    let generation = || {
        db.query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0))
            .unwrap()
    };
    let before = generation();
    let error = cli(root, "verify-vault", &[&vault], 1);
    assert!(error.contains(&hash), "{error}");
    assert_eq!(generation(), before, "diagnostic modified the database");
    assert_eq!(fs::read(&blob).unwrap(), b"intact bytes");
    cli(root, "recover-assets", &[&vault, &backup], 0);
    assert!(cli(root, "verify-vault", &[&vault], 0).contains("1 asset"));
    assert_eq!(fs::read(blob).unwrap(), b"intact bytes");
}

#[test]
fn recovery_copy_cli_never_uses_the_active_vault_or_overwrites_a_destination() {
    let dir = tempfile::tempdir().unwrap();
    let copy = dir.path().join("drafts");
    let target = dir.path().join("restored");
    let id = SheetId("draft".into());
    let draft = SheetSnapshot::new(id.clone(), GroupId("old".into()), "未提交的中文草稿");
    writer_io::exchange::export_native_exchange_bundle(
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

#[test]
fn migrate_every_revision_and_compare_again_without_opening_a_vault() {
    use sha2::{Digest, Sha256};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let source = root.join("source");
    let vault = root.join("fixture");
    let store = WriterStore::open(&vault).unwrap();
    note(&store, "first");
    fs::create_dir(&source).unwrap();
    let stage = root.join("first.bundle");
    let meta = VaultBundle::create(&store, &stage, 3).unwrap();
    let namespace = format!("{:x}", Sha256::digest(b"main"))[..16].to_owned();
    let name = format!(
        "01-{namespace}-0-{}-{}-3-1.bundle",
        meta.digest, meta.sha256
    );
    fs::rename(stage, source.join(&name)).unwrap();
    let archive = root.join("仓库 快照");
    let dest = root.join("新仓库");
    cli(root, "verify-archive", &[], 2);
    cli(root, "archive-repository", &[&source], 2);
    assert!(cli(root, "repository-usage", &[&source], 0).contains("远端余量未知"));
    cli(root, "archive-repository", &[&source, &archive], 0);
    cli(root, "verify-archive", &[&archive], 0);
    cli(root, "migrate-repository", &[&archive, &dest], 0);
    cli(root, "compare-repository", &[&archive, &dest], 0);
    cli(root, "verify-repository", &[&dest, Path::new("main")], 0);
    let restored = root.join("restored");
    cli(root, "restore-bundle", &[&dest.join(&name), &restored], 0);
    let recovered = WriterStore::open(&restored).unwrap();
    assert_eq!(
        VaultBundle::logical_digest(&recovered).unwrap(),
        meta.digest
    );
    fs::remove_file(dest.join(name)).unwrap();
    cli(root, "compare-repository", &[&archive, &dest], 1);
}
