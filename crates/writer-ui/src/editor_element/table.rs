//! Tables keep their source marker as one editable atom. The grid underneath
//! is bound to the same object ID, so cell text never becomes parent text.
use super::*;
use crate::theme::WriterTheme;
use gpui_kit::{
    ScrollHandle, component::scroll::ScrollbarAxis, component::tooltip::Tooltip, relative,
};
use writer_core::{ObjectId, ObjectKind, TableCell};

#[derive(Default)]
pub(super) struct GridScroll {
    handle: ScrollHandle,
    last: Option<(u64, usize, usize, Selection, gpui_kit::Size<Pixels>)>,
}

impl GridScroll {
    pub(super) fn reset(&mut self) {
        if self.last.take().is_some() {
            self.handle = ScrollHandle::new();
        }
    }

    // Keep the cursor in view on navigation or edits, but allow manual
    // scrolling away from it between user actions.
    fn reveal(
        handle: &ScrollHandle,
        mut cell: Bounds<Pixels>,
        caret: Option<Bounds<Pixels>>,
        window: &mut Window,
    ) {
        let view = handle.bounds();
        if cell.size.height > view.size.height
            && let Some(caret) = caret
        {
            cell = caret;
        }
        let old = handle.offset();
        let max = handle.max_offset();
        let mut offset = old;
        offset.x = (old.x
            + cell.left().clamp(
                view.left(),
                (view.right() - cell.size.width).max(view.left()),
            )
            - cell.left())
        .clamp(-max.x, px(0.));
        offset.y = (old.y
            + cell.top().clamp(
                view.top(),
                (view.bottom() - cell.size.height).max(view.top()),
            )
            - cell.top())
        .clamp(-max.y, px(0.));
        if (old.x - offset.x).abs() > px(0.5) || (old.y - offset.y).abs() > px(0.5) {
            handle.set_offset(offset);
            window.on_next_frame(|w, _| w.refresh());
        }
    }
}

struct TableTarget {
    sheet: SheetId,
    rev: Revision,
    object: ObjectId,
    neighbor_above: Option<bool>,
}

impl TableTarget {
    fn open_cell(
        &self,
        session: &Entity<EditorSession>,
        row: usize,
        col: usize,
        window: &mut Window,
        cx: &mut App,
    ) {
        session.update(cx, |s, cx| {
            if s.snapshot.id != self.sheet
                || s.snapshot.rev != self.rev
                || s.child_active()
                || s.ime_state.is_some()
            {
                return;
            }
            if s.open_table(&self.object) {
                window.focus(&s.focus_handle.clone(), cx);
                s.select_table_cell(row, col);
                cx.notify();
            }
        });
    }
}

impl EditorView {
    pub(super) fn open_table_at_caret(&self, cx: &mut Context<Self>) -> bool {
        let s = self.session.read(cx);
        let range = s.selection.ordered_range();
        let Some(table) = s.snapshot.objects.iter().find(|o| {
            matches!(o.kind, ObjectKind::Table { .. })
                && o.start <= range.start
                && range.end <= o.end
        }) else {
            return false;
        };
        let id = table.id.clone();
        self.session.update(cx, |s, cx| {
            let opened = s.open_table(&id);
            cx.notify();
            opened
        })
    }

    pub(super) fn table_previews(
        &self,
        proj: &DocumentProjection,
        visible: &[bool],
        neighbor: Option<(&SheetId, &Neighbor, bool)>,
        cx: &Context<Self>,
    ) -> HashMap<usize, Vec<AnyElement>> {
        let mut grids = HashMap::<usize, Vec<AnyElement>>::new();
        let session = self.session.read(cx);
        let snapshot = &session.snapshot;
        let (sheet, rev, objects) = if let Some((id, neighbor, _)) = neighbor {
            (id, neighbor.version, &neighbor.tables)
        } else {
            (&snapshot.id, snapshot.rev, &snapshot.objects)
        };
        for object in objects {
            let ObjectKind::Table { caption, rows } = &object.kind else {
                continue;
            };
            let (idx, _) = proj.source_to_display(object.start);
            if !visible.get(idx).copied().unwrap_or(false)
                || !proj.blocks[idx].segments.iter().any(|seg| {
                    matches!(seg, ProjectedSegment::Object { object_id, .. } if object_id == &object.id)
                }) {
                continue;
            }
            let target = Rc::new(TableTarget {
                sheet: sheet.clone(),
                rev,
                object: object.id.clone(),
                neighbor_above: neighbor.map(|(_, _, above)| above),
            });
            // Reflect edits immediately without modifying the sheet until Save.
            let rows = session
                .active_table
                .as_ref()
                .filter(|draft| neighbor.is_none() && draft.object_id == object.id)
                .map_or(rows, |draft| &draft.rows);
            grids
                .entry(idx)
                .or_default()
                .push(self.table_preview(&target, caption, rows, cx));
        }
        grids
    }

