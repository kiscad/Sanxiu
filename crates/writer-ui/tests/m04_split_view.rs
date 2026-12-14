use gpui_kit::{AppContext, TestAppContext};
use writer_core::{
    ByteOffset, EditTransaction, GroupId, Selection, SheetId, SheetSnapshot, TextEdit,
};
use writer_ui::{
    editor_session::EditorSession,
    split_view::{InterfaceVisibility, SplitViewCoordinator},
};

/// T18: Dual editor views open on the SAME sheet stay text-synchronized while keeping
/// independent carets; Hide Interface (`Ctrl+.`) saves and restores exact pane visibility;
/// navigation history moves back/forward independently of undo history.
#[gpui_kit::test]
fn t18_split_editor_sync_independent_carets_and_hide_interface_restore(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let sid = SheetId("shared-sheet".into());
    let snap = SheetSnapshot::new(
        sid.clone(),
        GroupId("inbox".into()),
        "第一行正文\n第二行正文",
    );

    let primary = cx.new(|cx| EditorSession::new(snap.clone(), cx));
    let coord = cx.new(|_| SplitViewCoordinator::new(primary.clone(), sid.clone()));

    let secondary = cx.update(|cx| {
        coord.update(cx, |c, cx| {
            let sec = c.open_secondary(snap.clone(), cx);
            // Set distinct carets in primary (offset 0) vs secondary (end of text)
            sec.update(cx, |s, _| {
                s.set_selection(Selection::caret(ByteOffset(s.snapshot.len_bytes())));
            });
            sec
        })
    });

    // Edit in primary: prepend "标题：" -> sync to secondary
    cx.update(|cx| {
        let updated = primary.update(cx, |s, _| {
            let tx = EditTransaction::simple_text(
                s.snapshot.rev,
                TextEdit::insert(ByteOffset(0), "标题："),
                s.selection,
                Selection::caret(ByteOffset("标题：".len())),
                false,
                "insert prefix",
            );
            assert!(s.commit_transaction(tx));
            s.snapshot.clone()
        });
        coord.update(cx, |c, cx| {
            c.sync_peer_if_same_sheet(false, &updated, cx);
        });

        // Both views have identical updated text & revision, but distinct carets
        let p_read = primary.read(cx);
        let s_read = secondary.read(cx);
        assert_eq!(p_read.snapshot.text_string(), s_read.snapshot.text_string());
        assert_eq!(p_read.snapshot.rev, s_read.snapshot.rev);
        assert_eq!(p_read.selection.head, ByteOffset("标题：".len()));
        assert_ne!(s_read.selection.head, p_read.selection.head);

        // Hide Interface toggle saves and restores exact visibility stack
        coord.update(cx, |c, _| {
            let before = c.visibility;
            assert_eq!(
                before,
                InterfaceVisibility {
                    show_library: true,
                    show_sheet_list: true,
                    show_toolbar: true,
                    split_open: true,
                }
            );
            c.toggle_hide_interface();
            assert!(!c.visibility.show_library);
            assert!(!c.visibility.show_sheet_list);
            assert!(!c.visibility.show_toolbar);
            c.toggle_hide_interface();
            assert_eq!(c.visibility, before);

            // Navigation history back/forward
            c.push_nav(SheetId("sheet-2".into()));
            assert_eq!(c.nav_back(), Some(sid.clone()));
            assert_eq!(c.nav_forward(), Some(SheetId("sheet-2".into())));
        });
    });
}
