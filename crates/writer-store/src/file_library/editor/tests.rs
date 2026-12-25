use super::*;
use crate::file_library::operations::Operation;
use std::time::Duration;
use writer_core::TextEdit;

fn fixture() -> (tempfile::TempDir, Writer, Editor, Pane) {
    let root = tempfile::tempdir().unwrap();
    let writer = Writer::create(&root.path().join("test")).unwrap();
    let session = writer.begin().unwrap();
    let request = Request {
        key: writer.next(session, None).unwrap(),
        now: 10,
        assets: vec![],
        action: Action::Structure {
            base: writer.snapshot().unwrap().seq(),
            op: Operation::Create {
                id: "a".into(),
                group: "inbox".into(),
                source: "".into(),
                objects: vec![],
            },
        },
    };
    writer.commit(std::slice::from_ref(&request)).unwrap();
    writer.ack(&request.key).unwrap();
    writer.close(session).unwrap();
    let mut editor = Editor::new(writer.clone()).unwrap();
    let pane = editor.attach("a").unwrap();
    (root, writer, editor, pane)
}

fn append(editor: &mut Editor, pane: &Pane, text: &str, assets: Vec<Attachment>) -> Key {
    let before = editor.snapshot(pane).unwrap();
    let n = before.len_bytes();
    let tx = EditTransaction::simple_text(
        before,
        TextEdit::insert(ByteOffset(n), text),
        Selection::caret(ByteOffset(n)),
        Selection::caret(ByteOffset(n + text.len())),
        true,
        "typing",
    );
    editor.edit(pane, tx, assets, 11).unwrap()
}

fn pause(editor: &Editor) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
    let (entered, parked) = mpsc::channel();
    let (resume, go) = mpsc::channel();
    editor.send(Command::Pause(entered, go)).unwrap();
    (parked, resume)
}

#[test]
fn queued_while_disk_is_stalled_old_success_does_not_publish_preview_permissions() {
    let (_root, writer, mut editor, pane) = fixture();
    let (entered, release) = pause(&editor);
    entered.recv_timeout(Duration::from_secs(10)).unwrap();
    let asset = Attachment {
        bytes: b"staged".to_vec(),
        name: "local.txt".into(),
        mime: "text/plain".into(),
        attached: false,
    };
    let hash = asset.hash();
    append(
        &mut editor,
        &pane,
        &format!("asset://{hash}.txt "),
        vec![asset],
    );
    let mut quit = editor.barrier(Purpose::Quit).unwrap();
    assert_eq!(editor.try_finish(&quit).unwrap(), WaitStatus::Pending);
    quit.cancel();
    let (entered_again, release_again) = pause(&editor);
    append(&mut editor, &pane, "还在写", vec![]);
    let save = editor.barrier(Purpose::Save).unwrap();
    assert_eq!(editor.try_finish(&save).unwrap(), WaitStatus::Pending);
    assert_eq!(writer.snapshot().unwrap().load("a").unwrap().rev.0, 0);
    release.send(()).unwrap();
    entered_again.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(editor.poll().unwrap().len(), 1);
    assert_eq!(editor.try_finish(&quit).unwrap(), WaitStatus::Cancelled);
    assert_eq!(editor.status(&pane).unwrap(), SaveState::Saving);
    assert!(editor.snapshot(&pane).unwrap().bound_assets.is_empty());
    assert_eq!(writer.snapshot().unwrap().load("a").unwrap().rev.0, 1);
    assert_eq!(editor.snapshot(&pane).unwrap().rev.0, 2);
    release_again.send(()).unwrap();
    assert!(matches!(
        editor.wait(&save).unwrap(),
        WaitStatus::Ready { .. }
    ));
    assert!(editor.snapshot(&pane).unwrap().bound_assets.contains(&hash));
    editor.finish().unwrap();
}

#[test]
fn lost_delivery_retries_original_batch_before_new_edits() {
    let (_root, writer, mut editor, pane) = fixture();
    let first = writer.snapshot().unwrap().seq();
    editor.send(Command::LoseDelivery).unwrap();
    let k1 = append(&mut editor, &pane, "甲", vec![]);
    let k2 = append(&mut editor, &pane, "乙", vec![]);
    let save = editor.barrier(Purpose::Save).unwrap();
    assert_eq!(editor.wait(&save).unwrap(), WaitStatus::Unresolved);
    assert_eq!(writer.snapshot().unwrap().pending().len(), 2);
    let k3 = append(&mut editor, &pane, "丙", vec![]);
    editor.retry(&pane).unwrap();
    let quit = editor.barrier(Purpose::Quit).unwrap();
    assert!(matches!(
        editor.wait(&quit).unwrap(),
        WaitStatus::Ready { .. }
    ));
    let receipts = editor.poll().unwrap();
    assert_eq!(
        receipts.iter().map(|r| &r.key).collect::<Vec<_>>(),
        [&k1, &k2, &k3]
    );
    assert_eq!(receipts[0].sequence, first + 1);
    assert_eq!(receipts[1].sequence, first + 1);
    assert_eq!(receipts[2].sequence, first + 2);
    editor.finish().unwrap();
    let snapshot = writer.snapshot().unwrap();
    assert_eq!(snapshot.load("a").unwrap().text_string(), "甲乙丙");
    assert!(snapshot.pending().is_empty());
    assert!(snapshot.active_sessions().is_empty());
}

