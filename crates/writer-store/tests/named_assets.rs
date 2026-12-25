//! Only private temporary roots are used here. A display name or a prefix
//! must never turn arbitrary files into assets, or assets into orphans.
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::{MetadataExt, symlink},
};
use tempfile::TempDir;
use writer_core::{GroupId, SheetId, SheetSnapshot};
use writer_store::{
    assets::{AssetStore, resolve_blob_path},
    backup::BackupManager,
    drive::{MAX_BUNDLE_BYTES, VaultBundle},
    writer_queue::WriterStore,
};

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn vault() -> (TempDir, WriterStore) {
    let test = tempfile::tempdir().unwrap();
    let store = WriterStore::open(test.path().join("vault")).unwrap();
    store
        .create_sheet(
            SheetSnapshot::new(SheetId("s".into()), GroupId("inbox".into()), "Note"),
            1,
        )
        .unwrap();
    (test, store)
}

fn legacy(store: &WriterStore, data: &[u8], name: &str) -> String {
    let h = store.assets().write_blob(data).unwrap();
    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    AssetStore::register_asset_ref(
        &conn,
        &h,
        "application/octet-stream",
        data.len(),
        name,
        "sheet",
        "s",
        "attachment",
        2,
    )
    .unwrap();
    h.0
}

#[test]
fn original_name_keeps_one_file_and_uncommitted_aliases_share_it() {
    let (_temp, store) = vault();
    let root = store.assets().root();
    let data = b"some bytes";
    let hash = digest(data);
    let name = "中文 空格.v2.lottie";
    let asset = store
        .stage_editor_asset(data, "application/zip+dotlottie", name)
        .unwrap();
    let alias = store
        .stage_editor_asset(data, "application/octet-stream", "alias.bin")
        .unwrap();
    let dir = root.join(&hash[..12]);
    let path = dir.join(name);
    assert_eq!(alias.hash(), asset.hash());
    assert_eq!(resolve_blob_path(root, &hash), Some(path.clone()));
    assert_eq!(fs::read(&path).unwrap(), data);
    assert_eq!(fs::read_dir(root).unwrap().count(), 1);
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    let unrelated = dir.join("keep.txt");
    fs::write(&unrelated, b"mine").unwrap();
    drop((asset, alias));
    let plan = store.preview_asset_cleanup().unwrap();
    assert_eq!(plan.files.len(), 1);
    assert_eq!(plan.files[0].path, path);
    assert_eq!(store.apply_asset_cleanup(&plan).unwrap(), 1);
    assert_eq!(fs::read(unrelated).unwrap(), b"mine");
    assert_eq!(resolve_blob_path(root, &hash), None);
}

#[test]
fn name_sanitization_prefix_collision_and_changed_file_cannot_redirect_a_uri() {
    let (temp, store) = vault();
    let root = store.assets().root();
    let data = b"picture";
    let hash = digest(data);
    let short = root.join(&hash[..12]);
    fs::create_dir(&short).unwrap();
    fs::write(short.join("image.png"), b"another").unwrap();
    assert_eq!(resolve_blob_path(root, &hash), None);
    let asset = store
        .stage_editor_asset(data, "image/png", "../../private\\image.png")
        .unwrap();
    let path = root.join(&hash[..16]).join("image.png");
    assert_eq!(resolve_blob_path(root, asset.hash()), Some(path.clone()));
    assert_eq!(fs::read(short.join("image.png")).unwrap(), b"another");
    fs::write(&path, b"changed").unwrap();
    assert_eq!(resolve_blob_path(root, &hash), None);
    fs::remove_file(&path).unwrap();
    let outside = temp.path().join("outside");
    fs::write(&outside, data).unwrap();
    symlink(&outside, &path).unwrap();
    assert_eq!(resolve_blob_path(root, &hash), None);
    assert!(
        store
            .stage_editor_asset(data, "image/png", "image.png")
            .is_err()
    );
    assert_eq!(fs::read(outside).unwrap(), data);
    let long = format!("{}.png", "动画".repeat(100));
    let item = store.stage_editor_asset(b"x", "image/png", &long).unwrap();
    let name = store.assets().path_for(item.hash());
    assert!(name.file_name().unwrap().len() <= 255);
    assert_eq!(name.extension().unwrap(), "png");
}

