//! End-to-end table draft interactions through GPUI.
use gpui_kit::{
    AppContext, Entity, EntityInputHandler, TestAppContext, VisualTestContext, px, size,
};
use sanxiu_core::{
    ByteOffset, GroupId, InlineObject, ObjectId, ObjectKind, SheetId, SheetSnapshot, TableCell,
};
use sanxiu_ui::{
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

fn cell_selection(s: &Entity<EditorSession>, v: &mut VisualTestContext) -> std::ops::Range<usize> {
    v.update(|w, cx| {
        s.update(cx, |s, cx| {
            let t = s.active_table.as_ref().unwrap();
            assert_eq!((t.active_row, t.active_col), (0, 0));
            s.selected_text_range(false, w, cx).unwrap().range
        })
    })
}

#[gpui_kit::test]
fn table_arrows_select_graphemes_inside_cell_and_tab_moves_between_cells(cx: &mut TestAppContext) {
    let (s, _view, v) = setup(cx, fixture());
    v.simulate_keystrokes("f2");
    v.simulate_input("A👩‍💻e\u{301}中");
    redraw(v);
    v.simulate_keystrokes("right left left");
    assert_eq!(cell_selection(&s, v), 6..6);
    v.simulate_keystrokes("shift-left");
    assert_eq!(cell_selection(&s, v), 1..6);
    v.simulate_keystrokes("left left left");
    assert_eq!(cell_selection(&s, v), 0..0);
    v.simulate_keystrokes("right shift-right x tab b shift-tab");
    assert_eq!(cell_selection(&s, v), 5..5);
    v.simulate_keystrokes("ctrl-enter");
    v.update(|_, cx| {
        let rows = committed(s.read(cx));
        assert_eq!(rows[0][0].text, "Axe\u{301}中");
        assert_eq!(rows[0][1].text, "b");
    });
}

#[gpui_kit::test]
fn tab_in_last_cell_appends_one_undoable_row_and_focuses_its_first_cell(cx: &mut TestAppContext) {
    let (s, _view, v) = setup(cx, fixture());
    click(v, "tbl-preview-t-3-2");
    v.simulate_keystrokes("a b left tab");
    v.update(|_, cx| {
        let s = s.read(cx);
        let t = s.active_table.as_ref().unwrap();
        assert_eq!((t.rows.len(), t.active_row, t.active_col), (5, 4, 0));
        assert_eq!(t.rows[4], vec![TableCell::placeholder(""); 3]);
        assert_eq!(t.rows[3][2].text, "ab");
        assert_eq!(committed(s).len(), 4);
    });
    v.simulate_keystrokes("ctrl-z");
    v.update(|w, cx| {
        s.update(cx, |s, cx| {
            let t = s.active_table.as_ref().unwrap();
            assert_eq!((t.rows.len(), t.active_row, t.active_col), (4, 3, 2));
            assert_eq!(s.selected_text_range(false, w, cx).unwrap().range, 1..1);
        });
    });
    v.simulate_keystrokes("ctrl-shift-z shift-tab c tab d ctrl-enter");
    v.update(|_, cx| {
        let s = s.read(cx);
        let rows = committed(s);
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[3][2].text, "abc");
        assert_eq!(rows[4][0].text, "d");
        assert_eq!(s.history.undo_len(), 1);
    });
    v.simulate_keystrokes("ctrl-z");
    v.update(|_, cx| assert_eq!(s.read(cx).snapshot.objects, fixture().objects));
}

#[gpui_kit::test]
fn single_cell_tab_grows_forward_only_and_cancel_discards_new_rows(cx: &mut TestAppContext) {
    let mut sheet = fixture();
    sheet.objects[0].kind = ObjectKind::Table {
        caption: String::new(),
        rows: vec![vec![TableCell::value("a")]],
    };
    let (s, _view, v) = setup(cx, sheet);
    v.simulate_keystrokes("f2 shift-tab tab tab shift-tab");
    v.update(|_, cx| {
        let t = s.read(cx).active_table.as_ref().unwrap();
        assert_eq!((t.rows.len(), t.active_row, t.active_col), (3, 1, 0));
    });
    v.simulate_keystrokes("escape");
    v.update(|_, cx| {
        assert_eq!(committed(s.read(cx)).len(), 1);
        assert_eq!(s.read(cx).history.undo_len(), 0);
    });
}

