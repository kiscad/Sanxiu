//! Version and backup dialogs. The target is captured once at presentation.
//! Restore a version only against the revision the user compared it with.
use super::*;
use gpui_kit::Role;

fn timestamp(seconds: i64) -> String {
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
            "{summary}    ·    首处变更在第 {line} 行\n当前稿    {}\n已保存    {}",
            excerpt(&a),
            excerpt(&b)
        );
    }
    format!(
        "{summary}    ·    First change on line {line}\nCurrent    {}\nSaved       {}",
        excerpt(&a),
        excerpt(&b)
    )
}

impl WriterWorkspace {
    pub(super) fn open_versions_backups(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
        self.history_target = self.command_target();
        self.version_preview = None;
        self.status_banner.clear();
        self.reload_history();
        if self.history_target.is_none() {
            self.history_tab = HistorySubTab::Backups;
        }
        self.enter_overlay(OverlayMode::VersionsBackups, window, cx);
    }

    fn reload_history(&mut self) {
        self.cached_versions.clear();
        self.cached_backups.clear();
        if let Some(id) = self.history_target.as_ref() {
            match self.repo.list_versions(id) {
                Ok(versions) => self.cached_versions = versions,
                Err(e) => {
                    self.status_banner = format!(
                        "{} · {e}",
                        self.ui.text("Cannot load versions", "读取版本失败")
                    )
                }
            }
        }
        match self.backups.list_backups() {
            Ok(mut backups) => {
                backups.reverse();
                self.cached_backups = backups;
            }
            Err(e) => {
                self.status_banner = format!(
                    "{} · {e}",
                    self.ui.text("Cannot load backups", "读取备份失败")
                )
            }
        }
    }

    pub(super) fn save_version(&mut self, cx: &mut Context<Self>) {
        let target = if self.overlay == OverlayMode::VersionsBackups {
            self.history_target.clone()
        } else {
            self.command_target()
        };
        if let Some(id) = target
            && self.command_target().as_ref() == Some(&id)
            && !self.has_child(cx)
        {
            self.status_banner = match self.store.create_version(&id, "Manual", now_secs()) {
                Ok(_) => self.ui.text("Version saved", "已保存版本").into(),
                Err(e) => format!(
                    "{} · {e}",
                    self.ui.text("Save version failed", "保存版本失败")
                ),
            };
            if self.overlay == OverlayMode::VersionsBackups {
                self.version_preview = None;
                self.reload_history();
            }
        } else {
            self.status_banner = self
                .ui
                .text(
                    "Select a sheet and finish editing before saving a version",
                    "请先选择稿件并完成编辑，再保存版本",
                )
                .into();
        }
        cx.notify();
    }

