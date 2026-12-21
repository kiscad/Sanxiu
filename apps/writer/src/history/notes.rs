//! Look across backup points without requiring the current editor to have a
//! target. Selecting an old title never changes which note is open.
use super::*;
use gpui_kit::component::input::InputEvent;
use writer_store::backup::{Attachment, BackupNote, NOTES_PER_PAGE, NotePage, NotePreview};

pub(super) struct Panel {
    title: Entity<InputState>,
    date: Entity<InputState>,
    offset: usize,
    page: NotePage,
    selected: Option<usize>,
    scroll: gpui_kit::ScrollHandle,
}

impl Panel {
    pub(super) fn selected(&self) -> Option<&BackupNote> {
        self.page.items.get(self.selected?)
    }

    fn query(&self, cx: &Context<WriterWorkspace>) -> (String, String) {
        (
            self.title.read(cx).value().trim().to_owned(),
            self.date.read(cx).value().trim().to_owned(),
        )
    }
}

fn describe(preview: NotePreview, zh: bool) -> String {
    let text = |en, cn| if zh { cn } else { en };
    let diff = if let Some(current) = &preview.current {
        let label = if preview.current_trashed {
            text("Current note is in Trash\n", "原笔记目前在废纸篓中\n")
        } else {
            ""
        };
        format!("{label}{}", compare(current, &preview.saved, zh))
    } else {
        text(
            "The original is no longer in this vault.",
            "当前文库中已没有原笔记。",
        )
        .into()
    };
    let names = |files: &[Attachment]| {
        if files.is_empty() {
            return text("None", "无").to_owned();
        }
        files
            .iter()
            .map(|f| {
                format!(
                    "{} ({} B, {})",
                    f.name,
                    f.bytes,
                    f.sha256.chars().take(12).collect::<String>()
                )
            })
            .collect::<Vec<_>>()
            .join(" · ")
    };
    let current = names(&preview.current_assets);
    let saved = names(&preview.saved_assets);
    let attachments = if preview.current_assets == preview.saved_assets {
        format!("{}  {saved}", text("Attachments match", "附件一致"))
    } else {
        format!(
            "{}  {current}\n{}  {saved}",
            text("Current attachments", "当前附件"),
            text("Backup attachments", "备份附件")
        )
    };
    format!(
        "{diff}\n{attachments}\n\n{}\n{}",
        text("Backup text", "备份正文"),
        preview.saved.text_string()
    )
}

