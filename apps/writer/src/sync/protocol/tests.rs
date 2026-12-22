use super::*;
use tempfile::TempDir;
use writer_core::{GroupId, SheetId, SheetSnapshot};

struct Folder(TempDir);
impl Folder {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }
}
impl Remote for Folder {
    fn list(&self) -> Result<Vec<String>> {
        fs::read_dir(self.0.path())
            .map_err(err)?
            .map(|f| f.map(|e| e.file_name().into_string().unwrap()).map_err(err))
            .collect()
    }
    fn upload(&self, path: &Path, name: &str) -> Result<()> {
        let mut out = File::create_new(self.path(name)).map_err(err)?;
        out.write_all(&fs::read(path).map_err(err)?).map_err(err)
    }
    fn download(&self, name: &str, path: &Path, limit: u64) -> Result<()> {
        assert!(!path.exists() && self.path(name).metadata().unwrap().len() <= limit);
        fs::copy(self.path(name), path).map(|_| ()).map_err(err)
    }
}

struct Peer {
    store: WriterStore,
    cfg: Settings,
    dir: TempDir,
}
impl Peer {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = WriterStore::open(dir.path().join("vault")).unwrap();
        let cfg = Settings::load(&dir.path().join("config/sync.json")).unwrap();
        Self { store, cfg, dir }
    }
    fn edit(&self, name: &str) {
        let sheet = SheetSnapshot::new(SheetId(name.into()), GroupId("inbox".into()), name);
        self.store.create_sheet(sheet, 100).unwrap();
    }
    fn add_text(&self, name: &str, s: &str) {
        use writer_core::{ByteOffset, EditTransaction, Selection, TextEdit};
        let id = SheetId(name.to_owned());
        let b = self.store.load_sheet(&id).unwrap();
        let txn = EditTransaction::simple_text(
            &b,
            TextEdit::replace(ByteOffset(0), ByteOffset(0), s),
            Selection::caret(ByteOffset(0)),
            Selection::caret(ByteOffset(s.len())),
            false,
            "sync test",
        );
        self.store.commit_transaction(id, txn, 101).unwrap();
    }
    fn body(&self, name: &str) -> String {
        self.store
            .load_sheet(&SheetId(name.into()))
            .unwrap()
            .text_string()
    }
    fn digest(&self) -> String {
        VaultBundle::logical_digest(&self.store).unwrap()
    }
    fn check(&self, remote: &dyn Remote, decision: Option<Decision>) -> Result<Outcome> {
        exchange(
            &self.store,
            &self.cfg,
            remote,
            decision,
            &AtomicBool::new(false),
        )
    }
    fn review(&self, remote: &dyn Remote) -> Review {
        let Outcome::Review(r) = self.check(remote, None).unwrap() else {
            panic!("expected review")
        };
        r
    }
    fn sync(&mut self, remote: &dyn Remote, choice: Option<Choice>) -> Tip {
        let decision = choice.map(|c| Decision(self.review(remote), c));
        let tip = match self.check(remote, decision).unwrap() {
            Outcome::Published(t) => t,
            Outcome::Incoming(i) => i.apply(&self.store).unwrap(),
            _ => panic!("expected a transfer"),
        };
        assert_eq!(tip.digest, self.digest());
        self.cfg.record(&tip);
        let path = self.dir.path().join("config/sync.json");
        self.cfg.save(&path).unwrap();
        let persisted = Settings::load(&path).unwrap();
        assert_eq!(persisted, self.cfg);
        self.cfg = persisted;
        tip
    }
}

fn pair() -> (Folder, Peer, Peer, Tip) {
    let remote = Folder::new();
    let (mut a, mut b) = (Peer::new(), Peer::new());
    a.edit("中文");
    let first = a.review(&remote);
    assert!(first.first && first.heads.is_empty() && remote.list().unwrap().is_empty());
    let tip = a.sync(&remote, Some(Choice::Local));
    assert_eq!(tip, b.sync(&remote, Some(Choice::Cloud(0))));
    (remote, a, b, tip)
}

#[test]
fn two_machines_resume_from_persisted_bases_without_republishing() {
    let (remote, mut a, mut b, root) = pair();
    a.edit("a");
    let tip = a.sync(&remote, None);
    assert_eq!(tip.parents, [root.id()]);
    assert_eq!(b.sync(&remote, None), tip);
    b.edit("b");
    let tip = b.sync(&remote, None);
    assert_eq!(a.sync(&remote, None), tip);
    assert!(matches!(a.check(&remote, None), Ok(Outcome::Current(t)) if t == tip));
    assert_eq!(remote.list().unwrap().len(), 3);
    assert_eq!(root.sha, hash(fs::read(remote.path(&root.name)).unwrap()));
}

#[test]
fn review_rejects_changes_to_either_side_and_apply_rechecks_the_writer() {
    let (remote, mut a, b, _) = pair();
    a.add_text("中文", "a");
    a.sync(&remote, None);
    let Ok(Outcome::Incoming(pending)) = b.check(&remote, None) else {
        panic!("expected pull")
    };
    b.add_text("中文", "b");
    assert!(pending.apply(&b.store).is_err());
    let review = b.review(&remote);
    assert!(!review.first);
    b.edit("newer");
    let local = b.digest();
    let choose = |r| b.check(&remote, Some(Decision(r, Choice::Cloud(0))));
    assert_eq!(choose(review).err().as_deref(), Some(CHANGED));
    let review = b.review(&remote);
    a.edit("later");
    a.sync(&remote, None);
    assert_eq!(choose(review).err().as_deref(), Some(CHANGED));
    assert_eq!(local, b.digest());
    assert_eq!(remote.list().unwrap().len(), 3);
}

#[test]
fn concurrent_independent_publications_merge_and_preserve_both_files() {
    let (remote, mut a, mut b, root) = pair();
    // Isolate the listings until both uploads have committed on the same parent.
    let other = Folder::new();
    other.upload(&remote.path(&root.name), &root.name).unwrap();
    a.edit("alpha");
    b.edit("beta");
    let left = a.sync(&remote, None);
    let right = b.sync(&other, None);
    remote
        .upload(&other.path(&right.name), &right.name)
        .unwrap();
    let merge = a.sync(&remote, None);
    assert_ne!(merge.digest, right.digest);
    assert_eq!(a.body("alpha"), "alpha");
    assert_eq!(a.body("beta"), "beta");
    assert!(merge.parents.contains(&left.id()) && merge.parents.contains(&right.id()));
    assert_eq!(b.sync(&remote, None), merge);
    assert_eq!(b.body("alpha"), "alpha");
    assert_eq!(remote.list().unwrap().len(), 4);
    for t in [root, left, right, merge] {
        assert_eq!(t.sha, hash(fs::read(remote.path(&t.name)).unwrap()));
    }
}

