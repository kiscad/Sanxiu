//! C03/C16. Every "remote", vault, image and offline transfer is synthetic.
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};
use std::{fs, io::Cursor, os::unix::fs::symlink, path::Path};
use tempfile::TempDir;
use writer_core::{GroupId, SheetId, SheetSnapshot};
use writer_store::{
    backup::{BackupManager, BackupPolicy, BackupSource, CapturePackage, OpenBackup},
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
fn setup() -> (TempDir, WriterStore, BackupManager) {
    let tmp = TempDir::new().unwrap();
    let local = tmp.path().join("local");
    let store = vault(&local, "first note");
    let manager = BackupManager::new(local.join("backups")).unwrap();
    (tmp, store, manager)
}

#[test]
fn same_note_bytes_with_or_without_private_sources_and_pull_preserves_them() {
    let (tmp, local, manager) = setup();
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
    let prior = manager.list_backups().unwrap().pop().unwrap();
    assert_eq!(prior.source, BackupSource::Sync);
    assert_eq!(prior.capture.unwrap().blobs, 1);
    let restore = tmp.path().join("prior");
    let _restored = manager.restore_full_library(&prior.id, &restore).unwrap();
    check_capture(&restore, &r);
}

#[test]
fn combined_manual_and_automatic_backups_preserve_their_own_versions() {
    let (tmp, store, manager) = setup();
    let root = tmp.path().join("local");
    let old = manager.create_backup(&store, 1, true).unwrap();
    assert!(old.capture.is_none());
    let r = sample(&root, "manual");
    let manual = manager.create_backup(&store, 2, true).unwrap();
    assert_eq!(manual.capture.as_ref().unwrap().blobs, 1);
    let s = sample(&root, "scheduled");
    let scheduled = manager.create_backup(&store, 3, false).unwrap();
    let original = VaultBundle::local_id(&root).unwrap();
    for m in [&old, &manual, &scheduled] {
        assert_eq!(manager.verify_backup(&m.id).unwrap(), *m);
        let dest = tmp.path().join(&m.id);
        let _copy = manager.restore_full_library(&m.id, &dest).unwrap();
        assert_ne!(VaultBundle::local_id(&dest).unwrap(), original);
        if m.id == old.id {
            assert!(!dest.join("capture-v1").exists());
        } else {
            check_capture(&dest, &r);
            assert_eq!(
                CaptureStore::open(&dest)
                    .unwrap()
                    .receipt(&s.request_id)
                    .unwrap()
                    .is_some(),
                m.id == scheduled.id
            );
        }
    }
    let other = vault(&tmp.path().join("only-note"), "other");
    manager
        .import_sheet_copy(
            &other,
            &manual.id,
            &SheetId("test".into()),
            GroupId("inbox".into()),
            40,
        )
        .unwrap();
    assert!(!tmp.path().join("only-note/capture-v1").exists());
}

#[test]
fn manual_directory_travels_alone_but_an_automatic_point_needs_its_pool() {
    let (tmp, store, manager) = setup();
    let root = tmp.path().join("local");
    let r = sample(&root, "transfer");
    let manual = manager.create_backup(&store, 1, true).unwrap();
    let automatic = manager.create_backup(&store, 2, false).unwrap();
    let offline = tmp.path().join("offline");
    fs::create_dir(&offline).unwrap();
    for m in [&manual, &automatic] {
        fs::rename(root.join("backups").join(&m.id), offline.join(&m.id)).unwrap();
    }
    let preview = OpenBackup::open(&offline.join(&manual.id)).unwrap();
    let dest = tmp.path().join("recovered");
    preview.restore_to_new(&dest).unwrap();
    check_capture(&dest, &r);
    assert!(OpenBackup::open(&offline.join(&automatic.id)).is_err());
    fs::rename(
        root.join("backups/capture-objects-v1"),
        offline.join("capture-objects-v1"),
    )
    .unwrap();
    let preview = OpenBackup::open(&offline.join(&automatic.id)).unwrap();
    let second = tmp.path().join("automatic");
    preview.restore_to_new(&second).unwrap();
    check_capture(&second, &r);
}

#[test]
fn published_identity_follows_local_material_but_join_isolates_even_on_equal_content() {
    for equal in [true, false] {
        let (tmp, local, manager) = setup();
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
        let m = manager.list_backups().unwrap().pop().unwrap();
        assert!(m.capture.is_some() && m.is_protected());
        assert_eq!(m.source, BackupSource::BeforeJoin);
        let recovered = tmp.path().join("recovered");
        let _copy = manager.restore_full_library(&m.id, &recovered).unwrap();
        check_capture(&recovered, &r);
        // A new local library can start at the previous one's serial.
        // The pre-join point must not suppress its first automatic backup.
        sample(&root, "after-join");
        assert!(
            manager
                .backup_captures_if_due(&local, m.created_at_secs + 1)
                .unwrap()
                .is_some()
        );
    }
}

#[test]
fn opening_an_empty_panel_does_not_prevent_first_import() {
    let (tmp, store, _) = setup();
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
    let (tmp, store, _) = setup();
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
    let (tmp, store, _) = setup();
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

#[test]
fn missing_or_unlabelled_capture_payload_cannot_masquerade_as_an_old_backup() {
    let (tmp, store, manager) = setup();
    let root = tmp.path().join("local");
    sample(&root, "recover");
    let m = manager.create_backup(&store, 1, true).unwrap();
    let dir = root.join("backups").join(&m.id);
    let target = tmp.path().join("restore");
    let payload = dir.join("capture-v1.bundle");
    let saved = fs::read(&payload).unwrap();
    fs::write(&payload, &saved[..saved.len() - 1]).unwrap();
    assert!(manager.verify_backup(&m.id).is_err());
    fs::remove_file(&payload).unwrap();
    assert!(manager.list_backups().unwrap().is_empty());
    assert!(manager.restore_full_library(&m.id, &target).is_err());
    assert!(!target.exists());
    let mut json = serde_json::to_value(&m).unwrap();
    json.as_object_mut().unwrap().remove("capture");
    json["layout"] = "embedded".into();
    fs::write(
        dir.join("manifest.json"),
        serde_json::to_vec(&json).unwrap(),
    )
    .unwrap();
    assert!(manager.verify_backup(&m.id).is_err());
    assert!(manager.restore_full_library(&m.id, &target).is_err());
    assert!(manager.list_backups().unwrap().is_empty());
    assert!(manager.preview_cleanup(BackupPolicy::default()).is_err());
    assert!(!target.exists());
}

#[test]
fn rotation_accounts_for_capture_files_and_respects_unknown_files() {
    let (tmp, store, manager) = setup();
    let root = tmp.path().join("local");
    sample(&root, "rotate");
    let old = manager.create_backup(&store, 1, false).unwrap();
    let dir = root.join("backups").join(&old.id);
    fs::write(dir.join("foreign"), "not ours").unwrap();
    let new = manager.create_backup(&store, 2, false).unwrap();
    let policy = BackupPolicy {
        max_auto_bytes: 0,
        recent_sync: 0,
    };
    let before = manager.preview_cleanup(policy).unwrap();
    assert!(before.skipped.contains(&old.id));
    assert!(before.by_source[&BackupSource::Scheduled] > old.capture.as_ref().unwrap().bytes);
    fs::remove_file(dir.join("foreign")).unwrap();
    let plan = manager.preview_cleanup(policy).unwrap();
    assert_eq!(plan.remove, [old]);
    assert_eq!(manager.apply_cleanup(&plan).unwrap(), 1);
    assert!(!dir.exists());
    assert_eq!(manager.verify_backup(&new.id).unwrap(), new);
}

#[test]
fn capture_only_schedule_is_debounced_and_a_restored_or_imported_vault_starts_fresh() {
    let (tmp, store, mgr) = setup();
    let root = tmp.path().join("local");
    assert!(mgr.backup_captures_if_due(&store, 10).unwrap().is_none());
    assert!(!root.join("capture-v1").exists());
    let captures = CaptureStore::open(&root).unwrap();
    assert!(mgr.backup_captures_if_due(&store, 20).unwrap().is_none());
    let r = sample(&root, "first-save");
    let first = mgr.backup_captures_if_due(&store, 40).unwrap().unwrap();
    assert_eq!(first.source, BackupSource::Scheduled);
    assert!(mgr.backup_captures_if_due(&store, 4000).unwrap().is_none());
    captures.add_note(&r.request_id, "additional note").unwrap();
    assert!(mgr.backup_captures_if_due(&store, 3639).unwrap().is_none());
    let later = mgr.backup_captures_if_due(&store, 3640).unwrap().unwrap();
    assert_ne!(first.id, later.id);
    assert!(mgr.backup_captures_if_due(&store, 7240).unwrap().is_none());
    let dest = tmp.path().join("restored");
    let restored = mgr.restore_full_library(&later.id, &dest).unwrap();
    let new_mgr = BackupManager::new(dest.join("backups")).unwrap();
    assert!(
        new_mgr
            .backup_captures_if_due(&restored, 3700)
            .unwrap()
            .is_some()
    );
    assert!(
        new_mgr
            .backup_captures_if_due(&restored, 8000)
            .unwrap()
            .is_none()
    );
    let file = tmp.path().join("reading.package");
    CapturePackage::export(&store, &file).unwrap();
    let target = tmp.path().join("imported");
    let other = vault(&target, "destination");
    CapturePackage::import(&other, &file).unwrap();
    let imported = BackupManager::new(target.join("backups")).unwrap();
    assert!(
        imported
            .backup_captures_if_due(&other, 100)
            .unwrap()
            .is_some()
    );
    assert!(
        imported
            .backup_captures_if_due(&other, 4100)
            .unwrap()
            .is_none()
    );
}

#[test]
fn image_pool_has_its_own_budget_and_collection_never_removes_a_matching_note_asset() {
    use writer_store::assets::AssetStore;
    let (tmp, store, mgr) = setup();
    let root = tmp.path().join("local");
    let r = sample(&root, "pool");
    let picture = png();
    let hash = store.assets().write_blob(&picture).unwrap();
    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    AssetStore::register_asset_ref(
        &conn,
        &hash,
        "image/png",
        picture.len(),
        "test.png",
        "sheet",
        "test",
        "inline",
        10,
    )
    .unwrap();
    drop(conn);
    let manual = mgr.create_backup(&store, 4, true).unwrap();
    let a = mgr.create_backup(&store, 6, false).unwrap();
    let b = mgr.create_backup(&store, 3606, false).unwrap();
    let pool_path = |pool: &str| {
        root.join("backups")
            .join(pool)
            .join(&hash.0[..2])
            .join(&hash.0)
    };
    let local_image = pool_path("capture-objects-v1");
    let note_image = pool_path("objects-v1");
    assert!(local_image.is_file() && note_image.is_file());
    assert_eq!(manual.capture.as_ref().unwrap().shared_bytes, 0);
    for m in [&a, &b] {
        assert_eq!(
            m.capture.as_ref().unwrap().shared_bytes,
            picture.len() as u64
        );
        assert_eq!(mgr.verify_backup(&m.id).unwrap(), *m);
    }
    let initial = mgr.preview_cleanup(BackupPolicy::default()).unwrap();
    assert_eq!(initial.capture_shared_bytes, picture.len() as u64);
    assert_eq!(initial.shared_bytes, (picture.len() * 2) as u64);
    assert_eq!(
        initial.kept_auto_bytes,
        initial.by_source[&BackupSource::Scheduled] + initial.shared_bytes
    );
    let no_budget = BackupPolicy {
        max_auto_bytes: 0,
        recent_sync: 0,
    };
    let plan = mgr.preview_cleanup(no_budget).unwrap();
    assert_eq!(plan.remove, [a]);
    mgr.apply_cleanup(&plan).unwrap();
    assert!(local_image.exists());
    let c = CaptureStore::open(&root).unwrap();
    c.set_trashed(&r.source_id, true).unwrap();
    c.purge(&r.source_id).unwrap();
    let last = mgr.create_backup(&store, 7206, false).unwrap();
    let plan = mgr.preview_cleanup(no_budget).unwrap();
    assert_eq!(plan.remove, [b]);
    assert!(plan.reclaim_bytes > picture.len() as u64);
    mgr.apply_cleanup(&plan).unwrap();
    assert!(!local_image.exists());
    assert!(note_image.is_file());
    assert_eq!(mgr.verify_backup(&last.id).unwrap(), last);
    let dest = tmp.path().join("manual-recovery");
    let _copy = mgr.restore_full_library(&manual.id, &dest).unwrap();
    check_capture(&dest, &r);
}

#[test]
fn damaged_pool_or_a_missing_manifest_reference_never_leads_to_false_recovery_or_gc() {
    let (tmp, store, mgr) = setup();
    let root = tmp.path().join("local");
    sample(&root, "protected");
    let m = mgr.create_backup(&store, 4, false).unwrap();
    let sha = format!("{:x}", Sha256::digest(png()));
    let image = root
        .join("backups/capture-objects-v1")
        .join(&sha[..2])
        .join(&sha);
    let dest = tmp.path().join("damaged");
    fs::write(&image, b"not a picture").unwrap();
    assert!(mgr.verify_backup(&m.id).is_err());
    assert!(mgr.restore_full_library(&m.id, &dest).is_err());
    assert!(!dest.exists());
    fs::write(&image, png()).unwrap();
    assert_eq!(mgr.verify_backup(&m.id).unwrap(), m);
    let manifest = root.join("backups").join(&m.id).join("manifest.json");
    let mut edited = serde_json::to_value(&m).unwrap();
    edited["capture"]["pooled"] = serde_json::json!([]);
    fs::write(manifest, serde_json::to_vec(&edited).unwrap()).unwrap();
    assert!(mgr.verify_backup(&m.id).is_err());
    assert!(mgr.rotate_backups().is_err());
    assert_eq!(fs::read(&image).unwrap(), png());
}