impl WriterWorkspace {
    pub(super) fn show_note_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.backup_busy {
            return;
        }
        let mut input = |hint: &'static str, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(hint))
        };
        let title = input(self.ui.text("Previous title", "历史标题"), cx);
        let date = input(
            self.ui
                .text("Backup date · YYYY-MM-DD", "备份日期 · 年-月-日"),
            cx,
        );
        for field in [&title, &date] {
            cx.subscribe(field, |s, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change)
                    && let Some(panel) = &mut s.backup_panel.notes
                {
                    panel.page = NotePage::default();
                    panel.offset = 0;
                    panel.selected = None;
                    s.backup_panel.preview = None;
                    s.status_banner.clear();
                    cx.notify();
                }
            })
            .detach();
        }
        self.backup_panel.preview = None;
        self.backup_panel.selected = None;
        self.status_banner.clear();
        window.focus(&title.read(cx).focus_handle(cx), cx);
        self.backup_panel.notes = Some(Panel {
            title,
            date,
            offset: 0,
            page: NotePage::default(),
            selected: None,
            scroll: Default::default(),
        });
        cx.notify();
    }

    fn find_backed_up_notes(&mut self, offset: usize, w: &mut Window, cx: &mut Context<Self>) {
        if self.backup_busy {
            return;
        }
        let Some(panel) = &mut self.backup_panel.notes else {
            return;
        };
        if panel.title.read(cx).is_composing() || panel.date.read(cx).is_composing() {
            return;
        }
        let (title, date) = panel.query(cx);
        if !date.is_empty()
            && (!matches!(date.len(), 4 | 7 | 10)
                || !date.bytes().enumerate().all(|(i, b)| {
                    if matches!(i, 4 | 7) {
                        b == b'-'
                    } else {
                        b.is_ascii_digit()
                    }
                }))
        {
            self.status_banner = self
                .ui
                .text(
                    "Use YYYY, YYYY-MM or YYYY-MM-DD in UTC",
                    "日期请按 UTC 填写年、年-月或年-月-日",
                )
                .into();
            cx.notify();
            return;
        }
        panel.selected = None;
        self.backup_panel.preview = None;
        self.backup_busy = true;
        self.status_banner = self.ui.text("Searching backups…", "正在检索备份…").into();
        w.focus(&self.shell_focus, cx);
        let mgr = self.backups.clone();
        let generation = self.generation;
        let requested = (title.clone(), date.clone());
        let task = cx.background_spawn(async move {
            mgr.find_notes(&title, offset, |time| {
                date.is_empty() || timestamp(time).starts_with(&date)
            })
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                if s.generation != generation {
                    return;
                }
                s.backup_busy = false;
                cx.notify();
                let Some(panel) = &mut s.backup_panel.notes else {
                    return;
                };
                if requested != panel.query(cx) {
                    return;
                }
                match result {
                    Err(error) => s.status_banner = error.to_string(),
                    Ok(page) => {
                        let label = if page.items.is_empty() {
                            s.ui.text("No matching backup notes", "没有找到匹配的备份笔记")
                        } else {
                            s.ui.text("Select a result to compare", "选择一项查看正文与附件差异")
                        };
                        s.status_banner = if page.unreadable > 0 {
                            format!(
                                "{label} · {} {}",
                                s.ui.text("Unreadable backups", "无法读取的备份"),
                                page.unreadable
                            )
                        } else {
                            label.into()
                        };
                        panel.offset = offset;
                        panel.page = page;
                        panel.scroll.scroll_to_item(0);
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn compare_backup_note(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.backup_busy {
            return;
        }
        let Some(panel) = &mut self.backup_panel.notes else {
            return;
        };
        let Some(hit) = panel.page.items.get(index).cloned() else {
            return;
        };
        panel.selected = Some(index);
        panel.scroll.scroll_to_item(index);
        self.backup_panel.preview = None;
        self.backup_busy = true;
        self.status_banner = self.ui.text("Verifying backup…", "正在验证备份…").into();
        window.focus(&self.shell_focus, cx);
        let (mgr, store, generation, zh) = (
            self.backups.clone(),
            self.store.clone(),
            self.generation,
            self.ui.chinese,
        );
        let selected = hit.clone();
        let task =
            cx.background_spawn(
                async move { mgr.preview_note(&store, &hit).map(|p| describe(p, zh)) },
            );
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                if s.generation != generation {
                    return;
                }
                s.backup_busy = false;
                cx.notify();
                if s.backup_panel.notes.as_ref().and_then(Panel::selected) != Some(&selected) {
                    return;
                }
                match result {
                    Ok(preview) => {
                        s.backup_panel.preview = Some(preview.into());
                        s.status_banner =
                            s.ui.text(
                                "A copy leaves the original unchanged",
                                "恢复副本不改变原笔记",
                            )
                            .into();
                    }
                    Err(error) => s.status_banner = error.to_string(),
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn note_search_key(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = &self.backup_panel.notes else {
            return;
        };
        if panel.title.read(cx).is_composing() || panel.date.read(cx).is_composing() {
            return;
        }
        let in_title = panel.title.read(cx).focus_handle(cx).is_focused(window);
        let in_date = panel.date.read(cx).focus_handle(cx).is_focused(window);
        match key {
            "escape" => {
                self.backup_panel.notes = None;
                self.backup_panel.preview = None;
                self.status_banner.clear();
                window.focus(&self.shell_focus, cx);
                cx.notify();
            }
            "tab" => {
                let field = if in_title { &panel.date } else { &panel.title };
                window.focus(&field.read(cx).focus_handle(cx), cx);
            }
            "enter" if in_title || in_date => self.find_backed_up_notes(0, window, cx),
            "enter" if self.backup_panel.preview.is_some() => self.restore_backup_copy(window, cx),
            "pageup" if panel.offset > 0 => {
                self.find_backed_up_notes(panel.offset.saturating_sub(NOTES_PER_PAGE), window, cx)
            }
            "pagedown" if panel.page.more => {
                self.find_backed_up_notes(panel.offset + NOTES_PER_PAGE, window, cx)
            }
            "up" | "down" | "enter" => {
                let index = match (panel.selected, key) {
                    (Some(i), "up") => i.saturating_sub(1),
                    (Some(i), "down") => (i + 1).min(panel.page.items.len().saturating_sub(1)),
                    (i, _) => i.unwrap_or(0),
                };
                self.compare_backup_note(index, window, cx);
            }
            _ => (),
        }
    }

    pub(super) fn render_note_search(
        &self,
        panel: &Panel,
        width: f32,
        height: f32,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let theme = self.theme();
        let text = |en, cn| self.ui.text(en, cn);
        let button = |label: &'static str, key: &'static str| {
            div()
                .id(gpui_kit::ElementId::Name(
                    format!("note-search-{key}").into(),
                ))
                .role(Role::Button)
                .aria_label(label)
                .rounded(px(5.))
                .bg(theme.bg_button)
                .hover(|b| b.bg(theme.bg_button_hover))
                .cursor_pointer()
                .px(px(8.))
                .py(px(6.))
                .text_xs()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |s, _, w, cx| {
                        if !s.backup_busy {
                            match key {
                                "search" => s.find_backed_up_notes(0, w, cx),
                                "restore" => s.restore_backup_copy(w, cx),
                                _ => s.note_search_key(key, w, cx),
                            }
                        }
                    }),
                )
                .child(label)
        };
        let mut rows = div()
            .id("note-search-list")
            .min_h_0()
            .flex_1()
            .overflow_y_scroll()
            .track_scroll(&panel.scroll)
            .flex()
            .flex_col()
            .gap(px(3.));
        for (index, hit) in panel.page.items.iter().enumerate() {
            let selected = panel.selected == Some(index);
            let title = if hit.trashed {
                format!("{} · {}", text("Trash", "废纸篓"), hit.title)
            } else {
                hit.title.clone()
            };
            let time = timestamp(hit.time);
            rows = rows.child(
                div()
                    .id(("backup-note", index))
                    .role(Role::Button)
                    .aria_selected(selected)
                    .aria_label(format!("{title} {time}"))
                    .flex()
                    .items_center()
                    .flex_shrink_0()
                    .gap(px(8.))
                    .rounded(px(5.))
                    .text_xs()
                    .p(px(7.))
                    .cursor_pointer()
                    .bg(if selected {
                        theme.active_selection_bg
                    } else {
                        theme.bg_popover
                    })
                    .text_color(if selected {
                        theme.active_selection_fg
                    } else {
                        theme.fg_primary
                    })
                    .when(!selected, |r| r.hover(|r| r.bg(theme.bg_button_hover)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |s, _, w, cx| s.compare_backup_note(index, w, cx)),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(title))
                    .child(time),
            );
        }
        let mut footer = div().flex().items_center().gap(px(6.)).flex_wrap();
        if !self.backup_busy {
            if panel.offset > 0 {
                footer = footer.child(button(text("Previous", "上一页"), "pageup"));
            }
            if panel.page.more {
                footer = footer.child(button(text("Next", "下一页"), "pagedown"));
            }
            if self.backup_panel.preview.is_some() && !self.store.is_read_only() {
                footer = footer.child(button(
                    text("Restore copy to Inbox", "将副本恢复到收件箱"),
                    "restore",
                ));
            }
        }
        let mut body = div()
            .id("backup-note-search")
            .role(Role::Dialog)
            .occlude()
            .w(px(width))
            .h(px(height))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(12.))
            .rounded(px(12.))
            .shadow_lg()
            .bg(theme.bg_popover)
            .text_color(theme.fg_primary)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(button(text("Back", "返回"), "escape"))
                    .child(
                        div()
                            .text_sm()
                            .child(text("Find an earlier note · UTC", "找回旧稿 · UTC")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(110.))
                            .child(Input::new(&panel.title)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(110.))
                            .child(Input::new(&panel.date)),
                    )
                    .child(button(text("Search", "查找"), "search")),
            )
            .child(rows);
        if let Some(preview) = &self.backup_panel.preview {
            body = body.child(
                div()
                    .id("note-search-preview")
                    .role(Role::Region)
                    .aria_label(text("Text and attachments", "正文和附件"))
                    .max_h(px(height * 0.38))
                    .overflow_y_scroll()
                    .bg(theme.bg_code)
                    .rounded(px(6.))
                    .p(px(8.))
                    .text_xs()
                    .child(preview.clone()),
            );
        }
        let status = if self.status_banner.is_empty() {
            text(
                "Enter a title, backup date or both · YYYY-MM-DD",
                "可按历史标题或备份日期查找，也可组合使用 · YYYY-MM-DD",
            )
            .into()
        } else {
            self.status_banner.clone()
        };
        body.child(
            div()
                .id("note-search-status")
                .role(Role::Status)
                .max_h(px(48.))
                .overflow_y_scroll()
                .text_xs()
                .text_color(theme.fg_secondary)
                .child(status),
        )
        .child(footer)
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::TestAppContext;

    #[gpui_kit::test]
    fn search_without_an_open_note_and_recover_a_purged_draft_from_trash(cx: &mut TestAppContext) {
        let (workspace, view, _vault) = crate::tests::interaction::setup(cx);
        let id = SheetId("alpha".into());
        view.update(|window, app| {
            workspace.update(app, |s, cx| {
                s.clear_active_sheet(cx);
                let file = s.data_root.join("图示.bin");
                std::fs::write(&file, b"saved resource").unwrap();
                s.store
                    .import_asset_for_sheet(&id, &file, "application/octet-stream", "attachment", 1)
                    .unwrap();
                s.backups.create_backup(&s.store, 0, true).unwrap();
                s.repo.trash_sheet(&id, 123).unwrap();
                s.backups.create_backup(&s.store, 86400, true).unwrap();
                s.store.purge_trashed_sheets(86401).unwrap();
                s.refresh_lists();
                s.clear_active_sheet(cx);
                s.open_backups(window, cx);
            })
        });
        view.simulate_keystrokes("f");
        view.update(|window, app| {
            workspace.update(app, |s, cx| {
                assert!(s.command_target().is_none());
                let panel = s.backup_panel.notes.as_ref().unwrap();
                panel
                    .title
                    .update(cx, |i, cx| i.set_value("ALPHA", window, cx));
                panel
                    .date
                    .update(cx, |i, cx| i.set_value("1970-01-02", window, cx));
            })
        });
        view.simulate_keystrokes("enter");
        view.run_until_parked();
        view.update(|_, app| {
            let s = workspace.read(app);
            let page = &s.backup_panel.notes.as_ref().unwrap().page;
            assert_eq!(page.items.len(), 1, "{}", s.status_banner);
            assert!(page.items[0].trashed);
        });
        view.simulate_keystrokes("down");
        view.run_until_parked();
        view.update(|_, app| {
            let s = workspace.read(app);
            let preview = s.backup_panel.preview.as_ref().unwrap();
            assert!(preview.contains("图示.bin") && preview.contains("alpha"));
            assert!(s.store.load_sheet(&id).is_err());
        });
        view.simulate_keystrokes("enter");
        view.run_until_parked();
        view.update(|_, app| {
            let s = workspace.read(app);
            let copy = s.command_target().unwrap();
            assert_ne!(id, copy);
            assert_eq!(s.store.load_sheet(&copy).unwrap().text_string(), "alpha");
            assert_eq!(s.store.verify_integrity().unwrap(), 1);
            assert!(s.store.load_sheet(&id).is_err());
        });
    }
}