#[test]
fn damaged_or_substituted_download_and_disappearing_base_never_overwrite_local() {
    let (remote, mut a, b, root) = pair();
    let local = b.digest();
    a.edit("next");
    let child = a.sync(&remote, None);
    let path = remote.path(&child.name);
    let bytes = fs::read(&path).unwrap();
    fs::write(&path, &bytes[..bytes.len() - 1]).unwrap();
    assert!(b.check(&remote, None).is_err());
    fs::copy(remote.path(&root.name), &path).unwrap();
    assert!(b.check(&remote, None).is_err());
    assert_eq!(b.digest(), local);
    fs::write(&path, &bytes).unwrap();
    fs::remove_file(remote.path(&root.name)).unwrap();
    b.edit("local draft");
    assert_ne!(b.digest(), local);
    let draft = b.digest();
    assert!(b.check(&remote, None).is_err());
    assert_eq!(b.digest(), draft);
    assert_eq!(remote.list().unwrap(), [child.name]);
}

#[test]
fn channels_and_endpoints_cannot_reuse_another_approval_or_base() {
    let (remote, mut a, b, root) = pair();
    a.cfg.channel = "work".into();
    assert!(a.cfg.base().is_none());
    let first = a.review(&remote);
    assert!(first.first && first.heads.is_empty());
    a.cfg.channel = "private".into();
    let result = a.check(&remote, Some(Decision(first, Choice::Local)));
    assert_eq!(result.err().as_deref(), Some(CHANGED));
    a.edit("private");
    a.sync(&remote, Some(Choice::Local));
    assert_eq!(a.cfg.bases.len(), 2);
    assert!(matches!(b.check(&remote, None), Ok(Outcome::Current(t)) if t == root));
    a.cfg.channel = b.cfg.channel;
    assert_eq!(a.cfg.base().unwrap().revision, root.id());
    a.cfg.ssh = true;
    a.cfg.endpoint = "example:/notes".into();
    assert!(a.cfg.base().is_none());
    assert_eq!(remote.list().unwrap().len(), 2);
}

#[test]
fn cancelling_a_pending_upload_cannot_create_a_new_revision() {
    let (remote, a, _b, root) = pair();
    a.edit("pending upload");
    let cancel = AtomicBool::new(true);
    let outcome = exchange(&a.store, &a.cfg, &remote, None, &cancel);
    assert_eq!(outcome.err().as_deref(), Some(CANCELLED));
    assert_eq!(remote.list().unwrap(), [root.name]);
    assert_ne!(a.digest(), root.digest);
}

#[test]
fn database_replacement_at_the_same_path_does_not_inherit_auto_sync() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vault");
    let original = WriterStore::open(&path).unwrap();
    let config = Settings::path(&path).unwrap();
    drop(original);
    let original = WriterStore::open(&path).unwrap();
    assert_eq!(config, Settings::path(&path).unwrap());
    drop(original);
    fs::rename(&path, dir.path().join("old")).unwrap();
    let _new = WriterStore::open(&path).unwrap();
    assert_ne!(config, Settings::path(&path).unwrap());
}

fn isolated_enrollment_test(name: &str) -> bool {
    // Settings::path uses the real per-profile config directory. Keep every
    // write inside a disposable HOME, even when run by a developer directly.
    if std::env::var_os("SANXIU_TEST_JOIN_CHILD").is_none() {
        let dir = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("sync::protocol::tests::{name}")])
            .env_clear()
            .env("HOME", dir.path())
            .env("SANXIU_PROFILE", "dev")
            .env("SANXIU_TEST_JOIN_CHILD", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{output:?}"
        );
        return true;
    }
    false
}

#[test]
fn joining_a_new_channel_revokes_the_old_grant_at_commit_even_before_settings_save() {
    use writer_store::writer_queue::FaultInjector;
    if isolated_enrollment_test(
        "joining_a_new_channel_revokes_the_old_grant_at_commit_even_before_settings_save",
    ) {
        return;
    }
    let (remote, b, old_peer, old_tip) = pair();
    let mut other = Peer::new();
    other.cfg.channel = "private".into();
    other.edit("private-other");
    let private_tip = other.sync(&remote, Some(Choice::Local));
    let vault = b.dir.path().join("vault");
    let old_path = Settings::path(&vault).unwrap();
    b.cfg.save(&old_path).unwrap();
    assert!(b.cfg.background_allowed(true));
    let mut draft = b.cfg.clone();
    draft.channel = other.cfg.channel.clone();
    draft.require_enrollment();
    let cancel = AtomicBool::new(false);
    let join = || {
        let (review, _) =
            enroll::inspect(&b.store, &draft, &remote, enroll::Mode::Join, &cancel).unwrap();
        let Outcome::Incoming(incoming) = exchange(
            &b.store,
            &draft,
            &remote,
            Some(Decision(review, Choice::Cloud(0))),
            &cancel,
        )
        .unwrap() else {
            panic!("missing join")
        };
        incoming.apply(&b.store)
    };

    b.store.set_faults(FaultInjector {
        fail_before_commit: true,
        ..Default::default()
    });
    assert!(join().is_err());
    assert_eq!(Settings::path(&vault).unwrap(), old_path);
    assert_eq!(b.digest(), old_tip.digest);
    b.store.set_faults(FaultInjector {
        fail_after_commit_before_ack: true,
        ..Default::default()
    });
    let tip = join().unwrap();
    assert_eq!(tip, private_tip);
    // Simulate losing the UI callback immediately after a committed join.
    drop(b.store);
    let reopened = WriterStore::open_exclusive(&vault).unwrap();
    assert_eq!(
        VaultBundle::logical_digest(&reopened).unwrap(),
        private_tip.digest
    );
    let new_path = Settings::path(&vault).unwrap();
    assert_ne!(new_path, old_path);
    assert_eq!(
        VaultBundle::local_id(&vault).unwrap(),
        VaultBundle::sync_origin_id(&vault).unwrap()
    );
    let saved = Settings::load(&new_path).unwrap();
    assert!(!saved.background_allowed(true));
    assert!(saved.base().is_none());
    assert!(matches!(
        exchange(&reopened, &saved, &remote, None, &cancel),
        Ok(Outcome::Review(_))
    ));
    assert!(matches!(old_peer.check(&remote, None), Ok(Outcome::Current(t)) if t == old_tip));

    // A race while writing settings must not overwrite another file.
    draft.record(&tip);
    fs::create_dir(&new_path).unwrap();
    assert!(
        draft
            .save_after_enrollment(&vault, &b.cfg, &old_path)
            .is_err()
    );
    fs::remove_dir(&new_path).unwrap();
    assert!(!Settings::load(&new_path).unwrap().background_allowed(true));
    assert_eq!(Settings::load(&old_path).unwrap(), b.cfg);
    draft
        .save_after_enrollment(&vault, &b.cfg, &old_path)
        .unwrap();
    assert!(
        draft
            .save_after_enrollment(&vault, &b.cfg, &old_path)
            .is_err()
    );
    let fresh = Settings::load(&new_path).unwrap();
    assert!(fresh.background_allowed(true));
    assert_eq!(fresh.bases.len(), 1);
    assert_eq!(fresh.channel, "private");
    assert!(
        matches!(exchange(&reopened, &fresh, &remote, None, &cancel), Ok(Outcome::Current(t)) if t == private_tip)
    );
    assert_eq!(remote.list().unwrap().len(), 2);
}

