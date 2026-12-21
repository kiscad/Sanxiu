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
        } else if self.sync.settings.background_allowed(self.sync.connected) {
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
        let by_note = review
            .merge
            .as_ref()
            .is_some_and(|m| !m.structural_conflict);
        if let Some(choice) = &self.sync.pending {
            let msg = match choice {
                Choice::KeepBoth => tr(
                    "Keep both versions of each conflicting note and merge the other edits? A backup will be saved.",
                    "为每篇冲突笔记保留两份，合并其余修改？应用前将备份本机文库。",
                ),
                Choice::Local if by_note => tr(
                    "Keep local edits for conflicting notes and merge all independent edits? Older remote versions remain available.",
                    "冲突笔记以本机为准，合并其余修改？远端旧版本仍可恢复。",
                ),
                Choice::Cloud(_) if by_note => tr(
                    "Keep remote edits for conflicting notes and merge all independent edits? Your original vault will be backed up.",
                    "冲突笔记以远端为准，合并其余修改？应用前将备份本机文库。",
                ),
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
                        if by_note {
                            tr("Confirm merge", "确认合并")
                        } else if matches!(choice, Choice::Local) {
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
        if let Some(m) = &review.merge {
            content = content.child(format!(
                "{} {}  ·  {} {}  ·  {} {}",
                tr("Changed locally", "本机改动"),
                m.local_changes,
                tr("Changed remotely", "远端改动"),
                m.remote_changes,
                tr("Conflicts", "冲突笔记"),
                m.conflicts.len()
            ));
            if m.structural_conflict {
                content = content.child(div().text_color(t.danger).child(tr(
                    "Linked changes require a whole-vault choice. Review both copies before proceeding.",
                    "分组、排序或关联内容无法独立合并。请先检查双方副本，再选择整库版本。",
                )));
            } else {
                let title = |name: &Option<String>| {
                    name.as_deref()
                        .unwrap_or(tr("Deleted", "已删除"))
                        .chars()
                        .take(26)
                        .collect::<String>()
                };
                let mut details = div().flex().flex_col().gap(px(6.)).flex_shrink_0();
                for (i, c) in m.conflicts.iter().enumerate() {
                    let heading = div().text_color(t.fg_muted).child(format!(
                        "{}  ↔  {}",
                        title(&c.local_title),
                        title(&c.remote_title)
                    ));
                    if i == 0 {
                        content = content.child(heading);
                    } else {
                        details = details.child(heading);
                    }
                    if c.local_preview.is_none() && c.remote_preview.is_none() {
                        details = details.child(tr(
                            "The text matches. Check attachments, properties or history.",
                            "正文相同，请核对附件、属性或历史。",
                        ));
                    } else {
                        for (label, preview) in [
                            (tr("Local", "本机"), &c.local_preview),
                            (tr("Remote", "远端"), &c.remote_preview),
                        ] {
                            let text = match preview.as_deref() {
                                None => tr("Deleted", "已删除"),
                                Some("") => tr("Empty note", "空白笔记"),
                                Some(text) => text,
                            };
                            details = details.child(format!("{label}   ·   {text}"));
                        }
                    }
                }
                return content
                    .child(tr(
                        "Independent edits will be merged. One choice applies to all conflicts.",
                        "独立修改将自动合并。以下选择适用于全部冲突笔记。",
                    ))
                    .child(
                        row()
                            .child(self.sync_button(
                                "sync-both",
                                tr("Keep both", "两份都保留"),
                                Action::KeepBoth,
                                true,
                                cx,
                            ))
                            .child(self.sync_button(
                                "sync-local",
                                tr("Prefer local", "以本机为准"),
                                Action::Local,
                                false,
                                cx,
                            ))
                            .child(self.sync_button(
                                "sync-remote-0",
                                tr("Prefer remote", "以远端为准"),
                                Action::Remote(review.other.unwrap_or(0)),
                                false,
                                cx,
                            ))
                            .child(self.sync_button(
                                "sync-back",
                                tr("Later", "稍后处理"),
                                Action::Back,
                                false,
                                cx,
                            )),
                    )
                    .child(details);
            }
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
                    "This choice applies to the entire vault.",
                    "本次选择会应用于整个文库。",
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
            ("sync-vps", tr("SSH repository", "SSH 文件仓库"), true),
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
                            tr("Turn off periodic SSH sync", "关闭 SSH 定时同步")
                        } else {
                            tr("Enable SSH polling · 10s", "启用 SSH 定时同步 · 10 秒")
                        },
                        Action::Auto,
                        false,
                        cx,
                    ));
                }
                if s.inputs(cx) == s.settings && s.settings.base().is_some() {
                    actions = actions.child(self.sync_button(
                        "sync-verify",
                        tr("Verify integrity", "完整性校验"),
                        Action::Verify,
                        false,
                        cx,
                    ));
                }
                body = body.child(actions);
                if s.inputs(cx) == s.settings && s.settings.base().is_some() {
                    body = body.child(
                        row()
                            .flex_wrap()
                            .child(self.sync_button(
                                "sync-on-return",
                                if s.settings.disable_on_return {
                                    tr("Enable on return", "开启启动与返回同步")
                                } else {
                                    tr("Disable on return", "关闭启动与返回同步")
                                },
                                Action::OnReturn,
                                false,
                                cx,
                            ))
                            .child(muted().child(if s.settings.disable_on_return {
                                tr("Startup and return sync is off", "启动与返回同步已关闭")
                            } else {
                                tr(
                                    "Sync on launch and after 5 min away",
                                    "启动时及闲置 5 分钟后返回时同步",
                                )
                            })),
                    );
                }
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
                if !s.ssh && s.inputs(cx).base().is_none() && !s.settings.disable_on_return {
                    body = body.child(muted().child(tr(
                        "Sync on launch and return starts after the first sync.",
                        "首次同步后默认在启动及久置返回时同步。",
                    )));
                }
                if s.ssh
                    && !s.settings.automatic
                    && s.settings.base().is_none()
                    && !s.settings.disable_on_return
                {
                    body = body.child(muted().child(tr(
                        "After setup, sync runs on launch and return. Periodic SSH checks are optional.",
                        "首次同步后默认在启动及久置返回时同步。可另外开启 SSH 定时检查。",
                    )));
                }
            }
            if s.paused() {
                body = body.child(div().text_color(t.danger).child(tr(
                    "Sync paused · sync manually to resume",
                    "自动同步已暂停，手动同步成功后恢复。",
                )));
            } else if s.auto_enabled() && s.inputs(cx) != s.settings {
                body = body.child(muted().child(tr(
                    "Sync still uses the saved destination. Choose Sync now to change it.",
                    "后台同步仍使用原目标，点击「立即同步」切换目标。",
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
            "The repository includes attachments, history and Trash. Settings and credentials stay here. Use private storage. No end-to-end encryption.",
            "仓库包含附件、历史和废纸篓。偏好设置和凭据保留在本机。仓库未做端到端加密，请使用私人目录。",
        );
        if ready && s.review.is_none() && !s.busy() {
            let retention = tr(
                "New versions reuse unchanged blocks. Keep all repository files together. Check local backup space regularly.",
                "新版会复用未变的数据块，请完整保留仓库文件并定期检查本机备份空间。",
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
