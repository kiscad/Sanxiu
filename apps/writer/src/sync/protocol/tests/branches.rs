use super::*;

fn fork(remote: &Folder, root: &Tip) -> Folder {
    let dir = Folder::new();
    let graph = History::read(
        remote,
        &Settings {
            channel: "main".into(),
            ..Default::default()
        }
        .namespace(),
    )
    .unwrap();
    let mut copy = vec![root];
    while let Some(tip) = copy.pop() {
        if !dir.path(&tip.name).exists() {
            dir.upload(&remote.path(&tip.name), &tip.name).unwrap();
            copy.extend(tip.parents.iter().map(|id| &graph.revisions[id]));
        }
    }
    dir
}

fn publish_to(peer: &mut Peer, remote: &Folder, root: &Tip) -> Tip {
    let branch = fork(remote, root);
    let tip = peer.sync(&branch, None);
    remote.upload(&branch.path(&tip.name), &tip.name).unwrap();
    tip
}

#[test]
fn three_heads_and_a_third_computers_offline_draft_merge_only_when_independent() {
    for heads in [2, 3] {
        let (remote, mut a, mut b, root) = pair();
        let mut c = Peer::new();
        c.sync(&remote, Some(Choice::Cloud(0)));
        a.edit("A");
        b.edit("B");
        c.edit("C");
        let mut originals = vec![
            publish_to(&mut a, &remote, &root),
            publish_to(&mut b, &remote, &root),
        ];
        if heads == 3 {
            originals.push(publish_to(&mut c, &remote, &root));
        }
        let final_tip = c.sync(&remote, None);
        assert_eq!(final_tip.sheets, 4);
        let history = History::read(&remote, &c.cfg.namespace()).unwrap();
        assert_eq!(history.heads.as_slice(), std::slice::from_ref(&final_tip));
        for original in originals {
            assert!(history.descends_from(&original.id()));
        }
        for peer in [&mut a, &mut b] {
            assert_eq!(peer.sync(&remote, None), final_tip);
            for note in ["A", "B", "C", "中文"] {
                assert_eq!(peer.body(note), note);
            }
        }
        assert_eq!(
            offline::inspect(remote.0.path(), "main", true)
                .unwrap()
                .len(),
            if heads == 3 { 6 } else { 4 }
        );
    }
}

#[test]
fn distinct_pairwise_forks_or_a_late_conflict_never_publish_a_partial_result() {
    for nested in [false, true] {
        let (remote, mut a, mut b, root) = pair();
        let mut c = Peer::new();
        c.sync(&remote, Some(Choice::Cloud(0)));
        let mut observer = Peer::new();
        observer.sync(&remote, Some(Choice::Cloud(0)));
        let fork_point = if nested {
            a.edit("shared");
            let next = a.sync(&remote, None);
            b.sync(&remote, None);
            next
        } else {
            root.clone()
        };
        a.edit("independent");
        b.add_text("中文", "B");
        if nested {
            c.edit("C");
        } else {
            c.add_text("中文", "C");
        }
        publish_to(&mut a, &remote, &fork_point);
        publish_to(&mut b, &remote, &fork_point);
        publish_to(&mut c, &remote, &root);
        let before = (observer.digest(), remote.list().unwrap().len());
        let review = observer.review(&remote);
        assert_eq!(review.heads.len(), 3);
        assert_eq!((observer.digest(), remote.list().unwrap().len()), before);
        assert_eq!(observer.body("中文"), "中文");
        let history = History::read(&remote, &observer.cfg.namespace()).unwrap();
        assert!(
            history
                .heads
                .iter()
                .all(|tip| history.descends_from(&tip.id()))
        );
    }
}

#[test]
fn independently_export_unselected_branch_and_recover_after_removing_the_repository() {
    use std::os::unix::fs::PermissionsExt;
    let (remote, mut a, mut b, root) = pair();
    let mut c = Peer::new();
    c.sync(&remote, Some(Choice::Cloud(0)));
    a.add_text("中文", "local ");
    b.add_text("中文", "chosen ");
    c.add_text("中文", "exported ");
    let file = c.dir.path().join("image.png");
    fs::write(&file, b"portable attachment").unwrap();
    let hash = c
        .store
        .import_asset_for_sheet(&SheetId("中文".into()), &file, "image/png", "image", 42)
        .unwrap()
        .0;
    publish_to(&mut a, &remote, &root);
    publish_to(&mut b, &remote, &root);
    let branch = fork(&remote, &root);
    let export_tip = c.sync(&branch, None);
    for name in branch.list().unwrap() {
        if !remote.path(&name).exists() {
            remote.upload(&branch.path(&name), &name).unwrap();
        }
    }
    let review = a.review(&remote);
    let index = review.heads.iter().position(|h| h == &export_tip).unwrap();
    let selected = review
        .heads
        .iter()
        .position(|h| h.digest == b.digest())
        .unwrap();
    let before = (a.digest(), remote.list().unwrap().len());
    let read = |output: Option<&Path>, cancelled| {
        super::super::branches::read_branch(
            &a.store,
            &a.cfg,
            &remote,
            &review,
            index,
            output,
            &AtomicBool::new(cancelled),
        )
    };
    let sample = read(None, false).unwrap();
    assert_eq!(sample.assets, 1);
    assert_eq!(sample.titles, ["exported 中文"]);
    let output = a.dir.path().join("exported.bundle");
    assert!(read(Some(&output), true).is_err());
    assert!(!output.exists());
    assert!(
        read(
            Some(&a.store.db_path().with_file_name("inside.bundle")),
            false
        )
        .is_err()
    );
    let absent = remote
        .list()
        .unwrap()
        .into_iter()
        .find(|n| {
            n.ends_with(".object") && fs::read(remote.path(n)).unwrap() == b"portable attachment"
        })
        .unwrap();
    fs::remove_file(remote.path(&absent)).unwrap();
    assert!(read(Some(&output), false).is_err());
    assert!(!output.exists());
    remote.upload(&branch.path(&absent), &absent).unwrap();
    read(Some(&output), false).unwrap();
    assert_eq!(
        output.metadata().unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(read(Some(&output), false).is_err());
    assert_eq!((a.digest(), remote.list().unwrap().len()), before);
    a.sync(&remote, Some(Choice::Cloud(selected)));
    assert_eq!(a.body("中文"), "chosen 中文");
    let stale = a.dir.path().join("stale.bundle");
    assert!(
        super::super::branches::read_branch(
            &a.store,
            &a.cfg,
            &remote,
            &review,
            index,
            Some(&stale),
            &AtomicBool::new(false)
        )
        .is_err()
    );
    assert!(!stale.exists());
    drop(remote);
    drop(branch);
    let restored =
        VaultBundle::restore(&output, a.dir.path().join("independent"), MAX_BUNDLE_BYTES).unwrap();
    assert_eq!(
        VaultBundle::logical_digest(&restored).unwrap(),
        export_tip.digest
    );
    assert_eq!(
        restored
            .load_sheet(&SheetId("中文".into()))
            .unwrap()
            .text_string(),
        "exported 中文"
    );
    assert!(restored.assets().verify_blob(&hash).unwrap());
}
