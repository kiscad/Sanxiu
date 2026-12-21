//! Single-host rehearsal. All vaults, configs, repositories and archives live
//! in separate temporary directories. No SSH credentials or network required.
use super::*;
use writer_store::{
    library::{LibraryRepository, WorkspaceExtras, WorkspaceState},
    preferences::WriterPreferences,
};

const RECORD: &str = "SANXIU-TRIAL-FIXTURE";
const PAYLOAD: &[u8] = b"Sanxiu trial attachment v1\n";

struct Fixture {
    version: String,
    sha: String,
}

impl Fixture {
    fn seed(a: &Peer) -> Self {
        for name in [RECORD, "接力", "双改", "删改", "废纸篓", "三头"] {
            a.edit(name);
        }
        let id = SheetId(RECORD.into());
        let repo = LibraryRepository::new(a.store.db_path());
        repo.set_sheet_flags(&id, Some(true), None).unwrap();
        repo.add_keyword_to_sheet("notes", &id, "试用", "red")
            .unwrap();
        repo.trash_sheet(&SheetId("废纸篓".into()), now_secs())
            .unwrap();
        let version = a.store.create_version(&id, "初稿", now_secs()).unwrap();
        let file = a.dir.path().join("payload.txt");
        fs::write(&file, PAYLOAD).unwrap();
        let sha = a
            .store
            .import_asset_for_sheet(&id, &file, "text/plain", "attachment", now_secs())
            .unwrap();
        Self {
            version,
            sha: sha.0,
        }
    }

    fn verify(&self, store: &WriterStore, after_delete: bool) {
        let id = SheetId(RECORD.into());
        let repo = LibraryRepository::new(store.db_path());
        assert!(repo.sheet_summary(&id).unwrap().favorite);
        assert_eq!(repo.keywords_for_sheet(&id).unwrap(), ["试用"]);
        assert_eq!(repo.version_source(&id, &self.version).unwrap(), RECORD);
        assert_eq!(store.verify_integrity().unwrap(), 1);
        assert_eq!(
            fs::read(store.assets().path_for(&self.sha)).unwrap(),
            PAYLOAD
        );
        let trash = repo.list_trashed_sheets().unwrap();
        assert_eq!(trash.len(), if after_delete { 2 } else { 1 });
        assert!(trash.iter().any(|s| s.id.0 == "废纸篓"));
        let live = repo.list_all_sheet_summaries().unwrap();
        for text in ["DUAL-A 双改", "DUAL-B 双改"] {
            assert_eq!(live.iter().filter(|s| s.title == text).count(), 1);
        }
        if after_delete {
            assert!(trash.iter().any(|s| s.id.0 == "删改"));
            let copy = live.iter().find(|s| s.title == "EDIT-C 删改").unwrap();
            assert_ne!(copy.id.0, "删改");
        }
    }
}

fn local(peer: &Peer, i: usize, initialize: bool) {
    let repo = LibraryRepository::new(peer.store.db_path());
    let state = WorkspaceState {
        active_sheet_id: Some(SheetId(RECORD.into())),
        caret_byte: i,
        ..Default::default()
    };
    let extras = WorkspaceExtras {
        library_width: 220. + i as f32,
        recent: vec![SheetId(RECORD.into())],
        ..Default::default()
    };
    let vault = peer.dir.path().join("vault");
    let prefs = WriterPreferences {
        daily_word_goal: 500 + i as u32,
        ..Default::default()
    };
    if initialize {
        repo.save_workspace_with_extras(&state, &extras).unwrap();
        prefs.save_to_vault(&vault).unwrap();
    }
    assert_eq!(
        repo.load_workspace_with_extras().unwrap(),
        (state, Some(extras))
    );
    assert_eq!(
        WriterPreferences::try_load_from_vault(&vault).unwrap(),
        prefs
    );
}

