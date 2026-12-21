//! Contract for an immutable repository. Real SSH and rclone trials use
//! local test credentials or a filesystem alias, never a personal account.
use super::*;
use std::cell::RefCell;

struct Hook<'a> {
    wire: &'a dyn Remote,
    before_snapshot: RefCell<Option<&'a dyn Fn()>>,
    after_block: Option<&'a AtomicBool>,
}

impl Remote for Hook<'_> {
    fn list(&self) -> Result<Vec<String>> {
        self.wire.list()
    }
    fn upload(&self, path: &Path, name: &str) -> Result<()> {
        if name.ends_with(".bundle")
            && let Some(hook) = self.before_snapshot.take()
        {
            hook();
        }
        self.wire.upload(path, name)?;
        if name.ends_with(".object")
            && let Some(cancel) = self.after_block
        {
            cancel.store(true, Ordering::Release);
        }
        Ok(())
    }
    fn download(&self, name: &str, path: &Path, limit: u64) -> Result<()> {
        self.wire.download(name, path, limit)
    }
    fn verify_objects(&self, expected: &BTreeMap<String, u64>) -> Result<()> {
        self.wire.verify_objects(expected)
    }
}

fn exercise(wire: &dyn Remote, directory: &Path) {
    let (mut a, mut b) = (Peer::new(), Peer::new());
    let cancel = AtomicBool::new(false);
    let send = |peer: &Peer, remote: &dyn Remote, choice: Option<Decision>| {
        exchange(&peer.store, &peer.cfg, remote, choice, &cancel)
    };
    let approve = |peer: &Peer, choice| {
        let Outcome::Review(review) = send(peer, wire, None).unwrap() else {
            panic!("missing first-join review")
        };
        Decision(review, choice)
    };
    let ns = a.cfg.namespace();
    assert!(wire.list().unwrap().is_empty());
    a.edit("base");
    let asset = a.dir.path().join("fixture.bin");
    fs::write(&asset, vec![91; 24576]).unwrap();
    let hash = a
        .store
        .import_asset_for_sheet(
            &SheetId("base".into()),
            &asset,
            "application/octet-stream",
            "attachment",
            12,
        )
        .unwrap()
        .0;

    let first = approve(&a, Choice::Local);
    let interrupted = Hook {
        wire,
        before_snapshot: RefCell::default(),
        after_block: Some(&cancel),
    };
    assert_eq!(
        send(&a, &interrupted, Some(first)).err().as_deref(),
        Some(CANCELLED)
    );
    cancel.store(false, Ordering::Release);
    let incomplete = History::read(wire, &ns).unwrap();
    assert!(incomplete.heads.is_empty() && !incomplete.objects.is_empty());
    let Outcome::Published(base) = send(&a, wire, Some(approve(&a, Choice::Local))).unwrap() else {
        panic!("could not resume")
    };
    a.cfg.record(&base);
    let Outcome::Incoming(initial) = send(&b, wire, Some(approve(&b, Choice::Cloud(0)))).unwrap()
    else {
        panic!("missing initial download")
    };
    b.cfg.record(&initial.apply(&b.store).unwrap());
    assert_eq!(a.digest(), b.digest());

    super::appearance::handoff(wire, &a.cfg, &b.cfg);

    // The second publication enters precisely after the final freshness
    // check. Both heads must survive even if their timestamps match.
    a.edit("alpha");
    b.edit("beta");
    let other = RefCell::new(None);
    let publish = || {
        let Outcome::Published(t) = send(&b, wire, None).unwrap() else {
            panic!("second publisher")
        };
        other.replace(Some(t));
    };
    let race = Hook {
        wire,
        before_snapshot: RefCell::new(Some(&publish)),
        after_block: None,
    };
    assert_eq!(send(&a, &race, None).err().as_deref(), Some(RACE));
    let history = History::read(wire, &ns).unwrap();
    assert_eq!(history.heads.len(), 2);
    assert!(history.heads.iter().all(|t| t.parents == [base.id()]));
    b.cfg.record(&other.into_inner().unwrap());
    let Outcome::Incoming(merged) = send(&b, wire, None).unwrap() else {
        panic!("no independent merge")
    };
    let head = merged.apply(&b.store).unwrap();
    b.cfg.record(&head);
    assert_eq!(b.body("alpha"), "alpha");
    assert_eq!(b.body("beta"), "beta");
    let before = wire.list().unwrap();
    let source = a.dir.path().join("not-a-bundle");
    fs::write(&source, b"must not overwrite the winner").unwrap();
    assert!(wire.upload(&source, &head.name).is_err());
    assert_eq!(
        History::read(wire, &ns).unwrap().heads,
        std::slice::from_ref(&head)
    );
    assert_eq!(wire.list().unwrap().len(), before.len());
    audit_remote(&b.store, &b.cfg, wire, &cancel).unwrap();

    let export = a.dir.path().join("export.bundle");
    offline::export(&directory.join(&head.name), &export).unwrap();
    let object = directory.join(writer_store::drive::repository::object_name(&ns, &hash));
    let content = fs::read(&object).unwrap();
    let mut damaged = content.clone();
    damaged[0] ^= 1;
    fs::write(&object, damaged).unwrap();
    assert!(audit_remote(&b.store, &b.cfg, wire, &cancel).is_err());
    b.add_text("beta", "new edit");
    assert!(send(&b, wire, None).is_err());
    assert_eq!(
        History::read(wire, &ns).unwrap().heads,
        std::slice::from_ref(&head)
    );
    let target = b.dir.path().join("recovered");
    offline::restore(&export, &target).unwrap();
    let restored = WriterStore::open(&target).unwrap();
    assert_eq!(VaultBundle::logical_digest(&restored).unwrap(), head.digest);
    assert_eq!(
        fs::read(restored.assets().path_for(&hash)).unwrap(),
        content
    );
}