#[test]
fn first_publication_and_identical_join_revoke_every_profiles_prior_grant() {
    use writer_store::{profile::Profile, writer_queue::FaultInjector};
    if isolated_enrollment_test(
        "first_publication_and_identical_join_revoke_every_profiles_prior_grant",
    ) {
        return;
    }
    struct Labelled(Folder);
    impl Remote for Labelled {
        fn label_publications(&self) -> bool {
            true
        }
        fn list(&self) -> Result<Vec<String>> {
            self.0.list()
        }
        fn upload(&self, path: &Path, name: &str) -> Result<()> {
            self.0.upload(path, name)
        }
        fn download(&self, name: &str, path: &Path, limit: u64) -> Result<()> {
            self.0.download(name, path, limit)
        }
    }
    let daily = |path: &Path| {
        Profile::Daily
            .config_dir()
            .unwrap()
            .join("sync")
            .join(path.file_name().unwrap())
    };
    let (old_remote, owner, other, prior_tip) = pair();
    let vault = owner.dir.path().join("vault");
    let source_id = VaultBundle::sync_origin_id(&vault).unwrap();
    let digest = owner.digest();
    let remote = Labelled(Folder::new());
    let cancel = AtomicBool::new(false);
    for mode in [enroll::Mode::Create, enroll::Mode::Join] {
        let old = Settings::path(&vault).unwrap();
        // The same physical vault has another profile with active grants.
        owner.cfg.save(&daily(&old)).unwrap();
        assert!(
            Settings::load(&daily(&old))
                .unwrap()
                .background_allowed(true)
        );
        let previous = Settings::load(&old).unwrap();
        let mut draft = previous.clone();
        draft.require_enrollment();
        draft.channel = "new".into();
        let label = draft.device_label(&vault).unwrap();
        let (review, _) = enroll::inspect(&owner.store, &draft, &remote, mode, &cancel).unwrap();
        let choice = match mode {
            enroll::Mode::Create => Choice::Local,
            enroll::Mode::Join => Choice::Cloud(0),
        };
        let approve = || {
            exchange(
                &owner.store,
                &draft,
                &remote,
                Some(Decision(review.clone(), choice.clone())),
                &cancel,
            )
        };
        if mode == enroll::Mode::Join {
            // Even a verified equality check without user approval is read-only.
            assert!(matches!(
                exchange(&owner.store, &draft, &remote, None, &cancel),
                Ok(Outcome::Current(_))
            ));
            owner.store.set_faults(FaultInjector {
                fail_before_commit: true,
                ..Default::default()
            });
            assert!(approve().is_err());
        }
        assert_eq!(Settings::path(&vault).unwrap(), old);
        owner.store.set_faults(FaultInjector {
            fail_after_commit_before_ack: true,
            ..Default::default()
        });
        let tip = match (mode, approve().unwrap()) {
            (enroll::Mode::Create, Outcome::Published(t))
            | (enroll::Mode::Join, Outcome::Current(t)) => t,
            _ => panic!("expected an enrollment without replacement"),
        };
        owner.store.set_faults(FaultInjector::default());
        let new = Settings::path(&vault).unwrap();
        assert_ne!(new, old);
        assert_eq!(owner.digest(), digest);
        assert_eq!(tip.source.as_deref(), Some(label.as_str()));
        assert_eq!(draft.device_label(&vault), Some(label));
        assert_eq!(VaultBundle::sync_origin_id(&vault).unwrap(), source_id);
        // Crash window before saving the new settings: neither grant is active.
        for path in [&new, &daily(&new)] {
            assert!(!Settings::load(path).unwrap().background_allowed(true));
        }
        draft.record(&tip);
        draft
            .save_after_enrollment(&vault, &previous, &old)
            .unwrap();
        assert_eq!(Settings::load(&new).unwrap(), draft);
        assert!(
            !Settings::load(&daily(&new))
                .unwrap()
                .background_allowed(true)
        );
        assert!(matches!(
            exchange(&owner.store, &draft, &remote, None, &cancel),
            Ok(Outcome::Current(_))
        ));
        assert_eq!(Settings::path(&vault).unwrap(), new);
    }
    assert_eq!(remote.list().unwrap().len(), 2); // one commit and its origin
    assert!(matches!(other.check(&old_remote, None), Ok(Outcome::Current(t)) if t == prior_tip));
}

#[test]
fn corrupted_settings_cannot_trigger_auto_sync_or_invalid_slice_offsets() {
    let (_remote, mut a, _b, _tip) = pair();
    let path = a.dir.path().join("config/sync.json");
    a.cfg.automatic = true;
    a.cfg.save(&path).unwrap();
    assert!(Settings::load(&path).is_err());
    a.cfg.automatic = false;
    let base = a.cfg.bases.values_mut().next().unwrap();
    base.digest = "你".repeat(21) + "0";
    a.cfg.save(&path).unwrap();
    assert!(Settings::load(&path).is_err());
}

#[test]
fn lost_intermediate_revision_blocks_sync_even_when_the_base_is_present() {
    let (remote, mut a, b, _root) = pair();
    a.edit("intermediate");
    let middle = a.sync(&remote, None);
    a.edit("last");
    a.sync(&remote, None);
    fs::remove_file(remote.path(&middle.name)).unwrap();
    assert_eq!(b.check(&remote, None).err().as_deref(), Some(DAMAGED));
}

#[test]
fn independent_offline_edits_continue_on_a_third_machine_and_lost_ack_is_safe() {
    let (remote, mut a, mut b, _) = pair();
    let mut c = Peer::new();
    c.sync(&remote, Some(Choice::Cloud(0)));
    a.add_text("中文", "independent edit ");
    b.edit("B");
    a.sync(&remote, None);
    // Publication succeeded but the editor became busy before applying.
    let Outcome::Incoming(pending) = b.check(&remote, None).unwrap() else {
        panic!()
    };
    let merged = pending.tip.clone();
    assert!(pending.merged);
    drop(pending);
    assert_eq!(c.sync(&remote, None), merged);
    assert_eq!(c.body("中文"), "independent edit 中文");
    assert_eq!(c.body("B"), "B");
    c.add_text("B", "new ");
    let next = c.sync(&remote, None);
    // The third computer has already advanced the newly merged head.
    assert_eq!(b.sync(&remote, None), next);
    assert_eq!(b.body("B"), "new B");
    assert_eq!(a.sync(&remote, None), next);
    assert_eq!(remote.list().unwrap().len(), 4);
}

