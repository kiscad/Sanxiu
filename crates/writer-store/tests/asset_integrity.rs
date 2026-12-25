//! Exercise editor URIs, structured images, recoverable history and discarded
//! legacy bindings using independent disposable vaults only.
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};
use std::fs;
use tempfile::TempDir;
use writer_core::{
    AssetHash, ByteOffset, EditTransaction, GroupId, InlineObject, ObjectId, ObjectKind, Selection,
    SheetId, SheetSnapshot, SubDocument, TextEdit,
};
use writer_store::{
    backup::{BackupManager, BackupManifest},
    drive::{MAX_BUNDLE_BYTES, VaultBundle},
    library::LibraryRepository,
    schema::StoreError,
    writer_queue::{FaultInjector, WriterStore},
};

fn inbox() -> GroupId {
    GroupId("inbox".into())
}

fn note() -> SheetId {
    SheetId("note".into())
}

fn fixture() -> (TempDir, WriterStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = WriterStore::open(dir.path().join("vault")).unwrap();
    store
        .create_sheet(SheetSnapshot::new(note(), inbox(), "第一段\n"), 1)
        .unwrap();
    (dir, store)
}

fn import(store: &WriterStore, bytes: &[u8], role: &str) -> String {
    let path = store.db_path().with_file_name("import");
    fs::write(&path, bytes).unwrap();
    let hash = store
        .import_asset_for_sheet(&note(), &path, "image/png", role, 2)
        .unwrap();
    fs::remove_file(&path).unwrap();
    hash.0
}

fn replace(store: &WriterStore, id: &SheetId, text: &str) {
    let sheet = store.load_sheet(id).unwrap();
    let tx = EditTransaction::simple_text(
        &sheet,
        TextEdit::replace(ByteOffset(0), ByteOffset(sheet.len_bytes()), text),
        Selection::caret(ByteOffset(0)),
        Selection::caret(ByteOffset(text.len())),
        false,
        "fixture",
    );
    store.commit_transaction(id.clone(), tx, 10).unwrap();
}

fn roles(store: &WriterStore, id: &SheetId, hash: &str) -> Vec<String> {
    let db = Connection::open(store.db_path()).unwrap();
    db.prepare("SELECT role FROM asset_refs WHERE owner_kind='sheet' AND owner_id=?1 AND sha256=?2 ORDER BY role")
        .unwrap().query_map(params![id.0,hash], |r| r.get::<_, String>(0)).unwrap()
        .collect::<Result<_, _>>().unwrap()
}

fn roundtrip(dir: &TempDir, store: &WriterStore, expected: usize) -> WriterStore {
    let path = dir.path().join("snapshot.bundle");
    let summary = VaultBundle::create(store, &path, 30).unwrap();
    assert_eq!(summary.assets, expected as u64);
    assert_eq!(
        summary,
        VaultBundle::verify(&path, MAX_BUNDLE_BYTES).unwrap()
    );
    let other = VaultBundle::restore(&path, dir.path().join("other"), MAX_BUNDLE_BYTES).unwrap();
    assert_eq!(VaultBundle::logical_digest(&other).unwrap(), summary.digest);
    assert_eq!(other.verify_integrity().unwrap(), expected);
    assert_eq!(store.gc_orphan_assets().unwrap(), 0);
    assert_eq!(store.verify_integrity().unwrap(), expected);
    other
}

#[test]
fn split_assigns_each_image_to_its_half_then_merge_and_purge_preserve_it() {
    let (dir, store) = fixture();
    let a = import(&store, b"left", "image");
    let b = import(&store, b"right", "dotlottie");
    let left = format!("第一段\n![](asset://{a}.PNG)\n");
    let right = format!("![动画](asset://{b}.lottie)\n");
    replace(&store, &note(), &format!("{left}{right}"));
    let (_, second, _) = store.split_sheet(&note(), left.len(), true, 11).unwrap();
    assert_eq!(roles(&store, &note(), &a), ["image"]);
    assert_eq!(roles(&store, &note(), &b), ["history"]);
    assert_eq!(roles(&store, &second.id, &b), ["dotlottie"]);
    assert!(roles(&store, &second.id, &a).is_empty());
    let other = roundtrip(&dir, &store, 2);
    assert_eq!(other.load_sheet(&second.id).unwrap().text_string(), right);
    other.merge_sheets(&note(), &second.id, "", 12).unwrap();
    assert_eq!(roles(&other, &note(), &b), ["dotlottie"]);
    assert_eq!(other.purge_trashed_sheets(13).unwrap(), 1);
    assert_eq!(other.verify_integrity().unwrap(), 2);
    assert_eq!(
        other.load_sheet(&note()).unwrap().text_string(),
        format!("{left}{right}")
    );
}

