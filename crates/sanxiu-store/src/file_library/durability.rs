//! Run every injected crash in its own process, with disposable fixtures.
//! No environment switches exist in a production build.
use super::{operations::Operation::*, *};
use crate::writer_queue::WriterStore;
use serde_json::{Value, json};
use std::{
    env, io,
    os::unix::fs::symlink,
    path::PathBuf,
    process::{Command, Stdio},
};
use sanxiu_core::{ByteOffset, EditTransaction, Selection, TextEdit};

fn create(id: &str) -> operations::Operation {
    Create {
        id: id.into(),
        group: "inbox".into(),
        source: format!("正文{id}"),
        objects: vec![],
    }
}
fn request(w: &Writer, session: u64, op: operations::Operation) -> Request {
    Request {
        key: w.next(session, None).unwrap(),
        action: Action::Structure {
            base: w.snapshot().unwrap().seq(),
            op,
        },
        assets: vec![],
        now: 11,
    }
}
fn apply(w: &Writer, s: u64, op: operations::Operation) {
    let r = request(w, s, op);
    w.commit(std::slice::from_ref(&r)).unwrap();
    w.ack(&r.key).unwrap();
}
fn fixture(path: &Path) -> (Writer, u64) {
    let w = Writer::create(path).unwrap();
    let s = w.begin().unwrap();
    apply(&w, s, create("a"));
    apply(&w, s, create("b"));
    (w, s)
}
fn asset() -> Attachment {
    Attachment {
        name: "示例.txt".into(),
        mime: "text/plain".into(),
        attached: true,
        bytes: b"safe".to_vec(),
    }
}
fn child(root: &Path, kind: &str) -> Command {
    let mut child = Command::new(env::current_exe().unwrap());
    child
        .args([
            "--exact",
            "file_library::durability::isolated_child",
            "--nocapture",
        ])
        .env("B03_FIXTURE", root)
        .env("B03_ACTION", kind)
        .env_remove("SANXIU_UNIT_TEST_CRASH")
        .env_remove("SANXIU_UNIT_TEST_WRITE_FAILURE")
        .env_remove("B03_TEST_IO");
    child
}
fn checked(child: &mut Command, code: i32) {
    let output = child.output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(code),
        "{} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
#[test]
fn isolated_child() {
    let Some(root) = env::var_os("B03_FIXTURE") else {
        return;
    };
    let root = PathBuf::from(root);
    let path = root.join("library");
    let kind = env::var("B03_ACTION").unwrap();
    if kind == "reader" {
        assert!(matches!(Writer::open(&path), Err(StoreError::VaultBusy)));
        let snap = Snapshot::open(&path).unwrap();
        println!("PINNED");
        let mut line = String::new();
        io::stdin().read_line(&mut line).unwrap();
        assert_eq!(snap.seq(), 4);
        assert_eq!(snap.load("a").unwrap().text_string(), "正文a");
        assert_eq!(
            snap.attachment("a", &asset().hash()).unwrap().bytes,
            b"safe"
        );
        assert!(
            snap.state().relations["keywords"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert_eq!(Snapshot::open(&path).unwrap().seq(), 7);
        return;
    }
    let w = Writer::open(&path).unwrap();
    if kind == "retire" {
        w.collect(&w.preview().unwrap(), false).unwrap();
        panic!("expected termination")
    }
    let s = w.begin().unwrap();
    let mut req = match kind.as_str() {
        "merge" => request(
            &w,
            s,
            Merge {
                ids: vec!["a".into(), "b".into()],
                separator: "/".into(),
            },
        ),
        "create" => request(&w, s, create("c")),
        _ => panic!("unknown scenario"),
    };
    if kind == "create" {
        req.assets.push(asset());
    }
    fs::write(root.join("request.json"), serde_json::to_vec(&req).unwrap()).unwrap();
    let phase = env::var("B03_PHASE").unwrap();
    // Arm only after the new session's maintenance commit is durable.
    disk::arm_test_fault(&phase);
    let result = w.commit(std::slice::from_ref(&req));
    if phase == "after-notify" {
        let receipt = result.unwrap().remove(0);
        fs::write(root.join("notified"), serde_json::to_vec(&receipt).unwrap()).unwrap();
        disk::fault("after-notify").unwrap();
        panic!("expected termination")
    }
    let err = result.unwrap_err();
    assert!(matches!(err, StoreError::Io(_)), "{err}");
    assert!(w.frozen() && w.begin().is_err() && w.preview().is_err() && w.commit(&[req]).is_err());
    assert_eq!(w.snapshot().unwrap().seq(), 3);
}

#[test]
fn boundaries_reopen_whole_and_retries_do_not_reapply() {
    let phases = [
        "resources",
        "originals",
        "parts",
        "receipts",
        "root",
        "previous",
        "current-ready",
        "current-rename",
        "directory-sync",
        "before-notify",
        "after-notify",
    ];
    for op in ["create", "merge"] {
        for phase in phases {
            for mode in ["crash", "full", "io"] {
                if phase == "after-notify" && mode != "crash" {
                    continue;
                }
                let tmp = tempfile::tempdir().unwrap();
                let root = tmp.path();
                let path = root.join("library");
                let (w, s) = fixture(&path);
                w.close(s).unwrap();
                drop(w);
                let mut c = child(root, op);
                c.env("B03_PHASE", phase).env("B03_MODE", mode);
                checked(&mut c, if mode == "crash" { 87 } else { 0 });
                let new = matches!(
                    phase,
                    "current-rename" | "directory-sync" | "before-notify" | "after-notify"
                );
                let current = Snapshot::open(&path).unwrap();
                assert_eq!(
                    current.seq(),
                    if new { 4 } else { 3 },
                    "{op}-{phase}-{mode}"
                );
                let prev = Snapshot::previous(&path).unwrap();
                assert_eq!(prev.seq(), current.seq() - 1);
                assert_eq!(
                    current.load("a").unwrap().text_string(),
                    if new && op == "merge" {
                        "正文a/正文b"
                    } else {
                        "正文a"
                    }
                );
                assert_eq!(current.load("b").is_ok(), !(new && op == "merge"));
                assert_eq!(current.load("c").is_ok(), new && op == "create");
                if new && op == "create" {
                    assert_eq!(
                        current.attachment("c", &asset().hash()).unwrap().bytes,
                        b"safe"
                    );
                }
                assert_eq!(current.pending().len(), usize::from(new));
                let req: Request =
                    serde_json::from_slice(&fs::read(root.join("request.json")).unwrap()).unwrap();
                if mode == "io" {
                    assert!(Writer::open(&path).is_err());
                    let dest = root.join("recovered");
                    current.fork(&dest).unwrap();
                    let fork = Writer::open(&dest).unwrap();
                    assert_eq!(fork.snapshot().unwrap().logical(), current.logical());
                    assert_ne!(fork.snapshot().unwrap().instance(), current.instance());
                    assert!(fork.commit(&[req]).is_err());
                } else {
                    let w = Writer::open(&path).unwrap();
                    let replay = w.commit(std::slice::from_ref(&req));
                    if new {
                        let receipts = replay.unwrap();
                        assert_eq!(receipts, current.pending());
                        if phase == "after-notify" {
                            assert_eq!(
                                serde_json::to_value(&receipts[0]).unwrap(),
                                serde_json::from_slice::<Value>(
                                    &fs::read(root.join("notified")).unwrap()
                                )
                                .unwrap()
                            );
                        }
                        w.ack(&req.key).unwrap();
                        w.close(req.key.session).unwrap();
                        assert_eq!(Snapshot::previous(&path).unwrap().logical(), prev.logical());
                    } else {
                        assert!(replay.is_err());
                    }
                    assert_eq!(w.snapshot().unwrap().logical(), current.logical());
                }
                eprintln!(
                    "B03 {op} {phase} {mode} current={} previous={} pending={}",
                    current.seq(),
                    prev.seq(),
                    current.pending().len()
                );
            }
        }
    }
}

#[test]
fn aliases_pins_maintenance_and_retake() {
    use std::io::{BufRead, BufReader, Write};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let path = root.join("library");
    let (w, s) = fixture(&path);
    let mut attach = request(&w, s, Attach { id: "a".into() });
    attach.assets.push(asset());
    w.commit(&[attach]).unwrap();
    let alias = root.join("alias");
    symlink(&path, &alias).unwrap();
    assert!(matches!(Writer::open(&alias), Err(StoreError::VaultBusy)));
    let other = Writer::create(&root.join("other")).unwrap();
    assert!(other.commit(&[request(&w, s, create("c"))]).is_err());
    let mut reader = child(root, "reader")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut out = BufReader::new(reader.stdout.take().unwrap());
    let mut line = String::new();
    loop {
        line.clear();
        assert!(out.read_line(&mut line).unwrap() > 0);
        if line.trim() == "PINNED" {
            break;
        }
    }
    apply(
        &w,
        s,
        Tag {
            id: "a".into(),
            scope: "notes".into(),
            name: "tag".into(),
            color: "#123456".into(),
        },
    );
    apply(
        &w,
        s,
        Detach {
            id: "a".into(),
            hash: asset().hash(),
        },
    );
    apply(
        &w,
        s,
        Merge {
            ids: vec!["a".into(), "b".into()],
            separator: "/".into(),
        },
    );
    let plan = w.preview().unwrap();
    assert!(matches!(
        w.collect(&plan, false),
        Err(StoreError::VaultBusy)
    ));
    reader
        .stdin
        .take()
        .unwrap()
        .write_all(b"release\n")
        .unwrap();
    assert!(reader.wait().unwrap().success());
    w.collect(&plan, false).unwrap();
    let p = w.preview().unwrap();
    assert!(p.candidates.is_empty());
    drop(w);
    let takeover = Writer::open(&alias).unwrap();
    assert!(takeover.next(s, None).is_err());
    assert_eq!(takeover.snapshot().unwrap().seq(), 7);
    let check = Command::new("python3")
        .args([
            "-I",
            "-S",
            "-c",
            include_str!("../../../../tools/read_file_library.py"),
            "verify",
        ])
        .arg(&path)
        .output()
        .unwrap();
    assert!(
        check.status.success(),
        "{}",
        String::from_utf8_lossy(&check.stderr)
    );
}

#[test]
fn failed_current_is_previewed_and_recovered_elsewhere() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("library");
    let (w, s) = fixture(&path);
    let mut req = request(&w, s, Attach { id: "a".into() });
    req.assets.push(asset());
    w.commit(&[req]).unwrap();
    apply(&w, s, create("c"));
    drop(w);
    let old = Snapshot::previous(&path).unwrap();
    let pointer = fs::read(path.join("CURRENT")).unwrap();
    let current: Value = serde_json::from_slice(&pointer).unwrap();
    fs::write(
        path.join(current["root"]["path"].as_str().unwrap()),
        b"corrupt",
    )
    .unwrap();
    assert!(Writer::open(&path).is_err() && Snapshot::open(&path).is_err());
    let preview = Snapshot::previous(&path).unwrap();
    assert_eq!(preview.logical(), old.logical());
    let target = tmp.path().join("recovered");
    assert!(preview.fork(&path).is_err() && preview.fork(&path.join("nested")).is_err());
    preview.fork(&target).unwrap();
    assert!(preview.fork(&target).is_err());
    let w = Writer::open(&target).unwrap();
    assert_eq!(
        w.snapshot().unwrap().asset(&asset().hash()).unwrap(),
        b"safe"
    );
    apply(&w, w.begin().unwrap(), create("continued"));
    assert_eq!(pointer, fs::read(path.join("CURRENT")).unwrap());
}

#[test]
fn collection_stops_on_unknowns_and_restores_interrupted_move() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("library");
    let (w, s) = fixture(&path);
    let first = w.preview().unwrap();
    apply(&w, s, create("c"));
    assert!(w.collect(&first, false).is_err());
    let extra = path.join("manifests/surprise");
    fs::write(&extra, b"preserve").unwrap();
    assert!(w.preview().is_err());
    fs::remove_file(&extra).unwrap();
    symlink(path.join("FORMAT"), &extra).unwrap();
    assert!(w.preview().is_err());
    fs::remove_file(&extra).unwrap();
    let plan = w.preview().unwrap();
    assert!(!plan.candidates.is_empty());
    drop(w);
    checked(
        child(tmp.path(), "retire")
            .env("SANXIU_UNIT_TEST_WRITE_FAILURE", "retired")
            .env("SANXIU_UNIT_TEST_CRASH", "1"),
        87,
    );
    assert!(path.join(".retired").is_dir());
    let w = Writer::open(&path).unwrap();
    assert!(!path.join(".retired").exists());
    assert_eq!(plan, w.preview().unwrap());
    w.collect(&plan, false).unwrap();
    assert!(w.preview().unwrap().candidates.is_empty());
}

#[test]
fn automatic_collection_preserves_the_previous_notes_and_resources() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("library");
    let w = Writer::create(&path).unwrap();
    let session = w.begin().unwrap();

    // Avoid acknowledgements here: an ordinary edit may collect at publish 64,
    // while a maintenance publish is allowed to collect as early as publish 32.
    for op in [create("a"), create("b"), Attach { id: "b".into() }] {
        let mut req = request(&w, session, op);
        if matches!(
            req.action,
            Action::Structure {
                op: Attach { .. },
                ..
            }
        ) {
            req.assets.push(asset());
        }
        w.commit(&[req]).unwrap();
    }
    w.commit(&[request(
        &w,
        session,
        Trash {
            ids: vec!["b".into()],
        },
    )])
    .unwrap();
    for index in 0..58 {
        w.commit(&[request(&w, session, create(&format!("filler-{index}")))])
            .unwrap();
    }

    let previous_seq = w.snapshot().unwrap().seq();
    let previous_logical = w.snapshot().unwrap().logical().to_owned();
    let reclaimed = w.preview().unwrap().candidates.into_keys().next().unwrap();
    assert_eq!(w.purge_trashed(&["b".into()]).unwrap(), 1);
    assert!(!path.join(&reclaimed).exists(), "automatic GC did not run");

    let previous = Snapshot::previous(&path).unwrap();
    assert_eq!(previous.seq(), previous_seq);
    assert_eq!(previous.logical(), previous_logical);
    assert_ne!(previous.state().notes["b"]["deleted"], 0);
    assert_eq!(load(previous.state(), "b").unwrap().text_string(), "正文b");
    assert!(model::own(previous.state(), "b").any(|r| r["sha256"] == asset().hash()));
    assert_eq!(previous.asset(&asset().hash()).unwrap(), b"safe");
    assert!(w.snapshot().unwrap().load("b").is_err());
}

