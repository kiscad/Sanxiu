use gpui_kit::{AppContext, EntityInputHandler, TestAppContext};
use writer_core::{
    ByteOffset, GroupId, InlineObject, ObjectId, ObjectKind, Revision, Selection, SheetId,
    SheetSnapshot, SubDocument,
};
use writer_ui::{editor_element::EditorView, editor_session::EditorSession};

/// T01: On `A🙂Z`, select middle emoji (UTF-16 [1,3)), compose `ni -> nihao -> 你好`,
/// verify commit produces `A你好Z`, undo restores `A🙂Z` with monotonic revision,
/// and cancellation leaves text and undo history untouched.
#[gpui_kit::test]
fn t01_ime_replace_undo_and_cancel(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let snap = SheetSnapshot::new(SheetId("t01".into()), GroupId("g1".into()), "A🙂Z");
    let session = cx.new(|cx| EditorSession::new(snap, cx));
    let (_, vcx) = cx.add_window_view(|_, _| EditorView::new(session.clone(), 420.0));
    vcx.run_until_parked();
    vcx.update(|w, c| w.draw(c).clear(c));
    vcx.run_until_parked();

    // Select middle emoji 🙂 (bytes 1..5, UTF-16 1..3)
    vcx.update(|window, cx| {
        session.update(cx, |sess, cx| {
            sess.set_selection(Selection::range(ByteOffset(1), ByteOffset(5)));
            // Step 1: ni
            sess.replace_and_mark_text_in_range(Some(1..3), "ni", Some(2..2), window, cx);
            assert_eq!(sess.snapshot.text_string(), "A🙂Z"); // preedit must NOT mutate snapshot
            assert_eq!(sess.snapshot.rev, Revision(0));
            assert_eq!(sess.marked_text_range(window, cx), Some(1..3));

            // Step 2: nihao (replaces marked range, does not append)
            sess.replace_and_mark_text_in_range(None, "nihao", Some(5..5), window, cx);
            assert_eq!(sess.marked_text_range(window, cx), Some(1..6));
            assert_eq!(sess.history.undo_len(), 0);

            // Step 3: commit "你好"
            sess.replace_text_in_range(None, "你好", window, cx);
            assert_eq!(sess.snapshot.text_string(), "A你好Z");
            assert_eq!(sess.snapshot.rev, Revision(1));
            assert_eq!(sess.history.undo_len(), 1);
            assert_eq!(sess.marked_text_range(window, cx), None);

            // Step 4: undo restores A🙂Z with monotonic revision 2
            assert!(sess.undo());
            assert_eq!(sess.snapshot.text_string(), "A🙂Z");
            assert_eq!(sess.snapshot.rev, Revision(2));

            // Step 5: start composition then cancel -> zero mutations, zero new history
            let undo_before = sess.history.undo_len();
            sess.set_selection(Selection::range(ByteOffset(1), ByteOffset(5)));
            sess.replace_and_mark_text_in_range(Some(1..3), "yu", Some(2..2), window, cx);
            sess.replace_text_in_range(None, "", window, cx);
            assert_eq!(sess.snapshot.text_string(), "A🙂Z");
            assert_eq!(sess.snapshot.rev, Revision(2));
            assert_eq!(sess.history.undo_len(), undo_before);
            assert_eq!(
                sess.selection,
                Selection::range(ByteOffset(1), ByteOffset(5))
            );
        });
    });
}