#[test]
fn restored_version_reacquires_current_role_and_copy_does_not_inherit_history() {
    let (dir, store) = fixture();
    let key = import(&store, b"version only", "image");
    let uri = format!("![图](asset://{key}.png)");
    replace(&store, &note(), &uri);
    let version = store.create_version(&note(), "带图", 11).unwrap();
    replace(&store, &note(), "当前已删图");
    assert_eq!(roles(&store, &note(), &key), ["history"]);
    let repo = LibraryRepository::new(store.db_path());
    let copy = repo.duplicate_sheet(&note(), 12).unwrap();
    assert!(roles(&store, &copy, &key).is_empty());
    let other = roundtrip(&dir, &store, 1);
    let restored = other.restore_version(&note(), &version, 30).unwrap();
    assert_eq!(restored.text_string(), uri);
    assert_eq!(roles(&other, &note(), &key), ["image"]);
    assert!(other.assets().verify_blob(&key).unwrap());
    let backups = BackupManager::new(dir.path().join("backups")).unwrap();
    let backup = backups.create_backup(&store, 40, true).unwrap();
    assert_eq!(backup.assets, std::slice::from_ref(&key));
    let clean = WriterStore::open(dir.path().join("copy")).unwrap();
    let copy = backups
        .import_sheet_copy(&clean, &backup.id, &note(), inbox(), 42)
        .unwrap();
    assert!(roles(&clean, &copy.id, &key).is_empty());
    assert_eq!(clean.verify_integrity().unwrap(), 0);
    let full = backups
        .restore_full_library(&backup.id, dir.path().join("full"))
        .unwrap();
    full.restore_version(&note(), &version, 50).unwrap();
    assert!(full.assets().verify_blob(&key).unwrap());
    repo.trash_sheet(&note(), 51).unwrap();
    assert_eq!(store.gc_orphan_assets().unwrap(), 0);
    assert_eq!(store.purge_trashed_sheets(51).unwrap(), 1);
    assert!(!store.assets().verify_blob(&key).unwrap());
}

#[test]
fn shared_hash_custom_roles_pending_import_and_unnamed_history_are_independent() {
    let (dir, store) = fixture();
    let hash = import(&store, b"shared", "image");
    assert_eq!(hash, import(&store, b"shared", "media"));
    replace(
        &store,
        &note(),
        "intermediate save before inserting the URI",
    );
    store.gc_orphan_assets().unwrap();
    assert_eq!(roles(&store, &note(), &hash), ["image", "media"]);
    let uri = format!("![图](asset://{hash}.png)");
    replace(&store, &note(), &uri);
    replace(&store, &note(), "now only history");
    assert_eq!(roles(&store, &note(), &hash), ["history", "media"]);
    let second = SheetId("pasted".into());
    store
        .create_sheet(SheetSnapshot::new(second.clone(), inbox(), &uri), 13)
        .unwrap();
    assert_eq!(roles(&store, &second, &hash), ["image"]);
    let other = roundtrip(&dir, &store, 1);
    let repo = LibraryRepository::new(other.db_path());
    repo.trash_sheet(&note(), 50).unwrap();
    other.purge_trashed_sheets(51).unwrap();
    assert_eq!(other.verify_integrity().unwrap(), 1);
    assert_eq!(other.load_sheet(&second).unwrap().text_string(), uri);
}

fn obj(kind: ObjectKind) -> InlineObject {
    InlineObject {
        id: ObjectId::generate(),
        start: ByteOffset(0),
        end: ByteOffset(1),
        kind,
    }
}

#[test]
fn nested_images_and_text_survive_after_the_original_owner_is_purged() {
    let (dir, store) = fixture();
    let image = import(&store, b"nested object", "image");
    let text = import(&store, b"nested source", "image");
    let mut body = SubDocument::new(format!("x\n![](asset://{text}.png)"));
    body.objects.push(obj(ObjectKind::Image {
        asset: Some(AssetHash(image.clone())),
        caption: String::new(),
    }));
    let mut annotation = SubDocument::new("x");
    annotation.objects.push(obj(ObjectKind::Footnote { body }));
    let mut sheet = SheetSnapshot::new(SheetId("nested".into()), inbox(), "x");
    sheet
        .objects
        .push(obj(ObjectKind::Annotation { note: annotation }));
    store.create_sheet(sheet.clone(), 20).unwrap();
    let repo = LibraryRepository::new(store.db_path());
    repo.trash_sheet(&note(), 21).unwrap();
    store.purge_trashed_sheets(22).unwrap();
    let other = roundtrip(&dir, &store, 2);
    assert_eq!(other.load_sheet(&sheet.id).unwrap().objects, sheet.objects);
    for key in [image, text] {
        assert!(other.assets().verify_blob(&key).unwrap());
        assert_eq!(roles(&other, &sheet.id, &key), ["image"]);
    }
}