#[test]
fn both_copies_survive_review_reconnect_and_retry() {
    let (remote, mut a, mut b, _) = pair();
    a.add_text("中文", "from A ");
    b.add_text("中文", "from B ");
    b.edit("B");
    a.edit("A");
    a.sync(&remote, None);
    let review = b.review(&remote);
    let m = review.merge.as_ref().unwrap();
    assert_eq!(m.conflicts.len(), 1);
    assert_eq!(m.conflicts[0].sheet_id, "中文");
    assert!(!m.structural_conflict);
    assert_eq!(b.body("中文"), "from B 中文");
    let decision = Decision(review, Choice::KeepBoth);
    let Outcome::Incoming(pending) = b.check(&remote, Some(decision.clone())).unwrap() else {
        panic!()
    };
    let merged = pending.tip.clone();
    drop(pending);
    assert_eq!(
        b.check(&remote, Some(decision)).err().as_deref(),
        Some(CHANGED)
    );
    assert_eq!(b.sync(&remote, None), merged);
    assert_eq!(a.sync(&remote, None), merged);
    for peer in [&a, &b] {
        assert_eq!(peer.body("A"), "A");
        assert_eq!(peer.body("B"), "B");
        assert_eq!(peer.body("中文"), "from B 中文");
        let db = rusqlite::Connection::open(peer.store.db_path()).unwrap();
        let count:i64=db.query_row("SELECT COUNT(*) FROM sheets s JOIN checkpoints c ON s.id=c.sheet_id AND s.head_rev=c.rev WHERE c.source='from A 中文'",[],|r|r.get(0)).unwrap();
        assert_eq!(count, 1);
        assert!(matches!(peer.check(&remote, None), Ok(Outcome::Current(_))));
    }
    assert_eq!(remote.list().unwrap().len(), 3);
}

#[test]
fn manual_audit_reads_even_an_unchanged_remote_snapshot() {
    let (remote, a, _b, root) = pair();
    let cancel = AtomicBool::new(false);
    assert_eq!(
        audit_remote(&a.store, &a.cfg, &remote, &cancel).unwrap(),
        (0, 1)
    );
    fs::write(remote.path(&root.name), b"same-name-corrupt").unwrap();
    assert!(audit_remote(&a.store, &a.cfg, &remote, &cancel).is_err());
    assert_eq!(a.digest(), root.digest);
}

#[test]
fn return_sync_requires_a_bound_target_and_respects_log_out_and_opt_out() {
    let (_remote, mut a, _, _) = pair();
    assert!(a.cfg.background_allowed(true));
    assert!(!a.cfg.background_allowed(false));
    a.cfg.disable_on_return = true;
    assert!(!a.cfg.background_allowed(true));
    a.cfg.disable_on_return = false;
    a.cfg.ssh = true;
    a.cfg.endpoint = "test:/sanxiu".into();
    assert!(!a.cfg.background_allowed(true));
    let base = a.cfg.bases.values().next().unwrap().clone();
    a.cfg.bases.insert(a.cfg.key(), base);
    assert!(a.cfg.background_allowed(false));
    a.cfg.disable_on_return = true;
    assert!(!a.cfg.background_allowed(false));
    a.cfg.automatic = true;
    assert!(a.cfg.background_allowed(false));
    a.cfg.channel = "other".into();
    assert!(!a.cfg.background_allowed(false));
}

#[test]
fn move_repository_with_reused_attachments_then_export_and_restore_offline() {
    let (remote, mut a, mut b, first) = pair();
    let raw = (0..(4 * 1024 * 1024 + 1500))
        .map(|i| (i % 251) as u8)
        .collect::<Vec<_>>();
    let asset = a.dir.path().join("fixture.bin");
    fs::write(&asset, &raw).unwrap();
    let sha = a
        .store
        .import_asset_for_sheet(
            &SheetId("中文".into()),
            &asset,
            "application/octet-stream",
            "attachment",
            101,
        )
        .unwrap()
        .0;
    let first_split = a.sync(&remote, None);
    assert!(!first.indexed && first_split.indexed);
    assert_eq!(first_split.parents, [first.id()]);
    assert_eq!(b.sync(&remote, None), first_split);
    assert_eq!(fs::read(b.store.assets().path_for(&sha)).unwrap(), raw);
    let old = remote.list().unwrap();
    a.add_text("中文", "A");
    let head = a.sync(&remote, None);
    let added: u64 = remote
        .list()
        .unwrap()
        .iter()
        .filter(|n| !old.contains(n))
        .map(|n| remote.path(n).metadata().unwrap().len())
        .sum();
    assert!(added < 64 * 1024, "retransmitted an attachment: {added}");
    assert_eq!(b.sync(&remote, None), head);
    let moved = Folder::new();
    fs::remove_dir(moved.0.path()).unwrap();
    let archive = a.dir.path().join("repository-archive");
    offline::archive::command(
        "archive-repository",
        &[remote.0.path().into(), archive.clone().into()],
    )
    .unwrap();
    offline::archive::command(
        "migrate-repository",
        &[archive.into(), moved.0.path().into()],
    )
    .unwrap();
    let original = moved.path(&head.name);
    assert_eq!(
        offline::inspect(moved.0.path(), "main", true)
            .unwrap()
            .len(),
        3
    );
    let output = a.dir.path().join("archive.bundle");
    offline::export(&original, &output).unwrap();
    assert!(offline::export(&original, &output).is_err());
    let full = VaultBundle::verify(&output, MAX_BUNDLE_BYTES).unwrap();
    assert_eq!(full.digest, head.digest);
    let target = a.dir.path().join("recovered");
    offline::restore(&original, &target).unwrap();
    assert_eq!(WriterStore::verify_integrity_at(&target).unwrap(), 1);
    assert!(offline::restore(&original, &target).is_err());
    for peer in [&mut a, &mut b] {
        peer.cfg.ssh = true;
        peer.cfg.endpoint = "replacement:/new".into();
        assert!(peer.cfg.base().is_none());
        let Outcome::Current(t) = peer.check(&moved, None).unwrap() else {
            panic!()
        };
        peer.cfg.record(&t);
    }
    b.add_text("中文", "B");
    let next = b.sync(&moved, None);
    assert_eq!(next.parents, [head.id()]);
    assert_eq!(a.sync(&moved, None), next);
    assert_eq!(a.body("中文"), "BA中文");
    let object = moved
        .list()
        .unwrap()
        .into_iter()
        .find(|n| moved.path(n).metadata().unwrap().len() == 4 * 1024 * 1024)
        .unwrap();
    fs::write(moved.path(&object), b"wrong").unwrap();
    assert!(offline::inspect(moved.0.path(), "main", true).is_err());
    assert!(audit_remote(&b.store, &b.cfg, &moved, &AtomicBool::new(false)).is_err());
    a.add_text("中文", "C");
    assert!(a.check(&moved, None).is_err());
    assert_eq!(
        History::read(&moved, &a.cfg.namespace()).unwrap().heads,
        [next]
    );
    // A fully exported file no longer depends on the repository.
    offline::restore(&output, &b.dir.path().join("standalone")).unwrap();
}

