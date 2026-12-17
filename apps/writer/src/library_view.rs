//! All list actions, including shift ranges, operate on the projected rows.
//! The separate source index is only dereferenced when GPUI asks to draw a row.
use super::*;
use gpui_kit::{
    AnyElement, ScrollStrategy, UniformListScrollHandle, component::tooltip::Tooltip, svg,
    uniform_list,
};
use writer_store::schema::StoreError;

// Only the common subset of GPUI Kit icons is embedded by the app. Draw
// the same pushpin in outline and solid so state also reads in monochrome.
const PIN_OUTLINE: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20" viewBox="0 0 20 20"><path d="M11.5 1.8 18.2 8.5H16l-4.3 4.3.2 3-7.7-7.7 3 .2L11.5 4zM8 12 2 18" stroke="black" stroke-linejoin="round" stroke-linecap="round" stroke-width="1.6" fill="none"/></svg>"#;
const PIN_SOLID: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20" viewBox="0 0 20 20"><path d="M11.5 1.8 18.2 8.5H16l-4.3 4.3.2 3-7.7-7.7 3 .2L11.5 4zM8 12 2 18" stroke="black" stroke-linejoin="round" stroke-linecap="round" stroke-width="1.6" fill="black"/></svg>"#;

#[derive(Default)]
pub(super) struct SheetList {
    pub(super) visible: Vec<usize>,
    pub(super) anchor: Option<SheetId>,
    pub(super) lead: Option<SheetId>,
    filter: Option<(String, SearchScope)>,
    pub(super) scope: Option<SearchScope>,
    snippets: HashMap<SheetId, String>,
    search: Option<gpui_kit::Task<()>>,
    request: u64,
    pending: bool,
    preserve_edit: Option<(SheetId, String, SearchScope)>,
    empty_result: bool,
    scroll: UniformListScrollHandle,
    undo: Option<(GroupId, Vec<SheetId>)>,
}
impl SheetList {
    pub(super) fn invalidate(&mut self) {
        self.filter = None;
        self.request += 1;
    }
    pub(super) fn refresh_after_edit(&mut self, id: &SheetId) {
        if let Some((query, scope)) = &self.filter
            && !query.is_empty()
        {
            self.preserve_edit = Some((id.clone(), query.clone(), *scope));
        }
    }
    pub(super) fn includes(&self, id: &SheetId) -> bool {
        self.filter.as_ref().is_none_or(|(q, _)| q.is_empty()) || self.snippets.contains_key(id)
    }
}

#[derive(Clone)]
pub(super) struct DraggedSheet {
    pub(super) id: SheetId,
    pub(super) generation: u64,
    title: String,
}
impl Render for DraggedSheet {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .bg(rgb(0x145e55))
            .text_color(rgb(0xffffff))
            .px(px(12.))
            .py(px(6.))
            .rounded(px(8.))
            .shadow_md()
            .child(self.title.clone())
    }
}
impl WriterWorkspace {
    pub(super) fn sheet_filter_off(&mut self) {
        self.show_sheet_filter = false;
        self.list.preserve_edit = None;
        self.list.invalidate();
    }

    pub(super) fn reveal_selection(&mut self) {
        if let Some(i) = self.list.visible.iter().position(|&i| {
            self.sheets
                .get(i)
                .is_some_and(|s| Some(&s.id) == self.active_sheet_id.as_ref())
        }) {
            self.list.scroll.scroll_to_item(i, ScrollStrategy::Center);
        }
    }