#[test]
fn read_only_audit_never_repairs_and_writable_reopen_is_additive_and_idempotent() {
    let (dir, store) = fixture();
    let root = dir.path().join("vault");
    let hash = import(&store, b"lost binding", "image");
    let line = format!("![photo](asset://{hash}.png)");
    replace(&store, &note(), &line);
    let saved = store.create_version(&note(), "version", 13).unwrap();
    replace(&store, &note(), "current");
    let other = SheetId("other".into());
    store
        .create_sheet(SheetSnapshot::new(other.clone(), inbox(), &line), 14)
        .unwrap();
    let db = Connection::open(store.db_path()).unwrap();
    drop(store);
    db.execute_batch("DELETE FROM asset_refs; DELETE FROM assets;")
        .unwrap();
    let data_version = || {
        db.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    let before = data_version();
    let error = WriterStore::verify_integrity_at(&root)
        .unwrap_err()
        .to_string();
    assert!(error.contains(&hash), "{error}");
    assert_eq!(data_version(), before);
    assert!(
        !db.prepare("SELECT 1 FROM asset_refs")
            .unwrap()
            .exists([])
            .unwrap()
    );
    let repaired = WriterStore::open(&root).unwrap();
    assert_eq!(roles(&repaired, &note(), &hash), ["history"]);
    assert_eq!(roles(&repaired, &other, &hash), ["image"]);
    let digest = VaultBundle::logical_digest(&repaired).unwrap();
    assert_eq!(repaired.verify_integrity().unwrap(), 1);
    assert_eq!(repaired.gc_orphan_assets().unwrap(), 0);
    assert_eq!(WriterStore::verify_integrity_at(&root).unwrap(), 1);
    drop(repaired);
    let reopened = WriterStore::open(&root).unwrap();
    assert_eq!(digest, VaultBundle::logical_digest(&reopened).unwrap());
    assert_eq!(
        reopened
            .restore_version(&note(), &saved, 21)
            .unwrap()
            .text_string(),
        line
    );
    let nonexistent = dir.path().join("must-not-create");
    assert!(WriterStore::verify_integrity_at(&nonexistent).is_err());
    assert!(!nonexistent.exists());
}

#[test]
fn preflight_upgrade_recovers_verified_bindings_in_legacy_safety_copy() {
    let (dir, store) = fixture();
    let root = dir.path().join("vault");
    let hash = import(&store, b"legacy", "image");
    replace(&store, &note(), &format!("![](asset://{hash}.png)"));
    let db = Connection::open(store.db_path()).unwrap();
    drop(store);
    db.execute_batch(
        "DELETE FROM asset_refs;
        UPDATE schema_meta SET value=1 WHERE key='schema_version';
        DROP TABLE note_documents;",
    )
    .unwrap();
    drop(db);
    let reopened = WriterStore::open(&root).unwrap();
    assert_eq!(reopened.verify_integrity().unwrap(), 1);
    let backups = BackupManager::new(root.join("backups")).unwrap();
    let all = backups.list_backups().unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(backups.verify_backup(&all[0].id).unwrap().assets, [hash]);
}

#[test]
fn damaged_or_missing_history_prevents_publishing_gc_and_restore_without_mutating_the_note() {
    for absent in [false, true] {
        let (dir, store) = fixture();
        let hash = import(&store, b"picture", "image");
        replace(&store, &note(), &format!("![photo](asset://{hash}.png)"));
        let version = store.create_version(&note(), "before", 13).unwrap();
        replace(&store, &note(), "current text");
        let orphan = store.assets().write_blob(b"other bytes").unwrap();
        let blob = store.assets().path_for(&hash);
        let db = Connection::open(store.db_path()).unwrap();
        db.execute("DELETE FROM asset_refs", []).unwrap();
        if absent {
            fs::remove_file(&blob).unwrap();
        } else {
            fs::write(&blob, b"damaged").unwrap();
        }
        drop(store);
        let reopened = WriterStore::open(dir.path().join("vault")).unwrap();
        let digest = VaultBundle::logical_digest(&reopened).unwrap();
        assert!(reopened.verify_integrity().is_err());
        assert!(reopened.gc_orphan_assets().is_err());
        assert!(reopened.assets().verify_blob(&orphan.0).unwrap());
        assert!(reopened.restore_version(&note(), &version, 99).is_err());
        assert_eq!(
            reopened.load_sheet(&note()).unwrap().text_string(),
            "current text"
        );
        assert_eq!(VaultBundle::logical_digest(&reopened).unwrap(), digest);
        assert!(roles(&reopened, &note(), &hash).is_empty());
        let bundle = dir.path().join("bad.bundle");
        assert!(VaultBundle::create(&reopened, &bundle, 45).is_err());
        assert!(!bundle.exists());
        let backups = BackupManager::new(dir.path().join("backup")).unwrap();
        assert!(backups.create_backup(&reopened, 60, true).is_err());
        assert!(backups.list_backups().unwrap().is_empty());
    }
}

#[test]
fn wrong_owner_invalid_length_and_broken_backup_graph_fail_even_with_matching_digests() {
    let (dir, store) = fixture();
    let hash = import(&store, b"image", "image");
    replace(&store, &note(), &format!("![](asset://{hash}.png)"));
    store
        .create_sheet(
            SheetSnapshot::new(SheetId("wrong".into()), inbox(), "other"),
            15,
        )
        .unwrap();
    let backups = BackupManager::new(dir.path().join("backup")).unwrap();
    let mut saved: BackupManifest = backups.create_backup(&store, 40, true).unwrap();
    let folder = dir.path().join("backup").join(&saved.id);
    let database = folder.join("library.sqlite");
    let live = Connection::open(store.db_path()).unwrap();
    for damage in [
        "UPDATE assets SET byte_len=999",
        "UPDATE assets SET byte_len=5; UPDATE asset_refs SET owner_id='wrong'",
        "UPDATE asset_refs SET owner_id='absent'",
    ] {
        live.execute_batch(damage).unwrap();
        assert!(store.verify_integrity().is_err());
        assert!(backups.create_backup(&store, 41, false).is_err());
        assert_eq!(backups.list_backups().unwrap().len(), 1);
        Connection::open(&database)
            .unwrap()
            .execute_batch(damage)
            .unwrap();
        saved.db_sha256 = format!("{:x}", Sha256::digest(fs::read(&database).unwrap()));
        fs::write(
            folder.join("manifest.json"),
            serde_json::to_vec(&saved).unwrap(),
        )
        .unwrap();
        assert!(backups.verify_backup(&saved.id).is_err());
        let output = dir.path().join("reject");
        assert!(backups.restore_full_library(&saved.id, &output).is_err());
        assert!(!output.exists());
    }
}

#[test]
fn examples_and_external_paths_are_not_assets_and_unrelated_files_are_not_garbage() {
    let (_dir, store) = fixture();
    let example = "a".repeat(64);
    let uri = format!("asset://{example}.png");
    replace(
        &store,
        &note(),
        &format!(
            "{example}\n![remote](https://example.org/?url={uri})\n![local](file:///tmp/{example}.png)\n`![example]({uri})`\n```md\n![sample]({uri})\n```\n~~~md\n![sample]({uri})\n~~~\n\n    ![sample]({uri})\n"
        ),
    );
    assert_eq!(store.verify_integrity().unwrap(), 0);
    assert!(
        writer_store::assets::referenced_hashes(&store.load_sheet(&note()).unwrap()).is_empty()
    );
    let orphan = store.assets().write_blob(b"orphan").unwrap();
    let prefix = store
        .assets()
        .path_for(&orphan.0)
        .parent()
        .unwrap()
        .to_path_buf();
    let extra = prefix.join(format!("{}个人备份", "x".repeat(63)));
    fs::write(&extra, b"keep").unwrap();
    let poster = prefix.join(format!("{}.frame-intro.poster.png", orphan.0));
    fs::write(&poster, b"not a frame").unwrap();
    let guard = store.assets().acquire_lease("in-flight");
    assert_eq!(store.gc_orphan_assets().unwrap(), 0);
    assert!(store.assets().verify_blob(&orphan.0).unwrap());
    drop(guard);
    assert_eq!(store.gc_orphan_assets().unwrap(), 1);
    assert_eq!(fs::read(&extra).unwrap(), b"keep");
    assert_eq!(fs::read(&poster).unwrap(), b"not a frame");
}

#[test]
fn rollback_and_future_schema_leave_the_bindings_and_files_intact() {
    let (dir, store) = fixture();
    let key = import(&store, b"picture", "image");
    replace(&store, &note(), &format!("lead\n![](asset://{key}.png)"));
    let digest = VaultBundle::logical_digest(&store).unwrap();
    store.set_faults(FaultInjector {
        fail_before_commit: true,
        ..Default::default()
    });
    assert!(matches!(
        store.split_sheet(&note(), 5, true, 50),
        Err(StoreError::InjectedFault(_))
    ));
    store.set_faults(Default::default());
    assert_eq!(roles(&store, &note(), &key), ["image"]);
    assert_eq!(VaultBundle::logical_digest(&store).unwrap(), digest);
    assert_eq!(store.verify_integrity().unwrap(), 1);
    let db = Connection::open(store.db_path()).unwrap();
    db.execute_batch(
        "DELETE FROM asset_refs; UPDATE schema_meta SET value='999' WHERE key='schema_version';",
    )
    .unwrap();
    assert!(matches!(
        store.gc_orphan_assets(),
        Err(StoreError::ReadOnly)
    ));
    drop(store);
    let readonly = WriterStore::open(dir.path().join("vault")).unwrap();
    assert!(readonly.is_read_only());
    assert!(roles(&readonly, &note(), &key).is_empty());
    assert!(readonly.assets().verify_blob(&key).unwrap());
    assert!(matches!(
        readonly.verify_integrity(),
        Err(StoreError::ReadOnly)
    ));
}

#[test]
fn receiver_rejects_legacy_bundle_that_omits_a_required_attachment_despite_a_valid_trailer() {
    use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};
    use std::io::{Read, Write};
    let (dir, store) = fixture();
    let hash = import(&store, b"embedded", "image");
    replace(&store, &note(), &format!("![](asset://{hash}.png)"));
    let bundle = dir.path().join("with-image");
    VaultBundle::create(&store, &bundle, 55).unwrap();
    let bytes = fs::read(bundle).unwrap();
    // Emulate the old split bug by dropping the sole asset_refs row and
    // attachment bytes. All source checksums and wire framing remain valid.
    let size_offset = b"SANXIU-VAULT\x01".len() + 8;
    let start = size_offset + 16;
    let mut rows = Vec::new();
    ZlibDecoder::new(&bytes[start..])
        .read_to_end(&mut rows)
        .unwrap();
    let mut pos = 0;
    let mut table = 0;
    while table != 8 {
        let n = u32::from_le_bytes(rows[pos..pos + 4].try_into().unwrap()) as usize;
        if n == 0 {
            table += 1;
        }
        pos += 4 + n;
    }
    let n = u32::from_le_bytes(rows[pos..pos + 4].try_into().unwrap()) as usize;
    assert_ne!(n, 0);
    assert!(String::from_utf8_lossy(&rows[pos..pos + 4 + n]).contains(&hash));
    rows.drain(pos..pos + 4 + n);
    let mut pack = ZlibEncoder::new(Vec::new(), Compression::fast());
    pack.write_all(&rows).unwrap();
    let body = pack.finish().unwrap();
    let mut old = bytes[..size_offset].to_vec();
    old.extend((body.len() as u64).to_le_bytes());
    old.extend((rows.len() as u64).to_le_bytes());
    old.extend(body);
    old.extend(Sha256::digest(&old));
    let missing = dir.path().join("missing");
    fs::write(&missing, old).unwrap();
    let error = VaultBundle::verify(&missing, MAX_BUNDLE_BYTES)
        .unwrap_err()
        .to_string();
    assert!(error.contains(&hash), "{error}");
    let destination = dir.path().join("reject");
    assert!(VaultBundle::restore(&missing, &destination, MAX_BUNDLE_BYTES).is_err());
    assert!(!destination.exists());
    let digest = VaultBundle::logical_digest(&store).unwrap();
    assert!(VaultBundle::apply(&store, &missing, &digest, MAX_BUNDLE_BYTES).is_err());
    assert_eq!(VaultBundle::logical_digest(&store).unwrap(), digest);
    assert_eq!(store.verify_integrity().unwrap(), 1);
    assert!(!store.db_path().with_file_name("backups").exists());
}

