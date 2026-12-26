//! C03/C16. Every "remote", vault, image and offline transfer is synthetic.
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};
use std::{fs, io::Cursor, os::unix::fs::symlink, path::Path};
use tempfile::TempDir;
use writer_core::{GroupId, SheetId, SheetSnapshot};
use writer_store::{
    backup::{BackupSource, CapturePackage},
    capture::{Block, CaptureInput, CaptureStore, Receipt, Selection},
    drive::{MAX_BUNDLE_BYTES, VaultBundle},
    writer_queue::{FaultInjector, WriterStore},
};

fn vault(root: &Path, text: &str) -> WriterStore {
    let store = WriterStore::open_exclusive(root).unwrap();
    store
        .create_sheet(
            SheetSnapshot::new(SheetId("test".into()), GroupId("inbox".into()), text),
            1,
        )
        .unwrap();
    store
}
fn png() -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(4, 4)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    bytes.into_inner()
}
fn sample(root: &Path, request: &str) -> Receipt {
    let c = CaptureStore::open(root).unwrap();
    let image = Block {
        kind: "image".into(),
        image: STANDARD.encode(png()),
        text: "图注".into(),
        ..Default::default()
    };
    let receipt = c
        .save(CaptureInput {
            request_id: request.into(),
            author: "合成作者".into(),
            title: "断网仍能查证".into(),
            url: "https://example.com/article".into(),
            note: "private note".into(),
            scope: "full".into(),
            blocks: vec![
                Block {
                    kind: "paragraph".into(),
                    text: format!("仅本地的原文 {request}"),
                    ..Default::default()
                },
                image.clone(),
                image,
            ],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(receipt.saved_images, 2);
    receipt
}
fn check_capture(root: &Path, r: &Receipt) {
    let captures = CaptureStore::open_existing(root).unwrap().unwrap();
    assert_eq!(captures.receipt(&r.request_id).unwrap().as_ref(), Some(r));
    let hash = format!("{:x}", Sha256::digest(png()));
    assert_eq!(
        fs::read(captures.image_path(&hash).unwrap()).unwrap(),
        png()
    );
}
fn setup() -> (TempDir, WriterStore) {
    let tmp = TempDir::new().unwrap();
    let local = tmp.path().join("local");
    let store = vault(&local, "first note");
    (tmp, store)
}

#[test]
fn same_note_bytes_with_or_without_private_sources_and_pull_preserves_them() {
    let (tmp, local) = setup();
    let root = tmp.path().join("local");
    let first = tmp.path().join("first.vault");
    let after = tmp.path().join("after.vault");
    let expected = VaultBundle::create(&local, &first, 33).unwrap();
    let r = sample(&root, "local");
    assert_eq!(
        VaultBundle::logical_digest(&local).unwrap(),
        expected.digest
    );
    assert_eq!(VaultBundle::create(&local, &after, 33).unwrap(), expected);
    assert_eq!(fs::read(&first).unwrap(), fs::read(&after).unwrap());
    let other = tmp.path().join("other");
    let dst = VaultBundle::restore(&after, &other, MAX_BUNDLE_BYTES).unwrap();
    assert!(CaptureStore::open_existing(&other).unwrap().is_none());
    assert!(!other.join("capture-v1").exists());
    dst.create_sheet(
        SheetSnapshot::new(
            SheetId("remote".into()),
            GroupId("inbox".into()),
            "remote note",
        ),
        20,
    )
    .unwrap();
    let remote = tmp.path().join("remote.vault");
    VaultBundle::create(&dst, &remote, 42).unwrap();
    VaultBundle::apply(&local, &remote, &expected.digest, MAX_BUNDLE_BYTES).unwrap();
    check_capture(&root, &r);
}

#[test]
fn published_identity_follows_local_material_but_join_isolates_even_on_equal_content() {
    for equal in [true, false] {
        let (tmp, local) = setup();
        let root = tmp.path().join("local");
        let r = sample(&root, "before");
        let stale = CaptureStore::open(&root).unwrap();
        VaultBundle::renew_sync_identity(&local).unwrap();
        assert!(stale.receipt(&r.request_id).is_err());
        check_capture(&root, &r);
        let stale = CaptureStore::open(&root).unwrap();
        let remote = vault(&tmp.path().join("remote"), "remote");
        let source = tmp.path().join("in.vault");
        VaultBundle::create(&remote, &source, 12).unwrap();
        let perform = || {
            if equal {
                VaultBundle::renew_join_identity(&local)
            } else {
                VaultBundle::apply_with_source(
                    &local,
                    &source,
                    &VaultBundle::logical_digest(&local).unwrap(),
                    MAX_BUNDLE_BYTES,
                    BackupSource::BeforeJoin,
                )
                .map(|_| ())
            }
        };
        local.set_faults(FaultInjector {
            fail_before_commit: true,
            ..Default::default()
        });
        assert!(perform().is_err());
        check_capture(&root, &r);
        local.set_faults(FaultInjector {
            fail_after_commit_before_ack: true,
            ..Default::default()
        });
        perform().unwrap();
        assert!(stale.receipt(&r.request_id).is_err());
        assert!(CaptureStore::open_existing(&root).unwrap().is_none());
    }
}

#[test]
fn opening_an_empty_panel_does_not_prevent_first_import() {
    let (tmp, store) = setup();
    let sample = sample(&tmp.path().join("local"), "initial");
    let pkg = tmp.path().join("first.package");
    CapturePackage::export(&store, &pkg).unwrap();
    let dest = tmp.path().join("dest");
    let other = vault(&dest, "unmodified");
    let stale = CaptureStore::open(&dest).unwrap();
    let unexpected = dest.join("capture-v1/personal-file");
    fs::write(&unexpected, b"preserve").unwrap();
    assert!(CapturePackage::import(&other, &pkg).is_err());
    assert_eq!(fs::read(&unexpected).unwrap(), b"preserve");
    fs::remove_file(&unexpected).unwrap();
    assert!(CapturePackage::import(&other, &pkg).unwrap());
    assert!(stale.receipt(&sample.request_id).is_err());
    check_capture(&dest, &sample);
    assert!(!CapturePackage::import(&other, &pkg).unwrap());
}

#[test]
fn portable_capture_transfer_is_explicit_repeatable_and_never_overwrites_other_data() {
    let (tmp, store) = setup();
    let root = tmp.path().join("local");
    let r = sample(&root, "import");
    let pkg = tmp.path().join("reading.bundle");
    let topic = GroupId("device-private-topic".into());
    store
        .create_study_project(topic.clone(), "test", 4)
        .unwrap();
    let capture = CaptureStore::open(&root).unwrap();
    capture.set_project(&r.source_id, &topic.0, true).unwrap();
    let ranges = [Selection {
        block: 0,
        start: 0,
        end: "仅本地".len(),
    }];
    let mark = capture.mark(&r.revision_id, &ranges, "本机划线").unwrap();
    let citation = capture.cite(&r.revision_id, &ranges).unwrap();
    capture.confirm_citation(&citation.id).unwrap();
    capture
        .set_progress(&r.source_id, "reading", 0, "仅本地".len())
        .unwrap();
    let revision = sample(&root, "second-version");
    assert_ne!(r.revision_id, revision.revision_id);
    assert_eq!(r.source_id, revision.source_id);
    let meta = CapturePackage::export(&store, &pkg).unwrap();
    assert_eq!(
        (meta.sources, meta.revisions, meta.anchors, meta.blobs),
        (1, 2, 2, 1)
    );
    assert_eq!(CapturePackage::preview(&pkg).unwrap(), meta);
    let raw = fs::read(&pkg).unwrap();
    assert_eq!(raw.len() as u64, meta.bytes);
    assert_eq!(format!("{:x}", Sha256::digest(&raw)), meta.sha256);
    for private in [
        VaultBundle::local_id(&root).unwrap(),
        "device-private-topic".into(),
        "first note".into(),
    ] {
        assert!(!String::from_utf8_lossy(&raw).contains(&private));
    }
    assert!(CapturePackage::export(&store, &pkg).is_err());
    assert!(CapturePackage::export(&store, &root.join("nested")).is_err());
    let dest = tmp.path().join("other");
    let other = vault(&dest, "unrelated");
    other.create_study_project(topic, "other", 5).unwrap();
    let before = VaultBundle::logical_digest(&other).unwrap();
    assert!(CapturePackage::import(&other, &pkg).unwrap());
    check_capture(&dest, &r);
    let imported = CaptureStore::open(&dest).unwrap();
    let (article, recovered) = imported.resolve(&citation.id).unwrap();
    assert_eq!(citation, recovered);
    assert_eq!(article.summary.revision_id, r.revision_id);
    assert_eq!(article.summary.offset, "仅本地".len());
    assert_eq!(imported.marks(&r.source_id).unwrap(), [mark]);
    assert!(article.projects.is_empty());
    let s = sample(&dest, "later");
    assert!(!CapturePackage::import(&other, &pkg).unwrap());
    check_capture(&dest, &s);
    assert!(CapturePackage::import(&store, &pkg).is_err());
    assert_eq!(VaultBundle::logical_digest(&other).unwrap(), before);
}

#[test]
fn invalid_package_is_never_published_even_if_external_hash_is_recomputed() {
    let (tmp, store) = setup();
    let root = tmp.path().join("local");
    sample(&root, "tamper");
    let pkg = tmp.path().join("good");
    CapturePackage::export(&store, &pkg).unwrap();
    let bytes = fs::read(&pkg).unwrap();
    let dest = tmp.path().join("dest");
    let other = vault(&dest, "unchanged");
    let bad = tmp.path().join("bad");
    let mut bad_blob = bytes.clone();
    let end = bytes.len() - 32;
    bad_blob[end - 1] ^= 1;
    let trailer = Sha256::digest(&bad_blob[..end]);
    bad_blob[end..].copy_from_slice(&trailer);
    let mut extra = bytes.clone();
    extra.push(1);
    for data in [&bytes[..end], &bad_blob, &extra] {
        fs::write(&bad, data).unwrap();
        assert!(CapturePackage::preview(&bad).is_err());
        assert!(CapturePackage::import(&other, &bad).is_err());
        assert!(!dest.join("capture-v1").exists());
    }
    let alias = tmp.path().join("symlink");
    symlink(&pkg, &alias).unwrap();
    assert!(CapturePackage::preview(&alias).is_err());
    other.set_faults(FaultInjector {
        force_read_only: true,
        ..Default::default()
    });
    assert!(CapturePackage::import(&other, &pkg).is_err());
    assert!(!dest.join("capture-v1").exists());
}
