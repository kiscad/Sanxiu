//! B03 public developer interface. All writers live below private scratch dirs.
use serde_json::json;
use std::{fs, path::Path};
use writer_core::{
    ByteOffset, EditTransaction, InlineObject, ObjectId, ObjectKind, Selection, SheetSnapshot,
    SubDocument, TableCell, TextEdit,
};
use writer_store::file_library::{
    Action, Attachment, Request, Writer,
    editor::{Editor, Pane, Purpose, SaveState, WaitStatus, restore},
};

fn create(writer: &Writer, id: &str, source: &str, objects: Vec<InlineObject>) {
    let session = writer.begin().unwrap();
    let request = Request {
        key: writer.next(session, None).unwrap(),
        now: 10,
        assets: vec![],
        action: Action::Recover {
            base: writer.snapshot().unwrap().seq(),
            doc: json!({"id":id, "created_at":10, "revision":40, "markup":"xl-v1",
                "source":source, "objects":objects, "bound":[], "unbound":[]}),
        },
    };
    writer.commit(std::slice::from_ref(&request)).unwrap();
    writer.ack(&request.key).unwrap();
    writer.close(session).unwrap();
}

fn setup(root: &Path) -> (Writer, Editor, Pane) {
    let writer = Writer::create(&root.join("source")).unwrap();
    create(&writer, "a", "", vec![]);
    let mut editor = Editor::new(writer.clone()).unwrap();
    let pane = editor.attach("a").unwrap();
    (writer, editor, pane)
}

fn typing(note: &SheetSnapshot, text: &str) -> EditTransaction {
    let n = note.len_bytes();
    EditTransaction::simple_text(
        note,
        TextEdit::insert(ByteOffset(n), text),
        Selection::caret(ByteOffset(n)),
        Selection::caret(ByteOffset(n + text.len())),
        true,
        "typing",
    )
}

fn append(editor: &mut Editor, pane: &Pane, text: &str) {
    let tx = typing(editor.snapshot(pane).unwrap(), text);
    editor.edit(pane, tx, vec![], 15).unwrap();
}

fn ready(editor: &mut Editor, purpose: Purpose) {
    let wait = editor.barrier(purpose).unwrap();
    assert!(matches!(
        editor.wait(&wait).unwrap(),
        WaitStatus::Ready { .. }
    ));
}

fn blob() -> Attachment {
    Attachment {
        bytes: b"private".to_vec(),
        name: "draft.txt".into(),
        mime: "text/plain".into(),
        attached: false,
    }
}

#[test]
fn consecutive_edits_share_a_commit_and_undo_keeps_each_intent() {
    let root = tempfile::tempdir().unwrap();
    let (writer, mut editor, pane) = setup(root.path());
    let start = writer.snapshot().unwrap().seq();
    for piece in ["青", "山", "。"] {
        append(&mut editor, &pane, piece);
    }
    assert_eq!(editor.status(&pane).unwrap(), SaveState::Saving);
    ready(&mut editor, Purpose::Save);
    let receipts = editor.poll().unwrap();
    assert_eq!(receipts.len(), 3);
    let mut revisions = Vec::new();
    for bucket in fs::read_dir(writer.path().join("notes")).unwrap() {
        for file in fs::read_dir(bucket.unwrap().path()).unwrap() {
            let bytes = fs::read(file.unwrap().path()).unwrap();
            let note: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            revisions.push(note["revision"].as_u64().unwrap());
        }
    }
    revisions.sort_unstable();
    assert_eq!(revisions, [40, 43]);
    for (index, receipt) in receipts.iter().enumerate() {
        assert_eq!(receipt.key.number, index as u64 + 1);
        assert_eq!(receipt.revisions["a"], index as u64 + 41);
        assert_eq!(receipt.sequence, start + 1);
    }
    assert!(editor.poll().unwrap().is_empty());
    assert_eq!(editor.status(&pane).unwrap(), SaveState::Local);
    assert!(editor.undo(&pane, 16).unwrap().is_some());
    assert_eq!(editor.snapshot(&pane).unwrap().text_string(), "青山");
    assert!(editor.redo(&pane, 17).unwrap().is_some());
    assert_eq!(editor.snapshot(&pane).unwrap().rev.0, 45);
    ready(&mut editor, Purpose::Quit);
    editor.finish().unwrap();
    drop(editor);
    drop(writer);
    let reopened = Writer::open(&root.path().join("source")).unwrap();
    let note = reopened.snapshot().unwrap().load("a").unwrap();
    assert_eq!(note.text_string(), "青山。");
    assert_eq!(note.rev.0, 45);
}