/// T03: Grapheme boundaries, inline footnote atomicity, cross-paragraph reverse selection,
/// literal U+FFFC preservation, and backspace + redo.
#[gpui_kit::test]
fn t03_grapheme_footnote_atomicity_and_cross_paragraph_selection(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let mut snap = SheetSnapshot::new(
        SheetId("t03".into()),
        GroupId("g1".into()),
        "中A🙂尾(fn)\n前\u{FFFC}后",
    );
    let fn_start = "中A🙂尾".len(); // 11
    let fn_end = fn_start + 4; // 15
    snap.objects.push(InlineObject {
        id: ObjectId("fn-1".into()),
        start: ByteOffset(fn_start),
        end: ByteOffset(fn_end),
        kind: ObjectKind::Footnote {
            body: SubDocument::new("海图"),
        },
    });

    let session = cx.new(|cx| EditorSession::new(snap, cx));
    let (_, vcx) = cx.add_window_view(|_, _| EditorView::new(session.clone(), 420.0));
    vcx.run_until_parked();
    vcx.update(|w, c| w.draw(c).clear(c));
    vcx.run_until_parked();

    vcx.update(|_, cx| {
        session.update(cx, |sess, _| {
            // Caret at end of footnote (byte 15), move_left jumps over entire (fn) to byte 11
            sess.set_selection(Selection::caret(ByteOffset(fn_end)));
            sess.move_left(false);
            assert_eq!(sess.selection.head, ByteOffset(fn_start));

            // move_right jumps over entire (fn) back to byte 15
            sess.move_right(false);
            assert_eq!(sess.selection.head, ByteOffset(fn_end));

            // Cross-paragraph reverse selection from paragraph 2 end back into paragraph 1
            let p2_end = sess.snapshot.len_bytes();
            sess.set_selection(Selection::range(ByteOffset(p2_end), ByteOffset(4)));
            assert!(sess.selection.is_reversed());
            assert_eq!(sess.selection.ordered_usize(), 4..p2_end);

            // Backspace right after (fn) deletes the entire footnote atomically, undo restores it
            sess.set_selection(Selection::caret(ByteOffset(fn_end)));
            assert!(sess.backspace());
            assert!(sess.snapshot.objects.is_empty());
            assert_eq!(sess.snapshot.text_string(), "中A🙂尾\n前\u{FFFC}后");

            assert!(sess.undo());
            assert_eq!(sess.snapshot.objects.len(), 1);
            assert_eq!(sess.snapshot.objects[0].start, ByteOffset(fn_start));

            // Literal U+FFFC in paragraph 2 is still ordinary text
            let proj = sess.projection();
            assert_eq!(proj.blocks.len(), 2);
            assert_eq!(proj.blocks[1].display_text, "前\u{FFFC}后");
            assert_eq!(proj.object_at_display(1, 3), None);
        });
    });
}

/// T04 (protocol & layout generation): Stale layout_generation rejects hit-tests;
/// footnote popover opens, edits body, commits in parent sheet's undo stack, and restores selection.
#[gpui_kit::test]
fn t04_stale_layout_generation_and_footnote_focus_roundtrip(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let mut snap = SheetSnapshot::new(
        SheetId("t04".into()),
        GroupId("g1".into()),
        "雨(fn)停\n第二段继续写。",
    );
    let fn_id = ObjectId("fn-t04".into());
    snap.objects.push(InlineObject {
        id: fn_id.clone(),
        start: ByteOffset(3),
        end: ByteOffset(7),
        kind: ObjectKind::Footnote {
            body: SubDocument::new("清晨"),
        },
    });

    let session = cx.new(|cx| EditorSession::new(snap, cx));
    let (view_handle, vcx) = cx.add_window_view(|_, _| EditorView::new(session.clone(), 420.0));
    vcx.run_until_parked();
    vcx.update(|w, c| w.draw(c).clear(c));
    vcx.run_until_parked();

    let gen1 = vcx.update(|_, cx| session.read(cx).hit_map.generation);
    assert!(gen1 >= 1);

    // Resize width -> triggers new layout generation
    vcx.update(|w, cx| {
        view_handle.update(cx, |v, cx| {
            v.editor_width_px = 300.0;
            cx.notify();
        });
        w.draw(cx).clear(cx);
    });
    vcx.run_until_parked();

    vcx.update(|_, cx| {
        session.update(cx, |sess, _| {
            let gen2 = sess.hit_map.generation;
            assert!(gen2 > gen1);
            // Hit-test using stale generation MUST be rejected
            let first_leaf = sess.hit_map.leaves.values().next().unwrap();
            let pt = first_leaf.position_for_index(0);
            assert!(sess.hit_test(gen1, pt).is_none());
            assert!(sess.hit_test(gen2, pt).is_some());

            // Open footnote, edit draft, commit -> updates object in same undo stack & restores selection
            assert!(sess.open_footnote(&fn_id));
            sess.active_footnote.as_mut().unwrap().draft_body = "雨后的清晨".to_string();
            sess.close_footnote(true);
            assert!(sess.active_footnote.is_none());
            assert_eq!(
                sess.selection,
                Selection::range(ByteOffset(3), ByteOffset(7))
            );

            match &sess.snapshot.object_by_id(&fn_id).unwrap().kind {
                ObjectKind::Footnote { body } => assert_eq!(body.source, "雨后的清晨"),
                _ => panic!("expected footnote"),
            }

            // Undo restores original footnote body
            assert!(sess.undo());
            match &sess.snapshot.object_by_id(&fn_id).unwrap().kind {
                ObjectKind::Footnote { body } => assert_eq!(body.source, "清晨"),
                _ => panic!("expected footnote"),
            }
        });
    });
}

