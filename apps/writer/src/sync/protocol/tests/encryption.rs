use super::*;
use sealed::{Key, Sealed};
use std::os::unix::fs::{PermissionsExt, symlink};

fn key() -> Key {
    Key::new(age::pq::Identity::generate())
}

fn setup() -> (Sealed<Folder>, Peer) {
    let mut a = Peer::new();
    let key = key();
    a.cfg.ssh = true;
    a.cfg.endpoint = format!("age+{}+alias:/private", key.id);
    let remote = Sealed::new(Folder::new(), key, a.cfg.namespace(), Arc::default());
    remote.initialize().unwrap();
    (remote, a)
}

#[test]
fn encrypted_sync_preserves_attachments_without_sending_content_or_public_hashes() {
    let (remote, mut a) = setup();
    let mut b = Peer::new();
    b.cfg = a.cfg.clone();
    a.edit("secret-title-245");
    let first = a.sync(&remote, Some(Choice::Local));
    assert_eq!(b.sync(&remote, Some(Choice::Cloud(0))), first);
    assert!(!first.indexed);
    let raw = b"private-attachment-782".repeat(9000);
    let file = a.dir.path().join("sample");
    fs::write(&file, &raw).unwrap();
    let sha = a
        .store
        .import_asset_for_sheet(
            &SheetId("secret-title-245".into()),
            &file,
            "application/octet-stream",
            "attachment",
            101,
        )
        .unwrap()
        .0;
    let split = a.sync(&remote, None);
    assert!(split.indexed);
    assert_eq!(b.sync(&remote, None), split);
    assert_eq!(fs::read(b.store.assets().path_for(&sha)).unwrap(), raw);
    let old = remote.inner.list().unwrap();
    a.add_text("secret-title-245", "private paragraph");
    let head = a.sync(&remote, None);
    assert_eq!(b.sync(&remote, None), head);
    let mut uploaded = 0;
    for name in remote.inner.list().unwrap() {
        assert!(sealed::reserved(&name));
        let data = fs::read(remote.inner.path(&name)).unwrap();
        assert!(data.starts_with(b"age-encryption.org/v1\n"));
        for text in [
            "secret-title-245",
            "private paragraph",
            "private-attachment-782",
            &sha,
            &head.digest,
            &head.id(),
        ] {
            assert!(!name.contains(text));
            assert!(!data.windows(text.len()).any(|part| part == text.as_bytes()));
        }
        if !old.contains(&name) {
            uploaded += data.len();
        }
    }
    assert!(
        uploaded < 65536,
        "retransmitted unchanged attachment: {uploaded}"
    );
    audit_remote(&b.store, &b.cfg, &remote, &AtomicBool::default()).unwrap();
}

#[test]
fn wrong_key_plain_downgrade_missing_marker_and_damaged_payload_fail_closed() {
    let (remote, mut a) = setup();
    a.edit("personal notes");
    let tip = a.sync(&remote, Some(Choice::Local));
    let b = Peer::new();
    b.edit("preserve this draft");
    let before = b.digest();
    assert!(remote.initialize().is_err());
    assert!(b.check(&remote.inner, None).is_err());
    assert!(History::read(&remote.inner, "0000000000000000").is_err());
    let real_key = Key::new(remote.key.identity.clone());
    let name = remote.key.wire_name(&tip.name).unwrap();
    let path = remote.inner.path(&name);
    let marker = remote.inner.path(&remote.key.marker(&a.cfg.namespace()));
    let wrong = Sealed::new(remote.inner, key(), a.cfg.namespace(), Arc::default());
    assert!(b.check(&wrong, None).is_err());
    assert!(wrong.upload(&path, &tip.name).is_err());
    let remote = Sealed::new(wrong.inner, real_key, a.cfg.namespace(), Arc::default());
    let decision = Decision(b.review(&remote), Choice::Cloud(0));
    let mut raw = fs::read(&path).unwrap();
    *raw.last_mut().unwrap() ^= 1;
    fs::write(&path, &raw).unwrap();
    assert!(b.check(&remote, Some(decision.clone())).is_err());
    raw.truncate(raw.len() - 17);
    fs::write(&path, &raw).unwrap();
    assert!(b.check(&remote, Some(decision.clone())).is_err());
    fs::write(&path, b"SANXIU-VAULT\x01plaintext").unwrap();
    assert!(b.check(&remote, Some(decision)).is_err());
    assert_eq!(b.digest(), before);
    fs::remove_file(&marker).unwrap();
    assert!(remote.list().is_err());
    assert!(remote.upload(&path, &tip.name).is_err());
    assert!(b.check(&remote.inner, None).is_err());
    assert_eq!(remote.inner.list().unwrap(), vec![name]);
}

