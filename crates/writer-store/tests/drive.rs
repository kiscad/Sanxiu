//! Full-vault handoff, using independent stores and no remote service.
use rusqlite::Connection;
use sha2::{Digest, Sha256};
use std::fs;
use tempfile::TempDir;
use writer_core::{GroupId, SheetId, SheetSnapshot};
use writer_store::{
    assets::AssetStore,
    backup::BackupManager,
    documents::read_document,
    drive::{MAX_BUNDLE_BYTES, VaultBundle},
    library::LibraryRepository,
    writer_queue::{FaultInjector, WriterStore},
};

fn fixture(text: &str) -> (TempDir, WriterStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = WriterStore::open(dir.path()).unwrap();
    store
        .create_sheet(
            SheetSnapshot::new(SheetId("sync".into()), GroupId("inbox".into()), text),
            100,
        )
        .unwrap();
    (dir, store)
}

fn attach(store: &WriterStore) -> String {
    let data = b"test attachment";
    let key = store.assets().write_blob(data).unwrap();
    let c = Connection::open(store.db_path()).unwrap();
    AssetStore::register_asset_ref(
        &c,
        &key,
        "image/png",
        data.len(),
        "name.png",
        "sheet",
        "sync",
        "inline",
        1,
    )
    .unwrap();
    key.0
}
fn digest(s: &WriterStore) -> String {
    VaultBundle::logical_digest(s).unwrap()
}

#[test]
fn handoff_preserves_metadata_and_referenced_assets_but_keeps_local_state_private() {
    let (root, a) = fixture("内容 and text");
    let id = SheetId("sync".into());
    let repo = LibraryRepository::new(a.db_path());
    repo.create_group(GroupId("z".into()), "Parent", None)
        .unwrap();
    repo.create_group(GroupId("a".into()), "Child", Some(GroupId("z".into())))
        .unwrap();
    repo.set_sheet_pinned(&GroupId("inbox".into()), &id, true)
        .unwrap();
    repo.add_keyword_to_sheet("notes", &id, "tag", "#ffffff")
        .unwrap();
    let other = SheetId("trash".into());
    a.create_sheet(
        SheetSnapshot::new(other.clone(), GroupId("a".into()), "Recoverable"),
        101,
    )
    .unwrap();
    repo.trash_sheet(&other, 102).unwrap();
    let key = attach(&a);
    let before = digest(&a);
    Connection::open(a.db_path())
        .unwrap()
        .execute(
            "INSERT INTO workspace_state VALUES('private','local-only-selection')",
            [],
        )
        .unwrap();
    // Only the wire format's explicit column allowlist may leave a device.
    Connection::open(a.db_path())
        .unwrap()
        .execute_batch(
            "ALTER TABLE sheets ADD COLUMN device_hint TEXT DEFAULT 'private-machine-identifier';",
        )
        .unwrap();
    assert_eq!(digest(&a), before);
    let bundle = root.path().join("vault.bundle");
    let m = VaultBundle::create(&a, &bundle, 505).unwrap();
    assert_eq!((m.assets, m.sheets, m.created_at_secs), (1, 2, 505));
    assert_eq!(m.digest, before);
    assert_eq!(VaultBundle::verify(&bundle, m.bytes).unwrap(), m);
    let bytes = fs::read(&bundle).unwrap();
    assert_eq!(m.sha256, format!("{:x}", Sha256::digest(&bytes)));
    for local_only in [
        "local-only-selection",
        "private-machine-identifier",
        "SQLite format 3",
    ] {
        assert!(!String::from_utf8_lossy(&bytes).contains(local_only));
    }
    let other_dir = root.path().join("restored");
    let b = VaultBundle::restore(&bundle, &other_dir, MAX_BUNDLE_BYTES).unwrap();
    assert_eq!(digest(&b), before);
    assert!(b.assets().verify_blob(&key).unwrap());
    let b_repo = LibraryRepository::new(b.db_path());
    assert_eq!(b_repo.list_trashed_sheets().unwrap().len(), 1);
    assert!(b_repo.sheet_summary(&id).unwrap().pinned);
    let note = read_document(b.db_path(), &id).unwrap();
    assert_eq!(note.tags, vec!["tag"]);
    assert_eq!(note.markdown, "内容 and text");
    assert!(VaultBundle::restore(&bundle, &other_dir, MAX_BUNDLE_BYTES).is_err());
    assert!(VaultBundle::create(&a, &bundle, 105).is_err());
    assert_eq!(fs::read(&bundle).unwrap(), bytes);
}

