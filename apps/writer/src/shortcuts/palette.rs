//! Search across both languages regardless of UI language. The palette owns
//! focus while open, but actions belong to the pane that opened it.
use super::*;
use gpui_kit::{Role, ScrollHandle, component::input::InputEvent};

pub(super) fn keywords(cmd: Cmd) -> &'static str {
    use Cmd::*;
    match cmd {
        New | NewGroup => "create 创建",
        Save => "write disk 存盘 落盘",
        SplitNote => "divide 分割",
        Pin => "favorite 固定",
        Trash => "delete remove 删除 回收站",
        Undo | Redo => "history 恢复 取消",
        Bold => "strong 加粗",
        Emphasis => "italic 斜体 强调",
        Link => "url hyperlink 超链接",
        Palette => "commands run 执行",
        Quick => "search notes jump 全局 搜索 笔记 跳转",
        Find | Next | Previous | Replace | Filter => "search 搜索 检索",
        Library | List | Editor | Dashboard => "focus sidebar 聚焦 侧边栏",
        Outline => "heading toc 标题 目录",
        Elements | Annotations => "comments 注释 元素",
        Split => "panes side by side 左右 并排",
        Hide => "focus distraction free 专注 隐藏",
        Theme => "light dark appearance 浅色 深色 外观",
        Back | Forward | Recent => "history navigate 历史 导航",
        MarkdownFolder => "import export batch folder 批量 导入 导出 文件夹",
        Export => "markdown html epub rtf txt 输出",
        InsertNoteLink | NoteRelations => "wiki reference 双链 引用",
        FileLinks => "repair broken 修复 失效",
        AssetCenter => "assets images media 图片 文件",
        Backups => "restore snapshots recovery 历史 快照 恢复",
        Sync => "repository ssh drive 仓库 同步",
        Prefs => "settings config options 配置 选项",
        Shortcuts => "keymap bindings hotkeys 热键 按键",
        Close => "window 窗口",
    }
}

pub(crate) struct Palette {
    pub(super) query: Entity<InputState>,
    pub(super) selected: usize,
    scroll: ScrollHandle,
    editor: bool,
    list: bool,
}

impl Palette {
    pub(crate) fn new(w: &mut Window, cx: &mut Context<WriterWorkspace>) -> Self {
        let query = cx.new(|cx| InputState::new(w, cx));
        cx.subscribe(&query, |s, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                s.palette.selected = 0;
                s.palette.scroll.scroll_to_item(0);
                cx.notify();
            }
        })
        .detach();
        Self {
            query,
            selected: 0,
            scroll: ScrollHandle::new(),
            editor: false,
            list: false,
        }
    }
}

impl WriterWorkspace {
    pub(super) fn open_palette(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.palette.editor = self
            .target_editor_session(self.active_editor_pane)
            .read(cx)
            .focus_handle
            .is_focused(w);
        self.palette.list = self.ui.list_focus.is_focused(w);
        self.enter_overlay(OverlayMode::Palette, w, cx);
        self.palette.selected = 0;
        self.palette.scroll.scroll_to_item(0);
        self.palette.query.update(cx, |input, cx| {
            input.set_placeholder(
                self.ui.text("Search commands or keys", "搜索命令或快捷键"),
                w,
                cx,
            );
            input.set_value("", w, cx);
        });
        w.focus(&self.palette.query.read(cx).focus_handle(cx), cx);
    }

    pub(super) fn palette_rows(&self, cx: &App) -> Vec<Cmd> {
        let mut rows = self.matching_commands(&self.palette.query, cx);
        rows.retain(|cmd| *cmd != Cmd::Palette);
        rows
    }