#[test]
fn legacy_missing_image_opens_read_only_until_recovered_from_verified_backup() {
    for old_schema in [false, true] {
        let (dir, store) = fixture();
        let root = dir.path().join("vault");
        let hash = import(&store, b"lost image", "image");
        let text = format!("![photo](asset://{hash}.png)");
        replace(&store, &note(), &text);
        let manager = BackupManager::new(dir.path().join("safety")).unwrap();
        let saved = manager.create_backup(&store, 100, true).unwrap();
        let version = store.create_version(&note(), "old image", 101).unwrap();
        replace(&store, &note(), "new text written after backup");
        fs::remove_file(store.assets().path_for(&hash)).unwrap();
        let db = Connection::open(store.db_path()).unwrap();
        drop(store);
        if old_schema {
            db.execute_batch(
                "DELETE FROM asset_refs; DELETE FROM assets;
                 DROP TRIGGER remove_trashed_note_document;
                 DROP TABLE note_documents;
                 UPDATE schema_meta SET value='1' WHERE key='schema_version';",
            )
            .unwrap();
        } else {
            db.execute_batch("UPDATE note_documents SET format_version=1;")
                .unwrap();
        }
        let generation = || {
            db.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
                .unwrap()
        };
        let before = generation();
        let ro = WriterStore::open(&root).unwrap();
        assert!(ro.is_read_only());
        assert_eq!(
            ro.load_sheet(&note()).unwrap().text_string(),
            "new text written after backup"
        );
        assert!(ro.verify_integrity().is_err());
        assert!(ro.gc_orphan_assets().is_err());
        let repo = LibraryRepository::new(ro.db_path());
        assert_eq!(repo.list_sheets_in_group(&inbox()).unwrap().len(), 1);
        assert!(repo.trash_sheet(&note(), 110).is_err());
        assert!(repo.set_node_archived(&inbox(), true).is_err());
        assert_eq!(generation(), before);
        drop(ro);
        let read_only_backups = BackupManager::for_vault(dir.path().join("safety"), true).unwrap();
        assert_eq!(
            read_only_backups
                .recover_vault_assets(&saved.id, &root)
                .unwrap(),
            1
        );
        assert_eq!(
            read_only_backups
                .recover_vault_assets(&saved.id, &root)
                .unwrap(),
            0
        );
        assert_eq!(WriterStore::verify_integrity_at(&root).unwrap(), 1);
        assert_eq!(
            manager.verify_backup(&saved.id).unwrap().db_sha256,
            saved.db_sha256
        );
        let repaired = WriterStore::open(&root).unwrap();
        assert!(!repaired.is_read_only());
        assert_eq!(
            repaired.load_sheet(&note()).unwrap().text_string(),
            "new text written after backup"
        );
        assert_eq!(
            repaired
                .restore_version(&note(), &version, 200)
                .unwrap()
                .text_string(),
            text
        );
        assert!(repaired.assets().verify_blob(&hash).unwrap());
    }
}

