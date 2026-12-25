use gpui_kit::{
    AppContext, EntityInputHandler, ExternalPaths, FileDropEvent, InputEvent, TestAppContext,
    point, px,
};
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

            // Open footnote, edit draft, commit -> updates object in same undo stack & places caret AFTER footnote (B02 / 9.1)
            assert!(sess.open_footnote(&fn_id));
            sess.active_footnote.as_mut().unwrap().draft_body = "雨后的清晨".to_string();
            sess.close_footnote(true);
            assert!(sess.active_footnote.is_none());
            assert_eq!(sess.selection, Selection::caret(ByteOffset(7)));

            match &sess.snapshot.object_by_id(&fn_id).unwrap().kind {
                ObjectKind::Footnote { body } => assert_eq!(body.source, "雨后的清晨"),
                _ => panic!("expected footnote"),
            }

            // Re-open footnote, edit draft, Esc cancel -> leaves footnote selected and parent unchanged
            assert!(sess.open_footnote(&fn_id));
            sess.active_footnote.as_mut().unwrap().draft_body = "丢弃的草稿".to_string();
            sess.close_footnote(false);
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
/// 3. Typing `/` then selecting `Table` replaces `/` with `(tbl)` + a compact 2x2 table.
#[gpui_kit::test]
fn slash_command_picker_open_dismiss_and_insert_elements(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    assert_eq!(
        writer_ui::editor_session::SlashCommandKind::ALL,
        [
            writer_ui::editor_session::SlashCommandKind::Table,
            writer_ui::editor_session::SlashCommandKind::CodeBlock,
            writer_ui::editor_session::SlashCommandKind::MathEquation,
            writer_ui::editor_session::SlashCommandKind::Image,
            writer_ui::editor_session::SlashCommandKind::Footnote,
            writer_ui::editor_session::SlashCommandKind::Annotation,
            writer_ui::editor_session::SlashCommandKind::Toc,
            writer_ui::editor_session::SlashCommandKind::Date,
        ]
    );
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
            if let ObjectKind::Table { rows, .. } = &sess.snapshot.objects[0].kind {
                assert_eq!((rows.len(), rows[0].len()), (2, 2));
            }

            // 4. Close table popover, move to end, type `\n` then `/` -> select Date -> inserts YYYY-MM-DD
            sess.close_table(true);
            let doc_end = ByteOffset(sess.snapshot.len_bytes());
            sess.set_selection(Selection::caret(doc_end));
            sess.insert_newline();
            let before = sess.snapshot.text_string();
            sess.replace_text_in_range(None, "/", window, cx);
            assert!(sess.slash_menu.is_some());
            assert!(sess.apply_slash_command(writer_ui::editor_session::SlashCommandKind::Date));
            assert!(sess.slash_menu.is_none());
            let after = sess.snapshot.text_string();
            let inserted = after.strip_prefix(&before).unwrap_or("");
            assert_eq!(inserted.len(), 10);
            assert_eq!(&inserted[4..5], "-");
            assert_eq!(&inserted[7..8], "-");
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

/// Regression test for fenced CodeBlock parsing, multi-language syntax highlighting
/// (`syntect` + `two-face`), programming font resolution, and GPUI layout rendering.
#[gpui_kit::test]
fn fenced_code_block_syntax_highlighting_and_rendering(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let src = "\
# Code Showcase
```rust
// Rust sample
fn add(a: i32, b: i32) -> i32 {
    let msg = \"ok\";
    a + b
}
```
```python
def greet(name: str) -> str:
    return f\"Hello {name}\"
```
After code.";

    let snap = SheetSnapshot::new(SheetId("code-test".into()), GroupId("g1".into()), src);
    let parsed = writer_core::parse_xl(&snap);

    // Verify FenceOpen / Body / FenceClose classification
    assert!(matches!(
        &parsed.blocks[1].kind,
        writer_core::BlockKind::CodeBlock {
            fence_lang,
            role: writer_core::CodeLineRole::FenceOpen
        } if fence_lang == "rust"
    ));
    assert!(matches!(
        &parsed.blocks[3].kind,
        writer_core::BlockKind::CodeBlock {
            fence_lang,
            role: writer_core::CodeLineRole::Body
        } if fence_lang == "rust"
    ));
    assert!(matches!(
        &parsed.blocks[7].kind,
        writer_core::BlockKind::CodeBlock {
            role: writer_core::CodeLineRole::FenceClose,
            ..
        }
    ));
    assert!(matches!(
        &parsed.blocks[8].kind,
        writer_core::BlockKind::CodeBlock {
            fence_lang,
            role: writer_core::CodeLineRole::FenceOpen
        } if fence_lang == "python"
    ));
    assert_eq!(
        parsed.blocks.last().unwrap().kind,
        writer_core::BlockKind::Paragraph
    );

    // Verify Tree-sitter handles mainstream languages directly and syntect handles fallback languages
    for lang in [
        "rust", "py", "ts", "tsx", "go", "cpp", "java", "sql", "json", "bash", "toml", "yaml",
    ] {
        assert_eq!(
            writer_ui::code_highlight::backend_for_language(lang),
            writer_ui::code_highlight::HighlightBackend::TreeSitter,
            "expected Tree-sitter backend for language '{lang}'"
        );
    }
    assert!(writer_ui::code_highlight::supports_language("ruby"));

    let rust_tokens = writer_ui::code_highlight::highlight_code_lines_styled(
        "rust",
        &[
            "// Rust sample",
            "fn add(a: i32, b: i32) -> i32 {",
            "    let msg = \"ok\";",
        ],
        true,
    );
    assert_eq!(rust_tokens.len(), 3);
    assert!(
        !rust_tokens[0].is_empty() && rust_tokens[0].iter().any(|t| t.color.is_some()),
        "expected highlighted comment token"
    );
    assert!(
        rust_tokens[1].len() >= 3 && rust_tokens[1].iter().any(|t| t.color.is_some()),
        "expected multiple Tree-sitter syntax tokens on Rust fn signature, got {:?}",
        rust_tokens[1]
    );
    assert!(
        rust_tokens[2].len() >= 2 && rust_tokens[2].iter().any(|t| t.color.is_some()),
        "expected Tree-sitter tokens on let/string line"
    );

    // Verify programming font resolves to a non-empty family
    assert!(!writer_ui::code_highlight::resolve_code_font_family().is_empty());

    // Preview keeps every body leaf but omits both sets of fences.
    let session = cx.new(|cx| EditorSession::new(snap, cx));
    let (_, vcx) = cx.add_window_view(|_, _| EditorView::new(session.clone(), 520.0));
    vcx.run_until_parked();
    vcx.update(|w, c| w.draw(c).clear(c));
    vcx.run_until_parked();

    vcx.update(|_, cx| {
        let leaves = &session.read(cx).hit_map.leaves;
        for block in &parsed.blocks {
            let fence = matches!(
                block.kind,
                writer_core::BlockKind::CodeBlock {
                    role: writer_core::CodeLineRole::FenceOpen
                        | writer_core::CodeLineRole::FenceClose,
                    ..
                }
            );
            assert_eq!(
                leaves.contains_key(&(1000 + block.block_index as u64)),
                !fence
            );
        }
    });
}

/// Regression test for IDE-style editing inside fenced CodeBlocks:
/// 1. Auto-pair `{` -> `{}` with caret inside.
/// 2. Enter between `{|}` splits into `{\n  |\n}` with 2-space indent.
/// 3. Enter after Python `def foo():` auto-indents 2 spaces.
/// 4. Typing `}` on an indented line auto-dedents 2 spaces.
/// 5. Typing `/` inside a CodeBlock stays literal (does not open Markdown slash menu).
#[gpui_kit::test]
fn code_block_ide_auto_indent_and_bracket_pairing(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        writer_ui::editor_element::init_editor_keybindings(cx);
    });
    let snap = SheetSnapshot::new(
        SheetId("ide-code".into()),
        GroupId("g1".into()),
        "```rust\nfn main() \n```\n```python\ndef hi():\n```",
    );
    let session = cx.new(|cx| EditorSession::new(snap, cx));
    let (_, vcx) = cx.add_window_view(|_, _| EditorView::new(session.clone(), 420.0));
    vcx.run_until_parked();

    vcx.update(|window, cx| {
        session.update(cx, |sess, cx| {
            // 1. Place caret at end of `fn main() `, type `{` -> auto-closes to `{}` with caret between
            let pos = sess.snapshot.text_string().find("fn main() ").unwrap() + "fn main() ".len();
            sess.set_selection(Selection::caret(ByteOffset(pos)));
            sess.replace_text_in_range(None, "{", window, cx);
            assert!(sess.snapshot.text_string().contains("fn main() {}"));
            assert_eq!(sess.selection.head, ByteOffset(pos + 1));

            // 2. Press Enter between `{|}` -> splits into `{\n  |\n}` with 2-space indent
            assert!(sess.insert_newline());
            assert!(sess.snapshot.text_string().contains("fn main() {\n  \n}"));
            assert_eq!(sess.selection.head, ByteOffset(pos + 1 + 3)); // `\n  `

            // 3. Typing `/` inside code block does NOT open slash picker (stays literal `//`)
            sess.replace_text_in_range(None, "/", window, cx);
            assert!(sess.slash_menu.is_none());

            // 4. Typing `}` on a 2-space indented empty line auto-dedents to column 0
            assert!(sess.insert_newline()); // stays at 2-space indent
            sess.replace_text_in_range(None, "}", window, cx);
            assert!(sess.snapshot.text_string().contains("\n  /\n}\n}"));

            // 5. Enter after Python `def hi():` auto-indents 2 spaces
            let py_end = sess.snapshot.text_string().find("def hi():").unwrap() + "def hi():".len();
            sess.set_selection(Selection::caret(ByteOffset(py_end)));
            assert!(sess.insert_newline());
            assert!(sess.snapshot.text_string().contains("def hi():\n  \n```"));
        });
    });
}