#[gpui_kit::test]
fn table_vertical_arrows_keep_goal_column_across_short_lines(cx: &mut TestAppContext) {
    let (s, _view, v) = setup(cx, fixture());
    v.simulate_keystrokes("f2");
    v.simulate_input("MMMMM\nM\nMMMMM");
    redraw(v);
    v.simulate_keystrokes("ctrl-home right right right right down");
    assert_eq!(cell_selection(&s, v), 7..7);
    v.simulate_keystrokes("down");
    assert_eq!(cell_selection(&s, v), 12..12);
    v.simulate_keystrokes("shift-up shift-up");
    assert_eq!(cell_selection(&s, v), 4..12);
    v.simulate_keystrokes("up");
    assert_eq!(cell_selection(&s, v), 0..0);
    v.simulate_keystrokes("ctrl-end down");
    assert_eq!(cell_selection(&s, v), 13..13);
}

#[gpui_kit::test]
fn table_down_from_start_tracks_wrapped_lines_without_changing_cell(cx: &mut TestAppContext) {
    let (s, _view, v) = setup(cx, fixture());
    v.simulate_resize(size(px(450.), px(520.)));
    v.simulate_keystrokes("f2");
    let text = "word ".repeat(45);
    v.simulate_input(&text);
    v.simulate_keystrokes("ctrl-home");
    redraw(v);
    v.simulate_keystrokes("down");
    let second = cell_selection(&s, v).start;
    assert!(second > 0 && second < text.len());
    v.simulate_keystrokes("down");
    let third = cell_selection(&s, v).start;
    assert!(third > second && third < text.len());
    v.simulate_keystrokes("up up");
    assert_eq!(cell_selection(&s, v), 0..0);
}

#[gpui_kit::test]
fn table_arrows_do_not_interrupt_ime_composition(cx: &mut TestAppContext) {
    let (s, _view, v) = setup(cx, fixture());
    v.simulate_keystrokes("f2 a b left");
    v.update(|w, cx| {
        s.update(cx, |s, cx| {
            s.replace_and_mark_text_in_range(None, "ni", None, w, cx)
        });
    });
    v.simulate_keystrokes("left up down right tab");
    v.update(|w, cx| {
        s.update(cx, |s, cx| {
            assert_eq!(s.marked_text_range(w, cx), Some(1..3));
            s.replace_text_in_range(None, "你", w, cx);
        });
    });
    assert_eq!(cell_selection(&s, v), 2..2);
    v.simulate_keystrokes("ctrl-enter");
    v.update(|_, cx| assert_eq!(committed(s.read(cx))[0][0].text, "a你b"));
}

#[gpui_kit::test]
fn table_remove_at_cursor_undo_then_commit_is_one_transaction(cx: &mut TestAppContext) {
    let (s, _view, v) = setup(cx, fixture());
    v.simulate_keystrokes("f2");
    v.simulate_input("标题 A");
    v.simulate_keystrokes("tab x tab b enter y enter c shift-tab shift-tab shift-tab shift-tab ctrl-shift-up ctrl-shift-left");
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
    v.simulate_keystrokes("tab");
    redraw(v);
    let next = v.debug_bounds("tbl-cell-12-0").unwrap();
    assert!(grid.contains(&next.center()), "{grid:?} {next:?}");
    v.simulate_keystrokes("ctrl-enter");
    redraw(v);
    assert!(v.debug_bounds("tbl-preview-t-12-10").is_some());
}

