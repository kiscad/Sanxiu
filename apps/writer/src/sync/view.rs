use super::*;
use gpui_kit::{Div, Role};

impl WriterWorkspace {
    fn sync_button(
        &self,
        id: impl Into<String>,
        label: &'static str,
        action: Action,
        accent: bool,
        cx: &Context<Self>,
    ) -> Shell {
        let t = self.theme();
        let id = id.into();
        div()
            .id(gpui_kit::ElementId::Name(id.clone().into()))
            .debug_selector(move || id.clone())
            .role(Role::Button)
            .aria_label(label)
            .flex_shrink_0()
            .tab_index(0)
            .cursor_pointer()
            .rounded(px(6.))
            .px(px(11.))
            .py(px(6.))
            .bg(if accent { t.accent } else { t.bg_button })
            .text_color(if accent { t.accent_ink } else { t.fg_primary })
            .hover(move |s| {
                s.bg(if accent {
                    t.active_selection_bg
                } else {
                    t.bg_button_hover
                })
                .text_color(if accent {
                    t.active_selection_fg
                } else {
                    t.fg_primary
                })
            })
            .focus(move |s| {
                s.bg(t.active_selection_bg)
                    .text_color(t.active_selection_fg)
            })
            .on_click(cx.listener(move |s, _, w, cx| {
                cx.stop_propagation();
                s.sync_action(action, w, cx)
            }))
            .child(label)
    }
    fn sync_review(&self, review: &Review, cx: &Context<Self>) -> Div {
        let tr = |en, zh| self.ui.text(en, zh);
        let t = self.theme();
        let row = || div().flex().flex_wrap().items_center().gap(px(8.));
        let mut content = div()
            .flex()
            .flex_col()
            .gap(px(9.))
            .rounded(px(8.))
            .p(px(12.))
            .bg(t.inactive_sheet_bg);
        let title = if review.heads.is_empty() {
            tr("New remote vault", "创建远端文库")
        } else if review.first && review.heads.len() == 1 {
            tr(
                "First sync · choose a starting version",
                "首次同步 · 选择起始版本",
            )
        } else if self.sync.settings.automatic {
            tr(
                "Conflicting edits · automatic sync paused",
                "两端内容有分歧 · 已暂停自动同步",
            )
        } else {
            tr(
                "Conflicting edits · choose a version",
                "两端内容有分歧 · 请选择要保留的版本",
            )
        };
        content = content.child(
            div()
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_sm()
                .child(title),
        );
        if let Some(choice) = &self.sync.pending {
            let msg = match choice {
                Choice::Local if review.heads.is_empty() => tr(
                    "Upload the vault including attachments, history and Trash?",
                    "将当前文库连同附件、历史和废纸篓上传到远端？",
                ),
                Choice::Local => tr(
                    "Publish this computer’s vault as the new version? Older snapshots remain available on the server.",
                    "将本机文库发布为新的同步版本？远端旧快照会保留。",
                ),
                Choice::Cloud(_) => tr(
                    "Replace this entire vault with the selected version? A local backup will be saved first.",
                    "用所选版本替换整个本机文库？应用前会先在本地保存备份。",
                ),
            };
            if let Choice::Cloud(i) = choice
                && let Some(tip) = review.heads.get(*i)
            {
                content =
                    content.child(history::timestamp(tip.when) + "   ·   " + &tip.digest[..8]);
            }
            return content.child(msg).child(
                row()
                    .child(self.sync_button(
                        "sync-confirm",
                        if matches!(choice, Choice::Local) {
                            tr("Confirm upload", "确认上传")
                        } else {
                            tr("Back up and replace", "备份并替换")
                        },
                        Action::Confirm,
                        true,
                        cx,
                    ))
                    .child(self.sync_button(
                        "sync-back",
                        tr("Cancel", "取消"),
                        Action::Back,
                        false,
                        cx,
                    )),
            );
        }
        let notes = |n| tr(if n == 1 { "note" } else { "notes" }, "篇笔记");
        let count = review.sheets;
        content = content.child(
            row()
                .justify_between()
                .child(format!(
                    "{}  ·  {count} {}  ·  {}",
                    tr("Local", "本机"),
                    notes(count),
                    &review.local[..8]
                ))
                .child(self.sync_button(
                    "sync-local",
                    tr("Use local", "使用本机版本"),
                    Action::Local,
                    review.heads.is_empty(),
                    cx,
                )),
        );
        for (i, tip) in review.heads.iter().enumerate() {
            content = content.child(
                row()
                    .justify_between()
                    .child(format!(
                        "{}  ·  {} {}  ·  {}  ·  {}",
                        tr("Remote", "远端"),
                        tip.sheets,
                        notes(tip.sheets),
                        &tip.digest[..8],
                        history::timestamp(tip.when)
                    ))
                    .child(self.sync_button(
                        format!("sync-remote-{i}"),
                        tr("Use remote", "使用远端版本"),
                        Action::Remote(i),
                        true,
                        cx,
                    )),
            );
        }
        content.child(
            row()
                .child(self.sync_button("sync-back", tr("Cancel", "取消"), Action::Back, false, cx))
                .child(div().text_color(t.fg_muted).child(tr(
                    "One whole version will be used. No automatic merge.",
                    "将使用一份完整文库，不会自动合并两边的笔记。",
                ))),
        )
    }