/// Real key dispatch, hierarchy constraints and visual marker projection.
#[gpui_kit::test]
fn list_body_projection_and_tab_hierarchy_constraint(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        writer_ui::editor_element::init_editor_keybindings(cx);
    });
    let snap = SheetSnapshot::new(
        SheetId("list-tab".into()),
        GroupId("g1".into()),
        "- First\n- Second\n- Third",
    );
    let session = cx.new(|cx| EditorSession::new(snap, cx));
    let (_, vcx) = cx.add_window_view(|_, _| EditorView::new(session.clone(), 420.0));
    vcx.run_until_parked();

    // Focus the editor and verify actual GPUI keystroke dispatch ("tab" and "shift-tab")
    // reaches EditorView's action handler instead of being stolen by Root focus traversal.
    vcx.update(|window, cx| {
        let fh = session.read(cx).focus_handle.clone();
        window.focus(&fh, cx);
        session.update(cx, |sess, _| {
            let second_pos = sess.snapshot.text_string().find("Second").unwrap();
            sess.set_selection(Selection::caret(ByteOffset(second_pos)));
        });
    });
    vcx.simulate_keystrokes("tab");
    vcx.run_until_parked();
    assert_eq!(
        vcx.update(|_, cx| session.read(cx).snapshot.text_string()),
        "- First\n  - Second\n- Third"
    );
    vcx.update(|w, c| {
        w.draw(c).clear(c);
        let editor = session.read(c);
        let projection = editor.projection();
        assert_eq!(projection.blocks[0].display_text, "First");
        assert_eq!(projection.blocks[1].display_text, "Second");
        assert_eq!(projection.blocks[2].display_text, "Third");
        let left = |i: usize| {
            editor.hit_map.leaves[&projection.blocks[i].leaf_key]
                .bounds()
                .left()
        };
        assert_eq!(left(0), left(2));
        assert_eq!(left(1) - left(0), gpui_kit::px(18.));
    });
    vcx.simulate_keystrokes("shift-tab");
    vcx.run_until_parked();
    assert_eq!(
        vcx.update(|_, cx| session.read(cx).snapshot.text_string()),
        "- First\n- Second\n- Third"
    );

    vcx.update(|_, cx| {
        session.update(cx, |sess, _| {
            // 1. Caret on `- First` (line 0): Tab MUST NOT indent (no parent list item above)
            sess.set_selection(Selection::caret(ByteOffset(4)));
            assert!(!sess.indent_current_line(false));
            assert_eq!(sess.snapshot.text_string(), "- First\n- Second\n- Third");

            // 2. Caret on `- Second`: Tab once -> level 1 (`  - Second`)
            let second_pos = sess.snapshot.text_string().find("Second").unwrap();
            sess.set_selection(Selection::caret(ByteOffset(second_pos)));
            assert!(sess.indent_current_line(false));
            assert_eq!(sess.snapshot.text_string(), "- First\n  - Second\n- Third");

            // 3. Another Tab on `  - Second` MUST be rejected (cannot jump from level 0 parent to level 2)
            assert!(!sess.indent_current_line(false));
            assert_eq!(sess.snapshot.text_string(), "- First\n  - Second\n- Third");

            // 4. Caret on `- Third` (whose parent above is now level 1 `  - Second`):
            //    can Tab to level 1, then Tab to level 2, then a 3rd Tab is rejected!
            let third_pos = sess.snapshot.text_string().find("Third").unwrap();
            sess.set_selection(Selection::caret(ByteOffset(third_pos)));
            assert!(sess.indent_current_line(false));
            assert_eq!(
                sess.snapshot.text_string(),
                "- First\n  - Second\n  - Third"
            );
            assert!(sess.indent_current_line(false));
            assert_eq!(
                sess.snapshot.text_string(),
                "- First\n  - Second\n    - Third"
            );
            assert!(!sess.indent_current_line(false));
            assert_eq!(
                sess.snapshot.text_string(),
                "- First\n  - Second\n    - Third"
            );

            // 5. Shift+Tab outdents level 2 -> level 1 -> level 0 -> no-op
            assert!(sess.indent_current_line(true));
            assert_eq!(
                sess.snapshot.text_string(),
                "- First\n  - Second\n  - Third"
            );
            assert!(sess.indent_current_line(true));
            assert_eq!(sess.snapshot.text_string(), "- First\n  - Second\n- Third");
            assert!(!sess.indent_current_line(true));
        });
    });
}

