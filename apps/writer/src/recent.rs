//! Per-vault, device-local MRU. Back/forward navigation can branch without
//! losing the readable positions of other recently visited notes.
use super::*;

#[derive(Default)]
pub(super) struct Panel {
    rows: Vec<SheetSummary>,
    scroll: gpui_kit::ScrollHandle,
    selected: usize,
}

impl WriterWorkspace {
    pub(super) fn remember_opened(&mut self, id: &SheetId) {
        let recent = &mut self.navigation.recent;
        recent.retain(|old| old != id);
        recent.insert(0, id.clone());
        recent.truncate(100);
    }
    pub(super) fn remember_secondary(&mut self, cx: &Context<Self>) {
        if let (Some(editor), Some(view)) = (&self.secondary_session, &self.secondary_view) {
            let s = editor.read(cx);
            if self.active_sheet_id.as_ref() != Some(&s.snapshot.id) {
                self.navigation
                    .anchors
                    .insert(s.snapshot.id.clone(), s.selection);
                self.navigation
                    .scroll
                    .insert(s.snapshot.id.clone(), view.read(cx).scroll_offset());
            }
        }
    }

    pub(super) fn open_recent(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.has_child(cx) {
            return;
        }
        self.remember_secondary(cx);
        let rows = match self.repo.recent_sheets(&self.navigation.recent) {
            Ok(rows) => rows,
            Err(e) => {
                self.status_banner = e.to_string();
                cx.notify();
                return;
            }
        };
        self.navigation.recent = rows.iter().map(|s| s.id.clone()).collect();
        self.recent_panel = Panel {
            rows,
            ..Default::default()
        };
        self.enter_overlay(OverlayMode::Recent, w, cx);
        self.save_state(cx);
    }

    fn clear_recent(&mut self, cx: &mut Context<Self>) {
        self.navigation.recent.clear();
        self.navigation.recent_captures.clear();
        self.recent_panel = Panel::default();
        self.navigation.anchors.clear();
        self.navigation.scroll.clear();
        self.nav_history = self.active_sheet_id.clone().into_iter().collect();
        self.nav_history_index = 0;
        self.invalidate_quick_open();
        self.save_state(cx);
        cx.notify();
    }

    fn resume_recent(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.recent_panel.rows.get(index) else {
            return;
        };
        let id = row.id.clone();
        if !self
            .repo
            .sheet_summary(&id)
            .is_ok_and(|current| current.created_at == row.created_at)
        {
            self.navigation.recent.retain(|old| old != &id);
            self.recent_panel.rows.remove(index);
            self.recent_panel.selected = index.min(self.recent_panel.rows.len().saturating_sub(1));
            self.save_state(cx);
            cx.notify();
            return;
        }
        let offset = self.navigation.scroll.get(&id).copied();
        let same = self.active_sheet_id.as_ref() == Some(&id);
        self.leave_overlay(w, cx);
        self.open_sheet(id.clone(), cx);
        if !same
            && self.active_sheet_id.as_ref() == Some(&id)
            && let Some(offset) = offset
        {
            self.editor_view.update(cx, |v, cx| {
                v.restore_scroll_offset(offset);
                cx.notify();
            });
        }
        self.focus_editor(w, cx);
    }

    pub(super) fn recent_key(&mut self, key: &str, w: &mut Window, cx: &mut Context<Self>) -> bool {
        let p = &mut self.recent_panel;
        let n = p.rows.len();
        match key {
            "up" if n > 0 => p.selected = (p.selected + n - 1) % n,
            "down" if n > 0 => p.selected = (p.selected + 1) % n,
            "enter" if n > 0 => {
                let index = p.selected;
                self.resume_recent(index, w, cx);
                return true;
            }
            _ => return false,
        }
        p.scroll.scroll_to_item(p.selected);
        cx.notify();
        true
    }

