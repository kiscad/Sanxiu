//! Close and switch use the same local save barrier and final exchange.
//! A pending decision belongs to the old workspace and never crosses a switch.
use super::*;
use gpui_kit::Role;

pub(super) enum Destination {
    Close(saving::CloseAction),
    Switch(PathBuf),
}

#[derive(Clone, Copy)]
enum Decision {
    Retry,
    Local,
    Cancel,
}

impl Panel {
    #[cfg(test)]
    pub(crate) fn pause_bound_test_vault(&mut self) {
        self.settings.bases.insert(
            self.settings.key(),
            protocol::Base {
                revision: "a".repeat(32),
                source: None,
                digest: "b".repeat(64),
                when: 1,
            },
        );
        self.connected = true;
        self.paused = true;
    }

    pub(crate) fn waiting_to_leave(&self) -> bool {
        self.leave.is_some() || self.close_after_job.is_some()
    }

    pub(crate) fn queue_background_close(
        &mut self,
        action: saving::CloseAction,
        focus: Option<FocusHandle>,
    ) -> bool {
        if self
            .task
            .as_ref()
            .is_some_and(|task| task.auto && !task.closing)
        {
            self.close_after_job = Some(action);
            self.leave_focus = focus;
            true
        } else {
            false
        }
    }

    fn prompt(&self) -> bool {
        self.leave.is_some() && !self.busy()
    }
}

impl WriterWorkspace {
    pub(super) fn restore_leave_focus(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(focus) = self.sync.leave_focus.take() {
            w.focus(&focus, cx);
        } else if self.overlay == OverlayMode::None {
            self.focus_editor(w, cx);
        }
    }

    pub(crate) fn finish_close(
        &mut self,
        action: saving::CloseAction,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prepare_leave(Destination::Close(action), w, cx);
    }

    pub(crate) fn finish_switch(&mut self, path: PathBuf, w: &mut Window, cx: &mut Context<Self>) {
        self.prepare_leave(Destination::Switch(path), w, cx);
    }

    fn prepare_leave(&mut self, destination: Destination, w: &mut Window, cx: &mut Context<Self>) {
        if self.sync.busy()
            || self.sync.waiting_to_leave()
            || self.has_child(cx)
            || self.dashboard.editing_keyword()
            || self.renaming_group.is_some()
            || self.backup_busy
            || !self.saved(cx)
        {
            self.status_banner = self
                .ui
                .text("Finish editing before leaving", "请先完成当前编辑")
                .into();
            cx.notify();
            return;
        }
        self.sync.leave = Some(destination);
        self.sync.leave_focus = w.focused(cx);
        if self.store.is_read_only() || !self.sync.settings.background_allowed(self.sync.connected)
        {
            self.continue_leave(w, cx);
        } else {
            w.focus(&self.shell_focus, cx);
            if self.sync.paused {
                self.sync.message = self
                    .ui
                    .text(
                        "Sync is paused. You can keep this copy locally.",
                        "同步已暂停，可以保留本机副本离开。",
                    )
                    .into();
                cx.notify();
            } else {
                self.start_job(Job::BeforeClose, true, w, cx);
            }
        }
    }

    pub(super) fn continue_leave(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(destination) = self.sync.leave.take() else {
            return;
        };
        if self.has_child(cx) || self.backup_busy || self.sync.busy() || !self.saved(cx) {
            self.status_banner = self
                .ui
                .text("Finish edits before leaving", "请先完成当前编辑")
                .into();
            cx.notify();
            return;
        }
        self.sync.leave_focus = None;
        match destination {
            Destination::Close(action) => {
                w.remove_window();
                if action == saving::CloseAction::Quit {
                    cx.quit();
                }
            }
            Destination::Switch(path) => self.open_destination(path, w, cx),
        }
    }

    fn decide_leave(&mut self, answer: Decision, w: &mut Window, cx: &mut Context<Self>) {
        if !self.sync.prompt() {
            return;
        }
        match answer {
            Decision::Retry => {
                w.focus(&self.shell_focus, cx);
                self.start_job(Job::BeforeClose, true, w, cx);
            }
            Decision::Local => self.continue_leave(w, cx),
            Decision::Cancel => {
                self.sync.leave = None;
                self.restore_leave_focus(w, cx);
                self.status_banner = self
                    .ui
                    .text("Saved locally · handoff pending", "已存本机 · 仍待交接")
                    .into();
                cx.notify();
            }
        }
    }

    pub(crate) fn leave_key(&mut self, key: &str, w: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.sync.prompt() {
            match key {
                "escape" => self.decide_leave(Decision::Cancel, w, cx),
                "r" => self.decide_leave(Decision::Retry, w, cx),
                "l" => self.decide_leave(Decision::Local, w, cx),
                _ => {}
            }
            true
        } else if self.sync.close_after_job.is_some() {
            if key == "escape" {
                self.sync.close_after_job = None;
                self.restore_leave_focus(w, cx);
                cx.notify();
            }
            true
        } else {
            false
        }
    }

    pub(crate) fn sync_shield(&self, root: Shell, cx: &Context<Self>) -> Shell {
        if !self.sync.blocking() {
            return root;
        }
        let theme = self.theme();
        let tr = |en, zh| self.ui.text(en, zh);
        let mut card = div()
            .bg(theme.bg_popover)
            .text_color(theme.fg_primary)
            .text_sm()
            .p(px(14.))
            .rounded(px(9.))
            .max_w(px(440.))
            .m(px(14.))
            .flex()
            .flex_col()
            .gap(px(10.));
        if self.sync.prompt() {
            let local = match self.sync.leave {
                Some(Destination::Switch(_)) => tr("Switch locally (L)", "仅存本机并切库 (L)"),
                _ => tr("Close locally (L)", "仅存本机并退出 (L)"),
            };
            let button = |id: &'static str, text: &'static str, answer: Decision| {
                div()
                    .id(id)
                    .role(Role::Button)
                    .aria_label(text)
                    .tab_index(0)
                    .rounded(px(6.))
                    .cursor_pointer()
                    .px(px(10.))
                    .py(px(6.))
                    .bg(theme.bg_button)
                    .hover(move |s| s.bg(theme.bg_button_hover))
                    .on_click(cx.listener(move |s, _, w, cx| {
                        cx.stop_propagation();
                        s.decide_leave(answer, w, cx);
                    }))
                    .child(text)
            };
            card = card
                .child(tr(
                    "Saved here · remote update unconfirmed",
                    "已存本机，远端尚未确认",
                ))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.fg_muted)
                        .child(self.sync.message.clone()),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(8.))
                        .child(button(
                            "handoff-retry",
                            tr("Retry (R)", "重试 (R)"),
                            Decision::Retry,
                        ))
                        .child(button("handoff-local", local, Decision::Local))
                        .child(button(
                            "handoff-cancel",
                            tr("Cancel (Esc)", "取消 (Esc)"),
                            Decision::Cancel,
                        )),
                );
        } else if self.sync.close_after_job.is_some() {
            card = card.child(tr(
                "Waiting for sync · Esc to stay",
                "正在等待同步完成 · Esc 取消关闭",
            ));
        } else {
            card = card.child(self.sync.message.clone());
        }
        root.child(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .bg(gpui_kit::rgba(0x11111155))
                .child(card),
        )
    }
}