/// Regression test for preview-mode rendering of Math Equations (`$$...$$`) and Images (`![alt](src)`):
/// 1. LaTeX parser converts fractions, square roots, Greek symbols, superscripts/subscripts cleanly.
/// 2. Image parser extracts alt text and path from `![alt](src)`.
/// 3. The formula keeps its navigation geometry in preview and expands to source for editing.
///    Images retain their separate preview cards.
#[gpui_kit::test]
fn math_and_image_preview_mode_toggles_with_edit_state(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        writer_ui::editor_element::init_editor_keybindings(cx);
    });

    // 1. LaTeX preview parsing
    let nodes = writer_ui::preview::parse_latex_preview(r"E = mc^2 + \frac{\alpha}{\sqrt{x_1}}");
    assert!(matches!(&nodes[0], writer_ui::preview::MathNode::Text(t) if t.contains("mc²")));
    assert!(matches!(
        &nodes[1],
        writer_ui::preview::MathNode::Frac { num, den } if num == "α" && den == "√(x₁)"
    ));

    // 2. Markdown image parsing
    let img = writer_ui::preview::parse_markdown_image_line("![Sunset](/tmp/nonexistent.png)")
        .expect("should parse markdown image line");
    assert_eq!(img.alt, "Sunset");
    assert_eq!(img.src, "/tmp/nonexistent.png");

    // 3. Preview vs Edit mode leaf toggling in EditorView
    let src = "Intro\n$$E = mc^2$$\n![Demo](/tmp/nonexistent.png)\nOutro";
    let snap = SheetSnapshot::new(SheetId("prev-test".into()), GroupId("g1".into()), src);
    let session = cx.new(|cx| EditorSession::new(snap, cx));
    let (_, vcx) = cx.add_window_view(|_, _| EditorView::new(session.clone(), 460.0));
    vcx.run_until_parked();

    // Keep math as a three-byte GPUI atom to support arrow navigation;
    // the image still has a separate card without a text leaf.
    vcx.update(|w, c| w.draw(c).clear(c));
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        let s = session.read(cx);
        assert_eq!(s.hit_map.leaves.len(), 3);
        assert_eq!(s.hit_map.leaves[&1001].len(), '\u{fffc}'.len_utf8());
        assert!(!s.hit_map.leaves.contains_key(&1002));
    });

    // Move caret into `$$E = mc^2$$`: block 1 switches to raw editable text -> 3 text leaves.
    let math_pos = src.find("E = mc^2").unwrap();
    vcx.update(|w, cx| {
        session.update(cx, |sess, cx| {
            sess.set_selection(Selection::caret(ByteOffset(math_pos)));
            cx.notify();
        });
        w.draw(cx).clear(cx);
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        let s = session.read(cx);
        assert_eq!(s.hit_map.leaves.len(), 3);
        assert_eq!(s.hit_map.leaves[&1001].len(), "$$E = mc^2$$".len());
    });
}

