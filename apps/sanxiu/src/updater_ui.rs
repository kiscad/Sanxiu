//! GPUI integration for automatic update checking, progress UI, and safe restart.
use super::*;
use sanxiu_updater::{
    ApplyOutcome, CheckOutcome, InstallMode, UpdateAvailable, UpdaterConfig,
};
use std::process::Command;

pub(super) struct State {
    pub(super) config: UpdaterConfig,
    pub(super) install_mode: InstallMode,
    pub(super) checking: bool,
    pub(super) downloading: bool,
    pub(super) downloaded_bytes: u64,
    pub(super) total_bytes: Option<u64>,
    pub(super) available: Option<UpdateAvailable>,
    pub(super) ready: Option<ApplyOutcome>,
    pub(super) status: String,
    pub(super) error: Option<String>,
    _task: Option<gpui_kit::Task<()>>,
}

impl State {
    pub(super) fn new() -> Self {
        Self {
            config: UpdaterConfig::load(),
            install_mode: InstallMode::detect(),
            checking: false,
            downloading: false,
            downloaded_bytes: 0,
            total_bytes: None,
            available: None,
            ready: None,
            status: String::new(),
            error: None,
            _task: None,
        }
    }

    pub(super) fn badge_version(&self) -> Option<&str> {
        let info = self.available.as_ref()?;
        if info.is_skipped {
            return None;
        }
        Some(info.manifest.version.as_str())
    }
}

