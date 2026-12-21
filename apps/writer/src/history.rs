//! A library backup can be inspected without changing the open note.
//! Restoration imports a separate note into Inbox.
mod cleanup;
mod notes;
mod repository;
use super::*;
use gpui_kit::Role;
use writer_store::backup::{BackupManifest, BackupSource};

pub(super) fn timestamp(seconds: i64) -> String {
    // Decompose days since Unix epoch into a Gregorian 400-year cycle.
    let day = seconds.div_euclid(86_400) + 719_468;
    let era = day.div_euclid(146_097);
    let days = day.rem_euclid(146_097);
    let y = (days - days / 1460 + days / 36_524 - days / 146_096) / 365;
    let d = days - (365 * y + y / 4 - y / 100);
    let m = (5 * d + 2) / 153;
    let dom = d - (153 * m + 2) / 5 + 1;
    let month = if m < 10 { m + 3 } else { m - 9 };
    let year = y + era * 400 + i64::from(month <= 2);
    let clock = seconds.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{dom:02}  {:02}:{:02}:{:02} UTC",
        clock / 3600,
        clock / 60 % 60,
        clock % 60
    )
}

fn compare(current: &SheetSnapshot, saved: &SheetSnapshot, chinese: bool) -> String {
    let a = current.text_string();
    let b = saved.text_string();
    let summary = format!(
        "{} → {} {}    ·    {} → {} {}",
        a.chars().count(),
        b.chars().count(),
        if chinese { "个字符" } else { "characters" },
        current.objects.len(),
        saved.objects.len(),
        if chinese { "个对象" } else { "objects" }
    );
    if a == b {
        // Object IDs are regenerated when importing a backup copy.
        let same = current
            .objects
            .iter()
            .map(|o| (&o.kind, o.start, o.end))
            .eq(saved.objects.iter().map(|o| (&o.kind, o.start, o.end)));
        return format!(
            "{summary}\n{}",
            match (same, chinese) {
                (true, true) => "正文与对象一致",
                (true, false) => "Text and objects match",
                (false, true) => "正文一致，对象内容或位置不同",
                (false, false) => "Text matches · object content or position changed",
            }
        );
    }
    let common = a
        .chars()
        .zip(b.chars())
        .take_while(|(left, right)| left == right)
        .count();
    let line = a.chars().take(common).filter(|&c| c == '\n').count() + 1;
    let excerpt = |value: &str| {
        let mut chars = value.chars().skip(common.saturating_sub(12));
        let part = chars
            .by_ref()
            .take(115)
            .collect::<String>()
            .replace('\n', " ↵ ");
        format!(
            "{}{}{}",
            if common > 12 { "…" } else { "" },
            part,
            if chars.next().is_some() { "…" } else { "" }
        )
    };
    if chinese {
        return format!(
            "{summary}    ·    首处变更在第 {line} 行\n当前    {}\n备份    {}",
            excerpt(&a),
            excerpt(&b)
        );
    }
    format!(
        "{summary}    ·    First change on line {line}\nCurrent    {}\nBackup    {}",
        excerpt(&a),
        excerpt(&b)
    )
}

#[derive(Default)]
pub(super) struct BackupPanel {
    target: Option<SheetId>,
    backups: Vec<BackupManifest>,
    selected: Option<usize>,
    preview: Option<gpui_kit::SharedString>,
    scroll: gpui_kit::ScrollHandle,
    cleanup: Option<writer_store::backup::BackupPreview>,
    repository: Option<repository::Panel>,
    notes: Option<notes::Panel>,
}

impl WriterWorkspace {
    pub(super) fn open_backups(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_child(cx) {
            self.status_banner = self
                .ui
                .text(
                    "Confirm or cancel the active edit first",
                    "请先确认或取消正在编辑的内容",
                )
                .into();
            cx.notify();
            return;
        }
        self.backup_panel = BackupPanel {
            target: self.command_target(),
            ..Default::default()
        };
        self.status_banner.clear();
        self.reload_backups();
        self.enter_overlay(OverlayMode::LibraryBackups, window, cx);
    }

    fn reload_backups(&mut self) {
        match self.backups.list_backups() {
            Ok(mut backups) => {
                backups.reverse();
                self.backup_panel.backups = backups;
                self.backup_panel.scroll.scroll_to_item(0);
            }
            Err(e) => {
                self.status_banner = format!(
                    "{} · {e}",
                    self.ui.text("Cannot load backups", "读取备份失败")
                )
            }
        }
    }