/// Regression test for drag-and-drop image insertion at a specific line:
/// 1. `is_image_path` filters image files and ignores non-image files.
/// 2. `drop_target_block_for_point` maps Y coordinates to exact target line indices.
/// 3. `insert_images_at_block` inserts `![stem](path)` at the target line and moves caret off the
///    image line so it renders in Preview mode immediately.
#[gpui_kit::test]
fn drag_drop_image_inserts_at_target_line(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        writer_ui::editor_element::init_editor_keybindings(cx);
    });

    assert!(writer_ui::preview::is_image_path(std::path::Path::new(
        "/tmp/photo.png"
    )));
    assert!(writer_ui::preview::is_image_path(std::path::Path::new(
        "/tmp/banner.WEBP"
    )));
    assert!(!writer_ui::preview::is_image_path(std::path::Path::new(
        "/tmp/readme.txt"
    )));
    assert!(writer_ui::preview::is_dotlottie_path(std::path::Path::new(
        "/tmp/diagram.lottie"
    )));

    let snap = SheetSnapshot::new(
        SheetId("drop-img".into()),
        GroupId("g1".into()),
        "Line 0\nLine 1\nLine 2",
    );
    let session = cx.new(|cx| EditorSession::new(snap, cx));
    let (_, vcx) = cx.add_window_view(|_, _| EditorView::new(session.clone(), 460.0));
    vcx.run_until_parked();
    vcx.update(|w, c| w.draw(c).clear(c));
    vcx.run_until_parked();

    vcx.update(|_, cx| {
        session.update(cx, |sess, _| {
            // Find the Y coordinate of Line 1 and verify drop_target_block_for_point targets block 1 or 2
            let proj = sess.projection();
            let line1_bounds = sess.hit_map.leaves[&proj.blocks[1].leaf_key].bounds();
            let above_mid = gpui_kit::Point::new(
                line1_bounds.origin.x,
                line1_bounds.origin.y + gpui_kit::px(1.0),
            );
            assert_eq!(sess.drop_target_block_for_point(above_mid), 1);

            let below_mid = gpui_kit::Point::new(
                line1_bounds.origin.x,
                line1_bounds.origin.y + line1_bounds.size.height - gpui_kit::px(1.0),
            );
            assert_eq!(sess.drop_target_block_for_point(below_mid), 2);

            // Drop one image, one dotLottie asset, and one ignored non-image at block 1
            // (between Line 0 and Line 1).
            let ok = sess.insert_images_at_block(
                1,
                &[
                    std::path::PathBuf::from("/tmp/diagram.png"),
                    std::path::PathBuf::from("/tmp/animation.lottie"),
                    std::path::PathBuf::from("/tmp/notes.txt"),
                ],
            );
            assert!(ok);
            assert_eq!(
                sess.snapshot.text_string(),
                "Line 0\n![diagram](/tmp/diagram.png)\n![animation](/tmp/animation.lottie)\nLine 1\nLine 2"
            );

            // Caret is placed on `Line 1`, so the newly dropped image line is NOT being edited
            // and will render in Preview mode immediately.
            let line1_start = sess.snapshot.text_string().find("Line 1").unwrap();
            assert_eq!(sess.selection.head, ByteOffset(line1_start));
        });
    });
}

