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
    fn digest(&self) -> String {
        VaultBundle::logical_digest(&self.store).unwrap()
    }
    fn check(&self, remote: &Folder, decision: Option<Decision>) -> Result<Outcome> {
        exchange(
            &self.store,
            &self.cfg,
            remote,
            decision,
            &AtomicBool::new(false),
        )
    }
    fn review(&self, remote: &Folder) -> Review {
        let Outcome::Review(r) = self.check(remote, None).unwrap() else {
            panic!("expected review")
        };
        r
    }
    fn sync(&mut self, remote: &Folder, choice: Option<Choice>) -> Tip {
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
    a.edit("a");
    a.sync(&remote, None);
    let Ok(Outcome::Incoming(pending)) = b.check(&remote, None) else {
        panic!("expected pull")
    };
    b.edit("b");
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
fn concurrent_publications_require_an_explicit_choice_and_preserve_both_files() {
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
    let review = a.review(&remote);
    assert_eq!(review.heads.len(), 2);
    let selected = review.heads.iter().position(|t| t == &right).unwrap();
    let merge = a.sync(&remote, Some(Choice::Cloud(selected)));
    assert_eq!(merge.digest, right.digest);
    assert!(merge.parents.contains(&left.id()) && merge.parents.contains(&right.id()));
    assert!(matches!(b.check(&remote, None), Ok(Outcome::Current(t)) if t == merge));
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
