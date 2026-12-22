use super::*;
use writer_store::backup::{BackupPolicy, BackupPreview};

fn size(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    if bytes < 1 << 20 {
        return format!("{:.1} KiB", bytes as f64 / 1024.);
    }
    format!("{:.1} MiB", bytes as f64 / (1 << 20) as f64)
}

impl WriterWorkspace {
    pub(super) fn show_usage(&mut self, budget: u64, cx: &mut Context<Self>) {
        if self.backup_busy {
            return;
        }
        self.backup_panel.preview = None;
        self.backup_panel.selected = None;
        self.backup_panel.cleanup = None;
        self.backup_busy = true;
        self.status_banner = self
            .ui
            .text("Checking storage…", "正在统计备份空间…")
            .into();
        let (mgr, generation) = (self.backups.clone(), self.generation);
        let task = cx.background_spawn(async move {
            mgr.preview_cleanup(BackupPolicy {
                max_auto_bytes: budget,
                ..BackupPolicy::default()
            })
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                if s.generation != generation {
                    return;
                }
                s.backup_busy = false;
                if s.overlay == OverlayMode::LibraryBackups {
                    match result {
                        Ok(plan) => {
                            s.status_banner.clear();
                            s.backup_panel.cleanup = Some(plan);
                        }
                        Err(e) => {
                            s.status_banner =
                                format!("{} · {e}", s.ui.text("Cleanup paused", "已暂停清理"))
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn finish_cleanup(&mut self, cx: &mut Context<Self>) {
        self.backup_panel.cleanup = None;
        self.status_banner.clear();
        self.reload_backups();
        cx.notify();
    }

    pub(super) fn confirm_cleanup(&mut self, cx: &mut Context<Self>) {
        if self.backup_busy
            || self.store.is_read_only()
            || !self
                .backup_panel
                .cleanup
                .as_ref()
                .is_some_and(BackupPreview::can_clean)
        {
            return;
        }
        let Some(plan) = self.backup_panel.cleanup.take() else {
            return;
        };
        let (mgr, generation) = (self.backups.clone(), self.generation);
        self.backup_busy = true;
        self.status_banner = self
            .ui
            .text(
                "Verifying retained backup and clearing space…",
                "正在验证保留的恢复点并清理备份…",
            )
            .into();
        let task = cx.background_spawn(async move { mgr.apply_cleanup(&plan) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                if s.generation != generation {
                    return;
                }
                s.backup_busy = false;
                if s.overlay == OverlayMode::LibraryBackups {
                    s.reload_backups();
                    s.status_banner = match result {
                        Ok(n) => format!("{} · {n}", s.ui.text("Backups removed", "已清理备份")),
                        Err(e) => format!(
                            "{} · {e}",
                            s.ui.text("Review storage again", "请重新检查备份用量")
                        ),
                    };
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn render_cleanup(
        &self,
        plan: &BackupPreview,
        width: f32,
        height: f32,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let theme = self.theme();
        let text = |en, zh| self.ui.text(en, zh);
        let button = || {
            div()
                .px(px(8.))
                .py(px(6.))
                .rounded(px(6.))
                .text_xs()
                .cursor_pointer()
                .bg(theme.bg_button)
                .hover(|b| b.bg(theme.bg_button_hover))
        };
        let mut summary = Vec::new();
        for (source, bytes) in &plan.by_source {
            let label = match source {
                BackupSource::Manual => text("Manual", "手动"),
                BackupSource::BeforeUpgrade => text("Pre-upgrade", "升级前"),
                BackupSource::BeforeJoin => text("Pre-join", "加入前"),
                BackupSource::BeforeConflict => text("Pre-merge", "合并或冲突前"),
                BackupSource::Sync => text("Sync", "日常同步"),
                BackupSource::Scheduled => text("Automatic", "自动备份"),
                BackupSource::Unknown => text("Unknown", "来源未知"),
            };
            summary.push(format!("{label}   {}", size(*bytes)));
        }
        summary.push(format!(
            "{}   {}",
            text("Shared attachments", "共享附件"),
            size(plan.shared_bytes)
        ));
        summary.push(format!(
            "{}   {}",
            text("Sync cache (excluded)", "同步缓存（不清理）"),
            size(plan.cache_bytes)
        ));
        if !plan.skipped.is_empty() {
            summary.push(
                text(
                    "Changed or busy backups kept. Shared file cleanup postponed.",
                    "已保留被修改或正在使用的备份，暂缓清理共享附件。",
                )
                .to_owned(),
            );
            summary.extend(plan.skipped.iter().cloned());
        }
        summary.push(String::new());
        summary.push(text("Automatic points have a 2 GiB default budget. Choose a one-time limit below. Locked backups and the last recovery point are protected.","自动备份的默认预算为 2 GiB。可在下方选择本次清理预算。锁定备份和最后的恢复点受保护。").to_owned());
        summary.push(format!(
            "{}  {} / {}",
            text("Kept automatic points", "保留的自动备份"),
            size(plan.kept_auto_bytes),
            size(plan.policy.max_auto_bytes)
        ));
        summary.push(format!(
            "{}  {}  ·  {}",
            text("To remove", "待清理"),
            plan.remove.len(),
            size(plan.reclaim_bytes)
        ));
        for m in &plan.remove {
            summary.push(format!("{}   {}", timestamp(m.created_at_secs), m.id));
        }
        let mut budgets = div().flex().flex_wrap().gap(px(5.));
        for (key, mib) in [256u64, 1024, 2048].into_iter().enumerate() {
            let label = format!("{} · {mib} MiB", key + 1);
            budgets = budgets.child(
                button()
                    .id(("cleanup-limit", key))
                    .role(Role::Button)
                    .aria_label(label.clone())
                    .aria_selected(plan.policy.max_auto_bytes == mib << 20)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |s, _, _, cx| s.show_usage(mib << 20, cx)),
                    )
                    .child(label),
            );
        }
        let mut buttons = div().flex().flex_wrap().items_center().gap(px(8.)).child(
            button()
                .id("cleanup-back")
                .role(Role::Button)
                .aria_keyshortcuts("Escape")
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|s, _, _, cx| s.finish_cleanup(cx)),
                )
                .child(text("Back", "返回")),
        );
        if plan.can_clean() && !self.store.is_read_only() {
            buttons = buttons.child(
                button()
                    .id("cleanup-confirm")
                    .role(Role::Button)
                    .aria_keyshortcuts("C")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|s, _, _, cx| s.confirm_cleanup(cx)),
                    )
                    .child(format!(
                        "{} {} · C",
                        text("Remove", "确认清理"),
                        size(plan.reclaim_bytes)
                    )),
            );
        }
        div()
            .id("backup-storage")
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
            .child(div().text_sm().child(text(
                "Backup storage · cleanup preview",
                "备份用量与清理预览",
            )))
            .child(
                div()
                    .id("cleanup-preview")
                    .min_h_0()
                    .flex_1()
                    .overflow_y_scroll()
                    .text_xs()
                    .child(summary.join("\n")),
            )
            .child(budgets)
            .child(buttons)
            .into_any_element()
    }
}