/// Exercise the platform file-drop path itself, rather than only the session helper.
/// A `.lottie` archive must arrive as `ExternalPaths`, be accepted by the editor root,
/// and become a Markdown image-like source line.
#[gpui_kit::test]
fn platform_drop_accepts_dotlottie_archive(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        writer_ui::editor_element::init_editor_keybindings(cx);
    });
    let snap = SheetSnapshot::new(SheetId("drop-lottie".into()), GroupId("g1".into()), "Intro");
    let session = cx.new(|cx| EditorSession::new(snap, cx));
    let (_, vcx) = cx.add_window_view(|_, _| EditorView::new(session.clone(), 460.0));
    vcx.run_until_parked();
    vcx.update(|w, c| w.draw(c).clear(c));
    vcx.run_until_parked();

    let position = point(px(24.0), px(24.0));
    vcx.update(|window, cx| {
        window.dispatch_event(
            FileDropEvent::Entered {
                position,
                paths: ExternalPaths(
                    [std::path::PathBuf::from("/tmp/animation.lottie")]
                        .into_iter()
                        .collect(),
                ),
            }
            .to_platform_input(),
            cx,
        );
        window.dispatch_event(FileDropEvent::Submit { position }.to_platform_input(), cx);
        assert_eq!(
            session.read(cx).snapshot.text_string(),
            "![animation](/tmp/animation.lottie)\nIntro"
        );
    });
}