/// Regression tests for:
/// 1. Left/Right without Shift collapsing selection strictly to start/end (both forward and reversed).
/// 2. Shift+Up/Down moving by visual wrapped lines inside a long paragraph.
/// 3. Heading folding hiding nested lower-level headings & body until next same/higher heading.
#[gpui_kit::test]
fn selection_collapse_visual_vertical_and_heading_folding(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let long_para = "这是一段用于测试自动折行的很长很长的中文段落，用来验证按住 Shift 加上下方向键时是按照显示行扩大或缩小选区，而不是整段跳到下一个逻辑段落。";
    let text = format!("# 第一章\n## 第一节\n{long_para}\n# 第二章\n尾声");
    let snap = SheetSnapshot::new(SheetId("nav-test".into()), GroupId("g1".into()), &text);

    // 1. Heading fold visibility logic
    let parsed = writer_core::parse_xl(&snap);
    let mut folded = std::collections::HashSet::new();
    folded.insert(0usize); // fold `# 第一章`
    let (vis, counts) =
        writer_ui::editor_element::compute_folded_visibility(&parsed.blocks, &folded);
    assert_eq!(vis, vec![true, false, false, true, true]);
    assert_eq!(counts.get(&0), Some(&2));

    let session = cx.new(|cx| EditorSession::new(snap, cx));
    let (_, vcx) = cx.add_window_view(|_, _| EditorView::new(session.clone(), 220.0));
    vcx.run_until_parked();
    vcx.update(|w, c| w.draw(c).clear(c));
    vcx.run_until_parked();

    vcx.update(|_, cx| {
        session.update(cx, |sess, _| {
            // 2. Left/Right selection collapse: forward selection [2..12)
            sess.set_selection(Selection::range(ByteOffset(2), ByteOffset(12)));
            sess.move_left(false);
            assert_eq!(sess.selection, Selection::caret(ByteOffset(2)));

            // Reversed selection [12..2): Left -> 2, Right -> 12
            sess.set_selection(Selection::range(ByteOffset(12), ByteOffset(2)));
            sess.move_left(false);
            assert_eq!(sess.selection, Selection::caret(ByteOffset(2)));

            sess.set_selection(Selection::range(ByteOffset(12), ByteOffset(2)));
            sess.move_right(false);
            assert_eq!(sess.selection, Selection::caret(ByteOffset(12)));

            // 3. Visual-line Shift+Down inside wrapped paragraph (block 2) stays inside block 2
            let para_start = text.find(long_para).unwrap();
            let para_end = para_start + long_para.len();
            sess.set_selection(Selection::caret(ByteOffset(para_start + 6)));
            sess.move_vertical(1, true);
            assert!(
                sess.selection.head.0 > para_start + 6 && sess.selection.head.0 < para_end,
                "Shift+Down on wrapped paragraph should advance by one visual line inside the paragraph, got {}",
                sess.selection.head.0
            );
            assert_eq!(sess.selection.anchor, ByteOffset(para_start + 6));
        });
    });
}

/// Regression test for `/` slash command picker:
/// 1. Typing `/` opens the picker; typing another character auto-dismisses it leaving `/a` intact.
/// 2. Typing `/` then selecting `MathEquation` replaces `/` with `$$$$` and places caret inside.
/// 3. Typing `/` then selecting `Table` replaces `/` with `(tbl)` + default 3x4 Table inline object.
#[gpui_kit::test]
fn slash_command_picker_open_dismiss_and_insert_elements(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let snap = SheetSnapshot::new(SheetId("slash-test".into()), GroupId("g1".into()), "Hello ");
    let session = cx.new(|cx| EditorSession::new(snap, cx));
    let (_, vcx) = cx.add_window_view(|_, _| EditorView::new(session.clone(), 420.0));
    vcx.run_until_parked();

    vcx.update(|window, cx| {
        session.update(cx, |sess, cx| {
            // Move to end of "Hello "
            let end = ByteOffset(sess.snapshot.len_bytes());
            sess.set_selection(Selection::caret(end));

            // 1. Type `/` -> slash_menu opens; continue typing "a" -> picker auto-dismisses, text is "Hello /a"
            sess.replace_text_in_range(None, "/", window, cx);
            assert!(sess.slash_menu.is_some());
            sess.replace_text_in_range(None, "a", window, cx);
            assert!(sess.slash_menu.is_none());
            assert_eq!(sess.snapshot.text_string(), "Hello /a");

            // 2. Type `\n` then `/` -> select MathEquation -> replaces `/` with `$$$$` with caret at middle
            sess.insert_newline();
            sess.replace_text_in_range(None, "/", window, cx);
            assert!(sess.slash_menu.is_some());
            assert!(
                sess.apply_slash_command(writer_ui::editor_session::SlashCommandKind::MathEquation)
            );
            assert!(sess.slash_menu.is_none());
            assert_eq!(sess.snapshot.text_string(), "Hello /a\n$$$$");
            assert_eq!(sess.selection.head, ByteOffset("Hello /a\n$$".len()));

            // 3. Move to end, type `\n` then `/` -> select Table -> replaces `/` with `(tbl)` + Table object
            let doc_end = ByteOffset(sess.snapshot.len_bytes());
            sess.set_selection(Selection::caret(doc_end));
            sess.insert_newline();
            sess.replace_text_in_range(None, "/", window, cx);
            assert!(sess.apply_slash_command(writer_ui::editor_session::SlashCommandKind::Table));
            assert_eq!(sess.snapshot.text_string(), "Hello /a\n$$$$\n(tbl)");
            assert_eq!(sess.snapshot.objects.len(), 1);
            assert!(matches!(
                sess.snapshot.objects[0].kind,
                ObjectKind::Table { .. }
            ));
        });
    });
}