#[test]
fn targeted_recovery_validates_source_preserves_corrupt_bytes_and_ignores_unrelated_assets() {
    let (dir, store) = fixture();
    let root = dir.path().join("vault");
    let hash = import(&store, b"recover this", "image");
    replace(&store, &note(), &format!("![](asset://{hash}.png)"));
    let backups = BackupManager::new(dir.path().join("backup")).unwrap();
    let clean = backups.create_backup(&store, 300, true).unwrap();
    let extra = import(&store, b"not needed", "image");
    let with_extra = backups.create_backup(&store, 301, true).unwrap();
    let bad = backups.create_backup(&store, 302, true).unwrap();
    fs::write(
        dir.path()
            .join("backup")
            .join(&bad.id)
            .join("assets")
            .join(&hash[..2])
            .join(&hash),
        b"invalid backup",
    )
    .unwrap();
    let dst = backups
        .restore_full_library(&clean.id, dir.path().join("copy"))
        .unwrap();
    let target = dst.db_path().parent().unwrap();
    let blob = dst.assets().path_for(&hash);
    let digest = VaultBundle::logical_digest(&dst).unwrap();
    fs::write(&blob, b"preserve damaged original").unwrap();
    assert!(backups.recover_vault_assets(&bad.id, target).is_err());
    assert_eq!(fs::read(&blob).unwrap(), b"preserve damaged original");
    assert_eq!(
        backups
            .recover_vault_assets(&with_extra.id, target)
            .unwrap(),
        1
    );
    assert!(dst.assets().verify_blob(&hash).unwrap());
    assert!(!dst.assets().path_for(&extra).exists());
    assert_eq!(VaultBundle::logical_digest(&dst).unwrap(), digest);
    let original = fs::read_dir(blob.parent().unwrap())
        .unwrap()
        .flatten()
        .find(|f| f.file_name().to_string_lossy().starts_with(".damaged-"))
        .unwrap()
        .path()
        .join(&hash);
    dst.gc_orphan_assets().unwrap();
    assert_eq!(fs::read(original).unwrap(), b"preserve damaged original");
    assert!(
        backups
            .recover_vault_assets(&with_extra.id, root.join("absent"))
            .is_err()
    );
    assert!(!root.join("absent").exists());
}