/// P0 Regression B02 + B03 + B04:
/// - B02: Typing into open footnote popover routes text ONLY to `draft_body` (never leaks to parent sheet).
/// - B03: Explicit-range IME cancellation `replace_text_in_range(marked_range, "")` restores original text with 0 undo history.
/// - B04: Ctrl+A -> Ctrl+B wraps selection by boundary insertion without deleting inline objects.
#[gpui_kit::test]
fn p0_b02_b03_b04_footnote_isolation_ime_cancel_and_bold_preserves_objects(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        writer_ui::editor_element::init_editor_keybindings(cx);
    });

    // B03: Explicit marked-range cancellation (`review_cancel.rs` probe)
    let snap_b03 = SheetSnapshot::new(SheetId("b03".into()), GroupId("g1".into()), "ABC");
    let sess_b03 = cx.new(|cx| EditorSession::new(snap_b03, cx));
    let (_, vcx_b03) = cx.add_window_view(|_, _| EditorView::new(sess_b03.clone(), 420.0));
    vcx_b03.run_until_parked();
    vcx_b03.update(|w, c| {
        sess_b03.update(c, |s, c| {
            s.set_selection(Selection::caret(ByteOffset(1)));
            s.replace_and_mark_text_in_range(None, "ni", Some(2..2), w, c);
            let mark = s.marked_text_range(w, c);
            assert_eq!(mark, Some(1..3));
            s.replace_text_in_range(mark, "", w, c);
            assert_eq!(
                (s.snapshot.text_string(), s.history.undo_len()),
                ("ABC".into(), 0)
            );
        });
    });

    // B02 + B04: Sheet with footnote
    let mut snap = SheetSnapshot::new(
        SheetId("b02-b04".into()),
        GroupId("g1".into()),
        "正文(fn)结尾",
    );
    let fn_id = ObjectId("fn-p0".into());
    let fn_start = "正文".len();
    snap.objects.push(InlineObject {
        id: fn_id.clone(),
        start: ByteOffset(fn_start),
        end: ByteOffset(fn_start + 4),
        kind: ObjectKind::Footnote {
            body: SubDocument::new("旧注"),
        },
    });
    let session = cx.new(|cx| EditorSession::new(snap, cx));
    let (_, vcx) = cx.add_window_view(|_, _| EditorView::new(session.clone(), 420.0));
    vcx.run_until_parked();

    vcx.update(|w, c| {
        session.update(c, |s, c| {
            // B02: Open footnote and send text via EntityInputHandler -> goes ONLY to draft_body
            assert!(s.open_footnote(&fn_id));
            s.replace_text_in_range(None, "ab", w, c);
            assert_eq!(s.active_footnote.as_ref().unwrap().draft_body, "旧注ab");
            assert_eq!(s.snapshot.text_string(), "正文(fn)结尾");
            // Cancel with Esc -> parent sheet untouched, footnote object still intact
            s.close_footnote(false);
            assert_eq!(s.snapshot.text_string(), "正文(fn)结尾");
            assert_eq!(s.snapshot.objects.len(), 1);

            // B04: Select all -> Bold -> wraps with `**...**` AND preserves footnote object relocated by +2 bytes!
            let len = s.snapshot.len_bytes();
            s.set_selection(Selection::range(ByteOffset(0), ByteOffset(len)));
            assert!(s.toggle_inline_wrapper("**", "**", "toggle bold"));
            assert_eq!(s.snapshot.text_string(), "**正文(fn)结尾**");
            assert_eq!(s.snapshot.objects.len(), 1);
            assert_eq!(s.snapshot.objects[0].start, ByteOffset(fn_start + 2));
            assert_eq!(s.snapshot.objects[0].end, ByteOffset(fn_start + 6));

            // Toggle bold off -> unwraps AND preserves footnote object back at original offset!
            assert!(s.toggle_inline_wrapper("**", "**", "toggle bold"));
            assert_eq!(s.snapshot.text_string(), "正文(fn)结尾");
            assert_eq!(s.snapshot.objects.len(), 1);
            assert_eq!(s.snapshot.objects[0].start, ByteOffset(fn_start));
        });
    });
}