fn open_external_url(url: &str) {
    if !url.starts_with("https://") {
        return;
    }
    let cmd = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let _ = Command::new(cmd)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

impl WriterWorkspace {
    pub(super) fn start_update_check_timer(&mut self, cx: &mut Context<Self>) {
        if !self.updater.config.should_auto_check() {
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(6))
                .await;
            let _ = this.update(cx, |ws, cx| {
                if ws.updater.config.should_auto_check() && !ws.updater.checking {
                    ws.check_for_updates_now(false, cx);
                }
            });
        });
        self.updater._task = Some(task);
    }

    pub(super) fn check_for_updates_now(&mut self, manual: bool, cx: &mut Context<Self>) {
        if self.updater.checking || self.updater.downloading {
            return;
        }
        self.updater.checking = true;
        self.updater.error = None;
        if manual {
            self.updater.status = self
                .ui
                .text("Checking for updates...", "正在检查更新…")
                .into();
        }
        cx.notify();

        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let result = sanxiu_updater::check_for_updates(manual);
            let _ = tx.send_blocking(result);
        });

        let task = cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |ws, cx| {
                ws.updater.checking = false;
                ws.updater.config = UpdaterConfig::load();
                match result {
                    Ok(CheckOutcome::UpToDate {
                        current_version, ..
                    }) => {
                        ws.updater.available = None;
                        ws.updater.ready = None;
                        if manual {
                            ws.updater.status = if ws.ui.chinese {
                                format!("当前已是最新版本（v{current_version}）")
                            } else {
                                format!("You're up to date (v{current_version})")
                            };
                        }
                    }
                    Ok(CheckOutcome::Available(info)) => {
                        let ver = info.manifest.version.clone();
                        ws.updater.available = Some(*info);
                        ws.updater.ready = None;
                        ws.updater.status = if ws.ui.chinese {
                            format!("发现新版本 v{ver}")
                        } else {
                            format!("Update available: v{ver}")
                        };
                    }
                    Err(e) => {
                        if manual {
                            ws.updater.error = Some(e);
                            ws.updater.status.clear();
                        }
                    }
                }
                cx.notify();
            });
        });
        self.updater._task = Some(task);
    }

    pub(super) fn start_apply_update(&mut self, cx: &mut Context<Self>) {
        let Some(info) = self.updater.available.clone() else {
            return;
        };
        if self.updater.downloading {
            return;
        }
        self.updater.downloading = true;
        self.updater.downloaded_bytes = 0;
        self.updater.total_bytes = Some(info.target.size);
        self.updater.error = None;
        self.updater.status = self
            .ui
            .text("Downloading and verifying update...", "正在下载并校验更新包…")
            .into();
        cx.notify();

        enum Msg {
            Progress(u64, Option<u64>),
            Done(Result<ApplyOutcome, String>),
        }

        let (tx, rx) = async_channel::unbounded();
        std::thread::spawn(move || {
            let mut last_reported: u64 = 0;
            let result = sanxiu_updater::apply_update(&info, |done, total| {
                if done.saturating_sub(last_reported) >= 256 * 1024
                    || total.is_some_and(|t| done >= t)
                {
                    last_reported = done;
                    let _ = tx.send_blocking(Msg::Progress(done, total));
                }
            });
            let _ = tx.send_blocking(Msg::Done(result));
        });

        let task = cx.spawn(async move |this, cx| {
            while let Ok(msg) = rx.recv().await {
                match msg {
                    Msg::Progress(done, total) => {
                        let _ = this.update(cx, |ws, cx| {
                            ws.updater.downloaded_bytes = done;
                            ws.updater.total_bytes = total;
                            cx.notify();
                        });
                    }
                    Msg::Done(res) => {
                        let _ = this.update(cx, |ws, cx| {
                            ws.updater.downloading = false;
                            match res {
                                Ok(outcome) => {
                                    ws.updater.status = match &outcome {
                                        ApplyOutcome::RestartDirect { new_version, .. }
                                        | ApplyOutcome::RestartViaHelper { new_version, .. } => {
                                            if ws.ui.chinese {
                                                format!("v{new_version} 已就绪，点击「立即重启完成更新」")
                                            } else {
                                                format!("v{new_version} is ready. Click Restart to finish.")
                                            }
                                        }
                                        ApplyOutcome::SystemPackageReady {
                                            new_version, ..
                                        } => {
                                            if ws.ui.chinese {
                                                format!("v{new_version} 系统安装包已校验完成，可直接原地升级")
                                            } else {
                                                format!("v{new_version} package verified and ready to install")
                                            }
                                        }
                                        ApplyOutcome::ManualOnly { reason, .. } => reason.clone(),
                                    };
                                    ws.updater.ready = Some(outcome);
                                }
                                Err(e) => {
                                    ws.updater.error = Some(e);
                                    ws.updater.status.clear();
                                }
                            }
                            cx.notify();
                        });
                        break;
                    }
                }
            }
        });
        self.updater._task = Some(task);
    }

    pub(super) fn finish_and_relaunch_update(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(outcome) = self.updater.ready.clone() else {
            return;
        };
        if let ApplyOutcome::SystemPackageReady { .. } = &outcome {
            if let Err(e) = sanxiu_updater::spawn_relaunch(&outcome) {
                self.updater.error = Some(e);
                cx.notify();
            } else {
                self.status_banner = self
                    .ui
                    .text(
                        "System installer launched. Restart Sanxiu once finished.",
                        "已拉起系统安装器，安装完成后重启散修即可生效。",
                    )
                    .into();
                cx.notify();
            }
            return;
        }
        // Flush all unsaved notes and release locks before spawning new process & quitting.
        self.after_save(window, cx, move |ws, _w, cx| {
            if let Err(e) = sanxiu_updater::spawn_relaunch(&outcome) {
                ws.updater.error = Some(e);
                cx.notify();
            } else {
                cx.quit();
            }
        });
    }

    pub(super) fn toggle_auto_update_check(&mut self, cx: &mut Context<Self>) {
        self.updater.config.auto_check = !self.updater.config.auto_check;
        let _ = self.updater.config.save();
        cx.notify();
    }

    pub(super) fn skip_available_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(info) = &mut self.updater.available {
            info.is_skipped = true;
            self.updater.config.skipped_version = Some(info.manifest.version.clone());
            let _ = self.updater.config.save();
        }
        self.leave_overlay(window, cx);
    }

    pub(super) fn render_update_badge(&self, cx: &mut Context<Self>) -> Option<gpui_kit::AnyElement> {
        let ver = self.updater.badge_version()?;
        let theme = self.theme();
        let label = if self.ui.chinese {
            format!("新版本 v{ver}")
        } else {
            format!("Update v{ver}")
        };
        Some(
            div()
                .id("btn-update-badge")
                .role(gpui_kit::Role::Button)
                .aria_label(label.clone())
                .px(px(8.0))
                .py(px(3.0))
                .rounded(px(999.0))
                .bg(theme.accent)
                .text_color(theme.accent_ink)
                .text_xs()
                .font_weight(gpui_kit::FontWeight::MEDIUM)
                .cursor_pointer()
                .on_click(cx.listener(|this, _, w, cx| {
                    cx.stop_propagation();
                    this.enter_overlay(OverlayMode::UpdateDialog, w, cx);
                }))
                .child(label)
                .into_any_element(),
        )
    }

    pub(super) fn render_update_preferences(&self, cx: &Context<Self>) -> gpui_kit::Div {
        let theme = self.theme();
        let fg = theme.fg_primary;
        let muted = theme.fg_muted;
        let hairline = theme.hairline;
        let active_bg = theme.active_selection_bg;
        let btn_bg = theme.bg_button;
        let auto = self.updater.config.auto_check;
        let checking = self.updater.checking;

        let mut box_div = div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .pt(px(8.0))
            .border_t_1()
            .border_color(hairline)
            .child(
                div()
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .child(self.ui.text("Software Updates", "软件更新")),
            )
            .child(div().text_color(muted).child(format!(
                "{} v{} · {}",
                self.ui.text("Current", "当前版本"),
                sanxiu_updater::current_version(),
                self.updater.install_mode.label(self.ui.chinese)
            )))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap(px(6.0))
                    .child(self.ui.text(
                        "Automatically check for updates",
                        "启动时自动检测更新",
                    ))
                    .child(
                        div()
                            .id("btn-prefs-auto-update")
                            .role(gpui_kit::Role::Button)
                            .px(px(10.0))
                            .py(px(3.0))
                            .rounded(px(4.0))
                            .bg(if auto { active_bg } else { btn_bg })
                            .text_color(if auto {
                                theme.active_selection_fg
                            } else {
                                fg
                            })
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.toggle_auto_update_check(cx);
                            }))
                            .child(if auto {
                                self.ui.text("On", "已开启")
                            } else {
                                self.ui.text("Off", "已关闭")
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .flex_wrap()
                    .child(
                        div()
                            .id("btn-prefs-check-updates")
                            .role(gpui_kit::Role::Button)
                            .px(px(10.0))
                            .py(px(4.0))
                            .rounded(px(5.0))
                            .bg(btn_bg)
                            .text_color(fg)
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.check_for_updates_now(true, cx);
                            }))
                            .child(if checking {
                                self.ui.text("Checking...", "检查中…")
                            } else {
                                self.ui.text("Check for Updates", "立即检查更新")
                            }),
                    )
                    .when(self.updater.available.is_some(), |el| {
                        el.child(
                            div()
                                .id("btn-prefs-open-update-dialog")
                                .role(gpui_kit::Role::Button)
                                .px(px(10.0))
                                .py(px(4.0))
                                .rounded(px(5.0))
                                .bg(theme.accent)
                                .text_color(theme.accent_ink)
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, w, cx| {
                                    cx.stop_propagation();
                                    this.enter_overlay(OverlayMode::UpdateDialog, w, cx);
                                }))
                                .child(self.ui.text("View Update", "查看更新")),
                        )
                    }),
            );

        if !self.updater.status.is_empty() {
            box_div = box_div.child(div().text_xs().text_color(muted).child(self.updater.status.clone()));
        }
        if let Some(err) = &self.updater.error {
            box_div = box_div.child(
                div()
                    .text_xs()
                    .text_color(theme.accent)
                    .child(format!(
                        "{}: {err}",
                        self.ui.text("Update error", "更新检查失败")
                    )),
            );
        }
        box_div
    }

    pub(super) fn render_update_dialog(
        &self,
        window: &mut Window,
        cx: &Context<Self>,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        let theme = self.theme();
        let bg = theme.bg_toolbar;
        let fg = theme.fg_primary;
        let muted = theme.fg_muted;
        let hairline = theme.hairline;
        let btn_bg = theme.bg_button;
        let vw = f32::from(window.viewport_size().width);
        let modal_w = (vw - 32.).clamp(300., 520.);

        let mut card = div()
            .id("update-dialog-card")
            .w(px(modal_w))
            .p(px(18.0))
            .rounded(px(10.0))
            .bg(bg)
            .border_1()
            .border_color(hairline)
            .text_color(fg)
            .flex()
            .flex_col()
            .gap(px(10.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

        card = card.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_base()
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .child(self.ui.text("Software Update", "软件更新")),
                )
                .child(
                    div()
                        .id("btn-update-close")
                        .px(px(8.0))
                        .py(px(2.0))
                        .rounded(px(4.0))
                        .bg(btn_bg)
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, w, cx| {
                            cx.stop_propagation();
                            this.leave_overlay(w, cx);
                        }))
                        .child("×"),
                ),
        );

        if let Some(info) = &self.updater.available {
            card = card.child(div().text_sm().child(format!(
                "v{}  →  v{}",
                info.current_version, info.manifest.version
            )));
            card = card.child(div().text_xs().text_color(muted).child(format!(
                "{} · {}",
                self.updater.install_mode.label(self.ui.chinese),
                if info.signature_verified {
                    self.ui.text("Ed25519 signature verified", "已通过 Ed25519 签名验证")
                } else {
                    self.ui.text("Signature not verified", "未通过签名验证")
                }
            )));

            if !info.formats_compatible {
                card = card.child(
                    div()
                        .p(px(8.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(theme.accent)
                        .text_xs()
                        .child(self.ui.text(
                            "This release changes vault or repository format. Back up your vault before upgrading manually.",
                            "此版本包含文库或同步仓库格式变更，请先备份文库后再手动升级。",
                        )),
                );
            }

            if !info.manifest.notes.trim().is_empty() {
                card = card.child(
                    div()
                        .p(px(10.0))
                        .rounded(px(6.0))
                        .bg(btn_bg)
                        .text_xs()
                        .child(info.manifest.notes.trim().to_owned()),
                );
            }

            if self.updater.downloading {
                let pct = match self.updater.total_bytes {
                    Some(total) if total > 0 => {
                        ((self.updater.downloaded_bytes as f64 / total as f64) * 100.0).min(100.0)
                    }
                    _ => 0.0,
                };
                let mb_done = self.updater.downloaded_bytes as f64 / (1024.0 * 1024.0);
                let mb_total = self.updater.total_bytes.unwrap_or(0) as f64 / (1024.0 * 1024.0);
                card = card.child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(format!("{mb_done:.1} MB / {mb_total:.1} MB ({pct:.0}%)")),
                );
            }

            if !self.updater.status.is_empty() {
                card = card.child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(self.updater.status.clone()),
                );
            }

            if let Some(err) = &self.updater.error {
                card = card.child(div().text_xs().text_color(theme.accent).child(err.clone()));
            }

            if let Some(ApplyOutcome::SystemPackageReady { manual_command, .. }) =
                &self.updater.ready
            {
                let cmd_copy = manual_command.clone();
                card = card.child(
                    div()
                        .p(px(8.0))
                        .rounded(px(6.0))
                        .bg(btn_bg)
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(div().text_xs().child(manual_command.clone()))
                        .child(
                            div()
                                .id("btn-copy-upgrade-cmd")
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded(px(4.0))
                                .bg(theme.accent)
                                .text_color(theme.accent_ink)
                                .text_xs()
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        cmd_copy.clone(),
                                    ));
                                    this.status_banner = this
                                        .ui
                                        .text("Upgrade command copied", "升级命令已复制")
                                        .into();
                                    cx.notify();
                                }))
                                .child(self.ui.text("Copy", "复制")),
                        ),
                );
            }

            let release_url = info.manifest.release_url.clone();
            let mut footer = div().flex().items_center().justify_end().flex_wrap().gap(px(8.0)).pt(px(6.0));

            footer = footer.child(
                div()
                    .id("btn-update-skip")
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(5.0))
                    .bg(btn_bg)
                    .text_xs()
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, w, cx| {
                        cx.stop_propagation();
                        this.skip_available_update(w, cx);
                    }))
                    .child(self.ui.text("Skip Version", "跳过此版本")),
            );

            footer = footer.child(
                div()
                    .id("btn-update-release-page")
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(5.0))
                    .bg(btn_bg)
                    .text_xs()
                    .cursor_pointer()
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.stop_propagation();
                        open_external_url(&release_url);
                    }))
                    .child(self.ui.text("Release Page", "打开发布页")),
            );

            match &self.updater.ready {
                Some(ApplyOutcome::RestartDirect { .. } | ApplyOutcome::RestartViaHelper { .. }) => {
                    footer = footer.child(
                        div()
                            .id("btn-update-restart")
                            .px(px(12.0))
                            .py(px(5.0))
                            .rounded(px(5.0))
                            .bg(theme.accent)
                            .text_color(theme.accent_ink)
                            .text_xs()
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, w, cx| {
                                cx.stop_propagation();
                                this.finish_and_relaunch_update(w, cx);
                            }))
                            .child(self.ui.text("Restart to Update", "立即重启完成更新")),
                    );
                }
                Some(ApplyOutcome::SystemPackageReady { .. }) => {
                    footer = footer.child(
                        div()
                            .id("btn-update-install-syspkg")
                            .px(px(12.0))
                            .py(px(5.0))
                            .rounded(px(5.0))
                            .bg(theme.accent)
                            .text_color(theme.accent_ink)
                            .text_xs()
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, w, cx| {
                                cx.stop_propagation();
                                this.finish_and_relaunch_update(w, cx);
                            }))
                            .child(self.ui.text("Install Package", "立即安装系统包")),
                    );
                }
                Some(ApplyOutcome::ManualOnly { .. }) => {}
                None if info.formats_compatible
                    && info.signature_verified
                    && !self.updater.downloading =>
                {
                    let can_download = !matches!(info.install_mode, InstallMode::Unmanaged);
                    if can_download {
                        footer = footer.child(
                            div()
                                .id("btn-update-download")
                                .px(px(12.0))
                                .py(px(5.0))
                                .rounded(px(5.0))
                                .bg(theme.accent)
                                .text_color(theme.accent_ink)
                                .text_xs()
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.start_apply_update(cx);
                                }))
                                .child(self.ui.text("Download & Prepare", "下载并准备更新")),
                        );
                    }
                }
                None => {}
            }

            card = card.child(footer);
        } else {
            card = card.child(
                div()
                    .text_sm()
                    .text_color(muted)
                    .child(self.ui.text("No update available.", "当前没有可用更新。")),
            );
        }

        card
    }
}