#[test]
fn failed_object_transfer_is_resumable_and_cannot_publish_partial_content() {
    use std::cell::Cell;
    struct FailSecond<'a>(&'a Folder, Cell<usize>);
    impl Remote for FailSecond<'_> {
        fn list(&self) -> Result<Vec<String>> {
            self.0.list()
        }
        fn upload(&self, path: &Path, name: &str) -> Result<()> {
            self.1.set(self.1.get() + 1);
            if self.1.get() == 2 {
                return Err("offline".into());
            }
            self.0.upload(path, name)
        }
        fn download(&self, name: &str, path: &Path, max: u64) -> Result<()> {
            self.0.download(name, path, max)
        }
    }
    let (remote, mut a, mut b, root) = pair();
    let asset = a.dir.path().join("fixture.bin");
    fs::write(&asset, vec![7u8; 500_000]).unwrap();
    a.store
        .import_asset_for_sheet(
            &SheetId("中文".into()),
            &asset,
            "application/octet-stream",
            "attachment",
            123,
        )
        .unwrap();
    let flaky = FailSecond(&remote, Cell::new(0));
    assert_eq!(
        exchange(&a.store, &a.cfg, &flaky, None, &AtomicBool::new(false))
            .err()
            .as_deref(),
        Some("offline")
    );
    assert!(matches!(b.check(&remote,None),Ok(Outcome::Current(t)) if t==root));
    assert_eq!(remote.list().unwrap().len(), 2);
    let tip = a.sync(&remote, None);
    assert_eq!(b.sync(&remote, None), tip);
    assert_eq!(remote.list().unwrap().len(), 4);
}

#[test]
fn choosing_a_version_with_three_concurrent_heads_retains_and_verifies_the_entire_history() {
    let (remote, mut a, mut b, root) = pair();
    let mut c = Peer::new();
    c.sync(&remote, Some(Choice::Cloud(0)));
    let mut tips = vec![];
    for (device, text) in [(&mut a, "A"), (&mut b, "B"), (&mut c, "C")] {
        let branch = Folder::new();
        branch.upload(&remote.path(&root.name), &root.name).unwrap();
        device.add_text("中文", text);
        let tip = device.sync(&branch, None);
        remote.upload(&branch.path(&tip.name), &tip.name).unwrap();
        tips.push(tip);
    }
    let review = a.review(&remote);
    assert_eq!(review.heads.len(), 3);
    let index = review.heads.iter().position(|t| t == &tips[1]).unwrap();
    // Even a non-selected branch must still be recoverable.
    let path = remote.path(&tips[2].name);
    let old = fs::read(&path).unwrap();
    fs::write(&path, b"incomplete").unwrap();
    assert!(
        a.check(&remote, Some(Decision(review, Choice::Cloud(index))))
            .is_err()
    );
    assert_eq!(remote.list().unwrap().len(), 4);
    fs::write(&path, old).unwrap();
    let merged = a.sync(&remote, Some(Choice::Cloud(index)));
    assert_eq!(a.body("中文"), "B中文");
    let graph = History::read(&remote, &a.cfg.namespace()).unwrap();
    assert_eq!(graph.heads, [merged]);
    for tip in tips {
        assert!(graph.descends_from(&tip.id()));
    }
    assert_eq!(
        offline::inspect(remote.0.path(), "main", true)
            .unwrap()
            .len(),
        6
    );
}

#[test]
fn startup_opt_in_is_scoped_and_legacy_settings_can_disable_it() {
    let (_folder, peer, _, _) = pair();
    let p = peer.dir.path().join("settings.json");
    let mut raw = serde_json::to_value(&peer.cfg).unwrap();
    raw.as_object_mut().unwrap().remove("disable_on_return");
    fs::write(&p, serde_json::to_vec(&raw).unwrap()).unwrap();
    let mut cfg = Settings::load(&p).unwrap();
    assert!(cfg.background_allowed(true));
    cfg.disable_on_return = true;
    cfg.save(&p).unwrap();
    assert!(!Settings::load(&p).unwrap().background_allowed(true));
    assert!(
        !Settings::load(&peer.dir.path().join("unbound"))
            .unwrap()
            .background_allowed(true)
    );
}

#[test]
fn unrelated_cache_and_corrupt_receipt_cannot_authorize_an_import() {
    let (remote, mut a, b, root) = pair();
    let dir = b.store.db_path().parent().unwrap();
    let cache = dir.join(writer_store::profile::Profile::current().cache_name());
    fs::create_dir_all(&cache).unwrap();
    let precious = cache.join("1".repeat(64));
    fs::write(&precious, b"leave intact").unwrap();
    let asset = a.dir.path().join("image");
    fs::write(&asset, b"test bytes").unwrap();
    a.store
        .import_asset_for_sheet(
            &SheetId("中文".into()),
            asset,
            "application/octet-stream",
            "attachment",
            119,
        )
        .unwrap();
    a.add_text("中文", "A");
    b.add_text("中文", "B");
    let tip = a.sync(&remote, None);
    let receipt = dir.join(format!(
        "test-receipt.{}.{}.pending",
        hash(b.cfg.key()),
        root.id()
    ));
    recovery::record(&b.store, &b.cfg, &b.digest(), &tip).unwrap();
    assert!(receipt.exists());
    fs::write(&receipt, b"bad receipt").unwrap();
    assert_eq!(b.review(&remote).merge.unwrap().conflicts.len(), 1);
    assert_eq!(b.body("中文"), "B中文");
    assert_eq!(fs::read(&precious).unwrap(), b"leave intact");
    assert_eq!(fs::read_dir(cache).unwrap().count(), 1);
    acknowledged(&b.store, &b.cfg);
    assert!(!receipt.exists());
}

#[test]
fn third_computer_can_reconcile_two_independent_publications_from_its_exact_base() {
    for conflict in [false, true] {
        let (remote, mut a, mut b, root) = pair();
        let mut c = Peer::new();
        c.sync(&remote, Some(Choice::Cloud(0)));
        let branch = Folder::new();
        branch.upload(&remote.path(&root.name), &root.name).unwrap();
        a.add_text("中文", "A");
        if conflict {
            b.add_text("中文", "B");
        } else {
            b.edit("second");
        }
        let left = a.sync(&remote, None);
        let right = b.sync(&branch, None);
        remote
            .upload(&branch.path(&right.name), &right.name)
            .unwrap();
        if conflict {
            let review = c.review(&remote);
            assert!(review.merge.is_none() && review.heads.len() == 2);
            assert_eq!(c.digest(), root.digest);
            assert_eq!(remote.list().unwrap().len(), 3);
        } else {
            let tip = c.sync(&remote, None);
            assert!(tip.parents.contains(&left.id()) && tip.parents.contains(&right.id()));
            assert_eq!(c.body("中文"), "A中文");
            assert_eq!(c.body("second"), "second");
            assert_eq!(a.sync(&remote, None), tip);
            assert_eq!(b.sync(&remote, None), tip);
        }
    }
}