/// Regression test for multi-level ordered/unordered lists & sublist folding:
/// 1. Parses multi-level `- `, `* `, `1. ` with spaces and tabs into normalized indent levels.
/// 2. `has_sublist` identifies parent items that have deeper child list items underneath.
/// 3. Folding a level-0 list item hides all nested level-1 & level-2 sub-items until next sibling or paragraph.
/// 4. Folding a level-1 sub-item hides only its level-2 children while keeping sibling level-1 items visible.
#[gpui_kit::test]
fn multilevel_list_rendering_and_sublist_folding(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let text = "\
# Outline
- Top Bullet
  - Child Bullet A
    1. Grandchild Ordered 1
    2. Grandchild Ordered 2
  - Child Bullet B
- Second Top Bullet
1. Ordered Root
\t1. Tab-Indented Child
Plain paragraph";

    let snap = SheetSnapshot::new(SheetId("list-test".into()), GroupId("g1".into()), text);
    let parsed = writer_core::parse_xl(&snap);
    assert_eq!(parsed.blocks.len(), 10);

    // Verify indent normalization (2 spaces = 2, 4 spaces = 4, 1 tab = 2)
    assert_eq!(
        writer_ui::editor_element::list_item_indent(&parsed.blocks[1].kind),
        Some(0)
    );
    assert_eq!(
        writer_ui::editor_element::list_item_indent(&parsed.blocks[2].kind),
        Some(2)
    );
    assert_eq!(
        writer_ui::editor_element::list_item_indent(&parsed.blocks[3].kind),
        Some(4)
    );
    assert_eq!(
        writer_ui::editor_element::list_item_indent(&parsed.blocks[8].kind),
        Some(2)
    );

    // Verify has_sublist detection
    assert!(writer_ui::editor_element::has_sublist(&parsed.blocks, 1));
    assert!(writer_ui::editor_element::has_sublist(&parsed.blocks, 2));
    assert!(!writer_ui::editor_element::has_sublist(&parsed.blocks, 3));
    assert!(!writer_ui::editor_element::has_sublist(&parsed.blocks, 5));
    assert!(!writer_ui::editor_element::has_sublist(&parsed.blocks, 6));
    assert!(writer_ui::editor_element::has_sublist(&parsed.blocks, 7));

    // Fold level-0 `- Top Bullet` (idx 1) -> hides idx 2, 3, 4, 5 (4 items), keeps idx 6+ visible
    let mut folded = std::collections::HashSet::new();
    folded.insert(1usize);
    let (vis, counts) =
        writer_ui::editor_element::compute_folded_visibility(&parsed.blocks, &folded);
    assert_eq!(
        vis,
        vec![
            true, true, false, false, false, false, true, true, true, true
        ]
    );
    assert_eq!(counts.get(&1), Some(&4));

    // Fold level-1 `  - Child Bullet A` (idx 2) -> hides only idx 3, 4 (2 items); idx 5 remains visible
    folded.clear();
    folded.insert(2usize);
    let (vis2, counts2) =
        writer_ui::editor_element::compute_folded_visibility(&parsed.blocks, &folded);
    assert_eq!(
        vis2,
        vec![true, true, true, false, false, true, true, true, true, true]
    );
    assert_eq!(counts2.get(&2), Some(&2));

    // Render EditorView with folded sublist to ensure GPUI layout & hit-map succeed cleanly
    let session = cx.new(|cx| EditorSession::new(snap, cx));
    let (view_handle, vcx) = cx.add_window_view(|_, _| EditorView::new(session.clone(), 420.0));
    vcx.run_until_parked();
    vcx.update(|w, cx| {
        view_handle.update(cx, |v, cx| {
            v.toggle_heading_fold(1);
            cx.notify();
        });
        w.draw(cx).clear(cx);
    });
    vcx.run_until_parked();
    let leaves_count = vcx.update(|_, cx| session.read(cx).hit_map.leaves.len());
    // 10 total blocks - 4 folded blocks = 6 rendered leaves
    assert_eq!(leaves_count, 6);
}
