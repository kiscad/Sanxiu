//! Real GPUI pointer dispatch for outline rails and nested folds.
use gpui_kit::{
    AppContext, Entity, EntityInputHandler, TestAppContext, VisualTestContext, px, size,
};
use writer_core::{ByteOffset, GroupId, Selection, SheetId, SheetSnapshot};
use writer_ui::{
    editor_element::{EditorView, init_editor_keybindings},
    editor_session::EditorSession,
};

const TEXT: &str =
    "- 根\n  - 甲\n    续行\n    - 甲一\n      - 注释\n  - 乙\n    - 乙一\n  - 丙\n- 尾";
const ROOT: &str = "outline-rail-0";
const INNER: &str = "outline-rail-1";

fn sheet(id: &str, text: &str) -> SheetSnapshot {
    SheetSnapshot::new(SheetId(id.into()), GroupId("g".into()), text)
}

fn setup<'a>(
    cx: &'a mut TestAppContext,
    text: &str,
) -> (
    Entity<EditorSession>,
    Entity<EditorView>,
    &'a mut VisualTestContext,
) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        init_editor_keybindings(cx);
    });
    let s = cx.new(|cx| EditorSession::new(sheet("s", text), cx));
    let (view, v) = cx.add_window_view(|_, cx| EditorView::new_observing(s.clone(), 500., cx));
    v.simulate_resize(size(px(720.), px(600.)));
    v.update(|w, cx| w.focus(&s.read(cx).focus_handle.clone(), cx));
    redraw(v);
    (s, view, v)
}

fn redraw(v: &mut VisualTestContext) {
    v.run_until_parked();
    v.update(|w, cx| w.draw(cx).clear(cx));
}

fn click(v: &mut VisualTestContext, selector: &'static str) {
    let bounds = v
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("missing {selector}"));
    assert_eq!(bounds.size.width, px(12.));
    assert!(bounds.size.height > px(0.));
    v.simulate_click(bounds.center(), Default::default());
    redraw(v);
}

fn jump(v: &mut VisualTestContext, s: &Entity<EditorSession>, needle: &str) {
    v.update(|_, cx| {
        s.update(cx, |s, cx| {
            let start = s.snapshot.text_string().find(needle).unwrap();
            s.set_selection(Selection::caret(ByteOffset(start)));
            cx.notify();
        })
    });
    redraw(v);
}

fn folds(v: &mut VisualTestContext, editor: &Entity<EditorView>, expected: &[usize]) {
    redraw(v);
    v.update(|_, cx| {
        assert_eq!(
            editor.read(cx).folded_headings,
            expected.iter().copied().collect()
        )
    });
}

#[gpui_kit::test]
fn ordered_markers_align_across_digits_tasks_and_mixed_nested_rows(cx: &mut TestAppContext) {
    let text = "9. 增加指标\n  1. 均线\n    - 周期\n  - 波幅\n10. 导出报告\n    续行\n11. [ ] 校对\n    记录\n\n99. 数据\n100. 结算";
    let (s, view, v) = setup(cx, text);
    let first = v.debug_bounds("outline-number-0").unwrap();
    let child = v.debug_bounds("outline-number-1").unwrap();
    let tenth = v.debug_bounds("outline-number-4").unwrap();
    let last = v.debug_bounds("outline-number-10").unwrap();
    assert_eq!(first.right(), tenth.right());
    assert_eq!(child.right() - first.right(), px(18.));
    assert_eq!(
        last.right(),
        v.debug_bounds("outline-number-9").unwrap().right()
    );
    assert!(last.right() > tenth.right());
    let rail = v.debug_bounds(ROOT).unwrap();
    assert!(rail.center().x >= first.left() && rail.center().x <= first.right());
    assert!(rail.right() <= child.left());
    v.update(|_, cx| {
        let session = s.read(cx);
        let left = |i| session.hit_map.leaves[&i].bounds().left();
        assert_eq!(left(1000), left(1004));
        assert_eq!(left(1004), left(1005));
        assert_eq!(left(1001), left(1003));
        assert_eq!(left(1002) - left(1001), px(18.));
        assert_eq!(left(1006), left(1007));
        assert_eq!(left(1009), left(1010));
        assert!(left(1004) - tenth.right() >= px(4.));
        assert!(left(1010) - last.right() >= px(4.));
    });
    for expected in [&[0][..], &[]] {
        v.simulate_click(first.center(), Default::default());
        folds(v, &view, expected);
        assert_eq!(
            v.debug_bounds("outline-number-4").unwrap().right(),
            tenth.right()
        );
    }
    v.update(|_, cx| assert_eq!(s.read(cx).snapshot.text_string(), text));
}

