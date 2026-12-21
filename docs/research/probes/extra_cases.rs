// Additional observations appended to the existing tests in a temporary checkout.
#[test]
fn metadata_does_not_prove_recoverability() {
    let (remote, a, b, root) = pair();
    let path = remote.path(&root.name);
    fs::write(&path, b"truncated").unwrap();
    assert!(matches!(a.check(&remote, None), Ok(Outcome::Current(_))));
    assert!(matches!(b.check(&remote, None), Ok(Outcome::Current(_))));
    assert!(VaultBundle::verify(&path, MAX_BUNDLE_BYTES).is_err());
}

#[test]
fn three_peers_with_independent_content() {
    let (remote, mut a, b, root) = pair();
    let mut c = Peer::new();
    assert_eq!(c.sync(&remote, Some(Choice::Cloud(0))), root);
    a.edit("A-note");
    b.edit("B-note");
    a.sync(&remote, None);
    let was_b = b.digest();
    assert!(matches!(
        b.check(&remote, None).unwrap(),
        Outcome::Review(_)
    ));
    assert_eq!(b.digest(), was_b);
    c.sync(&remote, None);
    assert_eq!(a.digest(), c.digest());
    assert_ne!(a.digest(), b.digest());
    assert_eq!(remote.list().unwrap().len(), 2);
}

#[test]
fn migrate_same_history_to_new_server_then_retire_old_target() {
    let (old, mut a, mut b, root) = pair();
    a.cfg.ssh = true;
    a.cfg.endpoint = "first-host:/vault".into();
    a.cfg.record(&root);
    b.cfg = a.cfg.clone();
    a.edit("new before migration");
    let head = a.sync(&old, None);
    assert_eq!(b.sync(&old, None), head);
    let new = Folder::new();
    // A renamed endpoint has no recorded base. A late offline client must
    // not silently upload to an empty replacement carrying the old name.
    assert!(b.check(&new, None).is_err());
    for name in old.list().unwrap() {
        new.upload(&old.path(&name), &name).unwrap();
        assert_eq!(
            fs::read(old.path(&name)).unwrap(),
            fs::read(new.path(&name)).unwrap()
        );
    }
    for peer in [&mut a, &mut b] {
        peer.cfg.endpoint = "new-host:/srv/notes".into();
        assert!(peer.cfg.base().is_none());
        let Ok(Outcome::Current(tip)) = peer.check(&new, None) else {
            panic!("rebind failed")
        };
        assert_eq!(tip, head);
        peer.cfg.record(&tip);
    }
    b.edit("after migration");
    let next = b.sync(&new, None);
    assert_eq!(a.sync(&new, None), next);
    assert_eq!(old.list().unwrap().len(), 2);
    assert_eq!(new.list().unwrap().len(), 3);
    assert_eq!(next.parents, [head.id()]);
}