#[test]
fn directory_contract() {
    let folder = Folder::new();
    exercise(&folder, folder.0.path());
}

#[test]
fn ssh_shell_contract() {
    let temp = tempfile::tempdir_in("/tmp").unwrap();
    let wire = crate::vps::tests::local_ssh(temp.path(), "for arg do :; done\nexec sh -c \"$arg\"");
    exercise(&wire, &temp.path().join("snapshots"));
}

#[test]
fn rclone_fixture_contract() {
    let temp = tempfile::tempdir().unwrap();
    let drive = crate::drive::tests::with_client(temp.path());
    drive.connect().unwrap();
    exercise(&drive, &temp.path().join("Sanxiu"));
}

#[test]
#[ignore = "explicit opt-in with SANXIU_CONTRACT_RCLONE=/absolute/path/to/rclone; local alias only"]
fn real_rclone_contract() {
    let executable = PathBuf::from(
        std::env::var_os("SANXIU_CONTRACT_RCLONE").expect("set absolute rclone path"),
    );
    assert!(executable.is_absolute());
    let temp = tempfile::tempdir_in("/tmp").unwrap();
    let root = temp.path();
    let wire = crate::drive::tests::with_client(root);
    wire.connect().unwrap(); // fixture only, no OAuth
    let local = root.join("local-files");
    fs::create_dir(&local).unwrap();
    fs::write(
        root.join("local.conf"),
        format!("[sanxiu]\ntype = alias\nremote = {}\n", local.display()),
    )
    .unwrap();
    std::os::unix::fs::symlink(executable, root.join("real")).unwrap();
    fs::write(
        root.join("rclone"),
        r#"#!/bin/sh
set -eu
test "$1" = --config
shift 2
home=${0%/*}
exec env -i HOME="$home" PATH=/usr/bin:/bin "$home/real" --config "$home/local.conf" "$@"
"#,
    )
    .unwrap();
    exercise(&wire, &local.join("Sanxiu"));
}

#[test]
#[ignore = "run exclusively through tests/sync/ssh_loopback.py --contract"]
fn openssh_loopback_contract() {
    let home =
        PathBuf::from(std::env::var_os("SANXIU_CONTRACT_HOME").expect("use the SSH test harness"));
    let temp = tempfile::tempdir_in(home).unwrap();
    let directory = temp.path().join("repository");
    let wire = Vps::new(
        &format!("sanxiu-isolated:{}", directory.display()),
        Arc::default(),
    )
    .unwrap();
    exercise(&wire, &directory);
}