    fn table_preview(
        &self,
        target: &Rc<TableTarget>,
        caption: &str,
        rows: &[Vec<TableCell>],
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = WriterTheme::for_mode(self.dark_theme).with_contrast(self.high_contrast);
        let width = rows.iter().map(Vec::len).max().unwrap_or(0).max(1);
        let height = rows.len().max(1);
        let key = format!("tbl-preview-{}", target.object.0);
        let mut grid = div()
            .id(ElementId::Name(key.clone().into()))
            .role(Role::Grid)
            .aria_label(if caption.is_empty() {
                self.tr("Table", "表格").to_owned()
            } else {
                caption.to_owned()
            })
            .aria_keyshortcuts("F2")
            .aria_row_count(height)
            .aria_column_count(width)
            .flex()
            .flex_col()
            .w_full()
            .min_w(px(width as f32 * 94.))
            .text_size(px(self.font_size_px * 0.92))
            .line_height(px((self.font_size_px * 1.4).round()))
            .rounded(px(5.))
            .border_1()
            .border_color(theme.border_popover)
            .overflow_hidden();
        for r in 0..height {
            let mut row = div()
                .id(("row", r))
                .role(Role::Row)
                .aria_row_index(r)
                .w_full()
                .flex()
                .when(r > 0, |d| d.border_t_1().border_color(theme.hairline));
            for c in 0..width {
                let value = rows
                    .get(r)
                    .and_then(|row| row.get(c))
                    .filter(|cell| !cell.is_placeholder)
                    .map_or("", |cell| cell.text.as_str());
                let target = target.clone();
                row = row.child(
                    div()
                        .id(("col", c))
                        .debug_selector(|| format!("{key}-{r}-{c}"))
                        .role(Role::GridCell)
                        .aria_label(self.cell_name(r, c))
                        .aria_row_index(r)
                        .aria_column_index(c)
                        .when(!value.is_empty(), |d| d.aria_value(value.to_owned()))
                        .flex_1()
                        .min_w_0()
                        .min_h(px(32.))
                        .px(px(10.))
                        .py(px(5.))
                        .overflow_hidden()
                        .when(c > 0, |d| d.border_l_1().border_color(theme.hairline))
                        .bg(if r == 0 {
                            theme.bg_toolbar
                        } else {
                            theme.bg_editor
                        })
                        .text_color(theme.fg_primary)
                        .when(r == 0, |d| d.font_weight(gpui_kit::FontWeight::SEMIBOLD))
                        .hover(move |d| d.bg(theme.inactive_sheet_bg))
                        .cursor_pointer()
                        .block_mouse_except_scroll()
                        .on_editor_action(cx.listener(move |this, _, w, cx| {
                            cx.stop_propagation();
                            let session = this.session.clone();
                            let s = session.read(cx);
                            if s.child_active() || s.ime_state.is_some() {
                                return;
                            }
                            if let Some(above) = target.neighbor_above {
                                let Some(callback) = this.on_activate_sheet.clone() else {
                                    return;
                                };
                                let target = target.clone();
                                let generation = s.focus_generation;
                                w.defer(cx, move |w, cx| {
                                    if session.read(cx).focus_generation == generation {
                                        callback(target.sheet.clone(), above, w, cx);
                                        target.open_cell(&session, r, c, w, cx);
                                    }
                                });
                            } else {
                                target.open_cell(&session, r, c, w, cx);
                            }
                        }))
                        .child(value.to_owned()),
                );
            }
            grid = grid.child(row);
        }
        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .mb(px(6.))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .child(grid)
                    .overflow_x_scrollbar()
                    .id(ElementId::Name(format!("{key}-scroll").into())),
            )
            .when(!caption.is_empty(), |d| {
                d.child(
                    div()
                        .text_sm()
                        .mt(px(4.))
                        .text_color(theme.fg_secondary)
                        .child(caption.to_owned()),
                )
            })
            .into_any_element()
    }

    pub(super) fn table_popover(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = WriterTheme::for_mode(self.dark_theme).with_contrast(self.high_contrast);
        let mut input = Some(self.render_child_text(window, cx));
        let session = self.session.read(cx);
        let table = session.active_table.as_ref().unwrap();
        let rows = table.rows.len();
        let cols = table.rows[0].len();
        let active = (table.active_row, table.active_col);
        let handle = &self.table_grid.handle;
        let (_, selection) = session.child_display();
        let position = (
            session.focus_generation,
            active.0,
            active.1,
            selection,
            window.viewport_size(),
        );
        let reveal = self.table_grid.last.replace(position) != Some(position);
        let mut grid = div()
            .id("table-grid")
            .debug_selector(|| "table-grid".into())
            .role(Role::Grid)
            .aria_label(self.tr("Table cells", "表格单元格"))
            .aria_row_count(rows)
            .aria_column_count(cols)
            .w_full()
            .min_h_0()
            .overflow_scroll()
            .track_scroll(handle)
            .flex()
            .flex_col()
            .gap(px(3.));
        for (r, row) in table.rows.iter().enumerate() {
            let mut line = div()
                .w_full()
                .min_w(px(cols as f32 * 96.))
                .flex_shrink_0()
                .flex()
                .gap(px(3.));
            if active.0 == r && reveal {
                let h = handle.clone();
                let session = self.session.clone();
                line = line.on_children_prepainted(move |cells, w, cx| {
                    if let Some(cell) = cells.get(active.1) {
                        let caret = session.read(cx).child_geometry.as_ref().map(|g| {
                            Bounds::new(
                                g.position_for_index(selection.head.0.min(g.len())),
                                size(px(2.), g.line_height()),
                            )
                        });
                        GridScroll::reveal(&h, *cell, caret, w);
                    }
                });
            }
            let mut line = line.id(("table-row", r)).role(Role::Row).aria_row_index(r);
            for (c, cell) in row.iter().enumerate() {
                let selected = (r, c) == active;
                let value = if selected {
                    input.take().unwrap()
                } else if cell.is_placeholder {
                    div()
                        .text_color(theme.fg_muted)
                        .child(format!("{} · {}", r + 1, c + 1))
                        .into_any_element()
                } else {
                    div().truncate().child(cell.text.clone()).into_any_element()
                };
                line = line.child(
                    div()
                        .id(("table-cell", c))
                        .debug_selector(|| format!("tbl-cell-{r}-{c}"))
                        .role(Role::GridCell)
                        .aria_label(self.cell_name(r, c))
                        .aria_row_index(r)
                        .aria_column_index(c)
                        .aria_selected(selected)
                        .when(!selected && !cell.is_placeholder, |d| {
                            d.aria_value(cell.text.clone())
                        })
                        .flex_1()
                        .min_w_0()
                        .min_h(px(29.))
                        .overflow_hidden()
                        .px(px(6.))
                        .py(px(4.))
                        .rounded(px(4.))
                        .border_1()
                        .border_color(if selected {
                            theme.accent
                        } else {
                            theme.border_popover
                        })
                        .bg(theme.bg_editor)
                        .text_size(px(14.))
                        .line_height(px(19.))
                        .cursor_text()
                        .on_editor_action(cx.listener(move |this, _, w, cx| {
                            cx.stop_propagation();
                            w.focus(&this.session.read(cx).focus_handle.clone(), cx);
                            this.session.update(cx, |s, cx| {
                                if s.ime_state.is_none() {
                                    s.select_table_cell(r, c);
                                    cx.notify();
                                }
                            });
                        }))
                        .child(value),
                );
            }
            grid = grid.child(line);
        }

        let writable = !session.read_only && session.ime_state.is_none();
        let button = |id: &'static str,
                      label: &'static str,
                      title: &'static str,
                      shortcut: &'static str,
                      enabled: bool,
                      action: fn(&mut EditorSession)| {
            let is_save = id == "tbl-save";
            let tip = format!("{title} · {shortcut}");
            div()
                .id(id)
                .debug_selector(|| id.to_owned())
                .role(Role::Button)
                .aria_label(title)
                .aria_keyshortcuts(shortcut)
                .h(px(25.))
                .min_w(px(24.))
                .px(px(5.))
                .rounded(px(5.))
                .flex()
                .items_center()
                .justify_center()
                .bg(if is_save {
                    theme.active_selection_bg
                } else {
                    theme.bg_button
                })
                .text_color(if is_save {
                    theme.active_selection_fg
                } else {
                    theme.fg_primary
                })
                .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                .when(!enabled, |d| {
                    d.opacity(0.4)
                        .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                })
                .when(enabled, |d| {
                    d.cursor_pointer()
                        .hover(move |d| d.bg(theme.bg_button_hover).text_color(theme.fg_primary))
                        .on_editor_action(cx.listener(move |this, _, w, cx| {
                            cx.stop_propagation();
                            w.focus(&this.session.read(cx).focus_handle.clone(), cx);
                            this.session.update(cx, |s, cx| {
                                action(s);
                                cx.notify();
                            });
                        }))
                })
                .child(label)
        };
        let controls = div()
            .w_full()
            .flex_shrink_0()
            .flex()
            .flex_wrap()
            .gap(px(6.))
            .justify_between()
            .child(
                div()
                    .flex()
                    .gap(px(4.))
                    .items_center()
                    .child(self.tr("Rows", "行"))
                    .child(button(
                        "tbl-remove-row",
                        "−",
                        self.tr("Remove current row", "删除当前行"),
                        "Ctrl+Shift+↑",
                        writable && rows > 1,
                        EditorSession::table_remove_row,
                    ))
                    .child(rows.to_string())
                    .child(button(
                        "tbl-add-row",
                        "+",
                        self.tr("Append row", "追加一行"),
                        "Ctrl+Shift+↓",
                        writable,
                        EditorSession::table_add_row,
                    )),
            )
            .child(
                div()
                    .flex()
                    .gap(px(4.))
                    .items_center()
                    .child(self.tr("Cols", "列"))
                    .child(button(
                        "tbl-remove-col",
                        "−",
                        self.tr("Remove current column", "删除当前列"),
                        "Ctrl+Shift+←",
                        writable && cols > 1,
                        EditorSession::table_remove_col,
                    ))
                    .child(cols.to_string())
                    .child(button(
                        "tbl-add-col",
                        "+",
                        self.tr("Append column", "追加一列"),
                        "Ctrl+Shift+→",
                        writable,
                        EditorSession::table_add_col,
                    )),
            )
            .child(
                div()
                    .flex()
                    .gap(px(4.))
                    .child(button(
                        "tbl-cancel",
                        self.tr("Cancel", "取消"),
                        self.tr("Cancel table edits", "取消修改"),
                        "Esc",
                        true,
                        |s| s.close_table(false),
                    ))
                    .child(button(
                        "tbl-save",
                        self.tr("Save", "保存"),
                        self.tr("Save table", "保存表格"),
                        "Ctrl+Enter",
                        writable,
                        |s| s.close_table(true),
                    )),
            );

        div()
            .id("floating-table-popover")
            .role(Role::Dialog)
            .aria_label(self.tr("Table editor", "编辑表格"))
            .absolute()
            .top(px(56.))
            .right(relative(0.025))
            .w(px(400.))
            .max_w(relative(0.95))
            .max_h(relative(0.8))
            .p(px(12.))
            .bg(theme.bg_popover)
            .text_color(theme.fg_primary)
            .border_1()
            .border_color(theme.border_popover)
            .rounded(px(8.))
            .shadow_md()
            .occlude()
            .flex()
            .flex_col()
            .gap(px(8.))
            .text_xs()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(controls)
            .child(grid.scrollbar(handle, ScrollbarAxis::Both))
            .child(
                div()
                    .flex_shrink_0()
                    .text_color(theme.fg_secondary)
                    .child(self.tr(
                        "Tab / arrows to move · Ctrl+Enter to save · Esc to cancel",
                        "Tab 或方向键移动 · Ctrl+Enter 保存 · Esc 取消",
                    )),
            )
            .into_any_element()
    }
}
