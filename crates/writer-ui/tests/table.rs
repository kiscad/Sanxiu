//! End-to-end table draft interactions through GPUI.
use gpui_kit::{AppContext, Entity, TestAppContext, VisualTestContext, px, size};
use writer_core::{
    ByteOffset, GroupId, InlineObject, ObjectId, ObjectKind, SheetId, SheetSnapshot, TableCell,
};
use writer_ui::{
    editor_element::{EditorView, init_editor_keybindings},
    editor_session::EditorSession,
};

fn fixture() -> SheetSnapshot {
    let mut sheet = SheetSnapshot::new(SheetId("s".into()), GroupId("g".into()), "(tbl)\nafter");
    sheet.objects.push(InlineObject::default_table(
        ObjectId("t".into()),
        ByteOffset(0),
        ByteOffset(5),
    ));
    sheet
}

fn setup(
    cx: &mut TestAppContext,
    sheet: SheetSnapshot,
) -> (
    Entity<EditorSession>,
    Entity<EditorView>,
    &mut VisualTestContext,
) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        init_editor_keybindings(cx);
    });
    let s = cx.new(|cx| EditorSession::new(sheet, cx));
    let (view, v) = cx.add_window_view(|_, cx| EditorView::new_observing(s.clone(), 620., cx));
    v.simulate_resize(size(px(740.), px(560.)));
    v.update(|w, cx| w.focus(&s.read(cx).focus_handle.clone(), cx));
    redraw(v);
    (s, view, v)
}

fn redraw(v: &mut VisualTestContext) {
    for _ in 0..3 {
        v.run_until_parked();
        v.update(|w, cx| w.draw(cx).clear(cx));
    }
}

fn click(v: &mut VisualTestContext, name: &'static str) {
    redraw(v);
    let bounds = v.debug_bounds(name).unwrap_or_else(|| panic!("No {name}"));
    assert!(
        bounds.size.width > px(0.) && bounds.size.height > px(0.),
        "{name}: {bounds:?}"
    );
    v.simulate_click(bounds.center(), Default::default());
    redraw(v);
}

fn committed(s: &EditorSession) -> &Vec<Vec<TableCell>> {
    let ObjectKind::Table { rows, .. } = &s.snapshot.objects[0].kind else {
        panic!()
    };
    rows
}

#[gpui_kit::test]
fn table_remove_at_cursor_undo_then_commit_is_one_transaction(cx: &mut TestAppContext) {
    let (s, _view, v) = setup(cx, fixture());
    v.simulate_keystrokes("f2");
    v.simulate_input("标题 A");
    v.simulate_keystrokes("right x right b down y down c up left ctrl-shift-up ctrl-shift-left");
    redraw(v);
    v.update(|_, cx| {
        let s = s.read(cx);
        assert_eq!(s.history.undo_len(), 0);
        let table = s.active_table.as_ref().unwrap();
        assert_eq!((table.rows.len(), table.rows[0].len()), (3, 2));
        assert_eq!(table.rows[0][0].text, "标题 A");
        assert_eq!(table.rows[0][1].text, "b");
        assert_eq!(table.rows[1][1].text, "c");
    });
    v.simulate_keystrokes("ctrl-z ctrl-z");
    v.update(|_, cx| {
        let s = s.read(cx);
        let t = s.active_table.as_ref().unwrap();
        assert_eq!(t.rows[0][1].text, "x");
        assert_eq!(t.rows[1][2].text, "y");
    });
    v.simulate_keystrokes("ctrl-shift-z ctrl-shift-z ctrl-enter");
    redraw(v);
    v.update(|_, cx| {
        let s = s.read(cx);
        assert_eq!(s.history.undo_len(), 1);
        assert_eq!(committed(s)[1][1].text, "c");
        assert_eq!(s.snapshot.text_string(), "(tbl)\nafter");
    });
    v.simulate_keystrokes("ctrl-z");
    v.update(|_, cx| assert_eq!(s.read(cx).snapshot.objects, fixture().objects));
    v.simulate_keystrokes("ctrl-shift-z");
    v.update(|_, cx| assert_eq!(committed(s.read(cx))[0][0].text, "标题 A"));
}

#[gpui_kit::test]
fn table_preview_click_reopens_exact_cell_and_controls_preserve_last_cell(cx: &mut TestAppContext) {
    let (s, _view, v) = setup(cx, fixture());
    let following = v.update(|_, cx| s.read(cx).hit_map.leaves[&1001].bounds().top());
    let last = v
        .debug_bounds("tbl-preview-t-3-2")
        .expect("visible grid before next paragraph");
    assert!(last.bottom() <= following);
    click(v, "tbl-preview-t-3-2");
    v.update(|_, cx| {
        let cell = s.read(cx).active_table.as_ref().unwrap();
        assert_eq!((cell.active_row, cell.active_col), (3, 2));
    });
    for _ in 0..4 {
        click(v, "tbl-remove-row");
        click(v, "tbl-remove-col");
    }
    v.simulate_input("one");
    click(v, "tbl-save");
    v.update(|_, cx| assert_eq!(committed(s.read(cx)), &vec![vec![TableCell::value("one")]]));
    click(v, "tbl-preview-t-0-0");
    click(v, "tbl-add-row");
    click(v, "tbl-add-col");
    v.update(|_, cx| {
        let cell = s.read(cx).active_table.as_ref().unwrap();
        assert_eq!((cell.active_row, cell.active_col), (1, 1));
    });
    click(v, "tbl-cancel");
    v.update(|_, cx| {
        assert!(s.read(cx).active_table.is_none());
        assert_eq!(s.read(cx).history.undo_len(), 1);
        assert_eq!(committed(s.read(cx)), &vec![vec![TableCell::value("one")]]);
    });
}

