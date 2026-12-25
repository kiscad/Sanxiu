//! The quick-open picker is also the search surface for inserting a note
//! link. Backlinks come from the store after pending edits have been saved.
use super::*;
use writer_store::note_links::{Destination, NoteLink};

#[derive(Default)]
pub(super) struct State {
    pub(super) picker: Option<attachments::Target>,
    request: u64,
    rows: Vec<(bool, Destination)>,
    selected: usize,
    scroll: gpui_kit::ScrollHandle,
    status: String,
}
impl WriterWorkspace {
    pub(super) fn install_note_links(
        view: &Entity<EditorView>,
        pane: EditorPaneSide,
        cx: &mut Context<Self>,
    ) {
        let owner = cx.weak_entity();
        let source = view.read(cx).session.clone();
        view.update(cx, |v, _| {
            v.on_note_link = Some(std::rc::Rc::new(move |uri, w, cx| {
                let _ = owner.update(cx, |s, cx| {
                    if s.target_editor_session(pane) != source
                        || s.overlay != OverlayMode::None
                        || s.sync.blocking()
                        || s.has_child(cx)
                    {
                        return;
                    }
                    if let Some(id) = uri.strip_prefix("writer-local://citation/") {
                        s.active_editor_pane = pane;
                        s.follow_capture(id, w, cx);
                        return;
                    }
                    let Some(link) = NoteLink::parse(&uri) else {
                        return;
                    };
                    s.active_editor_pane = pane;
                    s.follow_note_link(&link, w, cx);
                });
            }))
        });
    }

    pub(super) fn start_note_link(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.has_child(cx) || self.command_target().is_none() {
            return;
        }
        let editor = self.target_editor_session(self.active_editor_pane);
        let Some(target) = attachments::Target::new(self, editor, cx) else {
            return;
        };
        self.enter_overlay(OverlayMode::QuickOpen, w, cx);
        self.note_links.picker = Some(target);
        self.quick_open_input
            .update(cx, |i, cx| i.set_value(String::new(), w, cx));
        self.quick_open_selected = 0;
        w.focus(&self.quick_open_input.read(cx).focus_handle(cx), cx);
        cx.notify();
    }

    pub(super) fn insert_note_link(&mut self, id: SheetId, w: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.note_links.picker.clone() else {
            return;
        };
        let Ok(row) = self.repo.sheet_summary(&id) else {
            self.search.quick_error = Some(
                self.ui
                    .text("Target note no longer exists", "目标笔记已不存在")
                    .into(),
            );
            cx.notify();
            return;
        };
        let link = NoteLink::for_sheet(&row);
        if !target.matches(self, cx) || NoteLink::parse(&link.uri()) != Some(link.clone()) {
            self.search.quick_error = Some(
                self.ui
                    .text("Note changed. Try again.", "笔记已变化，请重试。")
                    .into(),
            );
            cx.notify();
            return;
        }
        let editor = target.editor.read(cx);
        let selected = editor.selected_text();
        let range = editor.selection.ordered_usize();
        let unsafe_selection = selected.contains(['[', ']', '\\', '\n', '\r'])
            || editor
                .snapshot
                .objects
                .iter()
                .any(|o| o.start.0 < range.end && range.start < o.end.0);
        if unsafe_selection {
            self.search.quick_error = Some(
                self.ui
                    .text(
                        "Select a plain label on one line",
                        "请只选择一行纯文本作为标签",
                    )
                    .into(),
            );
            cx.notify();
            return;
        }
        let label = if selected.is_empty() {
            let name = self
                .ui
                .note_title(&row.title)
                .replace(['[', ']', '\\', '\n', '\r'], " ");
            self.ui.note_title(&name).to_owned()
        } else {
            selected
        };
        let text = format!("[{label}]({})", link.uri());
        let changed = target.editor.update(cx, |e, cx| {
            let changed = e.insert_text_plain(&text, "insert note link");
            if changed {
                cx.notify();
            }
            changed
        });
        if changed {
            self.observe_edits(target.editor, cx);
            self.leave_overlay(w, cx);
        } else {
            self.search.quick_error =
                Some(self.ui.text("Cannot insert here", "此处无法插入").into());
        }
        cx.notify();
    }