#[test]
fn keep_both_matches_preview_with_two_or_three_pinned_notes() {
    use writer_store::library::LibraryRepository;
    for pins in [2, 3] {
        let (remote, mut a, mut b, _) = pair();
        a.edit("two");
        a.edit("three");
        let repo = LibraryRepository::new(a.store.db_path());
        for name in ["中文", "two", "three"].into_iter().take(pins) {
            repo.set_sheet_pinned(&GroupId("inbox".into()), &SheetId(name.into()), true)
                .unwrap();
        }
        a.sync(&remote, None);
        b.sync(&remote, None);
        a.add_text("中文", "A");
        b.add_text("中文", "B");
        a.sync(&remote, None);
        let review = b.review(&remote);
        let plan = review.merge.as_ref().unwrap();
        assert!(!plan.structural_conflict);
        assert_eq!(plan.conflicts.len(), 1);
        assert_eq!(plan.conflicts[0].sheet_id, "中文");
        let count = remote.list().unwrap().len();
        let tip = b.sync(&remote, Some(Choice::KeepBoth));
        assert_eq!(tip.sheets, 4);
        assert_eq!(a.sync(&remote, None), tip);
        assert_eq!(remote.list().unwrap().len(), count + 1);
        let notes = repo.list_all_sheet_summaries().unwrap();
        assert_eq!(notes.iter().filter(|s| s.pinned).count(), pins);
        assert!(
            notes
                .iter()
                .any(|s| s.id.0 == "中文" && s.title == "B中文" && s.pinned)
        );
        assert!(
            notes
                .iter()
                .any(|s| s.id.0 != "中文" && s.title == "A中文" && !s.pinned)
        );
    }
}

#[test]
fn joins_and_conflicts_are_protected_but_fast_forwards_rotate() {
    use writer_store::backup::BackupManager;
    let (remote, mut a, mut b, _) = pair();
    let backups = BackupManager::new(b.dir.path().join("vault/backups")).unwrap();
    let config = Settings::path(&b.dir.path().join("vault")).unwrap();
    let first = backups.list_backups().unwrap().pop().unwrap();
    assert_eq!(first.source, BackupSource::BeforeJoin);
    assert!(first.is_protected());
    a.add_text("中文", "a");
    a.sync(&remote, None);
    b.sync(&remote, None);
    a.add_text("中文", "a2");
    b.add_text("中文", "b2");
    a.sync(&remote, None);
    b.sync(&remote, Some(Choice::Cloud(0)));
    assert_eq!(config, Settings::path(&b.dir.path().join("vault")).unwrap());
    let entries = backups.list_backups().unwrap();
    assert!(
        entries
            .iter()
            .any(|m| m.source == BackupSource::Sync && !m.is_protected())
    );
    assert!(
        entries
            .iter()
            .any(|m| m.source == BackupSource::BeforeConflict && m.is_protected())
    );
}

#[test]
fn group_rename_and_concurrent_note_edit_publish_one_merged_snapshot() {
    use writer_store::library::LibraryRepository;
    let (remote, mut a, mut b, _) = pair();
    let repo = LibraryRepository::new(a.store.db_path());
    repo.rename_group(&GroupId("inbox".into()), "Reading")
        .unwrap();
    b.add_text("中文", "B");
    a.sync(&remote, None);
    let merged = b.sync(&remote, None);
    assert_eq!(a.sync(&remote, None), merged);
    assert_eq!(a.body("中文"), "B中文");
    assert!(
        repo.list_groups()
            .unwrap()
            .iter()
            .any(|g| g.id.0 == "inbox" && g.name == "Reading")
    );
    assert_eq!(remote.list().unwrap().len(), 3);
}

#[test]
fn development_does_not_inherit_credentials_or_background_permissions_for_the_same_vault() {
    use writer_store::{preferences::WriterPreferences, profile::Profile};
    if let Some(dir) = std::env::var_os("SANXIU_TEST_PROFILES") {
        let root = PathBuf::from(dir);
        let vault = root.join("vault");
        let profile = Profile::current();
        let settings = Settings::path(&vault).unwrap();
        let token = crate::drive::config_dir().unwrap().join("rclone.conf");
        let cache = vault.join(profile.cache_name());
        let prefs = WriterPreferences::file_path(&vault);
        if profile == Profile::Daily {
            let mut cfg = Settings::load(&settings).unwrap();
            let mut peer = Peer::new();
            peer.edit("fixture");
            let tip = peer.sync(&Folder::new(), Some(Choice::Local));
            cfg.record(&tip);
            cfg.save(&settings).unwrap();
            fs::create_dir_all(token.parent().unwrap()).unwrap();
            fs::write(&token, "[sanxiu]\ntype = drive\nscope = drive.file\ntoken = {\"refresh_token\":\"fake\"}\n").unwrap();
            fs::create_dir(&cache).unwrap();
            WriterPreferences::default().save_to_vault(&vault).unwrap();
            writer_store::preferences::save_active_vault_dir(&vault).unwrap();
        }
        let drive = Drive::new(Arc::new(AtomicBool::new(false))).unwrap();
        assert_eq!(drive.connected(), !profile.is_dev());
        assert_eq!(
            Settings::load(&settings).unwrap().background_allowed(true),
            !profile.is_dev()
        );
        for path in [settings, token, cache, prefs] {
            assert_eq!(path.exists(), !profile.is_dev());
        }
        assert_eq!(
            writer_store::preferences::resolve_active_vault_dir() == vault.canonicalize().unwrap(),
            !profile.is_dev()
        );
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    drop(WriterStore::open(root.join("vault")).unwrap());
    for profile in ["daily", "dev"] {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "sync::protocol::tests::development_does_not_inherit_credentials_or_background_permissions_for_the_same_vault"])
            .current_dir(root)
            .env_clear()
            .env("HOME", root)
            .env("SANXIU_TEST_PROFILES", root)
            .env("SANXIU_PROFILE", profile)
            .output()
            .unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{output:?}"
        );
    }
}