#[test]
fn explicit_migration_is_restartable_and_preserves_content_and_backup_layout() {
    let (temp, store) = vault();
    let name = "原始资源.lottie";
    let data = b"legacy payload";
    let h = legacy(&store, data, name);
    let old = store.assets().path_for(&h);
    let marker = old.with_extension("preview.thorvg");
    fs::write(&marker, "leave this alone").unwrap();
    let inode = old.metadata().unwrap().ino();
    let before = VaultBundle::logical_digest(&store).unwrap();
    let lease = store.assets().acquire_lease("editing");
    assert!(store.organize_assets().is_err());
    drop(lease);
    assert_eq!(store.organize_assets().unwrap(), 1);
    assert_eq!(store.organize_assets().unwrap(), 0);
    assert!(!old.exists());
    assert!(marker.exists());
    let path = store.assets().root().join(&h[..12]).join(name);
    assert_eq!(path.metadata().unwrap().ino(), inode);
    assert_eq!(store.assets().path_for(&h), path);
    assert_eq!(store.verify_integrity().unwrap(), 1);
    assert_eq!(VaultBundle::logical_digest(&store).unwrap(), before);
    let backups = temp.path().join("backups");
    let manager = BackupManager::new(&backups).unwrap();
    let backup = manager.create_backup(&store, 3, true).unwrap();
    let embedded = backups.join(&backup.id).join("assets");
    assert_eq!(fs::read(embedded.join(&h[..2]).join(&h)).unwrap(), data);
    assert!(!embedded.join(&h[..12]).exists());
    let recovered = manager
        .restore_full_library(&backup.id, temp.path().join("recovered"))
        .unwrap();
    let bundle = temp.path().join("a.bundle");
    VaultBundle::create(&store, &bundle, 4).unwrap();
    let restored =
        VaultBundle::restore(&bundle, temp.path().join("restored"), MAX_BUNDLE_BYTES).unwrap();
    let peer = WriterStore::open(temp.path().join("peer")).unwrap();
    VaultBundle::apply(
        &peer,
        &bundle,
        &VaultBundle::logical_digest(&peer).unwrap(),
        MAX_BUNDLE_BYTES,
    )
    .unwrap();
    for copy in [&recovered, &restored, &peer] {
        assert_eq!(
            copy.assets().path_for(&h),
            copy.assets().root().join(&h[..12]).join(name)
        );
        assert_eq!(fs::read(copy.assets().path_for(&h)).unwrap(), data);
        assert_eq!(VaultBundle::logical_digest(copy).unwrap(), before);
    }
    fs::write(&path, b"damaged bytes").unwrap();
    assert!(store.verify_integrity().is_err());
    assert_eq!(
        manager.recover_attachment(&store, &h).unwrap(),
        Some(backup.id)
    );
    assert_eq!(fs::read(&path).unwrap(), data);
    assert!(
        fs::read_dir(path.parent().unwrap())
            .unwrap()
            .flatten()
            .any(|e| fs::read(e.path().join(&h)).is_ok_and(|bytes| bytes == b"damaged bytes"))
    );
}

#[test]
fn migration_refuses_damage_and_symlinks_and_never_overwrites_an_existing_name() {
    let (temp, store) = vault();
    let h = legacy(&store, b"old", "data.bin");
    let path = store.assets().path_for(&h);
    fs::write(&path, b"bad").unwrap();
    assert!(store.organize_assets().is_err());
    assert_eq!(fs::read(&path).unwrap(), b"bad");
    fs::write(&path, b"old").unwrap();
    let short = store.assets().root().join(&h[..12]);
    let outside = temp.path().join("private");
    fs::create_dir(&outside).unwrap();
    symlink(&outside, &short).unwrap();
    assert!(store.organize_assets().is_err());
    assert!(path.is_file());
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    fs::remove_file(&short).unwrap();
    fs::create_dir(&short).unwrap();
    fs::write(short.join("data.bin"), b"my own file").unwrap();
    assert_eq!(store.organize_assets().unwrap(), 1);
    assert_eq!(fs::read(short.join("data.bin")).unwrap(), b"my own file");
    assert_eq!(
        fs::read(store.assets().root().join(&h[..16]).join("data.bin")).unwrap(),
        b"old"
    );
}

#[test]
fn simultaneous_staging_under_different_names_publishes_one_file() {
    let (_temp, store) = vault();
    let start = std::sync::Barrier::new(8);
    let bytes = b"one shared image";
    std::thread::scope(|scope| {
        for i in 0..8 {
            let store = &store;
            let start = &start;
            scope.spawn(move || {
                start.wait();
                let asset = store
                    .stage_editor_asset(bytes, "image/png", &format!("item-{i}.png"))
                    .unwrap();
                assert_eq!(asset.hash(), digest(bytes));
            });
        }
    });
    let h = digest(bytes);
    let root = store.assets().root();
    assert_eq!(fs::read_dir(root).unwrap().count(), 1);
    assert_eq!(fs::read_dir(root.join(&h[..12])).unwrap().count(), 1);
    assert_eq!(
        fs::read(resolve_blob_path(root, &h).unwrap()).unwrap(),
        bytes
    );
}
