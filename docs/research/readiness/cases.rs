// Characterization of the reviewed build. Intentionally asserts the observed
// limitations so a future behavior change is visible. Run only in the test copy.
#[test]
fn probe_pin_limit_keep_both() {
    use writer_store::library::LibraryRepository;
    for pins in [2, 3] {
        let (remote, mut a, mut b, _) = pair();
        let g = GroupId("inbox".into());
        a.edit("two");
        a.edit("three");
        let repo = LibraryRepository::new(a.store.db_path());
        for name in ["中文", "two", "three"].into_iter().take(pins) {
            repo.set_sheet_pinned(&g, &SheetId(name.into()), true)
                .unwrap();
        }
        a.sync(&remote, None);
        b.sync(&remote, None);
        a.add_text("中文", "A");
        b.add_text("中文", "B");
        a.sync(&remote, None);
        let review = b.review(&remote);
        let m = review.merge.as_ref().unwrap();
        assert!(!m.structural_conflict);
        assert_eq!(m.conflicts.len(), 1);
        assert_eq!(m.conflicts[0].sheet_id, "中文");
        println!(
            "pins={pins} preview={:?} structural={} conflicts={}",
            m.conflicts[0].sheet_id,
            m.structural_conflict,
            m.conflicts.len()
        );
        let before = (a.digest(), b.digest(), remote.list().unwrap().len());
        let result = b.check(&remote, Some(Decision(review, Choice::KeepBoth)));
        if pins == 2 {
            let Ok(Outcome::Incoming(pending)) = result else {
                panic!("expected successful merge");
            };
            let tip = pending.apply(&b.store).unwrap();
            println!(
                "pins={pins} keep_both=OK notes={} remote_added={}",
                tip.sheets,
                remote.list().unwrap().len() - before.2
            );
            assert_eq!(tip.sheets, 4);
        } else {
            let e = result.err().expect("expected refusal");
            println!(
                "pins={pins} keep_both=REJECTED error={e} remote_added={}",
                remote.list().unwrap().len() - before.2
            );
            assert!(e.contains("Linked changes prevent this merge"));
            assert_eq!(
                before,
                (a.digest(), b.digest(), remote.list().unwrap().len())
            );
            assert_eq!(a.body("中文"), "A中文");
            assert_eq!(b.body("中文"), "B中文");
        }
    }
}

#[test]
fn probe_group_rename_vs_note() {
    use writer_store::library::LibraryRepository;
    let (remote, mut a, b, _) = pair();
    LibraryRepository::new(a.store.db_path())
        .rename_group(&GroupId("inbox".into()), "Reading")
        .unwrap();
    b.add_text("中文", "B");
    a.sync(&remote, None);
    let review = b.review(&remote);
    let m = review.merge.unwrap();
    println!(
        "A group rename + B note edit structural={} note_conflicts={}",
        m.structural_conflict,
        m.conflicts.len()
    );
    assert!(m.structural_conflict && m.conflicts.is_empty());
}
#[test]
fn probe_second_handle_stale_same_rev() {
    use writer_core::{ByteOffset, EditTransaction, Selection, TextEdit};
    let (remote, mut a, mut b, _) = pair();
    let id = SheetId("中文".into());
    a.add_text("中文", "ABCDE");
    b.add_text("中文", "VWXYZ");
    let second = WriterStore::open(b.store.db_path().parent().unwrap()).unwrap();
    let shown = second.load_sheet(&id).unwrap();
    let stale_change = EditTransaction::simple_text(
        shown.rev,
        TextEdit::replace(ByteOffset(1), ByteOffset(2), "0"),
        Selection::caret(ByteOffset(1)),
        Selection::caret(ByteOffset(2)),
        false,
        "replace",
    );
    a.sync(&remote, None);
    b.sync(&remote, Some(Choice::Cloud(0)));
    let now = second.load_sheet(&id).unwrap();
    assert_eq!(shown.rev, now.rev);
    assert_ne!(shown.text_string(), now.text_string());
    let result = second
        .commit_transaction(id.clone(), stale_change, 200)
        .unwrap();
    let actual = b.body("中文");
    println!(
        "second handle showed={} rev={:?} then foreground import={} rev={:?} stale write accepted={:?} expected=V0XYZ中文 persisted={actual}",
        shown.text_string(),
        shown.rev,
        now.text_string(),
        now.rev,
        result.rev
    );
    assert_eq!(actual, "A0CDE中文");
}