#[cfg(unix)]
#[test]
fn recovery_and_gc_never_follow_symlinked_asset_directories() {
    let (dir, store) = fixture();
    let root = dir.path().join("vault");
    let hash = import(&store, b"asset", "image");
    replace(&store, &note(), &format!("![](asset://{hash}.png)"));
    let backups = BackupManager::new(dir.path().join("backups")).unwrap();
    let backup = backups.create_backup(&store, 45, true).unwrap();
    let path = store.assets().path_for(&hash);
    let prefix = path.parent().unwrap().to_owned();
    let outside = dir.path().join("outside");
    fs::rename(&prefix, &outside).unwrap();
    std::os::unix::fs::symlink(&outside, &prefix).unwrap();
    let unregistered = outside.join(format!("{}{}", &hash[..2], "a".repeat(62)));
    fs::write(&unregistered, b"do not touch").unwrap();
    assert!(store.verify_integrity().is_err());
    assert!(backups.recover_vault_assets(&backup.id, &root).is_err());
    assert!(VaultBundle::create(&store, dir.path().join("reject"), 50).is_err());
    let _ = store.gc_orphan_assets();
    assert_eq!(fs::read(unregistered).unwrap(), b"do not touch");
    assert_eq!(
        fs::read(outside.join(path.file_name().unwrap())).unwrap(),
        b"asset"
    );
}

#[cfg(unix)]
#[test]
fn apply_rejects_symlinked_buckets_preserves_damaged_files_and_reuses_healthy_inodes() {
    use std::os::unix::fs::{MetadataExt, symlink};

    let (dir, remote) = fixture();
    let hash = import(&remote, b"incoming image", "image");
    let text = format!("![](asset://{hash}.png)");
    replace(&remote, &note(), &text);
    let bundle = dir.path().join("first.bundle");
    let first = VaultBundle::create(&remote, &bundle, 10).unwrap();
    let local = WriterStore::open(dir.path().join("local")).unwrap();
    let before = VaultBundle::logical_digest(&local).unwrap();
    let image = local.assets().path_for(&hash);
    let bucket = image.parent().unwrap();
    let outside = dir.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join(&hash), b"outside file").unwrap();
    symlink(&outside, bucket).unwrap();
    assert!(VaultBundle::apply(&local, &bundle, &before, MAX_BUNDLE_BYTES).is_err());
    assert_eq!(VaultBundle::logical_digest(&local).unwrap(), before);
    assert_eq!(fs::read(outside.join(&hash)).unwrap(), b"outside file");
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);

    // An unregistered damaged local file should not prevent a valid upload
    // from being applied, nor should it be silently discarded.
    fs::remove_file(bucket).unwrap();
    fs::create_dir(bucket).unwrap();
    fs::write(&image, b"damaged local file").unwrap();
    VaultBundle::apply(&local, &bundle, &before, MAX_BUNDLE_BYTES).unwrap();
    assert_eq!(fs::read(&image).unwrap(), b"incoming image");
    assert!(fs::read_dir(bucket).unwrap().any(|entry| {
        fs::read(entry.unwrap().path().join(&hash)).is_ok_and(|data| data == b"damaged local file")
    }));

    let inode = image.metadata().unwrap().ino();
    replace(&remote, &note(), &format!("updated\n{text}"));
    let next = dir.path().join("updated.bundle");
    let second = VaultBundle::create(&remote, &next, 11).unwrap();
    assert_ne!(first.digest, second.digest);
    VaultBundle::apply(&local, &next, &first.digest, MAX_BUNDLE_BYTES).unwrap();
    assert_eq!(VaultBundle::logical_digest(&local).unwrap(), second.digest);
    assert_eq!(image.metadata().unwrap().ino(), inode);
    assert_eq!(local.verify_integrity().unwrap(), 1);
}

#[cfg(unix)]
#[test]
fn invalid_fifo_asset_root_does_not_block_diagnosis_or_collection() {
    use std::{process::Command, sync::mpsc, thread, time::Duration};

    let (dir, store) = fixture();
    import(&store, b"must be present", "attachment");
    let root = store.assets().root();
    fs::rename(root, dir.path().join("displaced-assets")).unwrap();
    assert!(Command::new("mkfifo").arg(root).status().unwrap().success());
    // A blocking open of the pipe cannot complete without a writer. Bound
    // the regression test itself even if a future change reintroduces one.
    let (send, receive) = mpsc::channel();
    let worker = thread::spawn(move || {
        let diagnosed = store.verify_integrity().is_err();
        let refused = store.gc_orphan_assets().is_err();
        send.send((diagnosed, refused)).unwrap();
    });
    let status = receive
        .recv_timeout(Duration::from_secs(5))
        .expect("blocked on FIFO");
    worker.join().unwrap();
    assert_eq!(status, (true, true));
}