    fn follow_note_link(&mut self, link: &NoteLink, w: &mut Window, cx: &mut Context<Self>) {
        if self.has_child(cx) || !self.saved(cx) {
            return;
        }
        if self.repo.resolve_note_link(link).is_err() {
            self.status_banner = self
                .ui
                .text(
                    "Linked note deleted or unavailable in this vault",
                    "关联笔记已删除或不在当前文库中",
                )
                .into();
            cx.notify();
            return;
        }
        if self.overlay == OverlayMode::NoteRelations {
            self.leave_overlay(w, cx);
        }
        // Keep the linked source visible when following from a split pane.
        if self.active_editor_pane == EditorPaneSide::Secondary
            && let Some(id) = self.secondary_id.clone()
        {
            let sel = self
                .target_editor_session(EditorPaneSide::Secondary)
                .read(cx)
                .selection;
            self.open_sheet(id.clone(), cx);
            self.editor_session.update(cx, |s, _| s.set_selection(sel));
        }
        self.open_sheet(link.id.clone(), cx);
        self.focus_editor(w, cx);
    }

    pub(super) fn open_note_relations(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.has_child(cx) {
            return;
        }
        let Some(id) = self.command_target() else {
            return;
        };
        self.enter_overlay(OverlayMode::NoteRelations, w, cx);
        let generation = self.generation;
        let repo = self.repo.clone();
        let request = self.note_links.request.wrapping_add(1);
        self.note_links = State {
            request,
            status: self.ui.text("Checking links…", "正在查询链接…").into(),
            ..Default::default()
        };
        let task = cx.background_spawn(async move { repo.note_relations(&id) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                if s.overlay != OverlayMode::NoteRelations
                    || s.generation != generation
                    || s.note_links.request != request
                {
                    return;
                }
                match result {
                    Ok(rel) => {
                        s.note_links.rows = rel
                            .incoming
                            .into_iter()
                            .map(|r| (true, r))
                            .chain(rel.outgoing.into_iter().map(|r| (false, r)))
                            .collect();
                        s.note_links.status = if s.note_links.rows.is_empty() {
                            s.ui.text("No links for this note", "当前笔记还没有关联链接")
                                .into()
                        } else {
                            String::new()
                        };
                    }
                    Err(e) => s.note_links.status = e.to_string(),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn relation_key(
        &mut self,
        key: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let state = &mut self.note_links;
        let n = state.rows.len();
        match key {
            "up" if n > 0 => state.selected = (state.selected + n - 1) % n,
            "down" if n > 0 => state.selected = (state.selected + 1) % n,
            "enter" if n > 0 => {
                let link = state.rows[state.selected].1.link.clone();
                self.follow_note_link(&link, w, cx);
                return true;
            }
            _ => return false,
        }
        state.scroll.scroll_to_item(state.selected);
        cx.notify();
        true
    }

    pub(super) fn render_note_relations(
        &self,
        w: &Window,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let t = |en, zh| self.ui.text(en, zh);
        let theme = self.theme();
        let state = &self.note_links;
        let mut list = div()
            .id("note-links")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&state.scroll);
        for (i, (incoming, row)) in state.rows.iter().enumerate() {
            let link = row.link.clone();
            let kind = if *incoming {
                t("Backlink", "反向链接")
            } else {
                t("Link", "笔记链接")
            };
            let title = row
                .title
                .as_deref()
                .map(|v| self.ui.note_title(v))
                .unwrap_or_else(|| t("Deleted or unavailable", "已删除或不在当前文库"));
            let active = i == state.selected;
            list = list.child(
                div()
                    .id(("note-relation", i))
                    .debug_selector(move || format!("note-relation-{i}"))
                    .cursor_pointer()
                    .px(px(9.))
                    .py(px(8.))
                    .rounded(px(6.))
                    .text_sm()
                    .when(active, |d| {
                        d.bg(theme.active_selection_bg)
                            .text_color(theme.active_selection_fg)
                    })
                    .child(format!("{kind} · {title}"))
                    .on_click(cx.listener(move |s, _, w, cx| s.follow_note_link(&link, w, cx))),
            );
        }
        let header = t("Note links and backlinks", "笔记链接与反向链接");
        div()
            .bg(theme.bg_popover)
            .text_color(theme.fg_primary)
            .rounded(px(10.))
            .p(px(16.))
            .w(px(
                (f32::from(w.viewport_size().width) - 32.).clamp(240., 580.)
            ))
            .h(px(
                (f32::from(w.viewport_size().height) - 64.).clamp(180., 440.)
            ))
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(format!("{header} · {}", state.rows.len()))
            .child(list)
            .child(div().text_xs().child(state.status.clone()))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().text_xs().child(t(
                        "↑↓ · Enter to open · Ctrl/Cmd + click in note",
                        "↑↓ · 回车打开 · 正文中按 Ctrl/Cmd 点击链接",
                    )))
                    .child(
                        self.file_button(t("Close · Esc", "关闭 · Esc"), false)
                            .id("note-links-close")
                            .on_click(cx.listener(|s, _, w, cx| s.leave_overlay(w, cx))),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{Modifiers, TestAppContext};

    #[gpui_kit::test]
    fn insert_from_search_click_link_follow_backlink_and_return(cx: &mut TestAppContext) {
        let (workspace, v, _dir) = crate::tests::interaction::setup(cx);
        v.simulate_keystrokes("f10 up up up up up up up enter");
        v.run_until_parked();
        v.update(|w, cx| {
            let s = workspace.read(cx);
            assert!(s.note_links.picker.is_some());
            s.quick_open_input
                .clone()
                .update(cx, |i, cx| i.set_value("beta".to_owned(), w, cx));
        });
        v.run_until_parked();
        v.simulate_keystrokes("enter");
        v.run_until_parked();
        let point = v.update(|_, cx| {
            let s = workspace.read(cx);
            let e = s.editor_session.read(cx);
            let src = e.snapshot.text_string();
            assert!(
                src.starts_with("alpha[beta](writer-local://sheet/beta?created="),
                "{src}"
            );
            s.store.flush().unwrap();
            assert_eq!(
                s.repo
                    .note_relations(&SheetId("beta".into()))
                    .unwrap()
                    .incoming
                    .len(),
                1
            );
            let index = src.find("beta").unwrap() + 1;
            let proj = e.projection();
            let (i, byte) = proj.source_to_display(ByteOffset(index));
            let leaf = &e.hit_map.leaves[&proj.blocks[i].leaf_key];
            let mut point = leaf.position_for_index(byte);
            point.y += leaf.line_height() * 0.5;
            point
        });
        v.simulate_click(
            point,
            Modifiers {
                control: true,
                ..Default::default()
            },
        );
        v.run_until_parked();
        v.update(|_, cx| {
            assert_eq!(
                workspace.read(cx).active_sheet_id.as_ref().unwrap().0,
                "beta"
            )
        });
        v.simulate_keystrokes("ctrl-[");
        v.run_until_parked();
        v.update(|_, cx| {
            assert_eq!(
                workspace.read(cx).active_sheet_id.as_ref().unwrap().0,
                "alpha"
            )
        });
        v.simulate_keystrokes("ctrl-]");
        v.run_until_parked();
        v.update(|w, cx| workspace.update(cx, |s, cx| s.open_note_relations(w, cx)));
        v.run_until_parked();
        v.update(|_, cx| {
            let rows = &workspace.read(cx).note_links.rows;
            assert_eq!(rows.len(), 1);
            assert!(rows[0].0);
        });
        v.simulate_keystrokes("enter");
        v.run_until_parked();
        v.update(|_, cx| {
            assert_eq!(
                workspace.read(cx).active_sheet_id.as_ref().unwrap().0,
                "alpha"
            )
        });
    }

    #[gpui_kit::test]
    fn cancelling_link_search_never_converts_normal_quick_open_to_insert(cx: &mut TestAppContext) {
        let (ws, v, _dir) = crate::tests::interaction::setup(cx);
        v.update(|w, cx| ws.update(cx, |s, cx| s.start_note_link(w, cx)));
        v.simulate_keystrokes("escape ctrl-o");
        v.run_until_parked();
        v.update(|_, cx| assert!(ws.read(cx).note_links.picker.is_none()));
        v.simulate_keystrokes("escape");
        v.run_until_parked();
        v.update(|_, cx| {
            assert_eq!(
                ws.read(cx).editor_session.read(cx).snapshot.text_string(),
                "alpha"
            )
        });
    }
}