#[gpui_kit::test]
fn column_widths_follow_values_across_rows_and_reflow_with_the_pane(cx: &mut TestAppContext) {
    let mut sheet = fixture();
    sheet.objects[0].kind = ObjectKind::Table {
        caption: String::new(),
        rows: vec![
            vec![
                TableCell::value("ID"),
                TableCell::value("Title"),
                TableCell::value("Fee"),
            ],
            vec![
                TableCell::value("S"),
                TableCell::value("Architecture Patterns with Python"),
                TableCell::value("免费"),
            ],
            vec![
                TableCell::placeholder("an imported placeholder should never affect column width"),
                TableCell::value("第一行\n第二行"),
            ],
        ],
    };
    let (s, _view, v) = setup(cx, sheet);
    let first = v.debug_bounds("tbl-preview-t-0-0").unwrap();
    let title = v.debug_bounds("tbl-preview-t-0-1").unwrap();
    let last = v.debug_bounds("tbl-preview-t-0-2").unwrap();
    assert!(title.size.width > first.size.width * 2. && title.size.width > last.size.width * 2.);
    assert!((last.right() - first.left() - px(618.)).abs() < px(2.));
    let multiline = v.debug_bounds("tbl-preview-t-2-1").unwrap();
    assert_eq!(multiline.size.width, title.size.width);
    assert!(multiline.size.height > title.size.height);
    assert_eq!(
        v.debug_bounds("tbl-preview-t-2-2").unwrap().left(),
        last.left()
    );
    v.simulate_resize(size(px(450.), px(500.)));
    redraw(v);
    let narrow = v.debug_bounds("tbl-preview-t-0-1").unwrap();
    assert!(narrow.size.width < title.size.width);
    assert!(v.debug_bounds("tbl-preview-t-1-2").unwrap().right() <= px(410.));
    click(v, "tbl-preview-t-1-1");
    v.simulate_keystrokes("ctrl-a x ctrl-enter");
    redraw(v);
    assert!(v.debug_bounds("tbl-preview-t-0-1").unwrap().size.width < narrow.size.width);
    v.update(|_, cx| assert_eq!(committed(s.read(cx))[1][1].text, "x"));
    v.simulate_keystrokes("ctrl-z");
    redraw(v);
    assert_eq!(
        v.debug_bounds("tbl-preview-t-0-1").unwrap().size.width,
        narrow.size.width
    );
}

#[gpui_kit::test]
fn expanding_table_preserves_draft_and_selection_and_resets_on_close(cx: &mut TestAppContext) {
    let (s, _view, v) = setup(cx, fixture());
    v.simulate_resize(size(px(1296.), px(692.)));
    v.simulate_keystrokes("f2 a b c shift-left");
    redraw(v);
    let initial = v.debug_bounds("table-editor").unwrap();
    assert!(initial.size.width > px(700.));
    click(v, "tbl-expand");
    let full = v.debug_bounds("table-editor").unwrap();
    assert!(full.size.width > initial.size.width && full.right() <= px(1296.));
    assert_eq!(cell_selection(&s, v), 2..3);
    v.simulate_keystrokes("d");
    click(v, "tbl-expand");
    assert_eq!(initial, v.debug_bounds("table-editor").unwrap());
    click(v, "tbl-expand");
    v.simulate_resize(size(px(470.), px(368.)));
    redraw(v);
    let small = v.debug_bounds("table-editor").unwrap();
    assert!(small.left() >= px(0.) && small.right() <= px(470.) && small.bottom() <= px(368.));
    click(v, "tbl-save");
    v.update(|_, cx| assert_eq!(committed(s.read(cx))[0][0].text, "abd"));
    v.simulate_resize(size(px(1296.), px(692.)));
    click(v, "tbl-preview-t-0-0");
    assert_eq!(
        initial.size.width,
        v.debug_bounds("table-editor").unwrap().size.width
    );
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
    v.simulate_keystrokes("f2 tab ctrl-shift-right ctrl-shift-down a ctrl-enter");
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

#[gpui_kit::test]
fn table_sizes_columns_using_visible_labels_but_edits_the_whole_link(cx: &mut TestAppContext) {
    let mut snap = fixture();
    let link = format!("[笔记](../{}/readme.md)", "目录".repeat(80));
    snap.objects[0].kind = ObjectKind::Table {
        caption: String::new(),
        rows: vec![vec![TableCell::value(&link), TableCell::value("笔记")]],
    };
    let (s, _, v) = setup(cx, snap);
    let a = v.debug_bounds("tbl-preview-t-0-0").unwrap();
    let b = v.debug_bounds("tbl-preview-t-0-1").unwrap();
    assert!((a.size.width - b.size.width).abs() < px(2.));
    assert!(a.size.height < px(45.));
    click(v, "tbl-preview-t-0-0");
    let end = link.encode_utf16().count();
    assert_eq!(cell_selection(&s, v), end..end);
    v.simulate_keystrokes("home right x tab ctrl-enter");
    v.update(|_, cx| {
        assert_eq!(
            committed(s.read(cx))[0][0].text,
            link.replace("笔记", "x笔记")
        )
    });
}