#[test]
fn names_are_authenticated_case_safe_compact_and_bound_to_the_payload() {
    let key = key();
    let ns = "abcde12345678901";
    let name = format!(
        "01-{ns}-02-{}-{}-{}-abcdef-ff.bundle",
        "0".repeat(64),
        "a".repeat(64),
        "f".repeat(64)
    );
    let object = format!("02-{ns}-{}.object", "4".repeat(64));
    let label = format!("03-{ns}-{}-{}.origin", "a".repeat(32), "e".repeat(12));
    for item in [&name, &object, &label] {
        let wire = key.wire_name(item).unwrap();
        assert!(wire.len() < 255);
        assert_eq!(wire, key.wire_name(item).unwrap());
        assert_eq!(item, &key.logical_name(&wire).unwrap());
        assert!(key.logical_name(&wire.to_lowercase()).is_err());
        assert!(
            key.logical_name(&format!("{}A.bundle", wire.split_once('.').unwrap().0))
                .is_err()
        );
    }
    let cancel = AtomicBool::default();
    let mut encoded = Vec::new();
    key.encrypt(&name, &b"test"[..], &mut encoded, &cancel)
        .unwrap();
    assert!(
        key.decrypt(&object, &encoded[..], std::io::sink(), 10, &cancel)
            .is_err()
    );
    assert!(
        key.decrypt(&name, &encoded[..], std::io::sink(), 3, &cancel)
            .is_err()
    );
    cancel.store(true, Ordering::Relaxed);
    assert!(
        key.decrypt(&name, &encoded[..], std::io::sink(), 4, &cancel)
            .is_err()
    );
    assert!(key.logical_name("05-../../path.bundle").is_err());
}

#[test]
fn recovery_keys_are_private_and_profiles_are_independent() {
    let stage = tempfile::tempdir().unwrap();
    let file = stage.path().join("key");
    let key = Key::generate(&file).unwrap();
    assert!(Key::generate(&file).is_err());
    assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    let profile = stage.path().join("profile");
    key.install_at(&profile).unwrap();
    key.install_at(&profile).unwrap();
    assert_eq!(Key::load_from(&profile, &key.id).unwrap().id, key.id);
    assert!(Key::load_from(stage.path(), &key.id).is_err());
    assert!(Key::load_from(stage.path(), "../file").is_err());
    let endpoint = format!("age+{}+host:/dir", key.id);
    assert_eq!(sealed::endpoint(&endpoint).unwrap().0, "host:/dir");
    assert!(Vps::new(&endpoint, Arc::default()).is_err());
    assert!(sealed::endpoint("age+wrong+host:/dir").is_err());
    let link = stage.path().join("link");
    symlink(&file, &link).unwrap();
    assert!(Key::read(&link).is_err());
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(Key::read(&file).is_err());
}

fn offline_command(command: &str, paths: &[&Path]) -> Result<()> {
    let mut args = vec![std::ffi::OsString::from(command)];
    args.extend(paths.iter().map(|p| p.as_os_str().to_owned()));
    match crate::cli::run(&args) {
        0 => Ok(()),
        1 => Err("Rejected repository".into()),
        code => panic!("CLI did not recognise {command} ({code})"),
    }
}

fn copy_all(source: &Path, target: &Path) {
    fs::create_dir(target).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        fs::copy(entry.path(), target.join(entry.file_name())).unwrap();
    }
}