/// P0 Regression B05 + B12:
/// - B05: Split-view editing on the same sheet shares unified chronological undo/redo history so
///   Left inserts 'x' ("abx"), Right inserts 'y' ("yabx"), Left Ctrl+Z -> "abx" (never "yax" losing 'b').
/// - B12: Pressing `ctrl-shift-b` inside focused `EditorView` does NOT fire `Ctrl+B` bold (`****`).
#[gpui_kit::test]
fn p0_b05_b12_split_shared_undo_and_exact_shortcut_modifiers(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        writer_ui::editor_element::init_editor_keybindings(cx);
    });

    let snap = SheetSnapshot::new(SheetId("b05".into()), GroupId("g1".into()), "ab");
    let sess_left = cx.new(|cx| EditorSession::new(snap.clone(), cx));
    let sess_right = cx.new(|cx| EditorSession::new(snap, cx));
    let (_, vcx) = cx.add_window_view(|_, _| EditorView::new(sess_left.clone(), 420.0));
    vcx.run_until_parked();

    // B12: Focus editor with caret between 'a' and 'b', send ctrl-shift-b -> MUST NOT insert `****`!
    vcx.update(|window, cx| {
        let fh = sess_left.read(cx).focus_handle.clone();
        window.focus(&fh, cx);
        sess_left.update(cx, |s, _| {
            s.set_selection(Selection::caret(ByteOffset(1)));
        });
    });
    vcx.simulate_keystrokes("ctrl-shift-b");
    vcx.run_until_parked();
    assert_eq!(
        vcx.update(|_, cx| sess_left.read(cx).snapshot.text_string()),
        "ab"
    );

    // B05: Left appends 'x' -> sync -> Right prepends 'y' -> sync -> Left Undo twice -> Redo twice
    vcx.update(|_, cx| {
        let (tx1, snap1, hist1) = sess_left.update(cx, |s, _| {
            s.set_selection(Selection::caret(ByteOffset(2)));
            assert!(s.insert_text_plain("x", "type x"));
            (
                s.last_tx.take().unwrap(),
                s.snapshot.clone(),
                s.history.clone(),
            )
        });
        sess_right.update(cx, |r, _| r.apply_peer_sync(snap1, hist1, &tx1));
        assert_eq!(sess_right.read(cx).snapshot.text_string(), "abx");

        let (tx2, snap2, hist2) = sess_right.update(cx, |r, _| {
            r.set_selection(Selection::caret(ByteOffset(0)));
            assert!(r.insert_text_plain("y", "type y"));
            (
                r.last_tx.take().unwrap(),
                r.snapshot.clone(),
                r.history.clone(),
            )
        });
        sess_left.update(cx, |l, _| l.apply_peer_sync(snap2, hist2, &tx2));
        assert_eq!(sess_left.read(cx).snapshot.text_string(), "yabx");

        assert!(sess_left.update(cx, |l, _| l.undo()));
        assert_eq!(sess_left.read(cx).snapshot.text_string(), "abx");
        assert!(sess_left.update(cx, |l, _| l.undo()));
        assert_eq!(sess_left.read(cx).snapshot.text_string(), "ab");
        assert!(sess_left.update(cx, |l, _| l.redo()));
        assert_eq!(sess_left.read(cx).snapshot.text_string(), "abx");
        assert!(sess_left.update(cx, |l, _| l.redo()));
        assert_eq!(sess_left.read(cx).snapshot.text_string(), "yabx");
    });
}

/// Regression test for Batch A2 (E07 multi-line Tab indent/outdent, O02 internal heading jump,
/// O04 interactive table editor popover with undoable commit).
#[gpui_kit::test]
fn batch_a2_multiline_indent_table_editor_and_internal_link_jump(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let snap = SheetSnapshot::new(
        SheetId("a2".into()),
        GroupId("g1".into()),
        "# Intro\nSee [Details]\nline1\nline2\n## Details\nBody",
    );
    let session = cx.new(|cx| EditorSession::new(snap, cx));
    let (_, vcx) = cx.add_window_view(|_, _| EditorView::new(session.clone(), 420.0));
    vcx.run_until_parked();

    vcx.update(|window, cx| {
        session.update(cx, |sess, cx| {
            // 1. O02: Internal link jump to matching heading
            assert!(sess.jump_to_internal_heading("Details"));
            let details_off = sess.snapshot.text_string().find("## Details").unwrap();
            assert_eq!(sess.selection.head, ByteOffset(details_off));

            // 2. E07: Multi-line selection indent & outdent
            let l1 = sess.snapshot.text_string().find("line1").unwrap();
            let l2_end = sess.snapshot.text_string().find("line2").unwrap() + 5;
            sess.set_selection(Selection::range(ByteOffset(l1), ByteOffset(l2_end)));
            assert!(sess.indent_current_line(false));
            assert!(sess.snapshot.text_string().contains("  line1\n  line2"));
            assert!(sess.indent_current_line(true));
            assert!(sess.snapshot.text_string().contains("\nline1\nline2\n"));

            // 3. O04: Slash Table opens interactive table editor; typing updates cell & commits undoably
            let end = sess.snapshot.len_bytes();
            sess.set_selection(Selection::caret(ByteOffset(end)));
            sess.replace_text_in_range(None, "/", window, cx);
            assert!(sess.apply_slash_command(writer_ui::editor_session::SlashCommandKind::Table));
            assert!(sess.active_table.is_some());
            sess.replace_text_in_range(None, "Revenue", window, cx);
            sess.table_move_cell(0, 1);
            sess.replace_text_in_range(None, "42", window, cx);
            sess.close_table(true);
            assert!(sess.active_table.is_none());

            let tbl_obj = sess
                .snapshot
                .objects
                .iter()
                .find(|o| matches!(o.kind, writer_core::ObjectKind::Table { .. }))
                .expect("table object exists");
            if let writer_core::ObjectKind::Table { rows, .. } = &tbl_obj.kind {
                assert_eq!(rows[0][0].text, "Revenue");
                assert!(!rows[0][0].is_placeholder);
                assert_eq!(rows[0][1].text, "42");
            }
            // Undo reverts table edit cleanly
            assert!(sess.undo());
            let tbl_reverted = sess
                .snapshot
                .objects
                .iter()
                .find(|o| matches!(o.kind, writer_core::ObjectKind::Table { .. }))
                .unwrap();
            if let writer_core::ObjectKind::Table { rows, .. } = &tbl_reverted.kind {
                assert!(rows[0][0].is_placeholder);
            }
        });
    });
}