#[test]
fn pane_identity_composition_and_cancelled_callbacks_do_not_replace_text() {
    let root = tempfile::tempdir().unwrap();
    let (writer, mut editor, pane) = setup(root.path());
    let split = editor.attach("a").unwrap();
    let old = typing(editor.snapshot(&pane).unwrap(), "stale");
    editor.composition(&pane, true).unwrap();
    assert!(editor.edit(&split, old.clone(), vec![], 11).is_err());
    assert!(editor.composition(&split, false).is_err());
    let composing = editor.barrier(Purpose::SwitchNote).unwrap();
    assert_eq!(editor.wait(&composing).unwrap(), WaitStatus::Unresolved);
    assert_eq!(writer.snapshot().unwrap().load("a").unwrap().rev.0, 40);
    editor.composition(&pane, false).unwrap();
    let mut quit = editor.barrier(Purpose::Quit).unwrap();
    quit.cancel();
    append(&mut editor, &pane, "青");
    assert_eq!(editor.try_finish(&quit).unwrap(), WaitStatus::Cancelled);
    assert!(editor.close_after(&quit).is_err());
    assert!(editor.edit(&split, old, vec![], 12).is_err());
    let mut forged = typing(editor.snapshot(&split).unwrap(), "wrong");
    forged.base_content = Some([0; 32]);
    assert!(editor.edit(&split, forged, vec![], 12).is_err());
    let stale = editor.barrier(Purpose::SwitchLibrary).unwrap();
    append(&mut editor, &split, "山");
    assert_eq!(editor.try_finish(&stale).unwrap(), WaitStatus::Changed);
    assert_eq!(editor.snapshot(&pane).unwrap().text_string(), "青山");
    editor.detach(&split).unwrap();
    assert!(editor.snapshot(&split).is_err());
    let sync = editor.barrier(Purpose::Sync).unwrap();
    let WaitStatus::Ready { logical, .. } = editor.wait(&sync).unwrap() else {
        panic!()
    };
    assert!(editor.confirm_remote(&sync, "other generation").is_err());
    editor.confirm_remote(&sync, &logical).unwrap();
    assert_eq!(editor.status(&pane).unwrap(), SaveState::Remote);
    append(&mut editor, &pane, "。");
    assert!(editor.confirm_remote(&sync, &logical).is_err());
    ready(&mut editor, Purpose::Backup);
    assert_eq!(editor.status(&pane).unwrap(), SaveState::Local);
    editor.finish().unwrap();
}

#[test]
fn ordinary_edits_do_not_cross_other_lanes_or_command_fences() {
    let root = tempfile::tempdir().unwrap();
    let (writer, mut editor, a) = setup(root.path());
    create(&writer, "b", "", vec![]);
    let b = editor.attach("b").unwrap();
    append(&mut editor, &a, "a");
    append(&mut editor, &b, "b");
    append(&mut editor, &a, "c");
    let command = editor.barrier(Purpose::Command).unwrap();
    editor.wait(&command).unwrap();
    let view = editor.checkpoint(&command).unwrap();
    append(&mut editor, &a, "d");
    ready(&mut editor, Purpose::Export);
    assert_eq!(view.load("a").unwrap().text_string(), "ac");
    assert_eq!(
        writer.snapshot().unwrap().load("a").unwrap().text_string(),
        "acd"
    );
    let receipts = editor.poll().unwrap();
    assert_eq!(receipts.len(), 4);
    assert!(receipts.windows(2).all(|r| r[0].sequence < r[1].sequence));
    editor.finish().unwrap();
}

