use super::*;
use gpui_kit::{Div, Stateful};

type Shell = Stateful<Div>;

impl WriterWorkspace {
    pub(crate) fn attachment_modal(&self) -> bool {
        self.attachments.drop_files.is_some()
            || self.attachments.links.is_some()
            || self.attachments.catalog.is_some()
    }

    pub(crate) fn attachment_key(
        &mut self,
        e: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.attachment_modal() {
            return false;
        }
        if self.attachments.catalog.is_some() {
            if e.keystroke.key == "escape" {
                self.close_asset_center(cx);
            }
            return true;
        }
        if self.attachments.links.is_some() {
            if e.keystroke.key == "escape" {
                self.attachments.links = None;
                cx.notify();
            }
            return true;
        }
        match e.keystroke.key.as_str() {
            "escape" => self.cancel_drop(cx),
            "enter"
                if self
                    .attachments
                    .drop_files
                    .as_ref()
                    .is_some_and(|b| b.finished) =>
            {
                self.cancel_drop(cx)
            }
            "enter" => self.start_drop(true, cx),
            "l" => self.start_drop(false, cx),
            _ => {}
        }
        true
    }

    pub(super) fn file_button(&self, label: &'static str, primary: bool) -> Div {
        let theme = self.theme();
        div()
            .text_xs()
            .rounded(px(5.))
            .px(px(10.))
            .py(px(7.))
            .cursor_pointer()
            .text_color(if primary {
                theme.active_selection_fg
            } else {
                theme.fg_primary
            })
            .bg(if primary {
                theme.active_selection_bg
            } else {
                theme.bg_button
            })
            .child(label)
    }

    pub(crate) fn render_attachments(
        &self,
        root: Shell,
        w: &Window,
        cx: &mut Context<Self>,
    ) -> Shell {
        if let Some(panel) = &self.attachments.catalog {
            return self.render_asset_center(root, panel, w, cx);
        }
        if let Some(panel) = &self.attachments.links {
            return self.render_link_check(root, panel, w, cx);
        }
        let Some(batch) = self.attachments.drop_files.as_ref() else {
            return root;
        };
        let theme = self.theme();
        let text = |en, zh| self.ui.text(en, zh);
        let title = if batch.finished {
            text("Import results", "导入结果")
        } else if batch.cancel.is_some() {
            text("Preparing files", "正在准备文件")
        } else {
            text("Insert files", "插入文件")
        };
        let title = format!("{title} · {}/{}", batch.lines.len(), batch.paths.len());
        let mut controls = div().flex().flex_wrap().gap(px(8.)).justify_end();
        controls = controls.child(
            self.file_button(
                if batch.finished {
                    text("Done", "完成")
                } else {
                    text("Cancel · Esc", "取消 · Esc")
                },
                false,
            )
            .id("drop-cancel")
            .on_click(cx.listener(|s, _, _, cx| s.cancel_drop(cx))),
        );
        let mut list = div()
            .id("drop-files")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .text_sm();
        if batch.cancel.is_none() && !batch.finished {
            list = list.child(div().pb(px(8.)).text_color(theme.fg_secondary)
                .child(text("Copies work offline on other devices. Links share the full path and require the original file.",
                    "复制入库后可在其他设备离线使用。仅链接会在笔记中保存完整路径，并依赖原文件。")));
            list = list.children(batch.paths.iter().map(|p| {
                div().child(
                    p.file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned(),
                )
            }));
            controls = controls
                .child(
                    self.file_button(text("Link only · L", "仅链接 · L"), false)
                        .id("drop-link")
                        .on_click(cx.listener(|s, _, _, cx| s.start_drop(false, cx))),
                )
                .child(
                    self.file_button(text("Copy to vault · ↵", "复制入库 · ↵"), true)
                        .id("drop-copy")
                        .on_click(cx.listener(|s, _, _, cx| s.start_drop(true, cx))),
                );
        } else {
            list = list.children(batch.lines.iter().map(|l| div().child(l.clone())));
        }
        let panel = div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .p(px(18.))
            .rounded(px(10.))
            .bg(theme.bg_popover)
            .text_color(theme.fg_primary)
            .w(px(
                (f32::from(w.viewport_size().width) - 32.).clamp(220., 560.)
            ))
            .h(px(
                (f32::from(w.viewport_size().height) - 40.).clamp(140., 340.)
            ))
            .child(title)
            .child(list)
            .child(controls);
        root.child(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .bg(gpui_kit::rgba(0x11111155))
                .child(panel),
        )
    }
}

