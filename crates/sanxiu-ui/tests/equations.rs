//! Verify source fidelity and GPUI geometry across formula rendering and editing.
use gpui_kit::{AppContext, Entity, EntityInputHandler, TestAppContext, VisualTestContext};
use sanxiu_core::{
    ByteOffset, GroupId, InlineObject, ObjectId, ObjectKind, SheetId, SheetSnapshot,
};
use sanxiu_ui::{editor_element::EditorView, editor_session::EditorSession};

fn setup(
    cx: &mut TestAppContext,
    snap: SheetSnapshot,
) -> (
    Entity<EditorSession>,
    Entity<EditorView>,
    &mut VisualTestContext,
) {
    cx.update(|c| {
        gpui_kit::init(c);
        sanxiu_ui::editor_element::init_editor_keybindings(c);
    });
    let s = cx.new(|c| EditorSession::new(snap, c));
    let (editor, v) = cx.add_window_view(|_, c| EditorView::new_observing(s.clone(), 520., c));
    v.update(|w, c| w.focus(&s.read(c).focus_handle.clone(), c));
    draw(v);
    (s, editor, v)
}
fn draw(v: &mut VisualTestContext) {
    v.run_until_parked();
    v.update(|w, c| w.draw(c).clear(c));
}
fn text(v: &mut VisualTestContext, s: &Entity<EditorSession>) -> String {
    v.update(|_, c| s.read(c).snapshot.text_string())
}

fn sheet(text: &str) -> SheetSnapshot {
    SheetSnapshot::new(SheetId("math".into()), GroupId("g".into()), text)
}

#[gpui_kit::test]
fn click_an_inline_formula_then_edit_it_without_disturbing_its_neighbors(cx: &mut TestAppContext) {
    let src = "代入 $a=3$、$b=4$，得到 **答案 $c=5$**。";
    let (s, _, v) = setup(cx, sheet(src));
    let b = src.find("$b").unwrap();
    let hit = v.update(|_, c| {
        let s = s.read(c);
        let p = s.projection();
        assert_eq!(p.ime_text(src), src);
        assert_eq!(
            p.blocks[0].display_text,
            "代入 \u{fffc}、\u{fffc}，得到 **答案 \u{fffc}**。"
        );
        let geom = &s.hit_map.leaves[&1000];
        assert_eq!(geom.len(), p.blocks[0].display_text.len());
        for offset in [b, b + 5, src.find("答案").unwrap(), src.len()] {
            let (i, byte) = p.source_to_display(ByteOffset(offset));
            assert_eq!(p.display_to_source(i, byte), ByteOffset(offset));
        }
        let (_, start) = p.source_to_display(ByteOffset(b));
        let mut point = geom.position_for_index(start);
        point.x += gpui_kit::px(4.);
        point.y += gpui_kit::px(3.);
        assert_eq!(geom.atom_at(point), Some(start..start + 3));
        point
    });
    v.simulate_click(hit, Default::default());
    draw(v);
    v.update(|_, c| {
        let s = s.read(c);
        assert_eq!(s.selection.head, ByteOffset(b + 1));
        assert_eq!(
            s.projection().blocks[0].display_text,
            "代入 \u{fffc}、$b=4$，得到 **答案 \u{fffc}**。"
        );
    });
    v.simulate_keystrokes("k");
    assert_eq!(text(v, &s), src.replace("b=4", "kb=4"));
    v.simulate_keystrokes("ctrl-z ctrl-end");
    assert_eq!(text(v, &s), src);
}

