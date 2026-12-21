use super::*;
use gpui_kit::{Div, Stateful};

type Shell = Stateful<Div>;

impl WriterWorkspace {
    pub(crate) fn attachment_modal(&self) -> bool {
        self.attachments.drop_files.is_some()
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