#[gpui_kit::test]
fn narrow_pane_compresses_each_list_independently_without_changing_the_document(
    cx: &mut TestAppContext,
) {
    let mut src = String::new();
    for n in 0..=8 {
        src.push_str(&format!("{}- {n}\n", "  ".repeat(n)));
    }
    src.push_str("\n- A\n  - B");
    let (s, _, v) = setup(cx, &src);
    for (width, indent) in [(720., 18.), (310., 12.), (720., 18.)] {
        v.simulate_resize(size(px(width), px(600.)));
        redraw(v);
        let outer = v.debug_bounds(ROOT).unwrap();
        let inner = v.debug_bounds(INNER).unwrap();
        assert_eq!(inner.left() - outer.left(), px(indent));
        v.update(|_, cx| {
            let s = s.read(cx);
            let left = |i| s.hit_map.leaves[&i].bounds().left();
            assert_eq!(left(1001) - left(1000), px(indent));
            assert_eq!(left(1008) - left(1000), px(indent * 8.));
            assert_eq!(left(1011) - left(1010), px(18.));
            assert_eq!(s.snapshot.text_string(), src);
            assert_eq!(s.history.undo_len(), 0);
        });
    }
}

#[gpui_kit::test]
fn rail_collapses_only_grandchildren_and_restores_preexisting_folds(cx: &mut TestAppContext) {
    let (s, view, v) = setup(cx, TEXT);
    let outer = v.debug_bounds(ROOT).unwrap();
    let inner = v.debug_bounds(INNER).unwrap();
    assert!(inner.top() > outer.top() && inner.bottom() < outer.bottom());
    assert_eq!(inner.left() - outer.left(), px(18.));
    assert!(v.debug_bounds("outline-rail-5").is_none());
    jump(v, &s, "注释");
    click(v, INNER);
    folds(v, &view, &[3]);
    v.update(|_, cx| {
        assert_eq!(
            s.read(cx).selection.head.0,
            TEXT.find("甲一").unwrap() + "甲一".len()
        )
    });
    jump(v, &s, "乙");
    v.simulate_keystrokes("ctrl-up");
    folds(v, &view, &[3, 5]);
    jump(v, &s, "甲一");
    click(v, ROOT);
    folds(v, &view, &[1, 3, 5]);
    assert!(v.debug_bounds(INNER).is_none());
    v.update(|_, cx| {
        let s = s.read(cx);
        assert_eq!(s.selection.head.0, TEXT.find("甲").unwrap() + "甲".len());
        assert_eq!(s.hit_map.leaves.len(), 6);
        assert!(s.hit_map.leaves.contains_key(&1002));
    });
    click(v, ROOT);
    folds(v, &view, &[3, 5]);
    click(v, INNER);
    folds(v, &view, &[5]);
    // If every foldable child was collapsed manually, a rail click should
    // reveal them rather than require an extra click with no visible effect.
    v.simulate_keystrokes("ctrl-up");
    folds(v, &view, &[1, 5]);
    click(v, ROOT);
    folds(v, &view, &[]);
    click(v, ROOT);
    folds(v, &view, &[1, 5]);
    v.update(|_, cx| {
        let s = s.read(cx);
        assert_eq!(s.snapshot.text_string(), TEXT);
        assert_eq!(s.snapshot.rev.0, 0);
        assert_eq!(s.history.undo_len(), 0);
    });
}