#[test]
fn edit_preimages_batches_and_delivery_are_independent() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("library");
    let (w, s) = fixture(&path);
    let old = w.snapshot().unwrap();
    let mut sheet = old.load("a").unwrap();
    let mut key = w.next(s, Some("a")).unwrap();
    let mut batch = Vec::new();
    for _ in 0..3 {
        let n = sheet.len_bytes();
        let tx = EditTransaction::simple_text(
            &sheet,
            TextEdit::insert(ByteOffset(n), "!"),
            Selection::caret(ByteOffset(n)),
            Selection::caret(ByteOffset(n + 1)),
            true,
            "typing",
        );
        sheet = sanxiu_core::apply_transaction(&sheet, &tx).unwrap().0;
        batch.push(Request {
            key: key.clone(),
            now: 12,
            action: Action::Edit { created_at: 11, tx },
            assets: vec![],
        });
        key.number += 1;
    }
    for bad in [Some([0; 32]), None] {
        let mut invalid = batch.clone();
        if let Action::Edit { tx, .. } = &mut invalid[1].action {
            tx.base_content = bad;
        }
        assert!(w.commit(&invalid).is_err());
        assert_eq!(w.snapshot().unwrap().logical(), old.logical());
        assert_eq!(w.next(s, Some("b")).unwrap().number, 1);
        assert_eq!(w.next(s, Some("a")).unwrap().number, 1);
    }
    let replies = w.commit(&batch).unwrap();
    for (i, row) in replies.iter().enumerate() {
        assert_eq!(row.revisions["a"], i as u64 + 1);
        assert_eq!(row.sequence, 4);
    }
    let files = fs::read_dir(path.join("notes").join(&format::digest("a")[..2]))
        .unwrap()
        .count();
    assert_eq!(files, 2);
    assert_eq!(old.load("a").unwrap().text_string(), "正文a");
    drop(w);
    let w = Writer::open(&path).unwrap();
    assert_eq!(w.commit(&batch).unwrap(), replies);
    batch[0].now += 1;
    assert!(w.commit(&batch).is_err());
    assert_eq!(
        w.snapshot().unwrap().load("a").unwrap().text_string(),
        "正文a!!!"
    );
}

#[test]
fn explicit_format_only_legacy_guard_survives_partial_damage() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("library");
    assert!(Writer::open(&path).is_err() && !path.exists());
    drop(Writer::create(&path).unwrap());
    assert!(Writer::create(&path).is_err() && WriterStore::open(&path).is_err());
    assert!(rusqlite::Connection::open(path.join("library.sqlite")).is_err());
    assert!(WriterStore::open(path.join("child")).is_err() && !path.join("child").exists());
    let mut header = disk::read_json(&path, "FORMAT", None).unwrap();
    header["min_writer"] = json!(42);
    fs::write(path.join("FORMAT"), format::canonical(&mut header).unwrap()).unwrap();
    assert!(Writer::open(&path).is_err());
    fs::remove_file(path.join("FORMAT")).unwrap();
    fs::remove_dir(path.join("library.sqlite")).unwrap();
    assert!(Writer::open(&path).is_err() && WriterStore::open(&path).is_err());
    assert!(!path.join("library.sqlite").exists());
    let legacy = tmp.path().join("legacy");
    drop(WriterStore::open(&legacy).unwrap());
    assert!(Writer::open(&legacy).is_err() && Writer::create(&legacy.join("b")).is_err());
    WriterStore::open(&legacy).unwrap();
}