/// Verify Continuous Group Stream: neighboring sheets render seamlessly above/below the active
/// sheet, and pressing Up/Down/Left/Right at sheet boundaries triggers seamless transitions.
#[gpui_kit::test]
fn continuous_group_stream_renders_neighbors_and_crosses_boundaries(cx: &mut TestAppContext) {
    use std::cell::RefCell;
    use std::rc::Rc;
    use writer_ui::editor_element::ContinuousSheetItem;

    cx.update(gpui_kit::init);
    let s1 = SheetId("day-1".into());
    let s2 = SheetId("day-2".into());
    let s3 = SheetId("day-3".into());
    let snap2 = SheetSnapshot::new(s2.clone(), GroupId("daily".into()), "# Day 2\nMiddle");
    let session = cx.new(|cx| EditorSession::new(snap2, cx));
    let transitions: Rc<RefCell<Vec<(SheetId, bool)>>> = Rc::new(RefCell::new(Vec::new()));
    let transitions_cb = transitions.clone();

    let (view, vcx) = cx.add_window_view(|_, _| {
        let mut ev = EditorView::new(session.clone(), 420.0);
        ev.set_stream_sheets(vec![
            ContinuousSheetItem {
                id: s1.clone(),
                title: "Day 1".into(),
                source: "# Day 1\nMorning tasks".into(),
            },
            ContinuousSheetItem {
                id: s2.clone(),
                title: "Day 2".into(),
                source: "# Day 2\nMiddle".into(),
            },
            ContinuousSheetItem {
                id: s3.clone(),
                title: "Day 3".into(),
                source: "# Day 3\nEvening wrap-up".into(),
            },
        ]);
        ev.set_on_activate_sheet(move |target, at_end, _, _| {
            transitions_cb.borrow_mut().push((target, at_end));
        });
        ev
    });
    vcx.run_until_parked();

    // Adjacent sheet lookup returns (prev=day-1, next=day-3)
    vcx.update(|_, cx| {
        let (prev, next) = view.read(cx).adjacent_stream_sheets(&s2);
        assert_eq!(prev, Some(s1.clone()));
        assert_eq!(next, Some(s3.clone()));
    });

    // Focus editor at start of Day 2 and press Left -> crosses into Day 1 (caret_at_end=true)
    vcx.update(|window, cx| {
        let focus = session.read(cx).focus_handle.clone();
        window.focus(&focus, cx);
        session.update(cx, |s, cx| {
            s.set_selection(Selection::caret(ByteOffset(0)));
            cx.notify();
        });
    });
    vcx.simulate_keystrokes("left");
    vcx.run_until_parked();

    // Move to end of Day 2 and press Right -> crosses into Day 3 (caret_at_end=false)
    vcx.update(|_, cx| {
        session.update(cx, |s, cx| {
            let end = s.snapshot.len_bytes();
            s.set_selection(Selection::caret(ByteOffset(end)));
            cx.notify();
        });
    });
    vcx.simulate_keystrokes("right");
    vcx.run_until_parked();

    let log = transitions.borrow().clone();
    assert_eq!(log, vec![(s1, true), (s3, false)]);
}