#[test]
fn new_machine_recovers_every_channel_head_origin_and_attachment_then_rotates() {
    let (live, mut a, mut b, base) = pair();
    a.edit("left fork");
    let left = a.sync(&live, None);
    let fork = Folder::new();
    fork.upload(&live.path(&base.name), &base.name).unwrap();
    b.edit("right fork");
    let right = b.sync(&fork, None);
    live.upload(&fork.path(&right.name), &right.name).unwrap();
    let label = format!("03-{}-{}-0123456789ab.origin", a.cfg.namespace(), left.id());
    fs::write(live.path(&label), &label).unwrap();
    let mut c = Peer::new();
    c.cfg.channel = "second channel".into();
    c.edit("with asset");
    let file = c.dir.path().join("private.bin");
    let asset = b"attachment for recovery".repeat(5000);
    fs::write(&file, &asset).unwrap();
    let sha = c
        .store
        .import_asset_for_sheet(
            &SheetId("with asset".into()),
            &file,
            "application/octet-stream",
            "attachment",
            101,
        )
        .unwrap()
        .0;
    let last = c.sync(&live, Some(Choice::Local));
    let versions = [base, left, right, last.clone()];

    let first = tempfile::tempdir().unwrap();
    let source = first.path().join("old");
    let archive = first.path().join("archive");
    let encrypted = first.path().join("private");
    let offline = first.path().join("offline");
    let old = first.path().join("offline.agekey");
    let identity = Key::generate(&old).unwrap();
    copy_all(live.0.path(), &source);
    offline_command("archive-repository", &[&source, &archive]).unwrap();
    assert!(offline_command("encrypt-repository", &[&old, &source, &encrypted]).is_err());
    assert!(!encrypted.exists());
    offline_command("encrypt-repository", &[&old, &archive, &encrypted]).unwrap();
    offline_command("verify-encrypted-repository", &[&old, &encrypted]).unwrap();
    assert!(offline_command("encrypt-repository", &[&old, &archive, &encrypted]).is_err());
    assert!(offline_command("verify-encrypted-archive", &[&old, &encrypted]).is_err());
    offline_command(
        "archive-encrypted-repository",
        &[&old, &encrypted, &offline],
    )
    .unwrap();
    offline_command("verify-encrypted-archive", &[&old, &offline]).unwrap();
    let orphan = identity.wire_name(&versions[2].name).unwrap();
    drop((a, b, c, live, fork, identity));

    // Only an independent encrypted archive and recovery material travel.
    let machine = tempfile::tempdir().unwrap();
    let copy = machine.path().join("archive");
    let recovery = machine.path().join("recovery.key");
    copy_all(&offline, &copy);
    fs::copy(&old, &recovery).unwrap();
    drop(first);
    let plain = machine.path().join("recovered");
    offline_command("decrypt-repository", &[&recovery, &copy, &plain]).unwrap();
    offline_command("verify-archive", &[&plain]).unwrap();
    assert_eq!(fs::read_to_string(plain.join(&label)).unwrap(), label);
    let catalog = offline::browser::Catalog::open(&plain).unwrap();
    assert_eq!(catalog.versions.len(), 4);
    assert_eq!(catalog.versions.iter().filter(|v| v.head).count(), 3);
    for tip in &versions {
        let version = catalog.versions.iter().find(|v| v.id == tip.id()).unwrap();
        let target = machine.path().join(&version.id);
        version.recover(&target, true).unwrap();
        let restored = WriterStore::open(&target).unwrap();
        assert_eq!(VaultBundle::logical_digest(&restored).unwrap(), tip.digest);
        if tip.id() == last.id() {
            assert_eq!(fs::read(restored.assets().path_for(&sha)).unwrap(), asset);
        }
    }

    let rotated = machine.path().join("rotated");
    let new_key = machine.path().join("new.key");
    Key::generate(&new_key).unwrap();
    assert!(
        offline_command(
            "rotate-repository-key",
            &[&recovery, &recovery, &copy, &rotated]
        )
        .is_err()
    );
    assert!(!rotated.exists());
    offline_command(
        "rotate-repository-key",
        &[&recovery, &new_key, &copy, &rotated],
    )
    .unwrap();
    assert!(offline_command("verify-encrypted-repository", &[&recovery, &rotated]).is_err());
    offline_command("verify-encrypted-repository", &[&new_key, &rotated]).unwrap();
    offline_command("verify-encrypted-archive", &[&recovery, &copy]).unwrap();
    let rotated_copy = machine.path().join("new-archive");
    let restored = machine.path().join("rotated-plain");
    offline_command(
        "archive-encrypted-repository",
        &[&new_key, &rotated, &rotated_copy],
    )
    .unwrap();
    offline_command("decrypt-repository", &[&new_key, &rotated_copy, &restored]).unwrap();
    offline_command("compare-repository", &[&plain, &restored]).unwrap();

    // Removing an entire leaf still leaves a valid graph. The seal catches it.
    fs::remove_file(copy.join(orphan)).unwrap();
    assert!(offline_command("verify-encrypted-archive", &[&recovery, &copy]).is_err());
    let failed = machine.path().join("never");
    assert!(offline_command("decrypt-repository", &[&recovery, &copy, &failed]).is_err());
    assert!(!failed.exists());
}