    pub(super) fn render_recent(&self, w: &Window, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let p = &self.recent_panel;
        let t = |en, zh| self.ui.text(en, zh);
        let theme = self.theme();
        let mut rows = div()
            .id("recent-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&p.scroll);
        if p.rows.is_empty() {
            rows = rows.child(t("No recent notes", "暂无打开记录"));
        }
        for (i, row) in p.rows.iter().enumerate() {
            let group = self
                .groups
                .iter()
                .find(|g| g.id == row.group_id)
                .map_or("", |g| g.name.as_str());
            rows = rows.child(
                div()
                    .id(("recent", i))
                    .debug_selector(move || format!("recent-{i}"))
                    .cursor_pointer()
                    .text_sm()
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(6.))
                    .when(i == p.selected, |el| {
                        el.bg(theme.active_selection_bg)
                            .text_color(theme.active_selection_fg)
                    })
                    .child(
                        div()
                            .truncate()
                            .child(self.ui.note_title(&row.title).to_owned()),
                    )
                    .child(div().truncate().text_xs().child(group.to_owned()))
                    .on_click(cx.listener(move |s, _, w, cx| s.resume_recent(i, w, cx))),
            );
        }
        let footer = div()
            .flex()
            .gap(px(8.))
            .items_center()
            .child(div().flex_1().text_xs().child(t(
                "This device · ↑↓ · Enter to resume",
                "仅本机 · ↑↓ 选择，回车继续写作",
            )))
            .when(!self.store.is_read_only() && !p.rows.is_empty(), |el| {
                el.child(
                    self.file_button(t("Clear history", "清除记录"), false)
                        .id("recent-clear")
                        .debug_selector(|| "recent-clear".into())
                        .on_click(cx.listener(|s, _, _, cx| s.clear_recent(cx))),
                )
            })
            .child(
                self.file_button(t("Close · Esc", "关闭 · Esc"), false)
                    .id("recent-close")
                    .on_click(cx.listener(|s, _, w, cx| s.leave_overlay(w, cx))),
            );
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
            .child(format!(
                "{} · {}",
                t("Recently opened", "最近打开"),
                p.rows.len()
            ))
            .child(rows)
            .child(footer)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::TestAppContext;
    #[gpui_kit::test]
    fn recent_tracks_open_order_across_history_branches_restores_and_clears(
        cx: &mut TestAppContext,
    ) {
        let (ws, v, _dir) = crate::tests::interaction::setup(cx);
        let a = SheetId("alpha".into());
        let b = SheetId("beta".into());
        let c = SheetId("gamma".into());
        v.update(|_, app| {
            ws.update(app, |s, cx| {
                s.open_sheet(b.clone(), cx);
                s.editor_session
                    .update(cx, |e, _| e.set_selection(Selection::caret(ByteOffset(2))));
                s.open_sheet(c.clone(), cx);
                s.navigate_history(-1, cx);
                s.open_sheet(a.clone(), cx);
                assert_eq!(s.navigation.recent, vec![a.clone(), b.clone(), c.clone()]);
                assert!(!s.nav_history.contains(&c));
                s.store.flush().unwrap();
                let saved = s.repo.load_workspace_with_extras().unwrap().1.unwrap();
                assert_eq!(saved.recent, s.navigation.recent);
                assert_eq!(saved.anchors[&b].head, ByteOffset(2));
                s.repo.trash_sheet(&c, now_secs()).unwrap();
            })
        });
        v.simulate_keystrokes("f10 up up up up up up up up enter");
        v.run_until_parked();
        v.update(|_, app| assert_eq!(ws.read(app).recent_panel.rows.len(), 2));
        v.simulate_keystrokes("down enter");
        v.run_until_parked();
        v.update(|w, app| {
            ws.update(app, |s, cx| {
                assert_eq!(s.active_sheet_id, Some(b.clone()));
                assert_eq!(s.editor_session.read(cx).selection.head, ByteOffset(2));
                s.open_recent(w, cx);
            })
        });
        v.run_until_parked();
        let bounds = v.debug_bounds("recent-clear").unwrap();
        v.simulate_click(bounds.center(), Default::default());
        v.run_until_parked();
        v.update(|_, app| {
            let s = ws.read(app);
            s.store.flush().unwrap();
            let saved = s.repo.load_workspace_with_extras().unwrap().1.unwrap();
            assert!(saved.recent.is_empty());
            assert_eq!(saved.nav_history, [b]);
            assert_eq!(s.store.load_sheet(&a).unwrap().text_string(), "alpha");
        });
    }
}