#[test]
fn same_revision_replacement_rejects_old_intents_even_after_a_reread() {
    use writer_core::{ByteOffset, CoreError, EditTransaction, Selection, TextEdit};
    use writer_store::schema::StoreError;
    let (remote, mut a, mut b, _) = pair();
    let id = SheetId("中文".into());
    a.add_text("中文", "ABCDE");
    b.add_text("中文", "VWXYZ");
    // Bypass the desktop launch guard and retain a stale handle intentionally.
    let second = WriterStore::open(b.store.db_path().parent().unwrap()).unwrap();
    let shown = second.load_sheet(&id).unwrap();
    let stale = EditTransaction::simple_text(
        &shown,
        TextEdit::replace(ByteOffset(1), ByteOffset(2), "0"),
        Selection::caret(ByteOffset(1)),
        Selection::caret(ByteOffset(2)),
        false,
        "replace",
    );
    a.sync(&remote, None);
    b.sync(&remote, Some(Choice::Cloud(0)));
    let count = remote.list().unwrap().len();
    let now = second.load_sheet(&id).unwrap();
    assert_eq!(shown.rev, now.rev);
    assert_eq!(now.text_string(), "ABCDE中文");
    for writer in [&second, &b.store] {
        let error = writer
            .commit_transaction(id.clone(), stale.clone(), 200)
            .unwrap_err();
        assert!(matches!(
            error,
            StoreError::Core(CoreError::ReplacedContent)
        ));
    }
    let unbound = serde_json::from_slice(&serde_json::to_vec(&stale).unwrap()).unwrap();
    assert!(second.commit_transaction(id.clone(), unbound, 201).is_err());
    let queued = second
        .commit_transaction_async(id.clone(), stale, 202)
        .unwrap();
    assert!(matches!(
        queued.wait(),
        Err(StoreError::Core(CoreError::ReplacedContent))
    ));
    assert!(second.flush().is_err());
    drop(second);
    assert_eq!(b.body("中文"), "ABCDE中文");
    for peer in [&a, &b] {
        assert!(matches!(peer.check(&remote, None), Ok(Outcome::Current(_))));
    }
    assert_eq!(remote.list().unwrap().len(), count);
    assert_eq!(a.body("中文"), "ABCDE中文");
    b.add_text("中文", "new ");
    assert_eq!(b.body("中文"), "new ABCDE中文");
}