    pub(super) fn refresh_query(&mut self, cx: &mut Context<Self>) {
        let query = if self.show_sheet_filter {
            self.sheet_filter_input
                .read(cx)
                .value()
                .trim()
                .to_lowercase()
        } else {
            String::new()
        };
        let scope = self.list.scope.unwrap_or(SearchScope::All);
        let key = (query.clone(), scope);
        if self.list.filter.as_ref() == Some(&key) {
            return;
        }
        let preserve = self.list.preserve_edit.take().filter(|(id, q, mode)| {
            Some(id) == self.active_sheet_id.as_ref() && q == &query && *mode == scope
        });
        self.list.filter = Some(key);
        self.list.request += 1;
        self.list.search = None;
        self.list.snippets.clear();
        self.list.pending = false;
        if query.is_empty() {
            self.list.visible = (0..self.sheets.len()).collect();
            if std::mem::take(&mut self.list.empty_result)
                && self.library_view != LibraryFilterView::Trash
                && self.active_sheet_id.is_none()
                && let Some(first) = self.sheets.first()
            {
                self.open_sheet(first.id.clone(), cx);
            }
            self.reveal_selection();
            return;
        }
        let seq = self.list.request;
        let generation = self.generation;
        let repo = self.repo.clone();
        let trash = self.library_view == LibraryFilterView::Trash;
        self.list.visible.clear();
        if trash {
            self.list.visible = self
                .sheets
                .iter()
                .enumerate()
                .filter_map(|(i, row)| {
                    (row.title.to_lowercase().contains(&query)
                        || row.preview.to_lowercase().contains(&query))
                    .then_some(i)
                })
                .collect();
            return;
        }
        self.list.pending = true;
        self.context_menu = None;
        self.list.search = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { repo.search_sheets(&query, scope) })
                .await;
            let _ = this.update(cx, |s, cx| {
                if s.generation != generation || s.list.request != seq {
                    return;
                }
                s.list.pending = false;
                match result {
                    Ok(hits) => s.list.snippets = hits,
                    Err(e) => s.status_banner = format!("Search failed · {e}"),
                }
                let mut visible = Vec::new();
                for (i, row) in s.sheets.iter().enumerate() {
                    if s.list.snippets.contains_key(&row.id) {
                        visible.push(i);
                    }
                }
                if let Some((id, _, _)) = preserve
                    && s.active_sheet_id.as_ref() == Some(&id)
                    && !s.list.snippets.contains_key(&id)
                {
                    // An edited match disappeared. Never redirect the next
                    // keystroke to an unrelated row behind the user's back.
                    s.sheet_filter_off();
                    s.status_banner =
                        s.ui.text(
                            "Filter cleared to keep the edited note open",
                            "当前笔记已不匹配，已清除筛选并保留编辑位置",
                        )
                        .into();
                    s.sync_continuous_stream(cx);
                    cx.notify();
                    return;
                }
                s.list.visible = visible;
                s.selected_sheets
                    .retain(|id| s.list.snippets.contains_key(id));
                if s.list
                    .anchor
                    .as_ref()
                    .is_some_and(|id| !s.list.includes(id))
                {
                    s.list.anchor = None;
                }
                if s.active_sheet_id
                    .as_ref()
                    .is_none_or(|id| !s.list.includes(id))
                    && !s.has_child(cx)
                {
                    if let Some(&i) = s.list.visible.first() {
                        s.open_sheet(s.sheets[i].id.clone(), cx);
                    } else {
                        s.list.empty_result = true;
                        s.drain_edits(cx);
                        s.remember_anchor(cx);
                        s.clear_active_sheet(cx);
                    }
                }
                s.sync_continuous_stream(cx);
                cx.notify();
            });
        }));
    }

    pub(super) fn render_filter(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let scope = self.list.scope.unwrap_or(SearchScope::All);
        let theme = self.theme();
        div()
            .w_full()
            .flex()
            .items_center()
            .gap(px(4.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(&self.sheet_filter_input)),
            )
            .child(
                div()
                    .id("filter-scope")
                    .rounded(px(5.))
                    .bg(theme.bg_button)
                    .px(px(5.))
                    .py(px(3.))
                    .text_xs()
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |s, _, _, cx| {
                            s.list.scope = Some(match scope {
                                SearchScope::All => SearchScope::Title,
                                SearchScope::Title => SearchScope::Keywords,
                                SearchScope::Keywords => SearchScope::All,
                            });
                            cx.notify();
                        }),
                    )
                    .child(match scope {
                        SearchScope::All => self.ui.text("Text", "全文"),
                        SearchScope::Title => self.ui.text("Title", "标题"),
                        SearchScope::Keywords => self.ui.text("Tags", "标签"),
                    }),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme.fg_muted)
                    .child(self.list.visible.len().to_string()),
            )
            .child(
                div()
                    .id("close-filter")
                    .px(px(4.))
                    .cursor_pointer()
                    .role(gpui_kit::Role::Button)
                    .aria_label(self.ui.text("Clear filter", "清除筛选"))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|s, _, w, cx| {
                            s.sheet_filter_off();
                            w.focus(&s.ui.list_focus, cx);
                            cx.notify();
                        }),
                    )
                    .child("×"),
            )
    }

    fn select_row(&mut self, id: SheetId, shift: bool, ctrl: bool, cx: &mut Context<Self>) {
        if self.has_child(cx) {
            return;
        }
        self.active_editor_pane = EditorPaneSide::Primary;
        let ids: Vec<_> = self
            .list
            .visible
            .iter()
            .filter_map(|&i| self.sheets.get(i).map(|s| s.id.clone()))
            .collect();
        let Some(idx) = ids.iter().position(|k| *k == id) else {
            return;
        };
        let lead = id.clone();
        if shift {
            let anchor = self.list.anchor.as_ref().or(self.active_sheet_id.as_ref());
            let start = ids.iter().position(|k| Some(k) == anchor).unwrap_or(idx);
            self.selected_sheets = ids[idx.min(start)..=idx.max(start)].to_vec();
        } else if ctrl {
            self.list.anchor = Some(id.clone());
            let mut selection = self.selected_sheets.iter().cloned().collect::<HashSet<_>>();
            if !selection.remove(&id) {
                selection.insert(id);
            }
            self.selected_sheets = ids.into_iter().filter(|k| selection.contains(k)).collect();
        } else {
            self.open_sheet(id, cx);
            return;
        }
        if let Some(first) = self.selected_sheets.first()
            && self
                .active_sheet_id
                .as_ref()
                .is_none_or(|id| !self.selected_sheets.contains(id))
        {
            let anchor = self.list.anchor.clone();
            let selected = self.selected_sheets.clone();
            self.open_sheet(first.clone(), cx);
            self.list.anchor = anchor;
            self.selected_sheets = selected;
        }
        self.list.lead = Some(lead);
        self.sync_continuous_stream(cx);
        cx.notify();
    }

    pub(super) fn pin_action_label(&self, pinned: bool) -> &'static str {
        if pinned {
            self.ui.text("Unpin from Group", "取消置顶")
        } else {
            self.ui.text("Pin to Top of Group", "在组内置顶")
        }
    }

    pub(super) fn request_pin(
        &mut self,
        id: SheetId,
        pinned: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.context_menu = None;
        cx.notify();
        let LibraryFilterView::Group(group) = self.library_view.clone() else {
            return;
        };
        if self.list.pending || !self.list.includes(&id) {
            return;
        }
        self.after_save(window, cx, move |s, _, cx| {
            if s.library_view != LibraryFilterView::Group(group.clone()) {
                return;
            }
            let result = if s.store.is_read_only() {
                Err(StoreError::ReadOnly)
            } else {
                s.repo.set_sheet_pinned(&group, &id, pinned)
            };
            match result {
                Ok(()) => {
                    // The order snapshot for a previous drag is scoped to
                    // its old partition. Never replay it across the boundary.
                    s.list.undo = None;
                    s.status_banner.clear();
                    s.refresh_lists();
                    s.refresh_query(cx);
                    s.sync_continuous_stream(cx);
                }
                Err(StoreError::SheetPinLimit) => {
                    s.status_banner =
                        s.ui.text(
                            "This group has 3 pinned notes. Unpin one first.",
                            "每组最多置顶 3 篇笔记，请先取消一篇置顶。",
                        )
                        .into();
                }
                Err(StoreError::ReadOnly) => {
                    s.status_banner =
                        s.ui.text(
                            "This group is read-only. Pins cannot be changed.",
                            "当前组为只读，无法更改置顶。",
                        )
                        .into();
                }
                Err(error) => s.status_banner = error.to_string(),
            }
            cx.notify();
        });
    }

    fn reorder(&mut self, id: &SheetId, target: &SheetId, cx: &mut Context<Self>) {
        if id == target || !self.saved(cx) {
            return;
        }
        let LibraryFilterView::Group(gid) = &self.library_view else {
            return;
        };
        if self.sort_mode != SortMode::Manual {
            return;
        }
        let Some(row) = self.sheets.iter().find(|r| r.id == *id) else {
            return;
        };
        let selected: HashSet<_> = if self.selected_sheets.contains(id) {
            self.selected_sheets.iter().collect()
        } else {
            HashSet::from([id])
        };
        if selected.contains(target) {
            return;
        }
        if self
            .sheets
            .iter()
            .any(|r| (r.id == *target || selected.contains(&r.id)) && r.pinned != row.pinned)
        {
            self.status_banner = self
                .ui
                .text(
                    "Drag within the same section, or use the pin button to change sections.",
                    "请在同一区域内拖动，点击图钉可置顶或取消置顶。",
                )
                .into();
            cx.notify();
            return;
        }
        let mut ids = self
            .list
            .visible
            .iter()
            .filter_map(|i| self.sheets.get(*i))
            .filter(|r| r.pinned == row.pinned)
            .map(|r| r.id.clone())
            .collect::<Vec<_>>();
        let (Some(from), Some(to)) = (
            ids.iter().position(|x| x == id),
            ids.iter().position(|x| x == target),
        ) else {
            return;
        };
        let previous = ids.clone();
        let moving = ids
            .iter()
            .filter(|k| selected.contains(k))
            .cloned()
            .collect::<Vec<_>>();
        ids.retain(|k| !selected.contains(k));
        let Some(index) = ids.iter().position(|k| k == target) else {
            return;
        };
        let at = index + usize::from(from < to);
        ids.splice(at..at, moving);
        match self.repo.reorder_sheets(gid, &ids) {
            Ok(()) => {
                self.list.undo = Some((gid.clone(), previous));
                self.refresh_lists();
                self.sync_continuous_stream(cx);
                self.status_banner = "Reordered · Ctrl+Z in the list to undo".into();
            }
            Err(e) => self.status_banner = e.to_string(),
        }
        cx.notify();
    }

    pub(super) fn render_sheet_rows(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let owner = cx.entity();
        let focused = self.ui.list_focus.is_focused(window);
        let count = self.list.visible.len();
        if count == 0 {
            return div()
                .text_sm()
                .p(px(10.))
                .text_color(self.theme().fg_muted)
                .child(if self.list.pending {
                    self.ui.text("Searching…", "正在查找…")
                } else if self.show_sheet_filter {
                    self.ui.text("No matches", "未找到结果")
                } else if self.library_view == LibraryFilterView::Trash {
                    self.ui.text("Trash is empty", "废纸篓为空")
                } else {
                    self.ui.text("No notes yet", "暂无笔记")
                })
                .into_any_element();
        }
        uniform_list("sheet-rows", count, move |range, _, cx| {
            owner.update(cx, |s, cx| {
                range
                    .filter_map(|ix| {
                        s.list
                            .visible
                            .get(ix)
                            .and_then(|&i| s.sheets.get(i))
                            .map(|row| s.render_row(row, focused, cx))
                    })
                    .collect()
            })
        })
        .flex_1()
        .min_h_0()
        .w_full()
        .track_scroll(&self.list.scroll)
        .into_any_element()
    }
    fn render_row(&self, row: &SheetSummary, focused: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme();
        let selected = self.selected_sheets.contains(&row.id);
        let bg = if selected && focused {
            theme.active_selection_bg
        } else if selected {
            theme.inactive_sheet_bg
        } else {
            theme.bg_sheet_list
        };
        let fg = if selected && focused {
            theme.active_selection_fg
        } else {
            theme.fg_primary
        };
        let muted = if selected && focused {
            fg
        } else {
            theme.fg_muted
        };
        let trash = self.library_view == LibraryFilterView::Trash;
        let click = row.id.clone();
        let ctx_id = click.clone();
        let mut title = String::new();
        if row.glued_chain_id.is_some() && self.sort_mode.shows_glue_lines() {
            title.push_str("┃ ");
        }
        if row.favorite {
            title.push_str("★ ");
        }
        title.push_str(&writer_ui::preview::link_labels(self.ui.note_title(&row.title)).0);
        let preview = self
            .list
            .snippets
            .get(&row.id)
            .cloned()
            .unwrap_or_else(|| writer_ui::preview::summary_labels(&row.preview));
        let target = row.id.clone();
        let release = target.clone();
        let lines = if trash {
            1.
        } else {
            f32::from(self.prefs.preview_lines)
        };
        let height = 42.
            + lines * 17.
            + if self.prefs.show_sheet_details && !trash {
                18.
            } else {
                0.
            };
        let group_view = matches!(self.library_view, LibraryFilterView::Group(_));
        let pinned = group_view && row.pinned;
        let label = if pinned {
            format!("{} · {title}", self.ui.text("Pinned", "已置顶"))
        } else {
            title.clone()
        };
        let mut card = div()
            .debug_selector(|| format!("sheet-{}", row.id.0))
            .id(gpui_kit::ElementId::Name(
                format!("sheet-{}", row.id.0).into(),
            ))
            .role(gpui_kit::Role::ListBoxOption)
            .aria_label(label)
            .group("sheet-row")
            .h(px(height - 4.))
            .px(px(11.))
            // With the 19px pin, the title and each preview line need
            // a fixed height. Do not let flex shrink the final preview line.
            .py(px(7.))
            .rounded(px(8.))
            .bg(bg)
            .text_color(fg)
            .hover(move |s| s.bg(if selected { bg } else { theme.bg_button_hover }))
            .flex()
            .flex_col()
            .gap(px(3.))
            .overflow_hidden()
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |s, ev: &gpui_kit::MouseDownEvent, w, cx| {
                    if trash {
                        return;
                    }
                    s.context_menu = None;
                    w.focus(&s.ui.list_focus, cx);
                    if !ev.modifiers.shift
                        && !ev.modifiers.control
                        && s.selected_sheets.len() > 1
                        && s.selected_sheets.contains(&click)
                    {
                        return;
                    }
                    s.select_row(click.clone(), ev.modifiers.shift, ev.modifiers.control, cx);
                    if ev.click_count >= 2 {
                        s.focus_editor(w, cx);
                    }
                }),
            )
            .on_click(cx.listener(move |s, ev: &gpui_kit::ClickEvent, w, cx| {
                let mods = ev.modifiers();
                if !trash
                    && !mods.shift
                    && !mods.control
                    && s.selected_sheets.len() > 1
                    && s.selected_sheets.contains(&release)
                {
                    s.select_row(release.clone(), false, false, cx);
                    if ev.click_count() >= 2 {
                        s.focus_editor(w, cx);
                    }
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |s, ev: &gpui_kit::MouseDownEvent, w, cx| {
                    cx.stop_propagation();
                    w.focus(&s.ui.list_focus, cx);

                    s.context_menu = Some(ContextMenuState {
                        position: ev.position,
                        target: ContextMenuTarget::Sheet {
                            id: ctx_id.clone(),
                            trashed: trash,
                        },
                    });
                    cx.notify();
                }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .h(px(19.))
                    .flex_shrink_0()
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .text_sm()
                    .line_height(px(19.))
                    .child(div().flex_1().min_w_0().truncate().child(title.clone()))
                    .when(group_view, |bar| {
                        let a11y_id = row.id.clone();
                        let accessible = cx.listener(move |s, _: &(), w, cx| {
                            s.request_pin(a11y_id.clone(), !pinned, w, cx)
                        });
                        let id = row.id.clone();
                        let label = self.pin_action_label(pinned);
                        let pin_color = if selected && focused {
                            fg
                        } else if pinned {
                            theme.accent
                        } else {
                            muted
                        };
                        bar.child(
                            div()
                                .debug_selector(|| format!("pin-{}", id.0))
                                .id(gpui_kit::ElementId::Name(format!("pin-{}", id.0).into()))
                                .role(gpui_kit::Role::Button)
                                .aria_label(label)
                                .aria_keyshortcuts("Ctrl+P")
                                .aria_toggled(pinned.into())
                                .size(px(19.))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(4.))
                                .opacity(if pinned { 1. } else { 0. })
                                .group_hover("sheet-row", |el| el.opacity(1.))
                                .hover(|el| el.bg(gpui_kit::rgba(0x6b9b8133)))
                                .tooltip(move |w, cx| Tooltip::new(label).build(w, cx))
                                .on_a11y_action(
                                    gpui_kit::AccessibleAction::Click,
                                    move |_, w, cx| accessible(&(), w, cx),
                                )
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |s, _: &gpui_kit::ClickEvent, w, cx| {
                                    cx.stop_propagation();
                                    s.request_pin(id.clone(), !pinned, w, cx);
                                }))
                                .child(
                                    svg()
                                        .data(if pinned { PIN_SOLID } else { PIN_OUTLINE })
                                        .size(px(15.))
                                        .text_color(pin_color),
                                ),
                        )
                    }),
            );
        if trash {
            let id = row.id.clone();
            card = card.child(
                div()
                    .id(gpui_kit::ElementId::Name(
                        format!("put-back-{}", row.id.0).into(),
                    ))
                    .text_xs()
                    .text_color(if selected && focused {
                        fg
                    } else {
                        theme.accent
                    })
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |s, _, _, cx| s.put_back_trashed_sheet(id.clone(), cx)),
                    )
                    .child(self.ui.text("Put Back", "放回")),
            );
        } else {
            card = card
                .when(lines > 0., |card| {
                    card.child(
                        div()
                            .text_xs()
                            .line_height(px(17.))
                            .max_h(px(17. * lines))
                            .flex_shrink_0()
                            .overflow_hidden()
                            .text_color(muted)
                            .child(preview),
                    )
                })
                .when(self.prefs.show_sheet_details, |card| {
                    let days = now_secs().saturating_sub(row.updated_at) / 86400;
                    let time = if days == 0 {
                        self.ui.text("Today", "今天").to_owned()
                    } else {
                        format!("{days} {}", self.ui.text("days ago", "天前"))
                    };
                    card.child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .line_height(px(15.))
                            .truncate()
                            .child(time),
                    )
                })
                .on_drag(
                    DraggedSheet {
                        id: row.id.clone(),
                        title,
                        generation: self.generation,
                    },
                    |drag, _, _, cx| cx.new(|_| drag.clone()),
                )
                .drag_over::<DraggedSheet>(move |style, _, _, _| {
                    style.border_t_2().border_color(theme.accent)
                })
                .on_drop(cx.listener(move |s, drag: &DraggedSheet, w, cx| {
                    if drag.generation != s.generation {
                        return;
                    }
                    let (id, to) = (drag.id.clone(), target.clone());
                    s.after_save(w, cx, move |s, _, cx| s.reorder(&id, &to, cx));
                }));
        }
        div().h(px(height)).child(card).into_any_element()
    }

    pub(super) fn handle_navigation_key(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = ev.keystroke.key.as_str();
        let mods = ev.keystroke.modifiers;
        let list = self.ui.list_focus.is_focused(window);
        let lib = self.ui.library_focus.is_focused(window);
        if key == "escape" && self.hidden_restore_stack.is_some() {
            self.toggle_hide_interface(window, cx);
            return true;
        }
        if key == "escape" && self.ui.more {
            self.ui.more = false;
            cx.notify();
            return true;
        }
        if mods.control && key == "enter" && !self.has_child(cx) {
            if list {
                self.show_pane(Pane::Library, false, window, cx);
                window.focus(&self.ui.library_focus, cx);
            } else {
                self.show_pane(Pane::Sheets, false, window, cx);
                window.focus(&self.ui.list_focus, cx);
            }
            cx.notify();
            return true;
        }
        if (list || lib) && key == "enter" {
            if lib {
                self.show_pane(Pane::Sheets, false, window, cx);
                window.focus(&self.ui.list_focus, cx);
            } else {
                self.focus_editor(window, cx);
            }
            cx.notify();
            return true;
        }
        if list
            && mods.control
            && !mods.alt
            && !mods.shift
            && key == "p"
            && matches!(self.library_view, LibraryFilterView::Group(_))
        {
            if !ev.is_held
                && let Some(id) = self.list.lead.as_ref().or(self.active_sheet_id.as_ref())
                && let Some(row) = self.sheets.iter().find(|r| &r.id == id)
            {
                self.request_pin(id.clone(), !row.pinned, window, cx);
            }
            return true;
        }
        if list
            && mods.control
            && key == "z"
            && let Some((gid, ids)) = self.list.undo.take()
        {
            match self.repo.reorder_sheets(&gid, &ids) {
                Ok(()) => {
                    self.refresh_lists();
                    self.sync_continuous_stream(cx);
                }
                Err(e) => self.status_banner = e.to_string(),
            }
            cx.notify();
            return true;
        }
        if list && mods.control && key == "backspace" {
            if self.list.pending {
                return true;
            }
            let ids = self.selected_sheets.clone();
            self.after_save(window, cx, move |s, _, cx| s.trash_ids(ids, cx));
            return true;
        }
        if (key == "up" || key == "down") && (list || lib || mods.control && mods.alt) {
            let delta = if key == "down" { 1 } else { -1 };
            if lib {
                let current = self
                    .groups
                    .iter()
                    .position(|g| g.id == self.active_group_id)
                    .unwrap_or(0);
                if let Some(row) = self.groups.get(current.saturating_add_signed(delta)) {
                    self.select_library_view(LibraryFilterView::Group(row.id.clone()), cx);
                }
            } else if self.library_view != LibraryFilterView::Trash {
                let index = self
                    .list
                    .visible
                    .iter()
                    .position(|&i| {
                        self.sheets.get(i).is_some_and(|r| {
                            Some(&r.id) == self.list.lead.as_ref().or(self.active_sheet_id.as_ref())
                        })
                    })
                    .unwrap_or_default();
                let n = index.saturating_add_signed(delta);
                if let Some(row) = self.list.visible.get(n).and_then(|i| self.sheets.get(*i)) {
                    self.select_row(row.id.clone(), mods.shift, false, cx);
                    self.list.scroll.scroll_to_item(n, ScrollStrategy::Center);
                }
            }
            return true;
        }
        false
    }
}

