//! Quote continuation through GPUI's editing, clipboard, layout and undo paths.
use gpui_kit::{AppContext, ClipboardItem, Entity, TestAppContext, VisualTestContext};
use writer_core::{
    ByteOffset, GroupId, InlineObject, ObjectId, ObjectKind, Selection, SheetId, SheetSnapshot,
    SubDocument,
};
use writer_ui::{editor_element::EditorView, editor_session::EditorSession};

fn sheet(text: &str) -> SheetSnapshot {
    SheetSnapshot::new(SheetId("quote".into()), GroupId("g".into()), text)
}

fn open(
    cx: &mut TestAppContext,
    snap: SheetSnapshot,
) -> (Entity<EditorSession>, &mut VisualTestContext) {
    cx.update(|c| {
        gpui_kit::init(c);
        writer_ui::editor_element::init_editor_keybindings(c);
    });
    let session = cx.new(|c| EditorSession::new(snap, c));
    let (_, view) = cx.add_window_view(|_, c| EditorView::new_observing(session.clone(), 480., c));
    view.run_until_parked();
    view.update(|w, c| w.focus(&session.read(c).focus_handle.clone(), c));
    view.run_until_parked();
    (session, view)
}

#[gpui_kit::test]
fn quote_enter_continues_and_second_enter_exits_with_one_undo_step_per_key(
    cx: &mut TestAppContext,
) {
    let (editor, view) = open(cx, sheet("> 潮涨。"));
    view.update(|_, c| editor.update(c, |s, _| s.set_input_preferences(4, false, false)));
    view.simulate_keystrokes("end enter");
    view.simulate_input("潮落。");
    view.simulate_keystrokes("enter");
    view.run_until_parked();
    view.update(|w, c| w.draw(c).clear(c));
    view.update(|_, c| {
        let s = editor.read(c);
        assert_eq!(s.snapshot.text_string(), "> 潮涨。\n> 潮落。\n> ");
        assert_eq!(s.selection.head.0, s.snapshot.len_bytes());
        let bounds = s
            .projection()
            .blocks
            .iter()
            .map(|b| s.hit_map.leaves[&b.leaf_key].bounds())
            .collect::<Vec<_>>();
        assert_eq!(bounds.len(), 3);
        for pair in bounds.windows(2) {
            assert_eq!(pair[0].origin.x, pair[1].origin.x);
            assert!(pair[0].origin.y < pair[1].origin.y);
        }
    });
    view.simulate_keystrokes("enter");
    view.update(|_, c| {
        let s = editor.read(c);
        assert_eq!(s.snapshot.text_string(), "> 潮涨。\n> 潮落。\n");
        assert_eq!(s.selection.head.0, s.snapshot.len_bytes());
    });
    view.simulate_keystrokes("ctrl-z");
    view.update(|_, c| {
        assert_eq!(
            editor.read(c).snapshot.text_string(),
            "> 潮涨。\n> 潮落。\n> "
        )
    });
    view.simulate_keystrokes("ctrl-shift-z");
    view.simulate_input("正文");
    view.update(|_, c| {
        assert_eq!(
            editor.read(c).snapshot.text_string(),
            "> 潮涨。\n> 潮落。\n正文"
        )
    });
}

#[gpui_kit::test]
fn quote_split_replaces_selection_and_keeps_suffix_and_fenced_text(cx: &mut TestAppContext) {
    let src = "> 甲🙂乙\n```\n> code\n```";
    let (editor, view) = open(cx, sheet(src));
    view.update(|_, c| {
        editor.update(c, |s, _| {
            let start = src.find('🙂').unwrap();
            let end = src.find('乙').unwrap();
            let selection = Selection::range(ByteOffset(end), ByteOffset(start));
            s.set_selection(selection);
            assert!(s.insert_newline());
            assert_eq!(s.snapshot.text_string(), "> 甲\n> 乙\n```\n> code\n```");
            assert_eq!(s.selection.head.0, "> 甲\n> ".len());
            assert!(s.insert_newline());
            assert_eq!(s.snapshot.text_string(), "> 甲\n乙\n```\n> code\n```");
            assert_eq!(s.selection.head.0, "> 甲\n".len());
            assert!(s.undo());
            assert_eq!(s.snapshot.text_string(), "> 甲\n> 乙\n```\n> code\n```");
            assert!(s.undo());
            assert_eq!(s.snapshot.text_string(), src);
            assert_eq!(s.selection, selection);
            s.set_selection(Selection::caret(ByteOffset(start)));
            assert!(s.insert_newline());
            assert_eq!(s.snapshot.text_string(), "> 甲\n> 🙂乙\n```\n> code\n```");
            // Returning to the split point later starts a fresh continuation.
            s.move_right(false);
            s.move_left(false);
            assert!(s.insert_newline());
            assert_eq!(
                s.snapshot.text_string(),
                "> 甲\n> \n> 🙂乙\n```\n> code\n```"
            );
            assert!(s.undo());
            assert!(s.undo());
            let pos = src.find("code").unwrap() + 4;
            s.set_selection(Selection::caret(ByteOffset(pos)));
            assert!(s.insert_newline());
            assert_eq!(s.snapshot.text_string(), "> 甲🙂乙\n```\n> code\n\n```");
        })
    });
}

#[gpui_kit::test]
fn multiline_paste_in_quote_keeps_markers_and_objects_without_duplicating(cx: &mut TestAppContext) {
    let src = "甲\n乙(fn)\n> ";
    let mut snap = sheet(src);
    let at = src.find("(fn)").unwrap();
    snap.objects.push(InlineObject {
        id: ObjectId("fn".into()),
        start: ByteOffset(at),
        end: ByteOffset(at + 4),
        kind: ObjectKind::Footnote {
            body: SubDocument::new("旁注"),
        },
    });
    let (editor, view) = open(cx, snap);
    view.update(|_, c| {
        editor.update(c, |s, c| {
            s.set_selection(Selection::range(ByteOffset(0), ByteOffset(at + 4)));
            assert!(s.copy_or_cut(false, c));
            s.set_selection(Selection::caret(ByteOffset(src.len())));
        })
    });
    view.simulate_keystrokes("ctrl-v");
    view.update(|_, c| {
        let s = editor.read(c);
        assert_eq!(s.snapshot.text_string(), "甲\n乙(fn)\n> 甲\n> 乙(fn)");
        assert_eq!(s.snapshot.objects.len(), 2);
        let pasted = s.snapshot.objects.iter().find(|o| o.id.0 != "fn").unwrap();
        assert_eq!(pasted.end.0, s.snapshot.len_bytes());
        assert_eq!(&s.snapshot.text_string()[pasted.byte_range()], "(fn)");
        c.write_to_clipboard(ClipboardItem::new_string("> 已引用\r\n另一段".to_string()));
    });
    view.simulate_keystrokes("ctrl-z ctrl-v");
    view.update(|_, c| {
        assert_eq!(
            editor.read(c).snapshot.text_string(),
            "甲\n乙(fn)\n> 已引用\n> 另一段"
        )
    });
    view.simulate_keystrokes("ctrl-a ctrl-shift-v down down enter");
    view.update(|_, c| assert_eq!(editor.read(c).snapshot.text_string(), "> 已引用\n> 另一段"));
}
