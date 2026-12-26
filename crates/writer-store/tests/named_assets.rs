//! Only private temporary roots are used here. A display name or a prefix
//! must never turn arbitrary files into assets, or assets into orphans.
use sha2::{Digest, Sha256};
use std::{fs, os::unix::fs::symlink};
use tempfile::TempDir;
use writer_core::{GroupId, SheetId, SheetSnapshot};
use writer_store::{assets::resolve_blob_path, writer_queue::WriterStore};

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