fn enroll_peer(peer: &mut Peer, remote: &Folder, role: usize) {
    peer.cfg.channel = "0123456789abcdef".into();
    let (mode, choice) = if role == 1 {
        (enroll::Mode::Create, Choice::Local)
    } else {
        (enroll::Mode::Join, Choice::Cloud(0))
    };
    let before = (peer.digest(), remote.list().unwrap().len());
    let (review, details) = enroll::inspect(
        &peer.store,
        &peer.cfg,
        remote,
        mode,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(before, (peer.digest(), remote.list().unwrap().len()));
    assert_eq!(details.remote.is_some(), role != 1);
    assert!(review.first);
    let tip = peer.sync(remote, Some(choice));
    assert!(tip.indexed);
    local(peer, role, true);
    assert_eq!(peer.digest(), tip.digest);
}

fn two_computers() -> (Fixture, Folder, Peer, Peer) {
    let remote = Folder::new();
    let (mut a, mut b) = (Peer::new(), Peer::new());
    let fixture = Fixture::seed(&a);
    a.edit("SANXIU-RUN-0123456789abcdef");
    enroll_peer(&mut a, &remote, 1);
    enroll_peer(&mut b, &remote, 2);
    b.add_text("接力", "B0 ");
    let handoff = b.sync(&remote, None);
    assert_eq!(a.sync(&remote, None), handoff);
    assert_eq!(a.body("接力"), "B0 接力");
    a.add_text("双改", "DUAL-A ");
    b.add_text("双改", "DUAL-B ");
    a.sync(&remote, None);
    let review = b.review(&remote);
    assert_eq!(review.merge.unwrap().conflicts[0].sheet_id, "双改");
    let head = b.sync(&remote, Some(Choice::KeepBoth));
    assert_eq!(a.sync(&remote, None), head);
    for (i, peer) in [&a, &b].into_iter().enumerate() {
        local(peer, i + 1, false);
        fixture.verify(&peer.store, false);
        assert_eq!(peer.digest(), head.digest);
    }
    (fixture, remote, a, b)
}

#[test]
fn dual_handoff_conflict_and_restart() {
    let (fixture, remote, a, b) = two_computers();
    for (i, peer) in [a, b].into_iter().enumerate() {
        let expected = peer.digest();
        let dir = peer.dir;
        drop(peer.store);
        let reopened = Peer {
            store: WriterStore::open(dir.path().join("vault")).unwrap(),
            cfg: Settings::load(&dir.path().join("config/sync.json")).unwrap(),
            dir,
        };
        local(&reopened, i + 1, false);
        fixture.verify(&reopened.store, false);
        assert_eq!(reopened.digest(), expected);
        assert!(
            matches!(reopened.check(&remote, None), Ok(Outcome::Current(t)) if t.digest == expected)
        );
    }
}

// All publishers see exactly the same parent until all three immutable
// uploads finish. Copy the objects as well as the commits into the union.
fn race(remote: &Folder, peers: [&mut Peer; 3]) -> Vec<Tip> {
    let names = remote.list().unwrap();
    let mut tips = Vec::new();
    for (peer, label) in peers.into_iter().zip(["HEAD-A ", "HEAD-B ", "HEAD-C "]) {
        let branch = Folder::new();
        for name in &names {
            branch.upload(&remote.path(name), name).unwrap();
        }
        peer.add_text("三头", label);
        tips.push(peer.sync(&branch, None));
        for name in branch.list().unwrap() {
            if !remote.path(&name).exists() {
                remote.upload(&branch.path(&name), &name).unwrap();
            }
        }
    }
    tips
}

#[test]
fn three_writers_recover_an_archived_branch_and_keep_writing_without_either_host() {
    let (fixture, remote, mut a, mut b) = two_computers();
    let mut c = Peer::new();
    enroll_peer(&mut c, &remote, 3);
    for (i, label) in ["A1 ", "B1 ", "C1 "].into_iter().enumerate() {
        let mut peers = [&mut a, &mut b, &mut c];
        peers[i].add_text("接力", label);
        let tip = peers[i].sync(&remote, None);
        for (j, peer) in peers.iter_mut().enumerate() {
            if i != j {
                assert_eq!(peer.sync(&remote, None), tip);
            }
        }
    }
    assert_eq!(a.body("接力"), "C1 B1 A1 B0 接力");
    LibraryRepository::new(a.store.db_path())
        .trash_sheet(&SheetId("删改".into()), now_secs())
        .unwrap();
    c.add_text("删改", "EDIT-C ");
    a.sync(&remote, None);
    let review = c.review(&remote);
    assert_eq!(review.merge.unwrap().conflicts[0].sheet_id, "删改");
    let both = c.sync(&remote, Some(Choice::KeepBoth));
    assert_eq!(a.sync(&remote, None), both);
    assert_eq!(b.sync(&remote, None), both);

    let tips = race(&remote, [&mut a, &mut b, &mut c]);
    let review = a.review(&remote);
    assert_eq!(review.heads.len(), 3);
    let index = review.heads.iter().position(|t| *t == tips[1]).unwrap();
    let converged = a.sync(&remote, Some(Choice::Cloud(index)));
    assert_eq!(converged.digest, tips[1].digest);
    let history = History::read(&remote, &a.cfg.namespace()).unwrap();
    assert_eq!(history.heads.as_slice(), std::slice::from_ref(&converged));
    assert!(tips.iter().all(|tip| history.descends_from(&tip.id())));
    let Outcome::Current(same) = b.check(&remote, None).unwrap() else {
        panic!()
    };
    assert_eq!(same, converged);
    b.cfg.record(&same);
    assert_eq!(c.sync(&remote, None), converged);
    for (i, peer) in [&a, &b, &c].into_iter().enumerate() {
        assert_eq!(peer.body("三头"), "HEAD-B 三头");
        fixture.verify(&peer.store, true);
        local(peer, i + 1, false);
    }

    let other = tempfile::tempdir().unwrap();
    let archive = other.path().join("archive");
    let moved = Folder::new();
    fs::remove_dir(moved.0.path()).unwrap();
    let command = offline::archive::command;
    command(
        "archive-repository",
        &[remote.0.path().into(), archive.clone().into()],
    )
    .unwrap();
    command("verify-archive", &[archive.clone().into()]).unwrap();
    command(
        "migrate-repository",
        &[archive.clone().into(), moved.0.path().into()],
    )
    .unwrap();
    command(
        "compare-repository",
        &[archive.clone().into(), moved.0.path().into()],
    )
    .unwrap();
    let old_path = remote.0.path().to_owned();
    drop(remote);
    assert!(!old_path.exists());

    for peer in [&mut a, &mut b, &mut c] {
        peer.cfg.ssh = true;
        peer.cfg.endpoint = "replacement:/new".into();
        assert!(peer.cfg.base().is_none());
        let Outcome::Current(t) = peer.check(&moved, None).unwrap() else {
            panic!()
        };
        assert_eq!(t, converged);
        peer.cfg.record(&t);
    }
    c.add_text("接力", "MOVE-C ");
    let next = c.sync(&moved, None);
    assert_eq!(next.parents, [converged.id()]);
    assert_eq!(a.sync(&moved, None), next);
    assert_eq!(b.sync(&moved, None), next);
    for (i, peer) in [&a, &b, &c].into_iter().enumerate() {
        assert_eq!(peer.body("接力"), "MOVE-C C1 B1 A1 B0 接力");
        local(peer, i + 1, false);
        fixture.verify(&peer.store, true);
    }

    // The last archived tip predates the replacement host's new edits.
    // A disconnected writer keeps its draft without silently advancing its base.
    let new_path = moved.0.path().to_owned();
    let offline_target = moved;
    fs::rename(&new_path, other.path().join("detached")).unwrap();
    assert!(!new_path.exists());
    c.add_text("接力", "离线 ");
    let draft = c.digest();
    assert!(c.check(&offline_target, None).is_err());
    assert_eq!(c.digest(), draft);
    assert_eq!(c.cfg.base().unwrap().revision, next.id());

    verify_field_tool(&archive, &converged);

    for (name, tip, body) in [
        ("chosen", &converged, "HEAD-B 三头"),
        ("other", &tips[2], "HEAD-C 三头"),
    ] {
        let dest = other.path().join(name);
        offline::restore(&archive.join(&tip.name), &dest).unwrap();
        let store = WriterStore::open(&dest).unwrap();
        assert_eq!(VaultBundle::logical_digest(&store).unwrap(), tip.digest);
        fixture.verify(&store, true);
        let repo = LibraryRepository::new(store.db_path());
        assert_eq!(
            repo.load_workspace_with_extras().unwrap(),
            Default::default()
        );
        assert!(!WriterPreferences::file_path(&dest).exists());
        assert_eq!(
            store
                .load_sheet(&SheetId("三头".into()))
                .unwrap()
                .text_string(),
            body
        );
        assert_eq!(
            store
                .load_sheet(&SheetId("接力".into()))
                .unwrap()
                .text_string(),
            "C1 B1 A1 B0 接力"
        );
        store
            .create_sheet(
                SheetSnapshot::new(
                    SheetId("after".into()),
                    GroupId("inbox".into()),
                    "恢复后离线写作",
                ),
                now_secs(),
            )
            .unwrap();
        drop(store);
        let reopened = WriterStore::open(&dest).unwrap();
        assert_eq!(
            reopened
                .load_sheet(&SheetId("after".into()))
                .unwrap()
                .text_string(),
            "恢复后离线写作"
        );
        fixture.verify(&reopened, true);
    }
}

/// Generate a synthetic v1 fixture with real store methods for portable trials.
/// Publish no local IDs, sync destinations, private preferences or credentials.
#[test]
#[ignore = "set SANXIU_TRIAL_OUTPUT to a new file, then update the fixture digest"]
fn export_machine_trial_fixture() {
    let a = Peer::new();
    Fixture::seed(&a);
    // The field operator moves this note to Trash at the start of the trial.
    // Shipping a timestamped trash entry would age it out on future runs.
    LibraryRepository::new(a.store.db_path())
        .restore_trashed_sheet(&SheetId("废纸篓".into()), now_secs())
        .unwrap();
    let path = PathBuf::from(std::env::var_os("SANXIU_TRIAL_OUTPUT").unwrap());
    assert!(path.is_absolute() && !path.exists());
    let meta = VaultBundle::create(&a.store, &path, now_secs()).unwrap();
    assert_eq!(VaultBundle::verify(&path, MAX_BUNDLE_BYTES).unwrap(), meta);
    println!("{}", serde_json::to_string(&meta).unwrap());
}

// Optional cross-check with the CLI, without a Python dependency in cargo test.
fn verify_field_tool(archive: &Path, tip: &Tip) {
    let Some(writer) = std::env::var_os("SANXIU_TRIAL_WRITER") else {
        return;
    };
    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path().join("D");
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/sync/machine_trial.py");
    let call = |action: &str, args: &[&std::ffi::OsStr]| {
        let out = std::process::Command::new("python3")
            .arg("-B")
            .arg(&script)
            .arg(action)
            .arg(&root)
            .args(args)
            .arg("--writer")
            .arg(&writer)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    call("init", &["D".as_ref(), "0123456789abcdef".as_ref()]);
    let report = call("restore", &[archive.as_os_str()]);
    assert_eq!(report["verified_forks"], 3);
    assert_eq!(report["digest"], tip.digest);
    let vault = root.join("vault");
    let peer = Peer {
        store: WriterStore::open(&vault).unwrap(),
        cfg: Settings::default(),
        dir: sandbox,
    };
    peer.add_text("接力", "OFFLINE-D ");
    let saved = peer.digest();
    drop(peer.store);
    let edited = call("capture", &["continued".as_ref()]);
    assert_eq!(edited["digest"], saved);
    assert_ne!(saved, tip.digest);
}