#[cfg(unix)]
#[test]
fn overlapping_leases_protect_files_across_independent_store_handles() {
    let (dir, store) = fixture();
    let other = WriterStore::open(dir.path().join("vault")).unwrap();
    let orphan = store.assets().write_blob(b"temporary").unwrap();
    let first = store.assets().acquire_lease("backup");
    let second = store.assets().acquire_lease("backup");
    drop(first);
    assert!(store.assets().has_active_leases());
    assert_eq!(other.gc_orphan_assets().unwrap(), 0);
    assert!(other.assets().verify_blob(&orphan.0).unwrap());
    drop(second);
    assert_eq!(other.gc_orphan_assets().unwrap(), 1);
}

#[test]
fn pasted_foreign_uri_survives_upgrade_undo_backup_sync_and_expiry_as_text() {
    let (_other_dir, other) = fixture();
    let hash = import(&other, b"only in the source vault", "image");
    let uri = format!("![](asset://{hash}.png)");
    let (dir, store) = fixture();
    let snap = store.load_sheet(&note()).unwrap();
    let mut history = writer_core::HistoryStack::new();
    let edit = EditTransaction::simple_text(
        &snap,
        TextEdit::insert(ByteOffset(0), &uri),
        Selection::default(),
        Selection::default(),
        false,
        "paste",
    );
    let (next, entry) = writer_core::apply_transaction(&snap, &edit).unwrap();
    history.push(entry);
    store.commit_transaction(note(), edit, 3).unwrap();
    assert!(store.create_version(&note(), "unrestorable", 4).is_err());
    // A v2 reading-copy upgrade must still allow removal of the broken link.
    let db = Connection::open(store.db_path()).unwrap();
    drop(store);
    db.execute_batch("DROP TABLE unbound_asset_uris; UPDATE note_documents SET format_version=2;")
        .unwrap();
    let store = WriterStore::open(dir.path().join("vault")).unwrap();
    assert!(!store.is_read_only());
    assert_eq!(
        store.load_sheet(&note()).unwrap().text_string(),
        next.text_string()
    );
    let (_, _, undo) = history.undo(&next).unwrap().unwrap();
    store.commit_transaction(note(), undo, 5).unwrap();
    drop(store);
    // The immediately previous checkpoint still contains the URI.
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM checkpoints WHERE instr(source,?1)>0",
            [&hash],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    let store = WriterStore::open(dir.path().join("vault")).unwrap();
    let clean = snap.text_string();
    assert_eq!(store.load_sheet(&note()).unwrap().text_string(), clean);
    assert_eq!(store.verify_integrity().unwrap(), 0);
    let backups = BackupManager::new(dir.path().join("snapshots")).unwrap();
    let save = backups.create_backup(&store, 6, true).unwrap();
    let restored = backups
        .restore_full_library(&save.id, dir.path().join("restored"))
        .unwrap();
    assert_eq!(restored.load_sheet(&note()).unwrap().text_string(), clean);
    let synced = roundtrip(&dir, &store, 0);
    assert_eq!(synced.load_sheet(&note()).unwrap().text_string(), clean);
    LibraryRepository::new(store.db_path())
        .trash_sheet(&note(), 7)
        .unwrap();
    assert_eq!(store.expire_trash(8).unwrap(), 1);
    assert!(other.assets().verify_blob(&hash).unwrap());
}

#[test]
fn orphan_payload_and_missing_managed_files_are_never_treated_as_pasted_text() {
    let (dir, store) = fixture();
    let hash = import(&store, b"data", "image");
    replace(&store, &note(), &format!("![](asset://{hash}.png)"));
    replace(&store, &note(), "after removal");
    let manager = BackupManager::new(dir.path().join("backup")).unwrap();
    let db = Connection::open(store.db_path()).unwrap();
    db.execute_batch("DELETE FROM asset_refs; DELETE FROM assets;")
        .unwrap();
    assert!(store.verify_integrity().is_err());
    assert!(manager.create_backup(&store, 6, true).is_err());
    assert!(store.gc_orphan_assets().is_err());
    drop(store);
    let store = WriterStore::open(dir.path().join("vault")).unwrap();
    assert_eq!(roles(&store, &note(), &hash), ["history"]);
    replace(&store, &note(), "older checkpoint now retired");
    assert_eq!(store.gc_orphan_assets().unwrap(), 0);
    fs::remove_file(store.assets().path_for(&hash)).unwrap();
    assert!(store.verify_integrity().is_err());
    assert!(manager.create_backup(&store, 7, true).is_err());
    assert!(VaultBundle::create(&store, dir.path().join("reject"), 8).is_err());
}

