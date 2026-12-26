//! Preview keeps real code leaves, source coordinates and editing behavior.
use gpui_kit::{AppContext, Entity, TestAppContext, VisualTestContext, px, size};
use writer_core::{ByteOffset, GroupId, Selection, SheetId, SheetSnapshot};
use writer_ui::{
    editor_element::{EditorView, init_editor_keybindings},
    editor_session::EditorSession,
};

fn setup<'a>(
    cx: &'a mut TestAppContext,
    text: &str,
) -> (
    Entity<EditorSession>,
    Entity<EditorView>,
    &'a mut VisualTestContext,
) {
    cx.update(|c| {
        gpui_kit::init(c);
        init_editor_keybindings(c);
    });
    let sheet = SheetSnapshot::new(SheetId("code".into()), GroupId("g".into()), text);
    let s = cx.new(|c| EditorSession::new(sheet, c));
    let (view, v) = cx.add_window_view(|_, c| EditorView::new_observing(s.clone(), 520., c));
    v.simulate_resize(size(px(720.), px(700.)));
    v.update(|w, c| w.focus(&s.read(c).focus_handle.clone(), c));
    draw(v);
    (s, view, v)
}

fn draw(v: &mut VisualTestContext) {
    v.run_until_parked();
    v.update(|w, c| w.draw(c).clear(c));
}

#[gpui_kit::test]
fn standalone_and_nested_code_share_line_metrics_and_hit_targets(cx: &mut TestAppContext) {
    let src = "Intro\n```rust\nlet a = 1;\n\nlet b = 2;\n```\n- Top\n  - ```rust\n    let a = 1;\n    \n    let b = 2;\n    ```\nAfter";
    let (s, view, v) = setup(cx, src);
    let first = v.debug_bounds("code-card-1").unwrap();
    let second = v.debug_bounds("code-card-7").unwrap();
    assert_eq!(first.size.height, second.size.height);
    assert_eq!(first.size.height, px(66.));
    let chip = v.debug_bounds("code-language-1").unwrap();
    let nested = v.debug_bounds("code-language-7").unwrap();
    assert_eq!(chip.right(), nested.right());
    let hit = v.update(|_, c| {
        let s = s.read(c);
        let leaves = &s.hit_map.leaves;
        for i in [1, 5, 7, 11] {
            assert!(!leaves.contains_key(&(1000 + i)));
        }
        for i in [2, 8] {
            let top = |idx| leaves[&idx].bounds().top();
            assert_eq!(top(1001 + i) - top(1000 + i), px(20.));
            assert_eq!(top(1002 + i) - top(1001 + i), px(20.));
        }
        assert_eq!(s.projection().ime_text(src), src);
        leaves[&1004].bounds().center()
    });
    v.simulate_click(hit, Default::default());
    draw(v);
    v.update(|_, c| {
        let s = s.read(c);
        assert!(s.hit_map.leaves.contains_key(&1001));
        assert!(s.hit_map.leaves.contains_key(&1005));
        assert!(!s.hit_map.leaves.contains_key(&1007));
        assert_eq!(s.projection().source_to_display(s.selection.head).0, 4);
    });
    v.simulate_keystrokes("end x");
    v.update(|_, c| {
        assert_eq!(
            s.read(c).snapshot.text_string(),
            src.replacen("b = 2;", "b = 2;x", 1)
        );
    });
    v.simulate_keystrokes("ctrl-z ctrl-home");
    draw(v);
    v.simulate_click(chip.center(), Default::default());
    draw(v);
    v.update(|_, c| {
        let editor = s.read(c);
        assert_eq!(
            editor.selection,
            Selection::caret(ByteOffset(src.find("rust").unwrap() + 4))
        );
        assert_eq!(editor.snapshot.text_string(), src);
        view.update(c, |e, c| {
            e.line_height = 2.;
            c.notify();
        });
    });
    draw(v);
    assert_eq!(v.debug_bounds("code-card-1").unwrap().size.height, px(106.));
    assert_eq!(v.debug_bounds("code-card-7").unwrap().size.height, px(66.));
}

#[gpui_kit::test]
fn xl_code_empty_and_incomplete_fences_stay_visible_and_editable(cx: &mut TestAppContext) {
    let src = "Start\n`` first\n'' second\n```\n```\n```python\nprint(1)";
    let (s, _, v) = setup(cx, src);
    for selector in ["code-card-1", "code-card-3", "code-card-5"] {
        assert_eq!(v.debug_bounds(selector).unwrap().size.height, px(46.));
    }
    assert!(v.debug_bounds("code-language-1").is_none());
    v.update(|_, c| {
        let s = s.read(c);
        assert_eq!(s.hit_map.leaves.len(), 7);
        assert_eq!(s.projection().ime_text(src), src);
    });
    v.simulate_keystrokes("ctrl-end x");
    v.update(|_, c| assert_eq!(s.read(c).snapshot.text_string(), format!("{src}x")));
}

#[gpui_kit::test]
fn line_numbers_reserve_one_column_across_digit_boundaries(cx: &mut TestAppContext) {
    let src = format!(
        "Start\n```rust\n{}```\nAfter",
        "let count = 0;\n".repeat(100)
    );
    let (s, _, v) = setup(cx, &src);
    v.update(|_, c| {
        let leaves = &s.read(c).hit_map.leaves;
        let first = leaves[&1002].bounds();
        let last = leaves[&1101].bounds();
        assert_eq!(first.left(), last.left());
        assert_eq!(last.top() - first.top(), px(99. * 20.));
    });
}