#[gpui_kit::test]
fn folding_does_not_renumber_equations_and_source_mode_is_lossless(cx: &mut TestAppContext) {
    let src = "前言 $x$\n- 计算\n  1. [ ] $$a^2 + b^2 = c^2$$\n$$\\sigma^\\theta$$\n\\$5 和 `$x$`\n$\\unknownmacro{x}$";
    let (s, editor, v) = setup(cx, sheet(src));
    let first = v.debug_bounds("equation-number-1").unwrap();
    let second = v.debug_bounds("equation-number-2").unwrap();
    assert_eq!(first.right(), second.right());
    assert!(first.top() < second.top());
    assert!(v.debug_bounds("equation-number-3").is_none());
    v.update(|_, c| {
        let p = s.read(c).projection();
        assert_eq!(p.blocks[2].display_text, "\u{fffc}");
        assert_eq!(p.blocks[3].display_text, "\u{fffc}");
        assert_eq!(p.blocks[4].display_text, src.lines().nth(4).unwrap());
        assert_eq!(p.blocks[5].display_text, src.lines().nth(5).unwrap());
        editor.update(c, |e, c| {
            e.toggle_heading_fold(1);
            c.notify()
        })
    });
    draw(v);
    assert!(v.debug_bounds("equation-number-1").is_none());
    assert!(v.debug_bounds("equation-number-2").unwrap().top() < second.top());
    v.update(|_, c| {
        editor.update(c, |e, c| {
            e.toggle_heading_fold(1);
            e.show_math_image_preview = false;
            c.notify()
        })
    });
    draw(v);
    assert!(v.debug_bounds("equation-number-2").is_none());
    v.update(|_, c| {
        let p = s.read(c).projection();
        assert_eq!(p.blocks[2].display_text, "$$a^2 + b^2 = c^2$$");
        assert_eq!(p.ime_text(src), src);
        assert_eq!(s.read(c).history.undo_len(), 0);
    });
}

#[gpui_kit::test]
fn preedit_and_commit_after_an_equation_use_the_original_utf16_indices(cx: &mut TestAppContext) {
    let src = "🙂令 $x_i$";
    let n = src.encode_utf16().count();
    let (s, _, v) = setup(cx, sheet(src));
    v.simulate_keystrokes("ctrl-end");
    v.update(|w, c| {
        s.update(c, |s, c| {
            assert_eq!(s.text_for_range(0..n, &mut None, w, c).unwrap(), src);
            s.replace_and_mark_text_in_range(None, "ni", Some(2..2), w, c);
            assert_eq!(s.marked_text_range(w, c), Some(n..n + 2));
        })
    });
    draw(v);
    v.update(|w, c| {
        s.update(c, |s, c| {
            let p = s.projection();
            assert_eq!(p.blocks[0].display_text, "🙂令 \u{fffc}ni");
            assert_eq!(p.ime_text(src), format!("{src}ni"));
            assert_eq!(s.snapshot.text_string(), src);
            s.replace_text_in_range(None, "你", w, c);
            assert_eq!(s.snapshot.text_string(), format!("{src}你"));
            assert!(s.undo());
        })
    });
    assert_eq!(text(v, &s), src);
}

#[gpui_kit::test]
fn slash_inline_math_and_object_click_open_the_correct_editor(cx: &mut TestAppContext) {
    let mut snapshot = sheet("(eq)\n值 ");
    snapshot.objects.push(InlineObject {
        id: ObjectId("m".into()),
        start: ByteOffset(0),
        end: ByteOffset(4),
        kind: ObjectKind::Equation {
            latex: r"\sigma^\theta".into(),
            is_block: true,
        },
    });
    let (s, _, v) = setup(cx, snapshot);
    let hit = v.debug_bounds("equation-0").unwrap().center();
    v.simulate_click(hit, Default::default());
    draw(v);
    v.update(|_, c| {
        s.update(c, |s, c| {
            assert_eq!(
                s.active_footnote.as_ref().unwrap().draft_body,
                r"\sigma^\theta"
            );
            s.close_footnote(false);
            c.notify();
        })
    });
    v.update(|window, cx| {
        s.update(cx, |sess, cx| {
            sess.set_selection(sanxiu_core::Selection::caret(ByteOffset(
                sess.snapshot.len_bytes(),
            )));
            sess.replace_text_in_range(None, "/", window, cx);
            assert!(
                sess.apply_slash_command(
                    sanxiu_ui::editor_session::SlashCommandKind::InlineEquation
                )
            );
            sess.replace_text_in_range(None, "x", window, cx);
        });
    });
    v.simulate_keystrokes("right");
    draw(v);
    assert_eq!(text(v, &s), "(eq)\n值 $x$");
    v.update(|_, c| assert_eq!(s.read(c).projection().blocks[1].display_text, "值 \u{fffc}"));
}