#[test]
fn joining_a_vault_never_attaches_residual_bytes_to_a_foreign_uri() {
    let (dir, local) = fixture();
    let hash = import(&local, b"private", "image");
    let (remote_dir, remote) = fixture();
    let uri = format!("![](asset://{hash}.png)");
    replace(&remote, &note(), &uri);
    let path = remote_dir.path().join("published");
    let published = VaultBundle::create(&remote, &path, 10).unwrap();
    assert_eq!(published.assets, 0);
    VaultBundle::apply_with_source(
        &local,
        &path,
        &VaultBundle::logical_digest(&local).unwrap(),
        MAX_BUNDLE_BYTES,
        writer_store::backup::BackupSource::BeforeJoin,
    )
    .unwrap();
    drop(local);
    let store = WriterStore::open(dir.path().join("vault")).unwrap();
    assert!(store.assets().verify_blob(&hash).unwrap());
    assert_eq!(store.verify_integrity().unwrap(), 0);
    assert!(store.load_sheet(&note()).unwrap().bound_assets.is_empty());
    assert!(roles(&store, &note(), &hash).is_empty());
    assert_eq!(
        VaultBundle::logical_digest(&store).unwrap(),
        published.digest
    );
    let repo = LibraryRepository::new(store.db_path());
    repo.trash_sheet(&note(), 11).unwrap();
    repo.restore_trashed_sheet(&note(), 12).unwrap();
    replace(&store, &note(), &format!("{uri}\nmore text"));
    assert!(roles(&store, &note(), &hash).is_empty());
    assert_eq!(
        VaultBundle::create(&store, dir.path().join("new"), 13)
            .unwrap()
            .assets,
        0
    );
    assert!(store.create_version(&note(), "unbound", 14).is_err());
    let other = SheetId("other".into());
    store
        .create_sheet(SheetSnapshot::new(other.clone(), inbox(), "other"), 14)
        .unwrap();
    let file = dir.path().join("private");
    fs::write(&file, b"private").unwrap();
    store
        .import_asset_for_sheet(&other, &file, "image/png", "attachment", 14)
        .unwrap();
    replace(&store, &note(), &format!("{uri}\nstill unbound"));
    assert!(roles(&store, &note(), &hash).is_empty());
    assert!(store.load_sheet(&note()).unwrap().bound_assets.is_empty());
    assert!(store.create_version(&note(), "still unbound", 14).is_err());
    // An explicit import into this note can bind the URL on its next save.
    assert_eq!(import(&store, b"private", "image"), hash);
    replace(&store, &note(), &format!("{uri}\nbound"));
    assert_eq!(roles(&store, &note(), &hash), ["image"]);
    assert!(
        store
            .load_sheet(&note())
            .unwrap()
            .bound_assets
            .contains(&hash)
    );
    store.create_version(&note(), "bound", 15).unwrap();
    assert_eq!(store.verify_integrity().unwrap(), 1);
}

#[test]
fn saving_cannot_reclassify_a_lost_managed_image_as_foreign_text() {
    let (_dir, store) = fixture();
    let hash = import(&store, b"managed", "image");
    replace(&store, &note(), &format!("![](asset://{hash}.png)"));
    let sheet = store.load_sheet(&note()).unwrap();
    Connection::open(store.db_path())
        .unwrap()
        .execute_batch("DELETE FROM asset_refs; DELETE FROM assets;")
        .unwrap();
    fs::remove_file(store.assets().path_for(&hash)).unwrap();
    let edit = EditTransaction::simple_text(
        &sheet,
        TextEdit::insert(ByteOffset(0), "edit"),
        Selection::default(),
        Selection::default(),
        false,
        "edit",
    );
    assert!(store.commit_transaction(note(), edit, 11).is_err());
    assert_eq!(store.load_sheet(&note()).unwrap().rev, sheet.rev);
    assert!(store.verify_integrity().is_err());
}

#[test]
fn duplicates_splits_merges_and_backup_copies_preserve_attachment_ownership() {
    let (dir, store) = fixture();
    let hash = format!("{:x}", Sha256::digest(b"other"));
    let uri = format!("![](asset://{hash}.png)");
    replace(&store, &note(), &format!("head\n{uri}"));
    let repo = LibraryRepository::new(store.db_path());
    let owner = repo.duplicate_sheet(&note(), 11).unwrap();
    let file = dir.path().join("other.png");
    fs::write(&file, b"other").unwrap();
    store
        .import_asset_for_sheet(&owner, &file, "image/png", "image", 12)
        .unwrap();
    replace(&store, &owner, &format!("bound\n{uri}"));
    let copy = repo.duplicate_sheet(&note(), 13).unwrap();
    assert!(roles(&store, &copy, &hash).is_empty());
    let (_, right, _) = store.split_sheet(&copy, 5, true, 14).unwrap();
    assert!(roles(&store, &right.id, &hash).is_empty());
    store.merge_sheets(&copy, &right.id, "", 15).unwrap();
    assert!(roles(&store, &copy, &hash).is_empty());
    assert!(store.create_version(&copy, "literal", 16).is_err());
    let backups = BackupManager::new(dir.path().join("backups")).unwrap();
    let backup = backups.create_backup(&store, 17, true).unwrap();
    let clean = WriterStore::open(dir.path().join("clean")).unwrap();
    let bound = backups
        .import_sheet_copy(&clean, &backup.id, &owner, inbox(), 18)
        .unwrap();
    assert_eq!(roles(&clean, &bound.id, &hash), ["image"]);
    clean.create_version(&bound.id, "restorable", 19).unwrap();
    let literal = backups
        .import_sheet_copy(&clean, &backup.id, &copy, inbox(), 20)
        .unwrap();
    assert!(roles(&clean, &literal.id, &hash).is_empty());
    assert!(clean.create_version(&literal.id, "literal", 21).is_err());
    clean
        .merge_sheets(&literal.id, &bound.id, "\n", 22)
        .unwrap();
    clean.create_version(&literal.id, "both", 23).unwrap();
    assert_eq!(clean.verify_integrity().unwrap(), 1);
}