    fn start_backup(&mut self, cx: &mut Context<Self>) {
        if self.backup_busy || self.store.is_read_only() || !self.saved(cx) {
            return;
        }
        self.backup_busy = true;
        self.backup_panel.preview = None;
        self.backup_panel.selected = None;
        self.status_banner = self
            .ui
            .text("Creating and verifying backup…", "正在创建并验证备份…")
            .into();
        let (mgr, store, generation) = (self.backups.clone(), self.store.clone(), self.generation);
        let task = cx.background_spawn(async move { mgr.create_backup(&store, now_secs(), true) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                if s.generation != generation {
                    return;
                }
                s.backup_busy = false;
                s.status_banner = match result {
                    Ok(backup) => format!(
                        "{} · {} {}",
                        s.ui.text("Verified backup", "备份已验证"),
                        backup.assets.len(),
                        s.ui.text("assets", "个资源")
                    ),
                    Err(e) => format!("{} · {e}", s.ui.text("Backup failed", "创建备份失败")),
                };
                if s.overlay == OverlayMode::LibraryBackups {
                    s.reload_backups();
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn preview_backup(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.backup_busy {
            return;
        }
        let Some(target) = self.backup_panel.target.clone() else {
            return;
        };
        if self.command_target().as_ref() != Some(&target) {
            return;
        }
        let Some(backup) = self.backup_panel.backups.get(index) else {
            return;
        };
        let id = backup.id.clone();
        self.backup_panel.selected = Some(index);
        self.backup_panel.scroll.scroll_to_item(index);
        self.backup_panel.preview = None;
        self.status_banner = self.ui.text("Verifying backup…", "正在验证备份…").into();
        self.backup_busy = true;
        let (mgr, store, generation) = (self.backups.clone(), self.store.clone(), self.generation);
        let sheet = target.clone();
        let chinese = self.ui.chinese;
        let job = cx.background_spawn(async move {
            let current = store.load_sheet(&sheet)?;
            let saved = mgr.restore_sheet_as_copy(&id, &sheet, GroupId("inbox".into()))?;
            let diff = compare(&current, &saved, chinese);
            let body = saved.text_string();
            let preview = if chinese {
                "备份正文"
            } else {
                "Backup text"
            };
            Ok::<_, writer_store::schema::StoreError>(format!("{diff}\n\n{preview}\n{body}"))
        });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |s, cx| {
                if s.generation != generation {
                    return;
                }
                s.backup_busy = false;
                if s.overlay == OverlayMode::LibraryBackups
                    && s.backup_panel.target.as_ref() == Some(&target)
                    && s.backup_panel.selected == Some(index)
                {
                    match result {
                        Ok(preview) => {
                            s.backup_panel.preview = Some(preview.into());
                            s.status_banner.clear();
                        }
                        Err(e) => {
                            s.status_banner = format!(
                                "{} · {e}",
                                s.ui.text("Could not preview this note", "无法预览这篇笔记")
                            );
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn restore_backup_copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.backup_busy
            || self.store.is_read_only()
            || self.backup_panel.preview.is_none()
            || self.has_child(cx)
            || !self.saved(cx)
        {
            return;
        }
        let hit = if let Some(panel) = &self.backup_panel.notes {
            let Some(hit) = panel.selected() else {
                return;
            };
            hit.clone()
        } else {
            let Some(sheet) = self.backup_panel.target.clone() else {
                return;
            };
            if self.command_target().as_ref() != Some(&sheet) {
                return;
            }
            let Some(backup) = self
                .backup_panel
                .selected
                .and_then(|i| self.backup_panel.backups.get(i))
            else {
                return;
            };
            writer_store::backup::BackupNote {
                backup: backup.id.clone(),
                db_sha256: backup.db_sha256.clone(),
                time: backup.created_at_secs,
                sheet,
                title: String::new(),
                trashed: false,
            }
        };
        let (mgr, store, generation) = (self.backups.clone(), self.store.clone(), self.generation);
        let task = cx.background_spawn(async move { mgr.import_note(&store, &hit, now_secs()) });
        self.status_banner = self.ui.text("Restoring a copy…", "正在恢复副本…").into();
        self.backup_busy = true;
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = cx.update(|window, cx| {
                this.update(cx, |s, cx| {
                    if s.generation != generation {
                        return;
                    }
                    s.backup_busy = false;
                    match result {
                        Ok(snap) => {
                            if s.overlay == OverlayMode::LibraryBackups {
                                s.leave_overlay(window, cx);
                                s.select_library_view(LibraryFilterView::Group(snap.group_id), cx);
                                s.open_sheet(snap.id, cx);
                                s.focus_editor(window, cx);
                            } else {
                                s.refresh_lists();
                            }
                            s.status_banner =
                                s.ui.text(
                                    "Restored an independent copy in Inbox",
                                    "独立副本已恢复到收件箱",
                                )
                                .into();
                        }
                        Err(e) => {
                            s.status_banner =
                                format!("{} · {e}", s.ui.text("Restore failed", "恢复失败"))
                        }
                    }
                    cx.notify();
                })
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn backup_key(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.backup_busy {
            return self.backup_panel.preview.is_some() || key != "escape";
        }
        if self.backup_panel.notes.is_some() {
            self.note_search_key(key, window, cx);
            return true;
        }
        if self.backup_panel.repository.is_some() {
            self.repository_action(key, window, cx);
            return true;
        }
        if self.backup_panel.cleanup.is_some() {
            match key {
                "escape" => self.finish_cleanup(cx),
                "1" => self.show_usage(256 << 20, cx),
                "2" => self.show_usage(1024 << 20, cx),
                "3" => self.show_usage(2048 << 20, cx),
                "c" => self.confirm_cleanup(cx),
                _ => (),
            }
            return true;
        }
        match key {
            "f" => self.show_note_search(window, cx),
            "r" => self.show_repository(cx),
            "u" => self.show_usage(2048 << 20, cx),
            "n" => self.start_backup(cx),
            "enter" if self.backup_panel.preview.is_some() => self.restore_backup_copy(window, cx),
            "up" | "down" | "enter" => {
                let last = self.backup_panel.backups.len().saturating_sub(1);
                let index = match self.backup_panel.selected {
                    None => 0,
                    Some(i) if key == "up" => i.saturating_sub(1),
                    Some(i) if key == "down" => (i + 1).min(last),
                    Some(i) => i,
                };
                self.preview_backup(index, cx);
            }
            _ => return false,
        }
        true
    }

    pub(super) fn render_backup_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let theme = self.theme();
        let text = |en, zh| self.ui.text(en, zh);
        let new_label = text("Create backup", "创建备份");
        let restore_label = text("Restore copy to Inbox", "将副本恢复到收件箱");
        let width = (f32::from(window.viewport_size().width) - 40.).clamp(280., 640.);
        let viewport_h = f32::from(window.viewport_size().height);
        let inset = if viewport_h < 440. { 20. } else { 64. };
        let height = (viewport_h - inset).clamp(1., 480.);
        if let Some(panel) = &self.backup_panel.notes {
            return self.render_note_search(panel, width, height, cx);
        }
        if let Some(panel) = &self.backup_panel.repository {
            return self.render_repository(panel, width, height, cx);
        }
        if let Some(plan) = &self.backup_panel.cleanup {
            return self.render_cleanup(plan, width, height, cx);
        }
        let compact = width <= 620. || height < 440.;
        let button = |active: bool| {
            div()
                .px(px(10.))
                .py(px(6.))
                .rounded(px(6.))
                .text_xs()
                .cursor_pointer()
                .text_color(if active {
                    theme.active_selection_fg
                } else {
                    theme.fg_primary
                })
                .bg(if active {
                    theme.active_selection_bg
                } else {
                    theme.bg_button
                })
        };

        let title = self
            .backup_panel
            .target
            .as_ref()
            .and_then(|id| {
                self.sheets
                    .iter()
                    .find(|s| s.id == *id)
                    .map(|s| self.ui.note_title(&s.title).to_owned())
            })
            .unwrap_or_else(|| {
                if self.backup_panel.target.is_some() {
                    text("Current note", "当前笔记").into()
                } else {
                    text("All notes", "全部笔记").into()
                }
            });
        let count = self.backup_panel.backups.len();
        let mut controls = div()
            .flex()
            .flex_wrap()
            .flex_shrink_0()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .flex_1()
                    .text_xs()
                    .text_color(theme.fg_secondary)
                    .child(if self.ui.chinese {
                        format!("{count} 份备份")
                    } else {
                        format!("Backups · {count}")
                    }),
            );
        if !self.backup_busy {
            controls = controls
                .child(
                    button(false)
                        .id("backup-note-finder")
                        .role(Role::Button)
                        .aria_label(text("Find an earlier note", "找回旧稿"))
                        .aria_keyshortcuts("F")
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|s, _, w, cx| s.show_note_search(w, cx)),
                        )
                        .child(text("Find note", "找回旧稿")),
                )
                .child(
                    button(false)
                        .id("backup-repository")
                        .role(Role::Button)
                        .aria_label(text("Restore a library", "恢复整个文库"))
                        .aria_keyshortcuts("R")
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|s, _, _, cx| s.show_repository(cx)),
                        )
                        .child(text("Restore vault", "恢复文库")),
                )
                .child(
                    button(false)
                        .id("backup-usage")
                        .role(Role::Button)
                        .aria_label(text("Storage and cleanup", "备份用量与清理"))
                        .aria_keyshortcuts("U")
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|s, _, _, cx| s.show_usage(2048 << 20, cx)),
                        )
                        .child(text("Storage", "用量")),
                );
        }
        if !self.backup_busy && !self.store.is_read_only() {
            controls = controls.child(
                button(false)
                    .id("btn-backup-now")
                    .role(Role::Button)
                    .aria_label(new_label)
                    .aria_keyshortcuts("N")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|s, _, _, cx| s.start_backup(cx)),
                    )
                    .child(new_label),
            );
        }
        let mut rows = div()
            .id("history-backup-list")
            .role(Role::Group)
            .aria_label(text("Library backups", "文库备份"))
            .aria_description(text(
                "Use Up and Down to preview this note in a backup",
                "按上下方向键预览备份中的当前笔记",
            ))
            .flex_1()
            .min_h(px(40.))
            .overflow_y_scroll()
            .track_scroll(&self.backup_panel.scroll)
            .flex()
            .flex_col()
            .gap(px(3.));
        if count == 0 {
            rows = rows.child(
                div()
                    .text_color(theme.fg_muted)
                    .text_sm()
                    .py(px(16.))
                    .child(text(
                        "This library has no backups yet.",
                        "这个文库还没有备份。",
                    )),
            );
        }
        let can_preview = self.backup_panel.target.is_some() && !self.backup_busy;
        for (index, backup) in self.backup_panel.backups.iter().enumerate() {
            let key = &backup.id;
            let active = self.backup_panel.selected == Some(index);
            let time = backup.created_at_secs;
            let label = format!(
                "{}  ·  {} {}",
                match backup.source {
                    BackupSource::Manual => text("Manual · locked", "手动 · 已锁定"),
                    BackupSource::BeforeUpgrade =>
                        text("Before upgrade · locked", "升级前 · 已锁定"),
                    BackupSource::BeforeJoin => text("Before join · locked", "加入前 · 已锁定"),
                    BackupSource::BeforeConflict =>
                        text("Before merge · locked", "合并或冲突前 · 已锁定"),
                    BackupSource::Unknown =>
                        text("Unknown source · protected", "来源未知 · 已保护"),
                    _ if backup.is_protected() => text("Locked backup", "已锁定备份"),
                    BackupSource::Sync => text("Sync", "日常同步"),
                    BackupSource::Scheduled => text("Automatic backup", "自动备份"),
                },
                backup.assets.len(),
                text("assets", "个资源")
            );
            rows = rows.child(
                div()
                    .id(gpui_kit::ElementId::Name(format!("history-{key}").into()))
                    .role(Role::Button)
                    .aria_label(format!("{label} {}", timestamp(time)))
                    .aria_selected(active)
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(10.))
                    .py(px(9.))
                    .text_xs()
                    .rounded(px(5.))
                    .bg(if active {
                        theme.active_selection_bg
                    } else {
                        theme.bg_popover
                    })
                    .text_color(if active {
                        theme.active_selection_fg
                    } else {
                        theme.fg_primary
                    })
                    .when(can_preview, |row| {
                        row.cursor_pointer()
                            .when(!active, |row| row.hover(|r| r.bg(theme.bg_button_hover)))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |s, _, _, cx| s.preview_backup(index, cx)),
                            )
                    })
                    .child(div().flex_1().min_w_0().truncate().child(label))
                    .child(
                        div()
                            .text_color(if active {
                                theme.active_selection_fg
                            } else {
                                theme.fg_muted
                            })
                            .child(timestamp(time)),
                    ),
            );
        }
        let mut content = div()
            .id("library-backups-dialog")
            .role(Role::Dialog)
            .aria_label(text("Library backups", "文库备份"))
            .aria_description(title.clone())
            .occlude()
            .w(px(width))
            .h(px(height))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(if compact { 6. } else { 10. }))
            .p(px(if compact { 10. } else { 16. }))
            .rounded(px(14.))
            .shadow_lg()
            .border_1()
            .border_color(theme.border_popover)
            .bg(theme.bg_popover)
            .text_color(theme.fg_primary)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .truncate()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_sm()
                            .child(format!(
                                "{}   ·   {title}",
                                text("Library backups", "文库备份")
                            )),
                    )
                    .child(
                        button(false)
                            .id("history-close")
                            .role(Role::Button)
                            .aria_label(text("Done", "完成"))
                            .aria_keyshortcuts("Escape")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|s, _, w, cx| {
                                    if !s.backup_busy || s.backup_panel.preview.is_none() {
                                        s.leave_overlay(w, cx);
                                    }
                                }),
                            )
                            .child(text("Done", "完成")),
                    ),
            )
            .child(controls)
            .child(rows);
        if let Some(preview) = &self.backup_panel.preview {
            content = content.child(
                div()
                    .id("history-diff")
                    .role(Role::Region)
                    .aria_label(text("Note in backup", "备份中的笔记"))
                    .aria_description(preview.clone())
                    .bg(theme.bg_code)
                    .rounded(px(8.))
                    .p(px(10.))
                    .text_xs()
                    .max_h(px((height * 0.32).max(60.)))
                    .overflow_y_scroll()
                    .child(preview.clone()),
            );
        }
        let status = if !self.status_banner.is_empty() {
            self.status_banner.as_str()
        } else if self.backup_panel.target.is_none() {
            text(
                "Choose Find note to search across backups.",
                "点击「找回旧稿」可跨备份搜索和恢复笔记。",
            )
        } else if self.store.is_read_only() {
            text("Read-only · ↑ ↓ Preview", "只读 · ↑ ↓ 预览")
        } else if self.backup_panel.preview.is_some() {
            text(
                "Restoring a copy leaves the original note unchanged.",
                "恢复副本会保留原笔记。",
            )
        } else {
            text("↑ ↓ Preview · N Create backup", "↑ ↓ 预览  ·  N 创建备份")
        }
        .to_owned();
        let mut footer = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(10.))
            .flex_shrink_0()
            .child(
                div()
                    .id("history-status")
                    .role(Role::Status)
                    .aria_label(status.clone())
                    .min_w_0()
                    .max_h(px(54.))
                    .overflow_y_scroll()
                    .flex_1()
                    .text_xs()
                    .text_color(theme.fg_secondary)
                    .child(status),
            );
        if self.backup_panel.preview.is_some() && !self.backup_busy && !self.store.is_read_only() {
            footer = footer.child(
                button(true)
                    .id("history-restore")
                    .role(Role::Button)
                    .aria_label(restore_label)
                    .aria_keyshortcuts("Enter")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|s, _, w, cx| s.restore_backup_copy(w, cx)),
                    )
                    .child(restore_label),
            );
        }
        content.child(footer).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::TestAppContext;
    #[test]
    fn history_comparison_finds_changes_across_unicode_lines() {
        let a = SheetSnapshot::new(SheetId("a".into()), GroupId("g".into()), "一🙂\n母稿");
        let b = SheetSnapshot::new(SheetId("a".into()), GroupId("g".into()), "一🙂\n旧稿");
        let diff = compare(&a, &b, false);
        assert!(diff.contains("line 2") && diff.contains("母稿") && diff.contains("旧稿"));
        assert!(compare(&a, &b, true).contains("第 2 行"));
        assert_eq!(timestamp(0), "1970-01-01  00:00:00 UTC");
        assert_eq!(timestamp(951_782_400), "2000-02-29  00:00:00 UTC");
    }

    #[gpui_kit::test]
    fn backups_preview_current_note_and_restore_only_an_independent_copy(cx: &mut TestAppContext) {
        let (workspace, view, _vault) = crate::tests::interaction::setup(cx);
        let (id, original) = view.update(|window, app| {
            workspace.update(app, |s, cx| {
                let id = s.command_target().unwrap();
                let original = s.store.load_sheet(&id).unwrap().text_string();
                s.open_backups(window, cx);
                (id, original)
            })
        });
        view.simulate_keystrokes("n");
        view.run_until_parked();
        view.update(|_, app| {
            let s = workspace.read(app);
            assert_eq!(s.backup_panel.backups.len(), 1, "{}", s.status_banner);
            assert!(s.backup_panel.backups[0].manual_locked);
            assert!(s.backup_panel.preview.is_none());
        });
        view.simulate_keystrokes("escape home x ctrl-s");
        view.run_until_parked();
        view.update(|window, app| {
            workspace.update(app, |s, cx| {
                assert_eq!(
                    s.store.load_sheet(&id).unwrap().text_string(),
                    format!("x{original}")
                );
                assert!(s.repo.list_versions(&id).unwrap().is_empty());
                assert_eq!(s.backups.list_backups().unwrap().len(), 1);
                s.open_backups(window, cx);
            });
        });
        view.simulate_keystrokes("down");
        view.run_until_parked();
        view.update(|_, app| {
            let s = workspace.read(app);
            let preview = s.backup_panel.preview.as_ref().unwrap();
            assert!(preview.ends_with(&original));
            assert!(preview.contains(&format!("x{original}")));
            assert_eq!(s.sheets.len(), 3);
        });
        view.simulate_keystrokes("enter");
        view.run_until_parked();
        view.update(|_, app| {
            let s = workspace.read(app);
            assert_eq!(s.overlay, OverlayMode::None, "{}", s.status_banner);
            let copy = s.command_target().unwrap();
            assert_ne!(copy, id);
            let restored = s.store.load_sheet(&copy).unwrap();
            assert_eq!(restored.group_id, GroupId("inbox".into()));
            assert_eq!(restored.text_string(), original);
            assert_eq!(
                s.store.load_sheet(&id).unwrap().text_string(),
                format!("x{original}")
            );
            assert_eq!(s.sheets.len(), 4);
        });
    }

    #[gpui_kit::test]
    fn cleanup_preview_has_no_side_effects_and_escape_returns_to_backups(cx: &mut TestAppContext) {
        let (workspace, view, _vault) = crate::tests::interaction::setup(cx);
        view.update(|window, app| workspace.update(app, |s, cx| s.open_backups(window, cx)));
        view.simulate_keystrokes("n");
        view.run_until_parked();
        view.simulate_keystrokes("u");
        view.run_until_parked();
        view.update(|_, app| {
            let s = workspace.read(app);
            let plan = s.backup_panel.cleanup.as_ref().unwrap();
            assert!(!plan.can_clean());
            assert!(plan.by_source[&BackupSource::Manual] > 0);
        });
        view.simulate_keystrokes("1");
        view.run_until_parked();
        view.update(|_, app| {
            let s = workspace.read(app);
            assert_eq!(
                s.backup_panel
                    .cleanup
                    .as_ref()
                    .unwrap()
                    .policy
                    .max_auto_bytes,
                256 << 20
            );
        });
        view.simulate_keystrokes("c escape");
        view.run_until_parked();
        view.update(|_, app| {
            let s = workspace.read(app);
            assert_eq!(s.overlay, OverlayMode::LibraryBackups);
            assert!(s.backup_panel.cleanup.is_none());
            assert_eq!(s.backup_panel.backups.len(), 1);
        });
    }

    #[gpui_kit::test]
    fn backup_creation_does_not_require_an_open_note(cx: &mut TestAppContext) {
        let (workspace, view, _vault) = crate::tests::interaction::setup(cx);
        view.update(|window, app| {
            workspace.update(app, |s, cx| {
                s.clear_active_sheet(cx);
                s.open_backups(window, cx);
            });
        });
        view.simulate_keystrokes("n");
        view.run_until_parked();
        view.simulate_keystrokes("down enter");
        view.run_until_parked();
        view.update(|_, app| {
            let s = workspace.read(app);
            assert_eq!(s.backup_panel.backups.len(), 1, "{}", s.status_banner);
            assert!(s.backup_panel.preview.is_none());
            assert_eq!(s.sheets.len(), 3);
        });
    }
}