#[test]
fn failed_request_retains_preimage_and_staging_while_other_notes_continue() {
    let root = tempfile::tempdir().unwrap();
    let (writer, mut editor, a) = setup(root.path());
    create(&writer, "b", "", vec![]);
    let b = editor.attach("b").unwrap();
    let mut other = Editor::new(writer.clone()).unwrap();
    let split = other.attach("a").unwrap();
    append(&mut other, &split, "concurrent content");
    ready(&mut other, Purpose::Save);
    other.finish().unwrap();
    let hash = blob().hash();
    let source = format!("draft asset://{hash}.txt");
    let tx = typing(editor.snapshot(&a).unwrap(), &source);
    editor.edit(&a, tx, vec![blob()], 12).unwrap();
    append(&mut editor, &b, "ok");
    let first = editor.barrier(Purpose::Sync).unwrap();
    assert_eq!(editor.wait(&first).unwrap(), WaitStatus::Unresolved);
    assert!(matches!(editor.status(&a).unwrap(), SaveState::Failed(_)));
    assert_eq!(editor.status(&b).unwrap(), SaveState::Local);
    assert_eq!(
        writer.snapshot().unwrap().load("b").unwrap().text_string(),
        "ok"
    );
    assert!(editor.finish().is_err());
    editor.retry(&a).unwrap();
    let second = editor.barrier(Purpose::Save).unwrap();
    assert_eq!(editor.wait(&second).unwrap(), WaitStatus::Unresolved);
    assert_eq!(editor.snapshot(&a).unwrap().rev.0, 41);
    assert!(editor.snapshot(&a).unwrap().bound_assets.is_empty());

    let recovery = editor.recovery().unwrap();
    let pointer = fs::read(writer.path().join("CURRENT")).unwrap();
    let package = root.path().join("drafts");
    assert!(recovery.publish(&writer.path().join("nested")).is_err());
    recovery.publish(&package).unwrap();
    assert!(recovery.publish(&package).is_err());
    assert!(editor.recovery_current(&recovery));
    append(&mut editor, &a, "!");
    assert!(!editor.recovery_current(&recovery));
    let destination = root.path().join("resumed");
    let mut resumed = restore(&package, &destination).unwrap();
    let pane = resumed.attach("a").unwrap();
    assert_eq!(resumed.snapshot(&pane).unwrap().text_string(), source);
    assert!(
        resumed
            .snapshot(&pane)
            .unwrap()
            .bound_assets
            .contains(&hash)
    );
    append(&mut resumed, &pane, "?");
    ready(&mut resumed, Purpose::Quit);
    resumed.finish().unwrap();
    drop(resumed);
    assert!(restore(&package, &destination).is_err());
    let new = Writer::open(&destination).unwrap();
    let note = new.snapshot().unwrap().load("a").unwrap();
    assert_eq!(note.text_string(), format!("{source}?"));
    assert_eq!(note.rev.0, 42);
    assert_eq!(
        new.snapshot()
            .unwrap()
            .attachment("a", &hash)
            .unwrap()
            .bytes,
        blob().bytes
    );
    assert_eq!(fs::read(writer.path().join("CURRENT")).unwrap(), pointer);
    let original = writer.snapshot().unwrap().load("a").unwrap();
    assert_eq!(original.text_string(), "concurrent content");
    assert!(original.bound_assets.is_empty());
    assert!(writer.snapshot().unwrap().attachment("a", &hash).is_err());

    fs::write(package.join(&hash), b"changed").unwrap();
    let damaged = root.path().join("damaged");
    assert!(restore(&package, &damaged).is_err());
    assert!(!damaged.exists());
    fs::remove_file(package.join(&hash)).unwrap();
    let payload = root.path().join("payload");
    fs::write(&payload, blob().bytes).unwrap();
    std::os::unix::fs::symlink(&payload, package.join(&hash)).unwrap();
    assert!(restore(&package, &damaged).is_err());
    fs::write(package.join("PACK.json"), "{}").unwrap();
    assert!(restore(&package, &damaged).is_err());
    assert!(!damaged.exists());
}

#[test]
fn child_editors_are_recovered_separately_and_cannot_overwrite_a_changed_parent() {
    let root = tempfile::tempdir().unwrap();
    let writer = Writer::create(&root.path().join("source")).unwrap();
    let foot = ObjectId("foot".into());
    let note = ObjectId("note".into());
    let table = ObjectId("table".into());
    let objects = vec![
        InlineObject {
            id: foot.clone(),
            start: ByteOffset(0),
            end: ByteOffset(1),
            kind: ObjectKind::Footnote {
                body: SubDocument::new(""),
            },
        },
        InlineObject {
            id: note.clone(),
            start: ByteOffset(1),
            end: ByteOffset(2),
            kind: ObjectKind::Annotation {
                note: SubDocument::new(""),
            },
        },
        InlineObject::default_table(table.clone(), ByteOffset(2), ByteOffset(3)),
    ];
    create(&writer, "a", "fnt", objects);
    let mut editor = Editor::new(writer.clone()).unwrap();
    let pane = editor.attach("a").unwrap();
    let hash = blob().hash();
    let footnote = ObjectKind::Footnote {
        body: SubDocument::new(format!("asset://{hash}.txt")),
    };
    editor
        .stage_child(&pane, foot.clone(), footnote.clone(), vec![blob()])
        .unwrap();
    editor
        .stage_child(
            &pane,
            note.clone(),
            ObjectKind::Annotation {
                note: SubDocument::new("未提交批注"),
            },
            vec![],
        )
        .unwrap();
    editor
        .stage_child(
            &pane,
            table.clone(),
            ObjectKind::Table {
                caption: "草稿".into(),
                rows: vec![vec![TableCell::value("新值")]],
            },
            vec![],
        )
        .unwrap();
    let copy = editor.snapshot(&pane).unwrap().text_string();
    assert_eq!(copy, "fnt");
    assert_eq!(editor.children(&pane).unwrap().count(), 3);
    assert_eq!(editor.status(&pane).unwrap(), SaveState::Unresolved);
    let wait = editor.barrier(Purpose::Quit).unwrap();
    assert_eq!(editor.wait(&wait).unwrap(), WaitStatus::Unresolved);
    let package = root.path().join("drafts");
    editor.recovery().unwrap().publish(&package).unwrap();
    let mut resumed = restore(&package, &root.path().join("resumed")).unwrap();
    assert_eq!(resumed.sheet_ids().collect::<Vec<_>>(), ["a"]);
    let resumed_pane = resumed.attach("a").unwrap();
    assert_eq!(resumed.children(&resumed_pane).unwrap().count(), 3);
    assert!(
        resumed
            .snapshot(&resumed_pane)
            .unwrap()
            .bound_assets
            .is_empty()
    );
    resumed.apply_child(&resumed_pane, &foot, 35).unwrap();
    resumed.apply_child(&resumed_pane, &note, 36).unwrap();
    append(&mut resumed, &resumed_pane, "正文变化");
    assert!(resumed.apply_child(&resumed_pane, &table, 37).is_err());
    assert_eq!(resumed.children(&resumed_pane).unwrap().count(), 1);
    resumed.discard_child(&resumed_pane, &table).unwrap();
    ready(&mut resumed, Purpose::Quit);
    assert_eq!(
        resumed
            .snapshot(&resumed_pane)
            .unwrap()
            .object_by_id(&foot)
            .unwrap()
            .kind,
        footnote
    );
    assert!(
        resumed
            .snapshot(&resumed_pane)
            .unwrap()
            .bound_assets
            .contains(&hash)
    );
    resumed.finish().unwrap();
    assert_eq!(editor.children(&pane).unwrap().count(), 3);
    assert_eq!(writer.snapshot().unwrap().load("a").unwrap().rev.0, 40);
    assert!(writer.snapshot().unwrap().attachment("a", &hash).is_err());
}