#[test]
fn reject_corruption_before_publishing_or_backing_up() {
    let (root, a) = fixture("Source");
    let (_b, b) = fixture("Unchanged");
    let old = digest(&b);
    let key = attach(&a);
    let bundle = root.path().join("vault.bundle");
    let m = VaultBundle::create(&a, &bundle, 100).unwrap();
    assert!(VaultBundle::verify(&bundle, m.bytes - 1).is_err());
    let bytes = fs::read(&bundle).unwrap();
    let mut altered = bytes.clone();
    let end = altered.len() - 32;
    altered[end - 1] ^= 1;
    // Replace the trailer too. Even a transport with a valid checksum can't
    // substitute different bytes for the same content-addressed asset.
    let checksum = Sha256::digest(&altered[..end]);
    altered[end..].copy_from_slice(&checksum);
    let mut extra = bytes.clone();
    extra.push(1);
    let mut bad_header = bytes.clone();
    bad_header[0] = 0;
    for invalid in [&bytes[..end - 1], &extra, &altered, &bad_header] {
        fs::write(&bundle, invalid).unwrap();
        assert!(VaultBundle::verify(&bundle, MAX_BUNDLE_BYTES).is_err());
        assert!(VaultBundle::apply(&b, &bundle, &old, MAX_BUNDLE_BYTES).is_err());
        let dst = root.path().join("bad");
        assert!(VaultBundle::restore(&bundle, &dst, MAX_BUNDLE_BYTES).is_err());
        assert!(!dst.exists());
        assert_eq!(digest(&b), old);
        assert!(!b.assets().path_for(&key).exists());
    }
    fs::remove_file(a.assets().path_for(&key)).unwrap();
    let missing = root.path().join("missing.bundle");
    assert!(VaultBundle::create(&a, &missing, 102).is_err());
    assert!(!missing.exists());
}

#[test]
fn apply_checks_baseline_under_lock_and_takes_verified_safety_backup() {
    let (root, a) = fixture("Remote");
    let (local, b) = fixture("Local");
    let key = attach(&a);
    let bundle = root.path().join("remote.bundle");
    let m = VaultBundle::create(&a, &bundle, 100).unwrap();
    let previous = digest(&b);
    let id = SheetId("sync".into());
    LibraryRepository::new(b.db_path())
        .set_sheet_pinned(&GroupId("inbox".into()), &id, true)
        .unwrap();
    let current = digest(&b);
    assert_ne!(previous, current);
    assert!(VaultBundle::apply(&b, &bundle, &previous, m.bytes).is_err());
    let backups = BackupManager::new(local.path().join("backups")).unwrap();
    assert!(backups.list_backups().unwrap().is_empty());
    assert_eq!(digest(&b), current);
    b.set_faults(FaultInjector {
        fail_before_commit: true,
        ..Default::default()
    });
    assert!(VaultBundle::apply(&b, &bundle, &current, m.bytes).is_err());
    assert_eq!(digest(&b), current);
    b.set_faults(FaultInjector::default());
    let conn = Connection::open(b.db_path()).unwrap();
    conn.execute(
        "INSERT INTO workspace_state VALUES('local','leave me here')",
        [],
    )
    .unwrap();
    assert_eq!(
        VaultBundle::apply(&b, &bundle, &current, m.bytes).unwrap(),
        m
    );
    assert_eq!(digest(&b), m.digest);
    assert_eq!(b.load_sheet(&id).unwrap().text_string(), "Remote");
    assert_eq!(
        conn.query_row(
            "SELECT payload_json FROM workspace_state WHERE scope='local'",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "leave me here"
    );
    assert!(b.assets().verify_blob(&key).unwrap());
    let saved = backups.list_backups().unwrap();
    assert_eq!(saved.len(), 2);
    for entry in saved {
        assert!(!entry.is_protected());
        assert_eq!(entry.source, writer_store::backup::BackupSource::Sync);
        backups.verify_backup(&entry.id).unwrap();
        let copy = backups
            .restore_sheet_as_copy(&entry.id, &id, GroupId("inbox".into()))
            .unwrap();
        assert_eq!(copy.text_string(), "Local");
    }
    drop(conn);
    drop(b);
    assert_eq!(digest(&WriterStore::open(local.path()).unwrap()), m.digest);
}

#[test]
fn reject_missing_reference_cycle_or_incompatible_schema() {
    use writer_core::{AssetHash, ByteOffset, InlineObject, ObjectId, ObjectKind};
    use writer_store::schema::CURRENT_SCHEMA_VERSION;

    let (root, a) = fixture("rejected");
    let out = root.path().join("invalid.bundle");
    let c = Connection::open(a.db_path()).unwrap();
    c.execute(
        "UPDATE schema_meta SET value=? WHERE key='schema_version'",
        [CURRENT_SCHEMA_VERSION + 1],
    )
    .unwrap();
    assert!(VaultBundle::logical_digest(&a).is_err());
    assert!(VaultBundle::create(&a, &out, 100).is_err());
    c.execute(
        "UPDATE schema_meta SET value=? WHERE key='schema_version'",
        [CURRENT_SCHEMA_VERSION],
    )
    .unwrap();

    c.execute("UPDATE nodes SET parent_id=id", []).unwrap();
    assert!(VaultBundle::create(&a, &out, 100).is_err());
    c.execute("UPDATE nodes SET parent_id=NULL", []).unwrap();

    let mut note = SheetSnapshot::new(SheetId("image".into()), GroupId("inbox".into()), "x");
    note.objects.push(InlineObject {
        id: ObjectId::generate(),
        start: ByteOffset(0),
        end: ByteOffset(1),
        kind: ObjectKind::Image {
            asset: Some(AssetHash("a".repeat(64))),
            caption: "unregistered".into(),
        },
    });
    a.create_sheet(note, 100).unwrap();
    assert!(VaultBundle::create(&a, &out, 100).is_err());
    assert!(!out.exists());
}

#[test]
fn cleared_library_remains_empty_after_lost_acknowledgement_and_reopen() {
    let root = tempfile::tempdir().unwrap();
    let a = WriterStore::open(root.path()).unwrap();
    let path = root.path().join("empty.bundle");
    let manifest = VaultBundle::create(&a, &path, 105).unwrap();
    assert_eq!(manifest.sheets, 0);
    let (local, b) = fixture("can recover from local backup");
    let old = digest(&b);
    b.set_faults(FaultInjector {
        fail_after_commit_before_ack: true,
        ..Default::default()
    });
    assert_eq!(
        VaultBundle::apply(&b, &path, &old, MAX_BUNDLE_BYTES).unwrap(),
        manifest
    );
    drop(b);
    let reopened = WriterStore::open(local.path()).unwrap();
    assert!(!reopened.is_new_library());
    assert_eq!(digest(&reopened), manifest.digest);
    let db = Connection::open(reopened.db_path()).unwrap();
    for table in ["sheets", "checkpoints", "sheet_index", "note_documents"] {
        assert_eq!(
            db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                .get::<_, u64>(0))
                .unwrap(),
            0
        );
    }
}