impl WriterWorkspace {
    pub(super) fn list_preferences(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let theme = self.theme();
        let mut row = div()
            .flex()
            .items_center()
            .gap(px(7.))
            .child(self.ui.text("Preview lines", "摘要行数"));
        for n in 0..=4u8 {
            row = row.child(
                div()
                    .id(("preview-lines", n as usize))
                    .role(gpui_kit::Role::Button)
                    .aria_label(format!("{n} {}", self.ui.text("preview lines", "行摘要")))
                    .rounded(px(5.))
                    .bg(if n == self.prefs.preview_lines {
                        theme.active_selection_bg
                    } else {
                        theme.bg_button
                    })
                    .text_color(if n == self.prefs.preview_lines {
                        theme.active_selection_fg
                    } else {
                        theme.fg_primary
                    })
                    .px(px(8.))
                    .py(px(4.))
                    .cursor_pointer()
                    .child(n.to_string())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |s, _, _, cx| {
                            s.prefs.preview_lines = n;
                            s.apply_preferences_to_ui(true, cx);
                        }),
                    ),
            );
        }
        row.child(
            div()
                .id("sheet-details")
                .cursor_pointer()
                .rounded(px(4.))
                .px(px(6.))
                .py(px(4.))
                .bg(theme.bg_button)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|s, _, _, cx| {
                        s.prefs.show_sheet_details = !s.prefs.show_sheet_details;
                        s.apply_preferences_to_ui(true, cx);
                    }),
                )
                .child(format!(
                    "{} {}",
                    if self.prefs.show_sheet_details {
                        "✓"
                    } else {
                        "○"
                    },
                    self.ui.text("Modified date", "修改时间")
                )),
        )
    }
    pub(super) fn group_drop(
        &self,
        row: gpui_kit::Stateful<gpui_kit::Div>,
        gid: GroupId,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        let theme = self.theme();
        row.drag_over::<DraggedSheet>(move |style, _, _, _| {
            style
                .bg(theme.bg_button_hover)
                .border_1()
                .border_color(theme.accent)
        })
        .on_drop(cx.listener(move |s, drag: &DraggedSheet, w, cx| {
            if drag.generation != s.generation || s.has_child(cx) {
                return;
            }
            let ids = if s.selected_sheets.contains(&drag.id) {
                s.selected_sheets.clone()
            } else {
                vec![drag.id.clone()]
            };
            if !ids.iter().all(|id| s.list.includes(id)) {
                return;
            }
            let dest = gid.clone();
            s.after_save(w, cx, move |s, _, cx| s.move_to_group(&ids, &dest, cx));
        }))
    }
    fn move_to_group(&mut self, ids: &[SheetId], dest: &GroupId, cx: &mut Context<Self>) {
        match self.repo.transfer_many(ids, dest, now_secs()) {
            Ok(moved) => {
                for session in std::iter::once(&self.editor_session).chain(&self.secondary_session)
                {
                    if moved.contains(&session.read(cx).snapshot.id) {
                        session.update(cx, |s, cx| {
                            s.snapshot.group_id = dest.clone();
                            cx.notify();
                        });
                    }
                }
                let copies = moved.iter().filter(|id| !ids.contains(id)).count();
                self.reconcile_deleted(cx);
                self.status_banner = format!(
                    "Moved {} · copied {} templates",
                    moved.len() - copies,
                    copies
                );
            }
            Err(e) => self.status_banner = format!("Could not move notes · {e}"),
        }
        cx.notify();
    }
}