impl WriterWorkspace {
    pub(super) fn files_frame(&self, root: Shell, w: &Window, heading: String, body: Div) -> Shell {
        let theme = self.theme();
        let panel = div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .p(px(16.))
            .rounded(px(10.))
            .bg(theme.bg_popover)
            .text_color(theme.fg_primary)
            .w(px(
                (f32::from(w.viewport_size().width) - 32.).clamp(220., 750.)
            ))
            .h(px(
                (f32::from(w.viewport_size().height) - 40.).clamp(140., 550.)
            ))
            .child(heading)
            .child(body);
        root.child(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .bg(gpui_kit::rgba(0x11111155))
                .child(panel),
        )
    }
    fn render_link_check(
        &self,
        root: Shell,
        panel: &links::Panel,
        w: &Window,
        cx: &mut Context<Self>,
    ) -> Shell {
        use links::Kind;
        let t = |en, zh| self.ui.text(en, zh);
        let theme = self.theme();
        let missing = panel.rows.iter().filter(|r| r.found == Some(false)).count();
        let title = format!(
            "{} · {} / {}",
            t("File links · unavailable", "文件链接 · 不可用"),
            missing,
            panel.rows.len()
        );
        let mut list = div()
            .id("files-check-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .text_sm();
        for (idx, row) in panel.rows.iter().enumerate() {
            let kind = match row.kind {
                Kind::Internal => t("Internal", "内部链接"),
                Kind::Web => t("URL · not opened", "网址 · 未访问"),
                Kind::Absolute => t("Absolute", "绝对路径"),
                Kind::Relative => t("Relative", "相对路径"),
                Kind::Asset => t("Vault", "文库附件"),
            };
            let found = match row.found {
                Some(true) => "✓",
                Some(false) => t("Unavailable", "不可用"),
                None => "",
            };
            let mut line = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .py(px(6.))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(140.))
                        .child(
                            div()
                                .text_color(theme.fg_secondary)
                                .text_xs()
                                .child(format!("{kind}  {found}")),
                        )
                        .child(row.raw.clone()),
                );
            if !panel.busy && matches!(row.kind, Kind::Absolute | Kind::Relative) {
                line = line
                    .child(
                        self.file_button(t("Relocate", "重新定位"), false)
                            .id(("file-relocate", idx))
                            .on_click(
                                cx.listener(move |s, _, _, cx| s.repair_file_link(idx, false, cx)),
                            ),
                    )
                    .child(
                        self.file_button(t("Copy to vault", "复制入库"), false)
                            .id(("file-copy", idx))
                            .on_click(
                                cx.listener(move |s, _, _, cx| s.repair_file_link(idx, true, cx)),
                            ),
                    );
            }
            list = list.child(line);
        }
        let body=div().flex().flex_col().flex_1().min_h_0().gap(px(10.))
            .child(div().text_xs().text_color(theme.fg_secondary)
                .child(t("Current note · Relative to vault folder. Only Copy reads external contents. Relocate stores the full path.",
                    "当前笔记 · 相对路径以文库目录为基准。仅复制时读取外部内容，重新定位会保存完整路径。")))
            .child(list)
            .child(div().flex().items_center().gap(px(10.)).child(div().flex_1().text_xs().child(panel.message.clone()))
                .child(self.file_button(t("Close · Esc","关闭 · Esc"),false).id("file-close").on_click(cx.listener(|s,_,_,cx|{s.attachments.links=None;cx.notify();})))
                .child(self.file_button(t("Recheck","重新检查"),true).id("file-recheck").on_click(cx.listener(|s,_,w,cx|{s.attachments.links=None;s.open_file_links(w,cx);}))));
        self.files_frame(root, w, title, body)
    }
}