    pub(super) fn palette_reason(&self, cmd: Cmd, cx: &Context<Self>) -> Option<&'static str> {
        use Cmd::*;
        let t = |en, zh| self.ui.text(en, zh);
        let editor = self.target_editor_session(self.active_editor_pane);
        let e = editor.read(cx);
        let list = self.palette.list;
        if self.waiting_for_save || self.sync.blocking() || self.has_child(cx) {
            return Some(t("Finish the current operation", "请先完成当前操作"));
        }
        if self.store.is_read_only()
            && (cmd.is_editor()
                || matches!(
                    cmd,
                    Save | New | NewGroup | Trash | SplitNote | Pin | InsertNoteLink | Replace
                ))
        {
            return Some(t("Read-only library", "文库为只读"));
        }
        if self.command_target().is_none()
            && (cmd.is_editor()
                || matches!(
                    cmd,
                    Save | SplitNote
                        | Split
                        | Editor
                        | InsertNoteLink
                        | NoteRelations
                        | Find
                        | Replace
                        | Next
                        | Previous
                        | Outline
                        | Annotations
                        | Elements
                )
                || (cmd == Trash && !list))
        {
            return Some(t("Open a note first", "请先打开笔记"));
        }
        if (cmd.is_editor() || matches!(cmd, SplitNote | InsertNoteLink | Replace)) && e.read_only {
            return Some(t("Read-only note", "笔记为只读"));
        }
        Some(match cmd {
            _ if cmd.is_editor() && !self.palette.editor => {
                t("Focus the editor first", "请先聚焦编辑器")
            }
            Undo if e.history.undo_len() == 0 => t("Nothing to undo", "暂无可撤销的操作"),
            Redo if e.history.redo_len() == 0 => t("Nothing to redo", "暂无可重做的操作"),
            Back if self.nav_history_index == 0 => t("No earlier note", "没有更早的笔记"),
            Forward if self.nav_history_index + 1 >= self.nav_history.len() => {
                t("No later note", "没有更晚的笔记")
            }
            Previous | Next if self.find_input.read(cx).value().trim().is_empty() => {
                t("Enter a search term first", "请先输入查找内容")
            }
            Trash if list && (self.list.pending || self.selected_sheets.is_empty()) => {
                t("Select notes first", "请先选择笔记")
            }
            Pin if !list
                || !matches!(self.library_view, LibraryFilterView::Group(_))
                || self.list.pending
                || !self
                    .list
                    .lead
                    .as_ref()
                    .or(self.active_sheet_id.as_ref())
                    .is_some_and(|id| self.list.includes(id)) =>
            {
                t("Select a note in a group", "请先在组内列表选择笔记")
            }
            _ => return None,
        })
    }

    fn run_from_palette(&mut self, cmd: Cmd, w: &mut Window, cx: &mut Context<Self>) {
        if self.overlay != OverlayMode::Palette
            || self.palette_reason(cmd, cx).is_some()
            || self.palette.query.read(cx).is_composing()
        {
            return;
        }
        self.leave_overlay(w, cx);
        self.run_command(cmd, w, cx);
    }

    pub(crate) fn palette_key(
        &mut self,
        ev: &KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.overlay != OverlayMode::Palette
            || ev.prefer_character_input
            || self.palette.query.read(cx).is_composing()
        {
            return false;
        }
        let key = ev.keystroke.key.as_str();
        let mods = ev.keystroke.modifiers;
        if keys::command(ev, cx) == Some(Cmd::Palette) || (key == "escape" && !mods.modified()) {
            if !ev.is_held {
                self.leave_overlay(w, cx);
            }
            return true;
        }
        if mods.modified()
            && !(key == "tab" && mods.shift && !mods.alt && !mods.platform && !mods.control)
        {
            return false;
        }
        let rows = self.palette_rows(cx);
        let n = rows.len();
        if n == 0 {
            return matches!(key, "enter" | "up" | "down" | "tab");
        }
        let index = self.palette.selected.min(n - 1);
        self.palette.selected = match key {
            "up" | "tab" if key == "up" || mods.shift => (index + n - 1) % n,
            "down" | "tab" => (index + 1) % n,
            "pageup" => index.saturating_sub(6),
            "pagedown" => (index + 6).min(n - 1),
            "enter" => {
                if !ev.is_held {
                    self.run_from_palette(rows[index], w, cx);
                }
                return true;
            }
            _ => return false,
        };
        self.palette.scroll.scroll_to_item(self.palette.selected);
        cx.notify();
        true
    }

    pub(crate) fn render_palette(
        &self,
        w: &Window,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let theme = self.theme();
        let t = |en, zh| self.ui.text(en, zh);
        let mut list = div()
            .id("palette-results")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.palette.scroll);
        let rows = self.palette_rows(cx);
        if rows.is_empty() {
            list = list.child(t("No commands found", "未找到命令"));
        }
        for (i, cmd) in rows.into_iter().enumerate() {
            let reason = self.palette_reason(cmd, cx);
            let mut label = self.command_label(cmd, cx);
            if let Some(reason) = reason {
                label.push_str(" · ");
                label.push_str(reason);
            }
            list = list.child(
                div()
                    .id(("palette-row", i))
                    .debug_selector(move || format!("palette-{}", cmd.id()))
                    .role(Role::Button)
                    .aria_label(label)
                    .text_sm()
                    .px(px(8.))
                    .py(px(6.))
                    .rounded(px(5.))
                    .when(reason.is_some(), |el| el.text_color(theme.fg_muted))
                    .when(i == self.palette.selected, |el| {
                        el.bg(theme.active_selection_bg)
                            .text_color(theme.active_selection_fg)
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(div().flex_1().child(cmd.label(self.ui.chinese)))
                            .child(keys::label(cmd, cx)),
                    )
                    .when_some(reason, |el, reason| el.child(div().text_xs().child(reason)))
                    .when(reason.is_none(), |el| {
                        el.cursor_pointer()
                            .hover(|el| el.bg(theme.bg_button_hover).text_color(theme.fg_primary))
                            .on_click(
                                cx.listener(move |s, _, w, cx| s.run_from_palette(cmd, w, cx)),
                            )
                    }),
            );
        }
        div()
            .bg(theme.bg_popover)
            .text_color(theme.fg_primary)
            .rounded(px(10.))
            .p(px(12.))
            .gap(px(8.))
            .flex()
            .flex_col()
            .w(px(
                (f32::from(w.viewport_size().width) - 24.).clamp(1., 580.)
            ))
            .h(px(
                (f32::from(w.viewport_size().height) - 24.).clamp(1., 440.)
            ))
            .child(Input::new(&self.palette.query))
            .child(list)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .child(t("↑↓ to select · Enter to run", "方向键选择 · 回车执行")),
                    )
                    .child(
                        self.file_button(t("Close · Esc", "关闭 · Esc"), false)
                            .id("palette-close")
                            .on_click(cx.listener(|s, _, w, cx| s.leave_overlay(w, cx))),
                    ),
            )
            .into_any_element()
    }
}