#[test]
fn frozen_media_allows_draft_rescue_without_retrying_or_publishing() {
    let (root, writer, mut editor, pane) = fixture();
    let pointer = std::fs::read(writer.path().join("CURRENT")).unwrap();
    writer.freeze();
    append(&mut editor, &pane, "pending", vec![]);
    let save = editor.barrier(Purpose::Receive).unwrap();
    assert_eq!(editor.wait(&save).unwrap(), WaitStatus::Unresolved);
    assert!(matches!(
        editor.status(&pane).unwrap(),
        SaveState::NeedsCheck(_)
    ));
    assert!(editor.retry(&pane).is_err());
    assert!(editor.refresh(&save, &writer.snapshot().unwrap()).is_err());
    assert!(editor.finish().is_err());
    let package = root.path().join("package");
    editor.recovery().unwrap().publish(&package).unwrap();
    let mut rescued = restore(&package, &root.path().join("rescued")).unwrap();
    let reopened = rescued.attach("a").unwrap();
    assert_eq!(
        rescued.snapshot(&reopened).unwrap().text_string(),
        "pending"
    );
    assert_eq!(
        std::fs::read(writer.path().join("CURRENT")).unwrap(),
        pointer
    );
    rescued.finish().unwrap();
}

#[test]
fn idle_flush_delivers_without_a_barrier() {
    let (_root, _writer, mut editor, pane) = fixture();
    append(&mut editor, &pane, "idle", vec![]);
    let event = editor.events.recv_timeout(Duration::from_secs(10)).unwrap();
    editor.receive(event).unwrap();
    assert_eq!(editor.status(&pane).unwrap(), SaveState::Local);
    editor.finish().unwrap();
}

#[test]
fn prepared_close_runs_off_thread_and_rejects_edits_during_shutdown() {
    let (_root, writer, mut editor, pane) = fixture();
    append(&mut editor, &pane, "quit", vec![]);
    let quit = editor.barrier(Purpose::Quit).unwrap();
    assert!(matches!(
        editor.wait(&quit).unwrap(),
        WaitStatus::Ready { .. }
    ));
    let (parked, resume) = pause(&editor);
    parked.recv_timeout(Duration::from_secs(10)).unwrap();
    editor.close_after(&quit).unwrap();
    assert!(!editor.try_closed().unwrap());
    assert!(editor.composition(&pane, true).is_err());
    resume.send(()).unwrap();
    editor.finish().unwrap();
    assert!(editor.try_closed().unwrap());
    assert!(writer.snapshot().unwrap().active_sessions().is_empty());
}

#[test]
fn staged_only_drafts_survive_an_unavailable_source_volume() {
    let (root, writer, mut editor, pane) = fixture();
    let (parked, resume) = pause(&editor);
    parked.recv_timeout(Duration::from_secs(10)).unwrap();
    let asset = Attachment {
        bytes: b"recovery".to_vec(),
        name: "draft.txt".into(),
        mime: "text/plain".into(),
        attached: true,
    };
    let hash = asset.hash();
    append(&mut editor, &pane, "unplugged", vec![asset]);
    std::fs::rename(writer.path(), root.path().join("disconnected")).unwrap();
    resume.send(()).unwrap();
    let save = editor.barrier(Purpose::Save).unwrap();
    assert_eq!(editor.wait(&save).unwrap(), WaitStatus::Unresolved);
    let package = root.path().join("bundle");
    editor.recovery().unwrap().publish(&package).unwrap();
    let mut restored = restore(&package, &root.path().join("fresh")).unwrap();
    let note = restored.attach("a").unwrap();
    assert!(
        restored
            .snapshot(&note)
            .unwrap()
            .bound_assets
            .contains(&hash)
    );
    assert_eq!(restored.snapshot(&note).unwrap().text_string(), "unplugged");
    restored.finish().unwrap();
}