#[gpui_kit::test]
fn table_keyboard_growth_reveals_edge_cell_in_narrow_window(cx: &mut TestAppContext) {
    let (_s, _view, v) = setup(cx, fixture());
    v.simulate_resize(size(px(385.), px(396.)));
    v.simulate_keystrokes("f2");
    for _ in 0..8 {
        v.simulate_keystrokes("ctrl-shift-right ctrl-shift-down");
    }
    redraw(v);
    let grid = v.debug_bounds("table-grid").unwrap();
    let last = v.debug_bounds("tbl-cell-11-10").unwrap();
    let save = v.debug_bounds("tbl-save").unwrap();
    assert!(
        save.bottom() <= grid.top() && save.right() <= px(385.),
        "{save:?} {grid:?}"
    );
    assert!(grid.contains(&last.center()), "{grid:?} {last:?}");
    v.simulate_keystrokes("ctrl-enter");
    redraw(v);
    assert!(v.debug_bounds("tbl-preview-t-11-10").is_some());
}

#[gpui_kit::test]
fn table_empty_import_can_be_edited_and_read_only_or_cancel_leaves_original(
    cx: &mut TestAppContext,
) {
    let mut sheet = fixture();
    sheet.objects[0].kind = ObjectKind::Table {
        caption: "x".into(),
        rows: vec![],
    };
    let (s, _view, v) = setup(cx, sheet);
    v.simulate_keystrokes("f2 ctrl-shift-up ctrl-shift-left ctrl-enter");
    v.update(|_, cx| {
        assert!(committed(s.read(cx)).is_empty());
        s.update(cx, |s, cx| {
            s.read_only = true;
            cx.notify()
        });
    });
    v.simulate_keystrokes("f2 ctrl-shift-right ctrl-shift-down a ctrl-enter");
    v.update(|_, cx| {
        assert!(committed(s.read(cx)).is_empty());
        assert!(!s.read(cx).child_active());
        s.update(cx, |s, cx| {
            s.read_only = false;
            cx.notify()
        });
    });
    v.simulate_keystrokes("f2 x ctrl-enter");
    v.update(|_, cx| assert_eq!(committed(s.read(cx)), &vec![vec![TableCell::value("x")]]));
}

#[gpui_kit::test]
fn table_in_neighbor_sheet_activates_owner_and_clicked_cell(cx: &mut TestAppContext) {
    let first = SheetSnapshot::new(SheetId("first".into()), GroupId("g".into()), "first");
    let second = fixture();
    let (s, view, v) = setup(cx, first.clone());
    v.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.set_stream_snapshots(vec![first, second.clone()]);
            let active = s.clone();
            view.set_on_activate_sheet(move |id, _, _, cx| {
                assert_eq!(id, second.id);
                active.update(cx, |s, cx| {
                    s.switch_sheet(second.clone());
                    cx.notify();
                });
            });
            cx.notify();
        });
    });
    click(v, "tbl-preview-t-1-2");
    v.update(|_, cx| {
        let s = s.read(cx);
        assert_eq!(s.snapshot.id.0, "s");
        let t = s.active_table.as_ref().expect("clicked table should open");
        assert_eq!((t.active_row, t.active_col), (1, 2));
    });
    v.simulate_keystrokes("x ctrl-enter");
    v.update(|_, cx| assert_eq!(committed(s.read(cx))[1][2].text, "x"));
}

#[gpui_kit::test]
fn table_in_list_and_quote_renders_beneath_its_own_line(cx: &mut TestAppContext) {
    let text = "- parent\n  - [ ] (tbl)\n> (tbl)\n> next";
    let mut sheet = SheetSnapshot::new(SheetId("s".into()), GroupId("g".into()), text);
    for (index, (at, _)) in text.match_indices("(tbl)").enumerate() {
        sheet.objects.push(InlineObject::default_table(
            ObjectId(format!("t{index}")),
            ByteOffset(at),
            ByteOffset(at + 5),
        ));
    }
    let (s, _view, v) = setup(cx, sheet);
    let bottom = v.debug_bounds("tbl-preview-t0-3-2").unwrap().bottom();
    let top = v.debug_bounds("tbl-preview-t1-0-0").unwrap().top();
    assert!(bottom < top);
    let nested = v.debug_bounds("tbl-preview-t0-0-0").unwrap();
    let quoted = v.debug_bounds("tbl-preview-t1-3-2").unwrap();
    v.update(|_, cx| {
        let leaves = &s.read(cx).hit_map.leaves;
        assert!(nested.left() >= leaves[&1001].bounds().left());
        assert!(quoted.bottom() <= leaves[&1003].bounds().top());
    });
    click(v, "tbl-preview-t1-1-0");
    v.update(|_, cx| {
        let t = s.read(cx).active_table.as_ref().unwrap();
        assert_eq!(t.object_id.0, "t1");
        assert_eq!((t.active_row, t.active_col), (1, 0));
    });
}
