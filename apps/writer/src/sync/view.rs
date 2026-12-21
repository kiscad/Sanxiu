use super::*;
use gpui_kit::{Div, Role};

impl WriterWorkspace {
    pub(super) fn sync_button(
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
            tr("Join · download only", "加入已有仓库 · 只接收，不上传")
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
                Choice::ByNote(choices) => {
                    if let Some(report) = review.merge.as_ref() {
                        content = content.child(self.resolution_summary(report, choices));
                    }
                    tr(
                        "Apply these choices and merge independent edits? Cancel to return to the preview.",
                        "按以上选择处理冲突并合并独立修改？取消可返回逐篇预览。",
                    )
                }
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
                        if review.first && review.heads.is_empty() {
                            tr("Confirm creation", "确认创建仓库")
                        } else if review.first {
                            tr("Back up and join", "备份并加入")
                        } else if by_note {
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
                content = self.note_review(content, m, review.other.unwrap_or(0), cx);
                if review.heads.len() > 1 {
                    for i in 0..review.heads.len() {
                        content = content.child(self.branch_row(review, i, false, cx));
                    }
                }
                return content;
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
                .when(review.first && !review.heads.is_empty(), |d| {
                    d.child(
                        div()
                            .py(px(6.))
                            .child(tr("Back up before joining", "加入前备份本机文库")),
                    )
                })
                .when(!review.first || review.heads.is_empty(), |d| {
                    d.child(self.sync_button(
                        "sync-local",
                        if review.first {
                            tr("Create from local", "用本机文库创建")
                        } else {
                            tr("Use local", "使用本机版本")
                        },
                        Action::Local,
                        review.heads.is_empty(),
                        cx,
                    ))
                }),
        );
        if review.heads.len() > 1 {
            content = content.child(tr(
                "Export any branch before choosing. Times are for reference only.",
                "可先导出任一分支。时间仅供参考，请核对标题和摘要再选择。",
            ));
        }
        for (i, tip) in review.heads.iter().enumerate() {
            if review.heads.len() > 1 {
                content = content.child(self.branch_row(review, i, true, cx));
                continue;
            }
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
                        if review.first {
                            tr("Join this version", "加入此版本")
                        } else {
                            tr("Use remote", "使用远端版本")
                        },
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

    pub(crate) fn sync_panel(&self, narrow: bool, cx: &Context<Self>) -> Div {
        let t = self.theme();
        let tr = |en, zh| self.ui.text(en, zh);
        let row = || div().flex().items_center().gap(px(8.));
        let muted = || div().text_color(t.fg_muted);
        let s = &self.sync;
        let frozen = s.review.is_some() || s.busy();
        let mut body = div().flex().flex_col().gap(px(11.)).flex_shrink_0();
        let mut buttons = row().flex_wrap();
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
                .flex_wrap()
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
            let hint = if s.endpoint.read(cx).value().trim().starts_with("age+") {
                tr(
                    "Encrypted SSH · Import the matching recovery key on every computer.",
                    "加密 SSH 仓库 · 每台电脑都需要单独导入匹配的恢复密钥。",
                )
            } else {
                tr(
                    "Plain SSH repository · Verify HOST:/DIR first. For encryption, use the full age+ address from init-encrypted-ssh.",
                    "普通 SSH 仓库 · 先确认主机密钥，填写 别名:/绝对目录。加密仓库请粘贴 init-encrypted-ssh 返回的完整 age+ 地址。",
                )
            };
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
                            .flex_wrap()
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
                    .when(!narrow, |el| {
                        el.child(muted().child(tr(
                            "Use the same name on both devices",
                            "两台机器填写相同名称",
                        )))
                    }),
            );
            if narrow {
                body = body.child(muted().child(tr(
                    "Use the same name on both devices",
                    "两台机器填写相同名称",
                )));
            }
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
            if let Some(details) = &s.details {
                let target = s.inputs(cx);
                let folder = if target.ssh {
                    target.endpoint.as_str()
                } else {
                    "Google Drive / Sanxiu"
                };
                body = body.child(muted().child(format!("{folder}  ·  {}", target.channel)));
                let line = |label, sample: &protocol::branches::Sample| {
                    let titles = sample
                        .titles
                        .iter()
                        .map(|title| title.split_whitespace().collect::<Vec<_>>().join(" "))
                        .collect::<Vec<_>>()
                        .join(" · ");
                    muted().child(format!(
                        "{label}  ·  {} {}  ·  {}",
                        sample.assets,
                        tr("attachments", "个附件"),
                        if titles.is_empty() {
                            tr("No visible titles", "无可见标题")
                        } else {
                            &titles
                        }
                    ))
                };
                body = body.child(line(tr("Local", "本机"), &details.local));
                if let Some(remote) = &details.remote {
                    body = body.child(line(tr("Remote", "远端"), remote));
                }
            }
        } else {
            if ready {
                let unbound = s.inputs(cx).base().is_none();
                let mut actions = row().flex_wrap().child(self.sync_button(
                    "sync-check",
                    if unbound {
                        tr("Join repository", "加入已有仓库")
                    } else if s.observation.problem.is_some() || s.paused {
                        tr("Retry sync", "重试同步")
                    } else {
                        tr("Sync now", "立即同步")
                    },
                    Action::Check,
                    true,
                    cx,
                ));
                if unbound {
                    actions = actions.child(self.sync_button(
                        "sync-create",
                        tr("Create repository", "创建仓库"),
                        Action::Create,
                        false,
                        cx,
                    ));
                }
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
                    && !unbound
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
                                    tr("Enable auto sync", "开启自动同步")
                                } else {
                                    tr("Disable auto sync", "关闭自动同步")
                                },
                                Action::OnReturn,
                                false,
                                cx,
                            ))
                            .child(muted().child(if s.settings.disable_on_return {
                                tr("Automatic handoff is off", "自动交接已关闭")
                            } else {
                                tr(
                                    "On launch, 5 s after saving, and after 5 min away",
                                    "启动、保存后空闲 5 秒及闲置 5 分钟后返回时同步",
                                )
                            })),
                    );
                }
                if s.inputs(cx) == s.settings
                    && let Some(base) = s.settings.base()
                {
                    let source = match &base.source {
                        Some(id) if Some(id) == s.device.as_ref() => {
                            format!("{} {id}", tr("Local label", "本机标识"))
                        }
                        Some(id) => format!("{} {id}", tr("Device label", "设备标识")),
                        None => tr("Device unknown", "来源设备未知").to_owned(),
                    };
                    body = body.child(muted().child(format!(
                        "{}  {}   ·   {}   ·   {source}",
                        tr("Last confirmed", "上次远端确认"),
                        &base.digest[..8],
                        history::timestamp(base.when)
                    )));
                    body = body.child(self.preference_handoff(cx));
                }
                if !s.ssh && s.inputs(cx).base().is_none() && !s.settings.disable_on_return {
                    body = body.child(muted().child(tr(
                        "Automatic handoff starts after setup.",
                        "首次绑定后默认自动交接。",
                    )));
                }
                if s.ssh
                    && !s.settings.automatic
                    && s.settings.base().is_none()
                    && !s.settings.disable_on_return
                {
                    body = body.child(muted().child(tr(
                        "Automatic handoff starts after setup. Periodic SSH checks are optional.",
                        "首次绑定后默认自动交接。可另外开启 SSH 定时检查。",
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
                    "Automatic sync keeps using the previous destination until setup succeeds.",
                    "确认并成功绑定新仓库前，后台同步仍使用原目标。",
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
        let privacy = if s.ssh && s.endpoint.read(cx).value().trim().starts_with("age+") {
            tr(
                "Encrypted SSH requires a verified marker and recovery key. Local notes and backups remain readable. Keep the key separately.",
                "加密 SSH 须校验仓库标记和恢复密钥。本机文库与备份仍为明文，请将密钥单独保管。",
            )
        } else {
            tr(
                "Use private storage. Notes, attachments, history, Trash and any preferences you explicitly send are not end-to-end encrypted.",
                "仓库包含笔记、附件、历史、废纸篓和你手动发送的偏好。未做端到端加密，请使用私人目录。",
            )
        };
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