    fn start_backup(&mut self, cx: &mut Context<Self>) {
        if self.backup_busy || !self.saved(cx) {
            return;
        }
        self.backup_busy = true;
        self.version_preview = None;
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
                if s.overlay == OverlayMode::VersionsBackups {
                    s.history_tab = HistorySubTab::Backups;
                    s.reload_history();
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn preview_history(&mut self, id: String, cx: &mut Context<Self>) {
        if self.backup_busy {
            return;
        }
        let Some(sheet) = self.history_target.clone() else {
            self.status_banner = self
                .ui
                .text(
                    "Choose a sheet to compare against this backup",
                    "请先选择要和备份比较的稿件",
                )
                .into();
            cx.notify();
            return;
        };
        if self.command_target().as_ref() != Some(&sheet) {
            return;
        }
        let tab = self.history_tab;
        self.status_banner = self.ui.text("Checking snapshot…", "正在读取快照…").into();
        self.version_preview = None;
        self.backup_busy = true;
        let (repo, mgr, store, generation) = (
            self.repo.clone(),
            self.backups.clone(),
            self.store.clone(),
            self.generation,
        );
        let target = sheet.clone();
        let selected = id.clone();
        let chinese = self.ui.chinese;
        let job = cx.background_spawn(async move {
            let current = store.load_sheet(&sheet)?;
            let saved = match tab {
                HistorySubTab::Versions => repo.read_version(&sheet, &selected)?,
                HistorySubTab::Backups => {
                    mgr.restore_sheet_as_copy(&selected, &sheet, GroupId("inbox".into()))?
                }
            };
            Ok::<_, writer_store::schema::StoreError>((
                current.rev.0,
                compare(&current, &saved, chinese),
            ))
        });
        cx.spawn(async move|this,cx|{
            let result=job.await;
            let _=this.update(cx,|s,cx|{
                if s.generation!=generation{return;}
                s.backup_busy=false;
                if s.overlay==OverlayMode::VersionsBackups && s.history_tab==tab && s.history_target.as_ref()==Some(&target){
                    match result{
                        Ok((rev,summary))=>{
                            s.version_preview=Some((format!("{rev}:{id}"),summary));
                            s.status_banner=match tab{
                                HistorySubTab::Versions=>s.ui.text("Restore creates a new revision and preserves the current version.","按回车将恢复为新修订，当前版本会保留。").into(),
                                HistorySubTab::Backups=>s.ui.text("Restore creates an independent copy in Inbox.","按回车将在收件箱中恢复一份独立副本。").into(),
                            };
                        }
                        Err(e)=>s.status_banner=format!("{} · {e}",s.ui.text("Cannot preview this sheet","无法预览此稿件")),
                    }
                }
                cx.notify();
            });
        }).detach();
        cx.notify();
    }

    fn history_selection(&self) -> Option<(u64, &str)> {
        let (key, _) = self.version_preview.as_ref()?;
        let (rev, id) = key.split_once(':')?;
        Some((rev.parse().ok()?, id))
    }

    fn restore_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.backup_busy || self.has_child(cx) || !self.saved(cx) {
            return;
        }
        let Some((rev, key)) = self.history_selection() else {
            return;
        };
        let key = key.to_owned();
        let Some(sheet) = self.history_target.clone() else {
            return;
        };
        if self.command_target().as_ref() != Some(&sheet) {
            return;
        }
        let (mgr, store, generation) = (self.backups.clone(), self.store.clone(), self.generation);
        let tab = self.history_tab;
        let task = cx.background_spawn(async move {
            match tab {
                HistorySubTab::Versions => {
                    store.restore_if_current(&sheet, &key, writer_core::Revision(rev), now_secs())
                }
                HistorySubTab::Backups => {
                    mgr.import_sheet_copy(&store, &key, &sheet, GroupId("inbox".into()), now_secs())
                }
            }
        });
        self.status_banner = self.ui.text("Restoring…", "正在恢复…").into();
        self.backup_busy = true;
        // Version replacement must keep keyboard editing paused until both
        // editing panes have observed the newly committed revision.

        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = cx.update(|window, cx| {
                this.update(cx, |s, cx| {
                    if s.generation != generation {
                        return;
                    }
                    s.backup_busy = false;

                    s.version_preview = None;
                    match result {
                        Ok(snap) => {
                            let in_history = s.overlay == OverlayMode::VersionsBackups;
                            if in_history {
                                s.leave_overlay(window, cx);
                            }
                            if tab == HistorySubTab::Versions {
                                s.replace_snapshot(snap, cx);
                                s.refresh_lists();
                                s.sync_continuous_stream(cx);
                                s.status_banner =
                                    s.ui.text(
                                        "Restored as a new revision · Previous version kept",
                                        "已恢复为新修订，原版本已保留",
                                    )
                                    .into();
                            } else {
                                s.refresh_lists();
                                if in_history {
                                    s.select_library_view(
                                        LibraryFilterView::Group(snap.group_id),
                                        cx,
                                    );
                                    s.open_sheet(snap.id, cx);
                                    s.focus_editor(window, cx);
                                }
                                s.status_banner =
                                    s.ui.text(
                                        "Restored an independent copy in Inbox",
                                        "独立副本已恢复到收件箱",
                                    )
                                    .into();
                            }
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

    fn show_history_tab(&mut self, tab: HistorySubTab, cx: &mut Context<Self>) {
        if self.backup_busy || self.history_tab == tab {
            return;
        }
        self.history_tab = tab;
        self.status_banner.clear();
        self.version_preview = None;
        cx.notify();
    }

    pub(super) fn history_key(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.backup_busy && self.version_preview.is_some() {
            return true;
        }
        match key {
            "left" => self.show_history_tab(HistorySubTab::Versions, cx),
            "right" => self.show_history_tab(HistorySubTab::Backups, cx),
            "n" if !self.backup_busy && !self.store.is_read_only() => {
                if self.history_tab == HistorySubTab::Versions {
                    self.save_version(cx);
                } else {
                    self.start_backup(cx);
                }
            }
            "up" | "down" | "enter" => {
                let ids = match self.history_tab {
                    HistorySubTab::Versions => self
                        .cached_versions
                        .iter()
                        .map(|v| v.0.clone())
                        .collect::<Vec<_>>(),
                    HistorySubTab::Backups => {
                        self.cached_backups.iter().map(|b| b.id.clone()).collect()
                    }
                };
                if !ids.is_empty() {
                    let pos = self
                        .history_selection()
                        .and_then(|(_, key)| ids.iter().position(|id| id == key));
                    if pos.is_some() && key == "enter" {
                        self.restore_history(window, cx);
                    } else {
                        let index = match pos {
                            Some(i) if key == "up" => i.saturating_sub(1),
                            Some(i) => (i + 1).min(ids.len() - 1),
                            None => 0,
                        };
                        self.preview_history(ids[index].clone(), cx);
                    }
                }
            }
            _ => return false,
        }
        true
    }

    pub(super) fn render_history_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let theme = self.theme();
        let text = |en, zh| self.ui.text(en, zh);
        let new_label = if self.history_tab == HistorySubTab::Versions {
            text("+ Save Version", "＋保存版本")
        } else {
            text("+ Create Backup", "＋创建备份")
        };
        let restore_label = if self.history_tab == HistorySubTab::Versions {
            text("Restore Version", "恢复版本")
        } else {
            text("Restore Copy to Inbox", "将副本恢复到收件箱")
        };
        let width = (f32::from(window.viewport_size().width) - 40.).clamp(280., 640.);
        let height = (f32::from(window.viewport_size().height) - 64.).clamp(230., 480.);
        let compact = width <= 620. || height < 440.;
        let versions = self.history_tab == HistorySubTab::Versions;
        let selected = self.history_selection().map(|(_, key)| key);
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
            .history_target
            .as_ref()
            .and_then(|id| {
                self.sheets
                    .iter()
                    .find(|s| s.id == *id)
                    .map(|s| s.title.clone())
            })
            .unwrap_or_else(|| {
                if self.history_target.is_some() {
                    text("Current sheet", "当前稿件").into()
                } else {
                    text("Library", "文库").into()
                }
            });
        let version_tab = button(versions)
            .id("history-versions")
            .role(Role::Button)
            .aria_label(text("Versions", "版本"))
            .aria_keyshortcuts("ArrowLeft")
            .aria_selected(versions)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|s, _, _, cx| s.show_history_tab(HistorySubTab::Versions, cx)),
            )
            .child(format!(
                "{}  {}",
                text("Versions", "版本"),
                self.cached_versions.len()
            ));
        let backup_tab = button(!versions)
            .id("history-backups")
            .role(Role::Button)
            .aria_label(text("Backups", "备份"))
            .aria_keyshortcuts("ArrowRight")
            .aria_selected(!versions)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|s, _, _, cx| s.show_history_tab(HistorySubTab::Backups, cx)),
            )
            .child(format!(
                "{}  {}",
                text("Backups", "备份"),
                self.cached_backups.len()
            ));
        let mut controls = div()
            .flex()
            .flex_wrap()
            .flex_shrink_0()
            .items_center()
            .gap(px(4.))
            .child(version_tab)
            .child(backup_tab)
            .child(div().flex_1());
        if !self.backup_busy
            && !self.store.is_read_only()
            && (!versions || self.history_target.is_some())
        {
            controls = controls.child(
                button(false)
                    .id(if versions {
                        "btn-version-save"
                    } else {
                        "btn-backup-now"
                    })
                    .role(Role::Button)
                    .aria_label(new_label)
                    .aria_keyshortcuts("N")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|s, _, _, cx| {
                            if s.history_tab == HistorySubTab::Versions {
                                s.save_version(cx);
                            } else {
                                s.start_backup(cx);
                            }
                        }),
                    )
                    .child(new_label),
            );
        }
        let items: Vec<_> = if versions {
            self.cached_versions
                .iter()
                .map(|(id, rev, label, time)| {
                    let label = match label.as_str() {
                        "Before restore" => text("Before restore", "恢复前"),
                        "Manual" => text("Manual", "手动"),
                        other => other,
                    };
                    (
                        id.clone(),
                        format!("{} {rev}  ·  {label}", text("Revision", "修订")),
                        *time,
                    )
                })
                .collect()
        } else {
            self.cached_backups
                .iter()
                .map(|b| {
                    (
                        b.id.clone(),
                        format!(
                            "{}  ·  {} {}",
                            if b.manual_locked {
                                text("Locked backup", "已锁定备份")
                            } else {
                                text("Automatic backup", "自动备份")
                            },
                            b.assets.len(),
                            text("assets", "个资源")
                        ),
                        b.created_at_secs,
                    )
                })
                .collect()
        };
        let mut rows = div()
            .id(if versions {
                "history-version-list"
            } else {
                "history-backup-list"
            })
            .role(Role::Group)
            .aria_label(if versions {
                text("Saved versions", "已保存的版本")
            } else {
                text("Library backups", "文库备份")
            })
            .aria_description(text(
                "Use Up and Down to compare snapshots",
                "按上下方向键选择快照并查看差异",
            ))
            .flex_1()
            .min_h(px(40.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(3.));
        if items.is_empty() {
            rows = rows.child(
                div()
                    .text_color(theme.fg_muted)
                    .text_sm()
                    .py(px(16.))
                    .child(if versions {
                        text(
                            "No versions yet. Press N to save one.",
                            "暂无版本。按 N 保存当前稿件。",
                        )
                    } else {
                        text(
                            "No backups yet. Create a verified backup of this library.",
                            "暂无备份。按 N 创建并验证完整文库备份。",
                        )
                    }),
            );
        }
        for (key, label, time) in items {
            let active = selected == Some(key.as_str());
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
                    .cursor_pointer()
                    .when(!active, |row| row.hover(|r| r.bg(theme.bg_button_hover)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |s, _, _, cx| s.preview_history(key.clone(), cx)),
                    )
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
            .id("versions-backups-dialog")
            .role(Role::Dialog)
            .aria_label(text("Versions and Backups", "版本与备份"))
            .aria_description(title.clone())
            .occlude()
            .w(px(width))
            .h(px(height))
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
                            .child(format!("{}   ·   {title}", text("History", "历史记录"))),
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
                                    if !s.backup_busy || s.version_preview.is_none() {
                                        s.leave_overlay(w, cx);
                                    }
                                }),
                            )
                            .child(text("Done", "完成")),
                    ),
            )
            .child(controls)
            .child(rows);
        if let Some((_, preview)) = &self.version_preview {
            content = content.child(
                div()
                    .id("history-diff")
                    .role(Role::Region)
                    .aria_label(text("Snapshot comparison", "快照差异"))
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
        let status = if self.status_banner.is_empty() {
            text(
                "← → Switch tabs · ↑ ↓ Compare · N Create · Enter Restore",
                "← → 切换  ·  ↑ ↓ 比较  ·  N 新建  ·  回车恢复",
            )
            .to_string()
        } else {
            self.status_banner.clone()
        };
        let mut footer = div()
            .flex()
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
        if self.version_preview.is_some() && !self.backup_busy && !self.store.is_read_only() {
            footer = footer.child(
                button(true)
                    .id("history-restore")
                    .role(Role::Button)
                    .aria_label(restore_label)
                    .aria_keyshortcuts("Enter")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|s, _, w, cx| s.restore_history(w, cx)),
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
}
