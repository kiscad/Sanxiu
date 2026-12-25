//! Library quick-open and pane-local, revision-bound find and replace.
use super::*;
use gpui_kit::{
    Div, ScrollStrategy, Stateful, UniformListScrollHandle, component::input::InputEvent,
    uniform_list,
};
use writer_core::{
    Revision, SearchHit,
    search::{can_replace_hit, replacement_transaction},
};
type Root = Stateful<Div>;
pub(super) type ResultRow = (writer_core::QuickOpenCandidate, String);

#[derive(Default)]
pub(super) struct SearchState {
    pub(super) quick_scope: Option<SearchScope>,
    pub(super) quick_scroll: UniformListScrollHandle,
    pub(super) loading: bool,
    pub(super) quick_error: Option<String>,
    pub(super) open_pending: Option<bool>,
    options: SearchOptions,
    key: Option<(SheetId, Revision, EditorPaneSide, String, SearchOptions)>,
    hits: Vec<SearchHit>,
    replaceable: usize,
    last_selection: Option<Selection>,
    message: Option<String>,
}

impl WriterWorkspace {
    pub(super) fn init_search(&self, cx: &mut Context<Self>) {
        for input in [
            &self.quick_open_input,
            &self.find_input,
            &self.replace_input,
            &self.sheet_filter_input,
            &self.font_search_input,
        ] {
            cx.subscribe(input, |s, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    s.search.message = None;
                    cx.notify();
                }
            })
            .detach();
        }
    }

    pub(super) fn clear_search_highlights(&mut self, cx: &mut Context<Self>) {
        self.search.key = None;
        self.search.message = None;
        for session in std::iter::once(&self.editor_session).chain(&self.secondary_session) {
            if !session.read(cx).find_ranges.is_empty() {
                session.update(cx, |s, cx| {
                    s.find_ranges.clear();
                    cx.notify();
                });
            }
        }
    }

    fn refresh_find(&mut self, cx: &mut Context<Self>) {
        let entity = self.target_editor_session(self.active_editor_pane);
        let editor = entity.read(cx);
        let query = self.find_input.read(cx).value().to_string();
        let key = (
            editor.snapshot.id.clone(),
            editor.snapshot.rev,
            self.active_editor_pane,
            query,
            self.search.options,
        );
        if self.search.key.as_ref() == Some(&key) {
            if self.search.last_selection != Some(editor.selection) {
                self.find_hit_index = None;
                self.search.last_selection = Some(editor.selection);
            }
            return;
        }
        self.search.hits = if self.command_target().as_ref() == Some(&key.0) {
            find_in_sheet(&editor.snapshot, &key.3, self.search.options)
        } else {
            Vec::new()
        };
        self.find_hit_index = None;
        self.search.replaceable = self
            .search
            .hits
            .iter()
            .filter(|h| can_replace_hit(&editor.snapshot, h))
            .count();
        self.search.last_selection = Some(editor.selection);
        self.search.key = Some(key);
        if self.overlay == OverlayMode::FindReplace {
            let ranges = self
                .search
                .hits
                .iter()
                .filter(|h| h.field == MatchField::Body)
                .map(|h| h.byte_range.clone())
                .collect();
            entity.update(cx, |s, cx| {
                s.find_ranges = ranges;
                cx.notify();
            });
        }
    }

    fn show_hit(session: &mut EditorSession, hit: &SearchHit) -> bool {
        if session.child_dirty() || session.ime_state.is_some() || session.active_table.is_some() {
            return false;
        }
        if session.active_footnote.is_some() {
            session.close_footnote(false);
        }
        match &hit.field {
            MatchField::Body => session.set_selection(Selection::range(
                ByteOffset(hit.byte_range.start),
                ByteOffset(hit.byte_range.end),
            )),
            MatchField::Footnote(id) => {
                let Some(note) = session.snapshot.object_by_id(id) else {
                    return false;
                };
                session.set_selection(Selection::range(note.start, note.end));
                if !session.open_footnote(id) {
                    return false;
                }
                session.select_child_range(hit.byte_range.clone());
            }
        }
        true
    }

    pub(super) fn jump_to_find_hit(&mut self, delta: isize, cx: &mut Context<Self>) {
        self.refresh_find(cx);
        let entity = self.target_editor_session(self.active_editor_pane);
        let editor = entity.read(cx);
        let caret = editor.selection.ordered_range().start.0;
        let hits = &self.search.hits;
        if hits.is_empty() {
            if self.overlay == OverlayMode::FindReplace {
                self.search.message = None;
            } else {
                self.status_banner = self.ui.text("No matches", "没有匹配项").into();
            }
            cx.notify();
            return;
        }
        let anchor = |h: &SearchHit| match &h.field {
            MatchField::Body => h.byte_range.start,
            MatchField::Footnote(id) => editor.snapshot.object_by_id(id).map_or(0, |o| o.start.0),
        };
        let next = match self.find_hit_index {
            None if delta < 0 => hits
                .iter()
                .rposition(|h| anchor(h) <= caret)
                .unwrap_or(hits.len() - 1),
            None => hits.iter().position(|h| anchor(h) >= caret).unwrap_or(0),
            Some(current) => (current as isize + delta).rem_euclid(hits.len() as isize) as usize,
        };
        if entity.update(cx, |s, cx| {
            let ok = Self::show_hit(s, &hits[next]);
            cx.notify();
            ok
        }) {
            self.find_hit_index = Some(next);
            self.search.last_selection = Some(entity.read(cx).selection);
            self.search.message = None;
            // The open panel already has a live count. Only a standalone
            // Find Next command needs a workspace notification.
            if self.overlay != OverlayMode::FindReplace {
                self.status_banner = format!(
                    "{} {} / {}",
                    self.ui.text("Match", "匹配"),
                    next + 1,
                    hits.len()
                );
            }
        } else {
            self.search.message = Some(
                self.ui
                    .text("Finish editing the open object first", "请先完成对象编辑")
                    .into(),
            );
        }
        cx.notify();
    }

    pub(super) fn replace_all_in_sheet(&mut self, cx: &mut Context<Self>) {
        self.replace_matches(true, cx);
    }
    fn replace_matches(&mut self, all: bool, cx: &mut Context<Self>) {
        let prior = self.search.key.clone();
        self.refresh_find(cx);
        if prior.is_some() && self.search.key != prior {
            self.search.message = Some(
                self.ui
                    .text(
                        "Matches changed. Check the new count.",
                        "匹配项已变化，请核对数量。",
                    )
                    .into(),
            );
            cx.notify();
            return;
        }
        if !all && self.find_hit_index.is_none() {
            self.jump_to_find_hit(1, cx);
        }
        let entity = self.target_editor_session(self.active_editor_pane);
        let editor = entity.read(cx);
        let replacement = self.replace_input.read(cx).value().to_string();
        let hits = self
            .search
            .hits
            .iter()
            .enumerate()
            .filter(|(i, h)| {
                (all || Some(*i) == self.find_hit_index) && can_replace_hit(&editor.snapshot, h)
            })
            .map(|(_, h)| h.clone())
            .collect::<Vec<_>>();
        let result = if editor.read_only || self.store.is_read_only() {
            self.ui
                .text("Read only · skipped this note", "只读，已跳过这篇笔记")
                .to_string()
        } else if editor.child_dirty()
            || editor.ime_state.is_some()
            || editor.active_table.is_some()
        {
            self.ui
                .text("Finish editing the open object first", "请先完成对象编辑")
                .to_string()
        } else if let Some(tx) =
            replacement_transaction(&editor.snapshot, &hits, &replacement, editor.selection)
        {
            let changed = entity.update(cx, |s, cx| {
                if s.active_footnote.is_some() {
                    s.close_footnote(false);
                }
                let changed = s.commit_transaction(tx);
                cx.notify();
                changed
            });
            if changed {
                let skipped = if all {
                    self.search.hits.len() - hits.len()
                } else {
                    0
                };
                self.refresh_find(cx);
                let undo = keys::label(Cmd::Undo, cx);
                if self.ui.chinese {
                    format!(
                        "已替换 {} 处，跳过 {skipped} 处 · Esc 后 {undo} 撤销",
                        hits.len()
                    )
                } else {
                    format!(
                        "Replaced {} · {skipped} skipped · Esc then {undo} to undo",
                        hits.len()
                    )
                }
            } else {
                self.ui
                    .text("Replacement rejected · no changes", "未能替换，原稿未更改")
                    .to_owned()
            }
        } else {
            self.ui
                .text("No editable matches", "没有可替换的匹配项")
                .to_owned()
        };
        // Instructions for undo only apply while this panel is open.
        self.search.message = Some(result);
        cx.notify();
    }

    pub(super) fn activate_quick_result(
        &mut self,
        id: SheetId,
        reveal: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_child(cx) {
            self.search.quick_error = Some(
                self.ui
                    .text("Finish editing the open object first", "请先完成对象编辑")
                    .into(),
            );
            cx.notify();
            return;
        }
        if self.note_links.picker.is_some() {
            self.insert_note_link(id, window, cx);
            return;
        }
        self.sheet_filter_off();
        if reveal && let Ok(row) = self.repo.sheet_summary(&id) {
            self.active_group_id = row.group_id.clone();
            self.library_view = LibraryFilterView::Group(row.group_id);
            self.show_pane(Pane::Sheets, false, window, cx);
            self.refresh_lists();
        }
        self.open_sheet(id.clone(), cx);
        if self.active_sheet_id.as_ref() != Some(&id) {
            self.search.quick_error = Some(self.status_banner.clone());
            cx.notify();
            return;
        }
        let query = self.quick_open_input.read(cx).value();
        if !query.trim().is_empty() && self.search.quick_scope != Some(SearchScope::Keywords) {
            self.editor_session.update(cx, |s, cx| {
                if let Some(hit) =
                    find_in_sheet(&s.snapshot, query.trim(), SearchOptions::default()).first()
                {
                    Self::show_hit(s, hit);
                    cx.notify();
                }
            });
        }
        self.invalidate_quick_open();
        self.overlay = OverlayMode::None;
        self.prior_focus = None;
        self.focus_editor(window, cx);
        cx.notify();
    }

    pub(super) fn handle_find_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        let command = keys::command(event, cx);
        match self.overlay {
            OverlayMode::QuickOpen if keys::primary(mods, cx) && key == "tab" => {
                let scope = self.search.quick_scope.unwrap_or(SearchScope::All);
                self.search.quick_scope = Some(match (scope, mods.shift) {
                    (SearchScope::All, false) | (SearchScope::Keywords, true) => SearchScope::Title,
                    (SearchScope::Title, false) | (SearchScope::All, true) => SearchScope::Keywords,
                    _ => SearchScope::All,
                });
            }
            OverlayMode::FindReplace
                if key == "enter" || (matches!(command, Some(Cmd::Previous | Cmd::Next))) =>
            {
                if key == "enter"
                    && self.find_show_replace
                    && (keys::primary(mods, cx)
                        || self
                            .replace_input
                            .read(cx)
                            .focus_handle(cx)
                            .is_focused(window))
                {
                    self.replace_matches(keys::primary(mods, cx), cx);
                } else {
                    self.jump_to_find_hit(
                        if command == Some(Cmd::Previous) || (key == "enter" && mods.shift) {
                            -1
                        } else {
                            1
                        },
                        cx,
                    );
                }
            }
            OverlayMode::FindReplace if command == Some(Cmd::Find) => {
                self.leave_overlay(window, cx)
            }
            OverlayMode::QuickOpen
                if matches!(key, "up" | "down" | "pageup" | "pagedown" | "enter") =>
            {
                let query = self.quick_open_input.read(cx).value().to_string();
                let items = self.quick_results(&query, window, cx);
                let n = if self.search.loading {
                    0
                } else {
                    items.len() + self.navigation.captures.rows.len()
                };
                if key == "enter" {
                    self.choose_quick(
                        self.quick_open_selected,
                        keys::primary(mods, cx),
                        window,
                        cx,
                    );
                } else if n > 0 {
                    self.quick_open_selected = match key {
                        "up" => (self.quick_open_selected + n - 1) % n,
                        "down" => (self.quick_open_selected + 1) % n,
                        "pageup" => self.quick_open_selected.saturating_sub(6),
                        _ => (self.quick_open_selected + 6).min(n - 1),
                    };
                    self.search
                        .quick_scroll
                        .scroll_to_item(self.quick_open_selected, ScrollStrategy::Nearest);
                }
            }
            _ => return false,
        }
        cx.stop_propagation();
        cx.notify();
        true
    }

    pub(super) fn render_search(
        &mut self,
        root: Root,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Root {
        match self.overlay {
            OverlayMode::QuickOpen => root.child(self.render_quick(window, cx)),
            OverlayMode::FindReplace => root.child(self.render_find(window, cx)),
            _ => root,
        }
    }

    fn render_quick(&mut self, window: &Window, cx: &mut Context<Self>) -> Root {
        let theme = self.theme();
        let query = self.quick_open_input.read(cx).value().to_string();
        let items = self.quick_results(&query, window, cx);
        let scope = self.search.quick_scope.unwrap_or(SearchScope::All);
        let width = f32::from(window.viewport_size().width);
        let modal = (width - 32.).clamp(250., 590.);
        let mut modes = div().flex().items_center().gap(px(4.)).child(
            div().mr(px(8.)).text_color(theme.fg_muted).child(
                if self.note_links.picker.is_some() {
                    self.ui.text("Insert note link", "插入笔记链接")
                } else {
                    self.ui.text("Library", "全文库")
                },
            ),
        );
        for (mode, en, zh) in [
            (SearchScope::All, "Full text", "全文"),
            (SearchScope::Title, "Titles", "标题"),
            (SearchScope::Keywords, "Tags", "标签"),
        ] {
            modes = modes.child(
                Self::button(
                    self.ui.text(en, zh),
                    self.ui.text(en, zh),
                    scope == mode,
                    &theme,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |s, _, _, cx| {
                        s.search.quick_scope = Some(mode);
                        cx.notify();
                    }),
                ),
            );
        }
        let captures = self.navigation.captures.rows.clone();
        let request = self.navigation.request;
        let total = items.len() + captures.len();
        let mut count = format!(
            "{} {}{}",
            self.ui.text("Notes", "笔记"),
            items.len(),
            if items.len() == 100 { "+" } else { "" }
        );
        if self.navigation.captures.failed {
            count.push_str(self.ui.text(" · Sources unavailable", " · 资料暂不可用"));
        } else if self.navigation.captures.loading {
            count.push_str(self.ui.text(" · Searching sources…", " · 正在搜索资料…"));
        } else if !captures.is_empty() {
            count.push_str(&format!(
                " · {} {}{}",
                self.ui.text("Sources", "资料"),
                captures.len(),
                if captures.len() == 40 { "+" } else { "" }
            ));
        }
        let list = if self.search.loading || self.search.quick_error.is_some() || total == 0 {
            let status = self.search.quick_error.clone().unwrap_or_else(|| {
                if self.search.loading || self.navigation.captures.loading {
                    self.ui.text("Searching…", "正在搜索…").to_owned()
                } else if self.note_links.picker.is_some() || scope == SearchScope::Keywords {
                    self.ui
                        .text("No matching notes", "没有匹配的笔记")
                        .to_owned()
                } else {
                    self.ui.text("No matches", "没有匹配项").to_owned()
                }
            });
            div()
                .p(px(12.))
                .text_color(theme.fg_muted)
                .child(status)
                .into_any_element()
        } else {
            let selected_row = self.quick_open_selected;
            let row_height = if !captures.is_empty()
                || items
                    .iter()
                    .any(|(row, text)| !text.is_empty() && text != &row.title)
            {
                54.
            } else {
                38.
            };
            let h = (total as f32 * row_height)
                .min((f32::from(window.viewport_size().height) - 200.).clamp(64., 386.));
            let owner = cx.entity();
            uniform_list("qo-results-scroll", total, move |range, _, cx| {
                owner.update(cx, |workspace, cx| {
                    range
                        .map(|i| {
                            let (title, group, snippet) = if let Some((row, snippet)) = items.get(i)
                            {
                                let group = if captures.is_empty() {
                                    row.group_name.clone()
                                } else {
                                    format!(
                                        "{} · {}",
                                        workspace.ui.text("Note", "笔记"),
                                        row.group_name
                                    )
                                };
                                (
                                    workspace.ui.note_title(&row.title).to_owned(),
                                    group,
                                    snippet,
                                )
                            } else {
                                let row = &captures[i - items.len()];
                                let mut group = format!(
                                    "{} · {}",
                                    workspace.ui.text("Source", "资料"),
                                    row.platform
                                );
                                if !row.author.is_empty() {
                                    group.push_str(" · ");
                                    group.push_str(&row.author);
                                }
                                (row.title.clone(), group, &row.preview)
                            };
                            let show_snippet = !snippet.is_empty() && snippet != &title;
                            let selected = i == selected_row;
                            let secondary = if selected {
                                theme.active_selection_fg
                            } else {
                                theme.fg_muted
                            };
                            div()
                                .id(("quick-result", i))
                                .w_full()
                                .h(px(row_height))
                                .flex_shrink_0()
                                .p(px(8.))
                                .rounded(px(6.))
                                .cursor_pointer()
                                .when(selected, |d| {
                                    d.bg(theme.active_selection_bg)
                                        .text_color(theme.active_selection_fg)
                                })
                                .when(!selected, |d| d.hover(move |d| d.bg(theme.bg_button_hover)))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |s, e: &gpui_kit::MouseDownEvent, w, cx| {
                                        cx.stop_propagation();
                                        if s.navigation.request == request {
                                            s.choose_quick(
                                                i,
                                                keys::primary(e.modifiers, cx),
                                                w,
                                                cx,
                                            );
                                        }
                                    }),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .justify_between()
                                        .items_center()
                                        .gap(px(12.))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_sm()
                                                .child(title),
                                        )
                                        .child(
                                            div()
                                                .max_w(px(modal * 0.42))
                                                .truncate()
                                                .text_color(secondary)
                                                .child(group),
                                        ),
                                )
                                .when(show_snippet, |d| {
                                    d.child(
                                        div()
                                            .truncate()
                                            .text_color(secondary)
                                            .child(snippet.clone()),
                                    )
                                })
                        })
                        .collect()
                })
            })
            .w_full()
            .h(px(h))
            .track_scroll(&self.search.quick_scroll)
            .into_any_element()
        };
        div()
            .id("floating-quick-open")
            .absolute()
            .occlude()
            .top(px(56.))
            .left(px((width - modal) * 0.5))
            .w(px(modal))
            .p(px(12.))
            .rounded(px(10.))
            .bg(theme.bg_popover)
            .text_color(theme.fg_primary)
            .border_1()
            .border_color(theme.border_popover)
            .shadow_md()
            .flex()
            .flex_col()
            .gap(px(8.))
            .text_xs()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(Input::new(&self.quick_open_input))
            .child(modes)
            .child(list)
            .child(
                div()
                    .text_color(theme.fg_muted)
                    .child(if self.note_links.picker.is_some() {
                        self.ui
                            .text(
                                "↑↓ · Enter to insert · Esc to cancel",
                                "↑↓ · 回车插入 · Esc 取消",
                            )
                            .into()
                    } else if self.saves.pending() {
                        self.ui
                            .text(
                                "Saving · search results may change",
                                "正在保存，结果可能更新",
                            )
                            .to_string()
                    } else {
                        format!(
                            "{}  ·  ↑↓  ↵  ·  {} {}  ·  Esc",
                            count,
                            keys::display("Ctrl+↵", cx.platform_info().is_mac()),
                            self.ui.text("Reveal in group", "在组内显示")
                        )
                    }),
            )
    }

    fn button(id: &'static str, title: &'static str, active: bool, theme: &WriterTheme) -> Root {
        div()
            .id(id)
            .px(px(7.))
            .py(px(4.))
            .rounded(px(5.))
            .cursor_pointer()
            .flex_shrink_0()
            .bg(if active {
                theme.active_selection_bg
            } else {
                theme.bg_button
            })
            .text_color(if active {
                theme.active_selection_fg
            } else {
                theme.fg_primary
            })
            .child(title)
    }

    fn render_find(&mut self, window: &Window, cx: &mut Context<Self>) -> Root {
        self.refresh_find(cx);
        let theme = self.theme();
        let count = self.search.hits.len();
        let label = if let Some(i) = self.find_hit_index {
            format!("{} / {count}", i + 1)
        } else if count == 0 {
            self.ui.text("No matches", "无匹配").to_string()
        } else {
            format!("{count} {}", self.ui.text("matches", "处"))
        };
        let mut options = div().flex().items_center().gap(px(4.));
        for (i, name, active) in [
            (
                0,
                self.ui.text("Case", "区分大小写"),
                self.search.options.case_sensitive,
            ),
            (
                1,
                self.ui.text("Whole word", "整词"),
                self.search.options.whole_word,
            ),
            (
                2,
                self.ui.text("Prefix", "词首"),
                self.search.options.word_prefix,
            ),
        ] {
            options = options.child(Self::button(name, name, active, &theme).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |s, _, _, cx| {
                    match i {
                        0 => s.search.options.case_sensitive = !active,
                        1 => {
                            s.search.options.whole_word = !active;
                            s.search.options.word_prefix = false;
                        }
                        _ => {
                            s.search.options.word_prefix = !active;
                            s.search.options.whole_word = false;
                        }
                    }
                    s.search.message = None;
                    cx.notify();
                }),
            ));
        }
        options = options.child(
            div()
                .min_w_0()
                .flex_1()
                .truncate()
                .text_color(theme.fg_muted)
                .child(label),
        );
        let width = (f32::from(window.viewport_size().width) - 24.).clamp(290., 470.);
        let mut panel = div()
            .id("floating-find-bar")
            .absolute()
            .occlude()
            .top(px(50.))
            .right(px(12.))
            .w(px(width))
            .p(px(9.))
            .rounded(px(9.))
            .bg(theme.bg_popover)
            .text_color(theme.fg_primary)
            .border_1()
            .border_color(theme.border_popover)
            .shadow_md()
            .flex()
            .flex_col()
            .gap(px(6.))
            .text_xs()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .child(div().flex_1().min_w_0().child(Input::new(&self.find_input)))
                    .child(
                        Self::button("btn-find-prev", "‹", false, &theme).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|s, _, _, cx| s.jump_to_find_hit(-1, cx)),
                        ),
                    )
                    .child(
                        Self::button("btn-find-next", "›", false, &theme).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|s, _, _, cx| s.jump_to_find_hit(1, cx)),
                        ),
                    )
                    .child(
                        Self::button(
                            "btn-toggle-replace",
                            self.ui.text("Replace", "替换"),
                            self.find_show_replace,
                            &theme,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|s, _, _, cx| {
                                s.find_show_replace = !s.find_show_replace;
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        Self::button("btn-close-find", "×", false, &theme).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|s, _, w, cx| s.leave_overlay(w, cx)),
                        ),
                    ),
            )
            .child(options);
        if self.find_show_replace {
            let editor = self.target_editor_session(self.active_editor_pane);
            let k = self.search.replaceable;
            let preview = if self.command_target().is_none() {
                self.ui.text("No active note", "没有活动笔记").into()
            } else if editor.read(cx).read_only || self.store.is_read_only() {
                self.ui
                    .text("Read only · skipped this note", "只读，已跳过这篇笔记")
                    .to_string()
            } else if self.ui.chinese {
                format!(
                    "1 篇 · {count} 处匹配 · 可替换 {k} 处 · 跳过 {} 个对象标记",
                    count - k
                )
            } else {
                format!(
                    "1 note · {k} of {count} editable · {} object markers skipped",
                    count - k
                )
            };
            panel = panel
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&self.replace_input)),
                        )
                        .child(
                            Self::button(
                                "btn-replace",
                                self.ui.text("Replace", "替换"),
                                false,
                                &theme,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|s, _, _, cx| s.replace_matches(false, cx)),
                            ),
                        )
                        .child(
                            Self::button(
                                "btn-replace-all",
                                self.ui.text("Replace all", "全部替换"),
                                false,
                                &theme,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|s, _, _, cx| s.replace_all_in_sheet(cx)),
                            ),
                        ),
                )
                .child(div().text_color(theme.fg_muted).child(preview));
        }
        if let Some(message) = self.search.message.clone() {
            panel = panel.child(div().text_color(theme.fg_secondary).child(message));
        }
        panel
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{EntityInputHandler, TestAppContext, VisualTestContext};

    struct Fixture(PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn setup(
        cx: &mut TestAppContext,
    ) -> (Entity<WriterWorkspace>, &mut VisualTestContext, Fixture) {
        cx.set_platform_info(gpui_kit::PlatformInfo {
            os: gpui_kit::OperatingSystem::Linux,
            target: gpui_kit::PlatformTarget::Native,
        });
        cx.update(|c| {
            gpui_kit::init(c);
            writer_ui::editor_element::init_editor_keybindings(c);
        });
        let dir =
            Fixture(std::env::temp_dir().join(format!("writer-find-{}", uuid::Uuid::new_v4())));
        let store = Arc::new(WriterStore::open(&dir.0).unwrap());
        let repo = LibraryRepository::new(store.db_path());
        let backups = BackupManager::new(dir.0.join("backups")).unwrap();
        for i in 0..12 {
            let mut snap = SheetSnapshot::new(
                SheetId(format!("s{i:02}")),
                GroupId("inbox".into()),
                &format!("# Chapter {i}\n{} road(fn)", "details ".repeat(32)),
            );
            let end = snap.len_bytes();
            snap.objects.push(InlineObject {
                id: ObjectId(format!("fn{i}")),
                start: ByteOffset(end - 4),
                end: ByteOffset(end),
                kind: ObjectKind::Footnote {
                    body: SubDocument::new("起点 road 终点"),
                },
            });
            store.create_sheet(snap, now_secs()).unwrap();
        }
        repo.add_keyword_to_sheet("inbox", &SheetId("s11".into()), "road", "red")
            .unwrap();
        let (workspace, v) = cx.add_window_view(|w, cx| {
            WriterWorkspace::new(store, repo, backups, dir.0.clone(), w, cx)
        });
        v.run_until_parked();
        (workspace, v, dir)
    }

    fn save_road_capture(dir: &Fixture) {
        let db = writer_store::capture::CaptureStore::open(&dir.0).unwrap();
        db.save(writer_store::capture::CaptureInput {
            url: "https://example.org/journey".into(),
            title: "远行记录".into(),
            text: "走过这条 road，再按脚印返回。".into(),
            scope: "full".into(),
            ..Default::default()
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn quick_open_keeps_notes_first_and_opens_a_source_by_keyboard(cx: &mut TestAppContext) {
        let (workspace, v, dir) = setup(cx);
        save_road_capture(&dir);
        v.simulate_keystrokes("ctrl-o");
        v.simulate_input("road");
        v.run_until_parked();
        for (scope, total) in [
            (SearchScope::Title, 0),
            (SearchScope::Keywords, 0),
            (SearchScope::All, 1),
        ] {
            v.update(|_, c| {
                workspace.update(c, |s, c| {
                    s.search.quick_scope = Some(scope);
                    c.notify();
                })
            });
            v.run_until_parked();
            v.update(|_, c| {
                let state = &workspace.read(c).navigation.captures;
                assert!(!state.loading && !state.failed);
                assert_eq!(state.rows.len(), total);
            });
        }
        v.update(|w, c| {
            workspace.update(c, |s, c| {
                assert_eq!(s.quick_results("road", w, c).len(), 12);
                assert!(s.navigation.captures.rows[0].hit.is_some());
                assert_eq!(s.quick_open_selected, 0);
            })
        });
        v.simulate_keystrokes("up enter");
        v.run_until_parked();
        v.update(|_, c| {
            let s = workspace.read(c);
            assert_eq!(s.overlay, OverlayMode::Capture);
            assert!(s.navigation.captures.rows.is_empty());
        });
    }

    #[gpui_kit::test]
    fn superseded_enter_cannot_follow_a_stale_source_or_a_note_link(cx: &mut TestAppContext) {
        let (workspace, v, dir) = setup(cx);
        save_road_capture(&dir);
        v.simulate_keystrokes("ctrl-o");
        v.update(|w, c| {
            workspace.update(c, |s, c| {
                for query in ["脚印", "无此结果"] {
                    s.quick_open_input
                        .update(c, |i, c| i.set_value(query, w, c));
                    s.quick_results(query, w, c);
                    s.choose_quick(0, false, w, c);
                }
            })
        });
        v.run_until_parked();
        v.update(|_, c| {
            let s = workspace.read(c);
            assert_eq!(s.overlay, OverlayMode::QuickOpen);
            assert!(s.navigation.captures.rows.is_empty());
            assert!(s.search.open_pending.is_none());
        });
        v.simulate_keystrokes("escape");
        v.update(|w, c| workspace.update(c, |s, c| s.start_note_link(w, c)));
        v.simulate_input("脚印");
        v.simulate_keystrokes("enter");
        v.run_until_parked();
        v.update(|_, c| {
            let s = workspace.read(c);
            assert!(s.note_links.picker.is_some());
            assert!(s.navigation.captures.rows.is_empty());
        });
        v.simulate_keystrokes("escape ctrl-o ctrl-a");
        v.simulate_input("脚印");
        v.simulate_keystrokes("enter");
        v.run_until_parked();
        v.update(|_, c| assert_eq!(workspace.read(c).overlay, OverlayMode::Capture));
    }

    #[gpui_kit::test]
    fn library_scopes_distinguish_title_keyword_tail_match_and_scroll(cx: &mut TestAppContext) {
        let (workspace, v, _dir) = setup(cx);
        v.simulate_keystrokes("ctrl-o");
        v.simulate_input("road");
        v.run_until_parked();
        for (scope, total) in [
            (SearchScope::All, 12),
            (SearchScope::Title, 0),
            (SearchScope::Keywords, 1),
            (SearchScope::All, 12),
        ] {
            v.update(|_, c| {
                workspace.update(c, |s, c| {
                    s.search.quick_scope = Some(scope);
                    c.notify();
                })
            });
            v.run_until_parked();
            v.update(|w, c| {
                workspace.update(c, |s, c| {
                    let rows = s.quick_results("road", w, c);
                    assert_eq!(rows.len(), total, "scope {scope:?}");
                    assert!(
                        rows.iter()
                            .all(|(row, text)| !row.group_name.is_empty() && text.contains("road"))
                    );
                })
            });
        }
        v.simulate_keystrokes("down down down down down down down down down down down enter");
        v.run_until_parked();
        v.update(|_, c| {
            let s = workspace.read(c);
            assert_eq!(s.overlay, OverlayMode::None);
            assert_eq!(s.active_sheet_id, Some(SheetId("s11".into())));
            assert_eq!(s.editor_session.read(c).selected_text(), "road");
        });
    }

    #[gpui_kit::test]
    fn find_selects_note_then_replaces_both_fields_and_undoes_once(cx: &mut TestAppContext) {
        let (workspace, v, _dir) = setup(cx);
        v.simulate_keystrokes("ctrl-h");
        v.simulate_input("road");
        v.run_until_parked();
        v.simulate_keystrokes("enter enter");
        v.update(|w, c| {
            workspace.update(c, |s, c| {
                assert_eq!(s.find_hit_index, Some(1));
                assert_eq!(s.search.replaceable, 2);
                s.editor_session.update(c, |e, c| {
                    assert!(e.active_footnote.is_some());
                    assert_eq!(e.selected_text_range(false, w, c).unwrap().range, 3..7);
                });
                s.replace_input
                    .update(c, |i, c| i.set_value("path".to_owned(), w, c));
            })
        });
        v.simulate_keystrokes("ctrl-enter");
        v.run_until_parked();
        v.update(|_,c|{
            let e=workspace.read(c).editor_session.read(c);
            assert_eq!(e.history.undo_len(),1);
            assert!(e.snapshot.text_string().ends_with("path(fn)"));
            assert!(matches!(&e.snapshot.objects[0].kind,ObjectKind::Footnote{body} if body.source=="起点 path 终点"));
        });
        v.update(|_, c| {
            let ws = workspace.read(c);
            assert!(ws.search.message.as_deref().unwrap().contains("Ctrl+Z"));
        });
        v.simulate_keystrokes("escape ctrl-z");
        v.run_until_parked();
        v.update(|_, c| {
            let ws = workspace.read(c);
            assert!(ws.search.message.is_none());
            assert!(!ws.status_banner.contains("Ctrl+Z"));
            let e = ws.editor_session.read(c);
            assert_eq!(e.history.undo_len(), 0);
            assert!(e.snapshot.text_string().ends_with("road(fn)"));
            assert!(matches!(&e.snapshot.objects[0].kind,ObjectKind::Footnote{body} if body.source=="起点 road 终点"));
        });
    }
}