#[test]
fn future_repository_cannot_look_empty_or_be_overwritten_even_with_an_old_approval() {
    let remote = Folder::new();
    let peer = Peer::new();
    peer.edit("unpublished");
    let original = peer.digest();
    let namespace = peer.cfg.namespace();
    fs::write(
        remote.path("99-123456789abcdeff-0.bundle"),
        b"another channel",
    )
    .unwrap();
    let approval = peer.review(&remote);
    assert!(approval.heads.is_empty());
    for name in [
        format!("03-{namespace}-0.bundle"),
        format!(
            "01-{namespace}-03-0-{}-{}-1-1.bundle",
            "0".repeat(64),
            "a".repeat(64)
        ),
    ] {
        let path = remote.path(&name);
        fs::write(&path, b"future version").unwrap();
        let files = remote.list().unwrap();
        assert_eq!(
            peer.check(&remote, None).err().as_deref(),
            Some(FUTURE_FORMAT)
        );
        assert_eq!(
            peer.check(&remote, Some(Decision(approval.clone(), Choice::Local)))
                .err()
                .as_deref(),
            Some(FUTURE_FORMAT)
        );
        let target = peer.dir.path().join("restored");
        assert_eq!(
            offline::restore(&path, &target).err().as_deref(),
            Some(FUTURE_FORMAT)
        );
        assert!(!target.exists());
        assert_eq!(peer.digest(), original);
        assert_eq!(remote.list().unwrap(), files);
        assert_eq!(fs::read(&path).unwrap(), b"future version");
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn mixed_decisions_are_scoped_to_exact_versions_and_preserve_independent_edits() {
    use writer_store::drive::NoteChoice;
    for stale in ["local", "remote", "neither"] {
        let (remote, mut a, mut b, _) = pair();
        a.edit("copy");
        a.edit("remote");
        a.sync(&remote, None);
        b.sync(&remote, None);
        for name in ["中文", "remote", "copy"] {
            a.add_text(name, "A ");
            b.add_text(name, "B ");
        }
        a.edit("a-only");
        b.edit("b-only");
        a.sync(&remote, None);
        let before = (b.digest(), remote.list().unwrap().len());
        let review = b.review(&remote);
        assert_eq!(review.merge.as_ref().unwrap().conflicts.len(), 3);
        let choice = Choice::ByNote(NoteChoices {
            default: NoteChoice::KeepBoth,
            overrides: [
                ("中文".into(), NoteChoice::Local),
                ("remote".into(), NoteChoice::Remote),
            ]
            .into(),
        });
        let decision = Decision(review, choice.clone());
        // Leaving the review and opening it again is read-only.
        assert_eq!(decision.0, b.review(&remote));
        assert_eq!(before, (b.digest(), remote.list().unwrap().len()));
        match stale {
            "local" => b.add_text("copy", "later "),
            "remote" => {
                a.add_text("copy", "later ");
                a.sync(&remote, None);
            }
            _ => {
                let tip = b.sync(&remote, Some(choice));
                assert_eq!(a.sync(&remote, None), tip);
                assert_eq!(a.body("中文"), "B 中文");
                assert_eq!(a.body("remote"), "A remote");
                assert_eq!(a.body("copy"), "B copy");
                assert_eq!(a.body("a-only"), "a-only");
                assert_eq!(a.body("b-only"), "b-only");
                let notes = writer_store::library::LibraryRepository::new(a.store.db_path())
                    .list_all_sheet_summaries()
                    .unwrap();
                assert_eq!(notes.len(), 6);
                assert_eq!(notes.iter().filter(|s| s.title == "A copy").count(), 1);
                continue;
            }
        }
        let before = (b.digest(), remote.list().unwrap().len());
        assert_eq!(
            b.check(&remote, Some(decision)).err().as_deref(),
            Some(CHANGED)
        );
        assert_eq!(before, (b.digest(), remote.list().unwrap().len()));
        assert_eq!(b.review(&remote).merge.unwrap().conflicts.len(), 3);
    }
}

mod branches;

mod encryption;
mod machines;
mod scale;

#[test]
fn enrollment_is_explicit_and_never_publishes_a_new_peers_notes() {
    use enroll::{Mode, inspect};
    let (remote, mut a, _, root) = pair();
    let mut b = Peer::new();
    b.edit("本机样稿");
    let draft = b.digest();
    let cancel = AtomicBool::new(false);
    let missing = Folder::new();
    let preview = |target: &Folder, mode| inspect(&b.store, &b.cfg, target, mode, &cancel);
    assert!(preview(&missing, Mode::Join).is_err());
    assert!(missing.list().unwrap().is_empty());
    let (create, details) = preview(&missing, Mode::Create).unwrap();
    assert!(details.remote.is_none());
    assert_eq!(details.local.titles, ["本机样稿"]);
    assert!(preview(&remote, Mode::Create).is_err());
    assert!(
        b.check(&remote, Some(Decision(create, Choice::Local)))
            .is_err()
    );
    let (r, details) = preview(&remote, Mode::Join).unwrap();
    assert_eq!(details.remote.unwrap().titles, ["中文"]);
    assert!(
        b.check(&remote, Some(Decision(r.clone(), Choice::Local)))
            .is_err()
    );
    assert_eq!(remote.list().unwrap(), [root.name]);
    assert!(b.cfg.base().is_none());
    assert_eq!(draft, b.digest());
    a.edit("new remote edit");
    a.sync(&remote, None);
    assert!(
        b.check(&remote, Some(Decision(r, Choice::Cloud(0))))
            .is_err()
    );
    let (r, _) = preview(&remote, Mode::Join).unwrap();
    cancel.store(true, Ordering::Release);
    assert!(preview(&remote, Mode::Join).is_err());
    assert_eq!(draft, b.digest());
    let Outcome::Incoming(i) = b
        .check(&remote, Some(Decision(r, Choice::Cloud(0))))
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(draft, b.digest());
    b.cfg.record(&i.apply(&b.store).unwrap());
    assert_eq!(a.digest(), b.digest());
    assert_eq!(remote.list().unwrap().len(), 2);
}

#[test]
fn switching_back_to_an_old_binding_requires_new_approval() {
    let (remote, a, _, _) = pair();
    let mut draft = a.cfg.clone();
    draft.automatic = true;
    draft.require_enrollment();
    assert!(!draft.background_allowed(true));
    assert!(draft.base().is_none() && a.cfg.base().is_some());
    let (r, _) = enroll::inspect(
        &a.store,
        &draft,
        &remote,
        enroll::Mode::Join,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(r.first);
    assert_eq!(r.heads[0].digest, r.local);
    assert_eq!(remote.list().unwrap().len(), 1);
}

#[test]
fn sealed_repository_preserves_all_channels_and_rejects_missing_leaves_and_bad_blocks() {
    use offline::archive::command;
    let (remote, mut a, mut b, root) = pair();
    a.edit("A");
    b.edit("B");
    let left = a.sync(&remote, None);
    let fork = Folder::new();
    fork.upload(&remote.path(&root.name), &root.name).unwrap();
    let right = b.sync(&fork, None);
    remote.upload(&fork.path(&right.name), &right.name).unwrap();
    let mut other = Peer::new();
    other.cfg.channel = "稿件二".into();
    other.edit("稿件");
    let source = other.dir.path().join("data");
    fs::write(&source, vec![42; 100_000]).unwrap();
    other
        .store
        .import_asset_for_sheet(
            &SheetId("稿件".into()),
            &source,
            "application/octet-stream",
            "attachment",
            999,
        )
        .unwrap();
    let with_image = other.sync(&remote, Some(Choice::Local));
    assert!(with_image.indexed);
    let repo = remote.0.path();
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("archive");
    let moved = temp.path().join("moved");
    let run = |op, args: &[&Path]| {
        command(
            op,
            &args
                .iter()
                .map(|arg| arg.as_os_str().to_owned())
                .collect::<Vec<_>>(),
        )
    };
    run("repository-usage", &[repo]).unwrap();
    assert!(run("archive-repository", &[repo, &repo.join("nested")]).is_err());
    assert!(
        run(
            "archive-repository",
            &[repo, &a.store.db_path().with_file_name("nested")]
        )
        .is_err()
    );
    run("archive-repository", &[repo, &archive]).unwrap();
    assert!(run("archive-repository", &[repo, &archive]).is_err());
    run("verify-archive", &[&archive]).unwrap();
    run("migrate-repository", &[&archive, &moved]).unwrap();
    assert!(run("migrate-repository", &[&archive, &moved]).is_err());
    run("compare-repository", &[&archive, &moved]).unwrap();
    assert_eq!(offline::inspect(&moved, "稿件二", true).unwrap().len(), 1);
    assert_eq!(offline::inspect(&moved, "main", true).unwrap().len(), 3);
    assert!(moved.join(&left.name).is_file());
    fs::remove_file(moved.join(&right.name)).unwrap();
    // The remaining graph is valid and looks like a straight line!
    assert_eq!(offline::inspect(&moved, "main", true).unwrap().len(), 2);
    assert!(run("compare-repository", &[&archive, &moved]).is_err());
    let object = remote
        .list()
        .unwrap()
        .into_iter()
        .find(|n| n.ends_with(".object"))
        .unwrap();
    let block = archive.join(&object);
    let mut bytes = fs::read(&block).unwrap();
    bytes[0] ^= 1;
    fs::write(&block, bytes).unwrap();
    assert!(run("verify-archive", &[&archive]).is_err());
    let failed = temp.path().join("failed");
    assert!(run("migrate-repository", &[&archive, &failed]).is_err());
    assert!(!failed.exists());
    fs::remove_file(&block).unwrap();
    std::os::unix::fs::symlink(remote.path(&object), &block).unwrap();
    assert!(run("verify-archive", &[&archive]).is_err());
    fs::remove_file(&block).unwrap();
    fs::copy(remote.path(&object), &block).unwrap();
    fs::remove_file(archive.join(&right.name)).unwrap();
    assert!(run("verify-archive", &[&archive]).is_err());
    assert!(run("migrate-repository", &[&archive, &failed]).is_err());
    assert!(!failed.exists());
    assert_eq!(offline::inspect(repo, "main", true).unwrap().len(), 3);
}

#[test]
fn optional_device_labels_survive_archiving_but_cannot_change_a_review() {
    let (remote, a, b, root) = pair();
    let space = a.cfg.namespace();
    let label = a
        .cfg
        .device_label(a.dir.path().join("vault").as_path())
        .unwrap();
    assert_ne!(
        Some(&label),
        b.cfg.device_label(&b.dir.path().join("vault")).as_ref()
    );
    let marker = format!("03-{space}-{}-{label}.origin", root.id());
    fs::write(remote.path(&marker), &marker).unwrap();
    let read = || History::read(&remote, &space).unwrap().heads.remove(0);
    let tip = read();
    assert_eq!(tip, root);
    assert_eq!(tip.source, Some(label));
    assert!(root.source.is_none());
    let archive = a.dir.path().join("archive");
    offline::archive::command(
        "archive-repository",
        &[remote.0.path().into(), archive.clone().into()],
    )
    .unwrap();
    assert_eq!(fs::read_to_string(archive.join(&marker)).unwrap(), marker);
    let catalog = offline::browser::Catalog::open(&archive).unwrap();
    assert_eq!(catalog.versions.len(), 1);
    assert_eq!(catalog.versions[0].device, tip.source);
    fs::write(archive.join(&marker), "x".repeat(marker.len())).unwrap();
    assert!(offline::archive::command("verify-archive", &[archive.into()]).is_err());
    let duplicate = format!("03-{space}-{}-0123456789ab.origin", root.id());
    fs::write(remote.path(&duplicate), &duplicate).unwrap();
    let ambiguous = offline::browser::Catalog::open(remote.0.path()).unwrap();
    assert_eq!(ambiguous.versions.len(), 1);
    assert!(ambiguous.versions[0].device.is_none());
    assert_eq!(read().source, None);
    assert_eq!(read(), root);
    assert!(origin::parse("03-a-aaaa-bbbb.origin").is_none());
}
mod contract;

mod appearance;