#[gpui_kit::test]
fn rail_follows_branch_edits_undo_and_sheet_switch(cx: &mut TestAppContext) {
    let (s, view, v) = setup(cx, TEXT);
    click(v, ROOT);
    folds(v, &view, &[1, 5]);
    v.simulate_keystrokes("alt-shift-down");
    folds(v, &view, &[2, 6]);
    v.simulate_keystrokes("ctrl-z");
    folds(v, &view, &[1, 5]);
    v.simulate_keystrokes("ctrl-shift-z");
    folds(v, &view, &[2, 6]);
    click(v, INNER);
    folds(v, &view, &[]);
    v.simulate_keystrokes("ctrl-z");
    folds(v, &view, &[]);
    click(v, ROOT);
    jump(v, &s, "甲一");
    folds(v, &view, &[5]);
    click(v, ROOT);
    folds(v, &view, &[]);
    click(v, ROOT);
    v.update(|_, cx| {
        s.update(cx, |s, cx| {
            s.switch_sheet(sheet("second", TEXT));
            cx.notify();
        })
    });
    folds(v, &view, &[]);
    click(v, ROOT);
    folds(v, &view, &[1, 5]);
}

#[gpui_kit::test]
fn rail_skips_ime_and_keeps_caret_in_continuation(cx: &mut TestAppContext) {
    let (s, view, v) = setup(cx, TEXT);
    jump(v, &s, "续行");
    v.update(|w, cx| {
        s.update(cx, |s, cx| {
            s.replace_and_mark_text_in_range(None, "xu", None, w, cx)
        })
    });
    redraw(v);
    click(v, ROOT);
    folds(v, &view, &[]);
    v.update(|_, cx| {
        s.update(cx, |s, cx| {
            assert!(s.ime_state.is_some());
            s.cancel_ime_composition();
            cx.notify();
        })
    });
    redraw(v);
    click(v, ROOT);
    folds(v, &view, &[1, 5]);
    v.simulate_input("再");
    folds(v, &view, &[1, 5]);
    v.update(|_, cx| {
        assert_eq!(
            s.read(cx).snapshot.text_string(),
            TEXT.replace("续行", "再续行")
        )
    });
}

#[gpui_kit::test]
fn rail_spans_ordered_items_with_code_math_and_wrapped_lines(cx: &mut TestAppContext) {
    let text = "1. Geometry\n   1. Computation\n      - ```rust\n        let a = 1;\n        let b = 2;\n        ```\n   2. Derivation\n      - $$a^2 + b^2 = c^2$$\n   3. A long description that wraps across multiple lines in a narrow editor.\n2. Next";
    let (s, view, v) = setup(cx, text);
    jump(v, &s, "let b");
    let rail = v.debug_bounds(ROOT).unwrap();
    v.update(|_, cx| {
        let session = s.read(cx);
        let leaves = &session.hit_map.leaves;
        let projection = session.projection();
        let rect = |n: usize| leaves[&projection.blocks[n].leaf_key].bounds();
        assert!(rail.top() <= rect(1).top());
        assert!(rail.bottom() >= rect(8).bottom());
        assert!(rail.bottom() <= rect(9).top());
        assert!(rail.top() < rect(4).top() && rail.bottom() > rect(4).bottom());
    });
    click(v, ROOT);
    folds(v, &view, &[1, 6]);
    v.update(|_, cx| {
        let s = s.read(cx);
        assert_eq!(s.snapshot.text_string(), text);
        assert_eq!(
            s.selection.head.0,
            text.find("Computation").unwrap() + "Computation".len()
        );
    });
    assert!(v.debug_bounds(ROOT).unwrap().size.height < rail.size.height);
    click(v, ROOT);
    folds(v, &view, &[]);
}