#[test]
fn digest_cache_observes_external_commits_and_local_identity_stays_private() {
    let (root, a) = fixture("note A");
    let identity = VaultBundle::local_id(root.path()).unwrap();
    let first = VaultBundle::local_summary(&a).unwrap();
    assert_eq!(first.1, 1);
    assert_eq!(first, VaultBundle::local_summary(&a).unwrap());
    let external = WriterStore::open(root.path()).unwrap();
    external
        .create_sheet(
            SheetSnapshot::new(SheetId("second".into()), GroupId("inbox".into()), "note B"),
            200,
        )
        .unwrap();
    let updated = VaultBundle::local_summary(&a).unwrap();
    assert_ne!(first.0, updated.0);
    assert_eq!(updated.1, 2);
    let bundle = root.path().join("example.bundle");
    VaultBundle::create(&a, &bundle, 201).unwrap();
    assert!(!String::from_utf8_lossy(&fs::read(&bundle).unwrap()).contains(&identity));
    let (other, b) = fixture("independent");
    let other_id = VaultBundle::local_id(other.path()).unwrap();
    VaultBundle::apply(&b, bundle, &digest(&b), MAX_BUNDLE_BYTES).unwrap();
    assert_ne!(identity, other_id);
    assert_eq!(other_id, VaultBundle::local_id(other.path()).unwrap());
    assert_eq!(updated, VaultBundle::local_summary(&b).unwrap());
}

#[test]
fn compresses_repeated_text_and_rejects_incorrect_expansion_length() {
    let text = "My draft and its revisions. 书写与思考。\n".repeat(8192);
    let (root, store) = fixture(&text);
    let bundle = root.path().join("compressed.bundle");
    let manifest = VaultBundle::create(&store, &bundle, 900).unwrap();
    assert!(manifest.bytes * 8 < text.len() as u64);
    assert_eq!(
        VaultBundle::verify(&bundle, manifest.bytes).unwrap(),
        manifest
    );
    let mut bytes = fs::read(&bundle).unwrap();
    let offset = b"SANXIU-VAULT\x01".len() + 16;
    for size in [10, MAX_BUNDLE_BYTES, MAX_BUNDLE_BYTES + 1] {
        bytes[offset..offset + 8].copy_from_slice(&size.to_le_bytes());
        let end = bytes.len() - 32;
        let hash = Sha256::digest(&bytes[..end]);
        bytes[end..].copy_from_slice(&hash);
        fs::write(&bundle, &bytes).unwrap();
        assert!(VaultBundle::verify(&bundle, manifest.bytes).is_err());
    }
}