#[test]
fn incoming_updates_require_a_clean_unchanged_generation() {
    let root = tempfile::tempdir().unwrap();
    let (writer, mut editor, pane) = setup(root.path());
    let mut external = Editor::new(writer.clone()).unwrap();
    let other = external.attach("a").unwrap();
    let branch = editor.barrier(Purpose::Receive).unwrap();
    assert!(matches!(
        editor.wait(&branch).unwrap(),
        WaitStatus::Ready { .. }
    ));
    append(&mut external, &other, "incoming");
    ready(&mut external, Purpose::Save);
    let update = writer.snapshot().unwrap();
    editor.refresh(&branch, &update).unwrap();
    assert_eq!(editor.snapshot(&pane).unwrap().text_string(), "incoming");
    assert!(editor.refresh(&branch, &update).is_err());
    let another = editor.barrier(Purpose::Receive).unwrap();
    editor.wait(&another).unwrap();
    append(&mut editor, &pane, " + local");
    assert!(editor.refresh(&another, &update).is_err());
    ready(&mut editor, Purpose::Save);
    let latest = editor.barrier(Purpose::Command).unwrap();
    editor.wait(&latest).unwrap();
    assert!(editor.refresh(&latest, &update).is_err());
    assert_eq!(
        editor.snapshot(&pane).unwrap().text_string(),
        "incoming + local"
    );
    editor.finish().unwrap();
    external.finish().unwrap();
}

#[test]
fn history_permissions_are_restored_only_by_explicit_undo_redo() {
    let root = tempfile::tempdir().unwrap();
    let (writer, mut editor, pane) = setup(root.path());
    let hash = blob().hash();
    let source = format!("asset://{hash}.txt");
    let tx = typing(editor.snapshot(&pane).unwrap(), &source);
    editor.edit(&pane, tx, vec![blob()], 12).unwrap();
    ready(&mut editor, Purpose::Save);
    assert!(editor.snapshot(&pane).unwrap().bound_assets.contains(&hash));
    editor.undo(&pane, 13).unwrap();
    ready(&mut editor, Purpose::Save);
    assert!(editor.snapshot(&pane).unwrap().bound_assets.is_empty());
    assert!(writer.snapshot().unwrap().attachment("a", &hash).is_ok());
    editor.redo(&pane, 14).unwrap();
    ready(&mut editor, Purpose::Save);
    assert!(editor.snapshot(&pane).unwrap().bound_assets.contains(&hash));
    editor.undo(&pane, 15).unwrap();
    ready(&mut editor, Purpose::Save);
    let mut forged = typing(editor.snapshot(&pane).unwrap(), &source);
    forged.label = "Undo: forged".into();
    assert!(editor.edit(&pane, forged, vec![], 16).is_err());
    append(&mut editor, &pane, &source);
    ready(&mut editor, Purpose::Save);
    assert!(editor.snapshot(&pane).unwrap().bound_assets.is_empty());
    editor.finish().unwrap();
}