    pub(crate) fn sync_panel(&self, cx: &Context<Self>) -> Div {
        let t = self.theme();
        let tr = |en, zh| self.ui.text(en, zh);
        let row = || div().flex().items_center().gap(px(8.));
        let muted = || div().text_color(t.fg_muted);
        let s = &self.sync;
        let frozen = s.review.is_some() || s.busy();
        let mut body = div().flex().flex_col().gap(px(11.)).flex_shrink_0();
        let mut buttons = row();
        for (id, label, ssh) in [
            ("sync-drive", "Google Drive", false),
            ("sync-vps", "VPS / SSH", true),
        ] {
            if !frozen || s.ssh == ssh {
                buttons = buttons.child(self.sync_button(
                    id,
                    label,
                    Action::Provider(ssh),
                    s.ssh == ssh,
                    cx,
                ));
            }
        }
        body = body.child(
            row()
                .justify_between()
                .child(buttons)
                .child(muted().child(if s.ssh {
                    tr("OpenSSH · key or agent", "OpenSSH · 密钥或 SSH 代理")
                } else if s.connected {
                    tr("Signed in on this computer", "本机已登录")
                } else {
                    tr("Not connected", "尚未连接")
                })),
        );
        if s.ssh {
            let hint = tr(
                "Use a trusted SSH alias or user@host:/absolute/path. Verify the host key in a terminal first.",
                "请填写 别名:/绝对目录 或 user@host:/绝对目录，先在终端确认主机密钥。",
            );
            body = body
                .child(
                    row()
                        .child(div().w(px(86.)).child(tr("SSH folder", "远端目录")))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&s.endpoint).disabled(frozen)),
                        ),
                )
                .child(muted().child(hint));
        } else if !s.connected {
            let hint = tr(
                "Authorize in your browser. Use the same Google account and desktop OAuth client on both computers. Signing in does not upload notes.",
                "在浏览器中授权，两台机器请使用同一 Google 账号和桌面 OAuth 客户端。登录时不会上传笔记。",
            );
            body = body.child(muted().child(hint));
            if !frozen {
                let help = tr(
                    "Install rclone. For reliable access, save your desktop OAuth client as client_secret.json in the configuration folder before connecting.",
                    "需要 rclone。建议在连接前将个人桌面 OAuth 客户端文件命名为 client_secret.json，放入配置目录。",
                );
                body = body
                    .child(
                        row()
                            .child(self.sync_button(
                                "sync-connect",
                                tr("Connect Google Drive", "连接 Google Drive"),
                                Action::Connect,
                                true,
                                cx,
                            ))
                            .child(self.sync_button(
                                "sync-setup",
                                tr("Open configuration folder", "打开配置目录"),
                                Action::Setup,
                                false,
                                cx,
                            )),
                    )
                    .child(muted().child(help));
            }
        }
        let ready = s.ssh || s.connected;
        if ready {
            body = body.child(
                row()
                    .child(div().w(px(86.)).child(tr("Sync name", "同步名称")))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&s.channel).disabled(frozen)),
                    )
                    .child(muted().child(tr(
                        "Use the same name on both devices",
                        "两台机器填写相同名称",
                    ))),
            );
        }
        if s.busy() {
            body = body.child(row().child(div().flex_1().child(s.message.clone())).child(
                self.sync_button(
                    "sync-cancel",
                    tr("Cancel", "取消"),
                    Action::Cancel,
                    false,
                    cx,
                ),
            ));
        } else if let Some(review) = &s.review {
            body = body.child(self.sync_review(review, cx));
        } else {
            if ready {
                let mut actions = row().flex_wrap().child(self.sync_button(
                    "sync-check",
                    tr("Sync now", "立即同步"),
                    Action::Check,
                    true,
                    cx,
                ));
                if !s.ssh {
                    actions = actions.child(self.sync_button(
                        "sync-disconnect",
                        tr("Sign out here", "本机退出登录"),
                        Action::Logout,
                        false,
                        cx,
                    ));
                }
                if s.ssh
                    && (s.settings.automatic || (s.settings.ssh && s.settings.base().is_some()))
                {
                    actions = actions.child(self.sync_button(
                        "sync-auto",
                        if s.settings.automatic {
                            tr("Turn off SSH auto sync", "关闭 SSH 自动同步")
                        } else {
                            tr("Enable SSH auto sync · 10s", "启用 SSH 自动同步 · 10 秒")
                        },
                        Action::Auto,
                        false,
                        cx,
                    ));
                }
                body = body.child(actions);
                if s.inputs(cx) == s.settings
                    && let Some(base) = s.settings.base()
                {
                    body = body.child(muted().child(format!(
                        "{}  {}   ·   {}",
                        tr("Last version", "上次同步版本"),
                        &base.digest[..8],
                        history::timestamp(base.when)
                    )));
                }
                if s.ssh && !s.settings.automatic && s.settings.base().is_none() {
                    body = body.child(muted().child(tr(
                        "Automatic sync is available after the first manual sync.",
                        "首次手动同步成功后可开启自动同步。",
                    )));
                }
            }
            if s.paused() {
                body = body.child(div().text_color(t.danger).child(tr(
                    "SSH auto sync paused · sync manually to resume",
                    "SSH 自动同步已暂停，手动同步成功后恢复。",
                )));
            } else if s.settings.automatic && s.inputs(cx) != s.settings {
                body = body.child(muted().child(tr(
                    "SSH auto sync will keep using the previous destination until you sync here.",
                    "当前仍使用原 SSH 目录自动同步，点击「立即同步」切换目标。",
                )));
            }
            if !s.message.is_empty() {
                body = body.child(
                    div()
                        .text_color(if s.warning { t.danger } else { t.success })
                        .id("sync-status")
                        .role(Role::Status)
                        .child(s.message.clone()),
                );
            }
        }
        let privacy = tr(
            "Full snapshots include attachments, history and Trash. Preferences and credentials stay here. Use a private destination. Snapshots are not end-to-end encrypted.",
            "完整快照包含附件、历史和废纸篓。偏好设置和凭据保留在本机。快照未做端到端加密，请使用私人目录。",
        );
        if s.ssh && s.review.is_none() && !s.busy() {
            let retention = tr(
                "Each change sent keeps a full snapshot. Pulls keep local backups. Check free space and sync before switching computers.",
                "每次上传会保留完整快照，接收时会在本机备份。请留意两端空间，换机前建议先手动同步。",
            );
            body = body.child(muted().child(retention));
        }
        body.child(
            muted()
                .border_t_1()
                .border_color(t.hairline)
                .pt(px(8.))
                .child(privacy),
        )
    }
}
