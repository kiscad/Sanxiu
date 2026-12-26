//! Pane-aligned actions, modal backdrop, and a persistent place for failed writes.
use super::*;
use gpui_kit::{Div, Role, Stateful, component::tooltip::Tooltip, svg};
type Root = Stateful<Div>;
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Pane {
    Library,
    Sheets,
    Dashboard,
}
#[derive(Default, Clone, Copy)]
pub(super) struct Layout {
    pub(super) library: f32,
    pub(super) sheets: f32,
    pub(super) dashboard: f32,
}
impl Layout {
    pub(super) fn reserved(self) -> f32 {
        [self.library, self.sheets, self.dashboard]
            .into_iter()
            .filter(|w| *w > 0.)
            .map(|w| w + metrics::DIVIDER_HIT_WIDTH_PX)
            .sum()
    }
    fn shows(self, pane: Pane) -> bool {
        (match pane {
            Pane::Library => self.library,
            Pane::Sheets => self.sheets,
            Pane::Dashboard => self.dashboard,
        }) > 0.
    }
}
pub(super) struct Chrome {
    pub(super) layout: Layout,
    priority: Option<Pane>,
    pub(super) peek: bool,
    pub(super) wait_focus: Option<FocusHandle>,
    popup_focus: Option<FocusHandle>,

    pub(super) library_focus: FocusHandle,
    pub(super) list_focus: FocusHandle,
    pub(super) more: bool,
    current: usize,
    status: String,
    more_scroll: gpui_kit::ScrollHandle,
    pub(super) chinese: bool,
    pub(super) contrast: bool,
    pub(super) diagnostics: bool,
}
impl Chrome {
    pub(super) fn new(cx: &mut Context<WriterWorkspace>) -> Self {
        let lang = ["LC_ALL", "LC_MESSAGES", "LANG"]
            .iter()
            .find_map(|k| std::env::var(k).ok().filter(|s| !s.is_empty()))
            .unwrap_or_default();
        Self {
            layout: Layout::default(),
            priority: None,
            peek: false,
            wait_focus: None,
            popup_focus: None,
            library_focus: cx.focus_handle(),
            list_focus: cx.focus_handle(),
            more: false,
            current: 0,
            status: String::new(),
            more_scroll: Default::default(),
            chinese: lang.starts_with("zh"),
            contrast: false,
            diagnostics: false,
        }
    }
    pub(super) fn note_title<'a>(&self, title: &'a str) -> &'a str {
        if title.trim().is_empty() {
            self.text("Untitled", "无标题")
        } else {
            title
        }
    }
    pub(super) fn text(&self, en: &'static str, zh: &'static str) -> &'static str {
        if self.chinese { zh } else { en }
    }
}
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq)]
enum Tool {
    Palette,
    Shortcuts,
    Library,
    List,
    Back,
    Forward,
    New,
    Quick,
    Find,
    Split,
    Export,
    Backups,
    Sync,
    Dashboard,
    Prefs,
    More,
    Min,
    Max,
    Close,
    Hide,
    Language,
    Contrast,
    Diagnostics,
    MarkdownFolder,
    Recent,
    Captures,
    InsertNoteLink,
    NoteRelations,
    FileLinks,
    AssetCenter,
}
use Tool::*;
const MENU: [Tool; 9] = [
    Export,
    Prefs,
    Palette,
    Hide,
    FileLinks,
    AssetCenter,
    Language,
    Contrast,
    Diagnostics,
];

impl Tool {
    fn command(self) -> Option<Cmd> {
        match self {
            Library => Some(Cmd::Library),
            List => Some(Cmd::List),
            Back => Some(Cmd::Back),
            Forward => Some(Cmd::Forward),
            New => Some(Cmd::New),
            Quick => Some(Cmd::Quick),
            Find => Some(Cmd::Find),
            Split => Some(Cmd::Split),
            Export => Some(Cmd::Export),
            Backups => Some(Cmd::Backups),
            Sync => Some(Cmd::Sync),
            Dashboard => Some(Cmd::Dashboard),
            Prefs => Some(Cmd::Prefs),
            Hide => Some(Cmd::Hide),
            Close => Some(Cmd::Close),
            Shortcuts => Some(Cmd::Shortcuts),
            Palette => Some(Cmd::Palette),
            MarkdownFolder => Some(Cmd::MarkdownFolder),
            Recent => Some(Cmd::Recent),
            InsertNoteLink => Some(Cmd::InsertNoteLink),
            NoteRelations => Some(Cmd::NoteRelations),
            FileLinks => Some(Cmd::FileLinks),
            AssetCenter => Some(Cmd::AssetCenter),
            _ => None,
        }
    }
}

impl WriterWorkspace {
    // Keep requested widths and visibility independent of what fits at this instant.
    pub(super) fn fit_panes(&mut self, width: f32) -> Layout {
        let min_editor = if self.secondary_view.is_some() {
            720.
        } else {
            480.
        };
        let mut layout = Layout {
            library: if self.show_library {
                self.library_width
            } else {
                0.
            },
            sheets: if self.show_sheet_list {
                self.sheet_list_width
            } else {
                0.
            },
            dashboard: if self.show_dashboard && self.command_target().is_some() {
                self.dashboard_width
            } else {
                0.
            },
        };
        let requested = layout;
        if width - layout.reserved() < min_editor {
            layout.dashboard = 0.;
        }
        if width - layout.reserved() < min_editor {
            layout.library = 0.;
        }
        if width - layout.reserved() < min_editor {
            layout.sheets = 0.;
        }
        // A manually requested pane remains reachable even at 640px.
        if let Some(p) = self.ui.priority
            && requested.shows(p)
            && !layout.shows(p)
        {
            let cap = (width - 280. - metrics::DIVIDER_HIT_WIDTH_PX).max(190.);
            layout = Layout::default();
            match p {
                Pane::Library => layout.library = requested.library.min(cap),
                Pane::Sheets => layout.sheets = requested.sheets.min(cap),
                Pane::Dashboard => layout.dashboard = requested.dashboard.min(cap),
            }
        }
        self.ui.layout = layout;
        layout
    }
    pub(super) fn show_pane(
        &mut self,
        pane: Pane,
        toggle: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let visible = !toggle || !self.ui.layout.shows(pane);
        if self.hidden_restore_stack.is_some() {
            self.toggle_hide_interface(w, cx);
        }
        match pane {
            Pane::Library => self.show_library = visible,
            Pane::Sheets => self.show_sheet_list = visible,
            Pane::Dashboard => self.show_dashboard = visible,
        }
        self.ui.priority = visible.then_some(pane);
        let layout = self.fit_panes(f32::from(w.viewport_size().width));
        if (!layout.shows(Pane::Library) && self.ui.library_focus.is_focused(w))
            || (!layout.shows(Pane::Sheets)
                && (self.ui.list_focus.is_focused(w)
                    || self
                        .sheet_filter_input
                        .read(cx)
                        .focus_handle(cx)
                        .is_focused(w)))
        {
            self.focus_editor(w, cx);
        }
        self.save_state(cx);
        cx.notify();
    }
    pub(super) fn handle_more_key(
        &mut self,
        key: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if key == "f10" {
            self.invoke_tool(More, w, cx);
            return true;
        }
        if !self.ui.more {
            return false;
        }
        match key {
            "escape" => self.invoke_tool(More, w, cx),
            "up" => self.ui.current = (self.ui.current + MENU.len() - 1) % MENU.len(),
            "down" | "tab" => self.ui.current = (self.ui.current + 1) % MENU.len(),
            "enter" | "space" => {
                let t = MENU[self.ui.current];
                self.invoke_tool(t, w, cx);
            }
            _ => {}
        }
        self.ui.more_scroll.scroll_to_item(self.ui.current);
        cx.notify();
        true
    }
    pub(super) fn toggle_diagnostics(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.ui.diagnostics = !self.ui.diagnostics;
        if self.ui.diagnostics {
            self.ui.popup_focus = w.focused(cx);
            w.focus(&self.shell_focus, cx);
        } else {
            self.restore_popup_focus(w, cx);
        }
        cx.notify();
    }
    fn restore_popup_focus(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(f) = self.ui.popup_focus.take() {
            w.focus(&f, cx);
        } else {
            self.focus_editor(w, cx);
        }
    }

    fn invoke_tool(&mut self, t: Tool, w: &mut Window, cx: &mut Context<Self>) {
        if self.waiting_for_save {
            return;
        }
        if self.ui.more {
            self.ui.more = false;
            self.restore_popup_focus(w, cx);
            if t == More {
                cx.notify();
                return;
            }
        } else if t == More {
            self.ui.popup_focus = w.focused(cx);
            self.ui.more = true;
            self.ui.current = 0;
            self.ui.more_scroll.scroll_to_item(0);
            w.focus(&self.shell_focus, cx);
        }
        match t {
            Captures => self.after_save(w, cx, Self::open_captures),
            More => {}
            Min => w.minimize_window(),
            Max => w.zoom_window(),

            Language => {
                self.prefs.chinese = Some(!self.ui.chinese);
                self.apply_preferences_to_ui(true, cx);
                self.localize_window(w, cx);
            }
            Contrast => {
                self.prefs.high_contrast = !self.ui.contrast;
                self.apply_preferences_to_ui(true, cx);
            }
            Diagnostics => self.toggle_diagnostics(w, cx),
            _ => {
                if let Some(cmd) = t.command() {
                    self.run_command(cmd, w, cx);
                }
            }
        }
        cx.notify();
    }

    fn tool(&self, t: Tool, expanded: bool, cx: &mut Context<Self>) -> Root {
        let (id, icon, en, zh, active, enabled) = match t {
            Library => (
                "library",
                "panel-left",
                "Library",
                "文库",
                self.ui.layout.shows(Pane::Library),
                true,
            ),
            List => (
                "list",
                "file-text",
                "Notes",
                "笔记列表",
                self.ui.layout.shows(Pane::Sheets),
                true,
            ),
            Back => (
                "back",
                "chevron-left",
                "Back",
                "后退",
                false,
                self.nav_history_index > 0,
            ),
            Forward => (
                "forward",
                "chevron-right",
                "Forward",
                "前进",
                false,
                self.nav_history_index + 1 < self.nav_history.len(),
            ),
            New => (
                "new-sheet",
                "plus",
                "New Note",
                "新建笔记",
                false,
                !self.store.is_read_only(),
            ),
            Quick => (
                "quick-open",
                "search",
                "Quick Open",
                "快速打开",
                false,
                true,
            ),
            Find => (
                "find",
                "replace",
                "Find & Replace",
                "查找与替换",
                false,
                self.command_target().is_some(),
            ),
            Split => (
                "split",
                "book-open",
                "Split View",
                "分屏",
                self.secondary_id.is_some(),
                self.command_target().is_some(),
            ),
            Export => (
                "export",
                "external-link",
                "Export",
                "导出",
                false,
                self.command_target().is_some(),
            ),
            Sync => (
                "vault-sync",
                "refresh-cw",
                "Vault sync",
                "文库同步",
                false,
                true,
            ),
            AssetCenter => (
                "attachment-center",
                "paperclip",
                "Attachment manager",
                "附件管理中心",
                false,
                true,
            ),
            MarkdownFolder => (
                "markdown-folder",
                "external-link",
                "Markdown folder migration",
                "全库 Markdown 迁移",
                false,
                true,
            ),
            Captures => (
                "captures",
                "book-open",
                "Research inbox",
                "资料采集",
                false,
                !self.store.is_read_only(),
            ),
            Recent => (
                "recent",
                "clock",
                "Recently opened",
                "最近打开",
                false,
                true,
            ),
            InsertNoteLink => (
                "insert-note-link",
                "link",
                "Insert note link",
                "插入笔记链接",
                false,
                self.command_target().is_some() && !self.store.is_read_only(),
            ),
            NoteRelations => (
                "note-relations",
                "arrow-left",
                "Note links and backlinks",
                "笔记链接与反向链接",
                false,
                self.command_target().is_some(),
            ),
            FileLinks => (
                "file-links",
                "link",
                "Check file links",
                "检查文件链接",
                false,
                self.command_target().is_some(),
            ),
            Backups => (
                "backups",
                "rotate-cw",
                "Library Backups",
                "文库备份",
                false,
                true,
            ),
            Dashboard => (
                "dashboard",
                "panel-right",
                "Note sidebar",
                "笔记侧栏",
                self.ui.layout.shows(Pane::Dashboard),
                true,
            ),
            Prefs => (
                "preferences",
                "settings",
                "Preferences",
                "偏好设置",
                false,
                true,
            ),
            Hide => ("hide", "eye-off", "Immersive Mode", "沉浸模式", false, true),
            Palette => (
                "palette",
                "search",
                "Command Palette",
                "命令面板",
                false,
                true,
            ),
            Shortcuts => (
                "shortcuts",
                "settings",
                "Keyboard Shortcuts",
                "快捷键",
                false,
                true,
            ),
            More => (
                "more",
                "ellipsis",
                "More actions · F10",
                "更多操作 · F10",
                self.ui.more,
                true,
            ),
            Min => (
                "win-min",
                "window-minimize",
                "Minimize",
                "最小化",
                false,
                true,
            ),
            Max => (
                "win-max",
                "window-maximize",
                "Maximize or restore",
                "最大化或还原",
                false,
                true,
            ),
            Close => ("win-close", "window-close", "Close", "关闭", false, true),
            Language => ("language", "globe", "中文界面", "English", false, true),
            Contrast => (
                "contrast",
                "eye",
                "High contrast",
                "高对比度",
                self.ui.contrast,
                true,
            ),
            Diagnostics => (
                "diagnostics",
                "info",
                "Diagnostics · F12",
                "诊断信息 · F12",
                false,
                true,
            ),
        };
        let theme = self.theme();
        let label = if let Some(cmd) = t.command() {
            self.command_label(cmd, cx)
        } else {
            self.ui.text(en, zh).to_owned()
        };
        let mut button = div()
            .debug_selector(|| format!("btn-{id}"))
            .id(gpui_kit::ElementId::Name(format!("btn-{id}").into()))
            .role(Role::Button)
            .aria_label(label.clone())
            .h(px(31.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .rounded(px(8.))
            .gap(px(9.))
            .text_color(if enabled {
                theme.fg_primary
            } else {
                theme.fg_muted
            })
            .child(
                svg()
                    .text_color(if expanded && MENU[self.ui.current] == t {
                        theme.active_selection_fg
                    } else if active {
                        theme.accent
                    } else {
                        theme.fg_primary
                    })
                    .path(format!("icons/{icon}.svg"))
                    .size(px(if matches!(t, Min | Max | Close) {
                        13.
                    } else {
                        17.
                    })),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |s, _, w, cx| {
                    cx.stop_propagation();
                    if enabled {
                        s.invoke_tool(t, w, cx);
                    }
                }),
            );
        if expanded {
            button = button.px(px(9.)).w_full().text_sm().child(label);
        } else {
            button = button
                .w(px(32.))
                .justify_center()
                .tooltip(move |w, cx| Tooltip::new(label.clone()).build(w, cx));
        }
        if active {
            button = button.bg(theme.bg_button).text_color(theme.accent);
        }
        if expanded && MENU[self.ui.current] == t {
            button = button
                .bg(theme.active_selection_bg)
                .text_color(theme.active_selection_fg);
        }
        if enabled {
            let highlighted = expanded && MENU[self.ui.current] == t;
            button = button.cursor_pointer().hover(move |s| {
                s.bg(if highlighted {
                    theme.active_selection_bg
                } else if t == Close {
                    theme.danger.opacity(0.19)
                } else {
                    theme.bg_button_hover
                })
            });
        } else {
            button = button.opacity(0.42);
        }
        button
    }

    pub(super) fn theme(&self) -> WriterTheme {
        WriterTheme::for_mode(self.dark_theme).with_contrast(self.ui.contrast)
    }

    pub(super) fn render_toolbar(
        &self,
        width: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Root {
        let theme = self.theme();
        let compact = width < 900.;
        let mut group = div()
            .flex()
            .items_center()
            .flex_shrink_0()
            .gap(px(3.))
            .child(
                div()
                    .id("sanxiu-brand")
                    .debug_selector(|| "sanxiu-brand".into())
                    .role(Role::Image)
                    .aria_label(self.ui.text(brand::NAME, brand::NAME_ZH))
                    .flex()
                    .flex_shrink_0()
                    .mr(px(4.))
                    .child(brand::logo(26., window, cx)),
            )
            .when(sanxiu_store::profile::Profile::current().is_dev(), |el| {
                el.child(div().text_xs().text_color(theme.accent).child("DEV"))
            })
            .child(self.tool(Library, false, cx));
        if width >= 530. {
            group = group.child(self.tool(List, false, cx));
        }
        if !compact {
            group = group
                .child(self.tool(Back, false, cx))
                .child(self.tool(Forward, false, cx));
            if self.ui.layout.library > 0. && width >= 1080. {
                group = group.min_w(px(self.library_width.min(width * 0.25) - 8.));
            }
        }
        let mut actions = div().flex().flex_shrink_0().items_center().gap(px(3.));
        if let Some(badge) = self.render_update_badge(cx) {
            actions = actions.child(badge);
        }
        if !compact {
            for t in [Find, Split] {
                actions = actions.child(self.tool(t, false, cx));
            }
        }
        if width >= 530. {
            actions = actions.child(self.tool(Dashboard, false, cx));
        }
        actions = actions.child(self.tool(More, false, cx));
        if !cx.platform_info().is_mac() {
            actions = actions.child(div().h(px(18.)).w(px(1.)).mx(px(5.)).bg(theme.hairline));
            for t in [Min, Max, Close] {
                actions = actions.child(self.tool(t, false, cx));
            }
        }
        let title = self
            .command_target()
            .and_then(|id| self.sheets.iter().find(|r| r.id == id))
            .map(|r| self.ui.note_title(&r.title))
            .unwrap_or_else(|| self.ui.text("No note selected", "未选择笔记"));
        let status = self.delivery_label();
        div()
            .id("writer-titlebar")
            .role(Role::Toolbar)
            .aria_label(self.ui.text("Workspace", "工作区"))
            .h(px(metrics::TOOLBAR_HEIGHT_PX))
            .flex_shrink_0()
            .px(px(10.))
            .bg(theme.bg_toolbar)
            .border_b_1()
            .border_color(theme.hairline)
            .flex()
            .items_center()
            .gap(px(3.))
            .child(group)
            .child(self.tool(New, false, cx))
            .child(self.tool(Quick, false, cx))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .text_color(theme.fg_muted)
                    .window_control_area(WindowControlArea::Drag)
                    .on_mouse_down(MouseButton::Left, |ev, w, _| {
                        if ev.click_count >= 2 {
                            w.zoom_window();
                        } else {
                            w.start_window_move();
                        }
                    })
                    .child(
                        div()
                            .truncate()
                            .child(sanxiu_ui::preview::link_labels(title).0),
                    ),
            )
            .child(
                div()
                    .id("delivery-status")
                    .role(Role::Button)
                    .aria_label(status.clone())
                    .when(width < 530., |el| el.max_w(px(90.)).truncate())
                    .text_xs()
                    .text_color(theme.fg_muted)
                    .cursor_pointer()
                    .px(px(5.))
                    .rounded(px(5.))
                    .hover(move |style| style.bg(theme.bg_button_hover))
                    .on_click(cx.listener(|s, _, w, cx| {
                        cx.stop_propagation();
                        if !s.sync.blocking() && s.overlay == OverlayMode::None {
                            s.open_sync(w, cx);
                        }
                    }))
                    .child(status),
            )
            .child(actions)
    }

    pub(super) fn render_save_status(&self, mut root: Root, cx: &mut Context<Self>) -> Root {
        let theme = self.theme();
        if let Some(error) = &self.save_error {
            let action = |label: &'static str,
                          callback: fn(&mut Self, &mut Window, &mut Context<Self>),
                          cx: &mut Context<Self>| {
                div()
                    .id(label)
                    .role(Role::Button)
                    .aria_label(label)
                    .px(px(9.))
                    .py(px(4.))
                    .rounded(px(6.))
                    .bg(theme.bg_editor)
                    .text_color(theme.fg_primary)
                    .cursor_pointer()
                    .flex_shrink_0()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |s, _, w, cx| {
                            cx.stop_propagation();
                            callback(s, w, cx);
                            s.focus_editor(w, cx);
                        }),
                    )
                    .child(label)
            };
            root = root.child(
                div()
                    .flex()
                    .gap(px(8.))
                    .items_center()
                    .p(px(6.))
                    .bg(theme.danger_fill)
                    .text_color(rgb(0xffffff))
                    .text_xs()
                    .child(div().flex_1().min_w_0().child(error.clone()))
                    .flex_wrap()
                    .when(!self.saves.recovering, |d| {
                        d.child(action(
                            self.ui.text("Retry", "重试"),
                            |s, _, cx| s.retry_saves(cx),
                            cx,
                        ))
                        .child(action(
                            self.ui.text("Save recovery copy", "另存恢复副本"),
                            |s, _, cx| s.save_recovery_copy(cx),
                            cx,
                        ))
                        .when(self.saves.recovery.is_some(), |d| {
                            d.child(action(
                                self.ui.text("Switch to recovery copy", "切换到恢复副本"),
                                Self::open_recovery_copy,
                                cx,
                            ))
                        })
                    })
                    .when(self.saves.recovering, |d| {
                        d.child(self.ui.text("Verifying copy…", "正在校验副本…"))
                    }),
            );
        }
        root
    }

    pub(super) fn render_overlays(
        &mut self,
        mut root: Root,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Root {
        if self.overlay != OverlayMode::None {
            let mut modal = div()
                .id("overlay-shield")
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .bg(gpui_kit::rgba(0x12162235));
            if self.overlay == OverlayMode::Palette {
                modal = modal.child(self.render_palette(window, cx));
            } else if self.overlay == OverlayMode::ExportDialog {
                modal = modal.child(self.render_export_dialog(window, cx));
            } else if self.overlay == OverlayMode::MarkdownFolder {
                modal = modal.child(self.render_markdown_folder(window, cx));
            } else if self.overlay == OverlayMode::Recent {
                modal = modal.child(self.render_recent(window, cx));
            } else if self.overlay == OverlayMode::NoteRelations {
                modal = modal.child(self.render_note_relations(window, cx));
            } else if self.overlay == OverlayMode::UpdateDialog {
                modal = modal.child(self.render_update_dialog(window, cx));
            } else {
                modal = modal.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|s, _, w, cx| {
                        cx.stop_propagation();
                        s.leave_overlay(w, cx);
                    }),
                );
            }
            root = root.child(modal);
        }
        root
    }
    pub(super) fn render_frontmost(
        &mut self,
        mut root: Root,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Root {
        let theme = self.theme();
        if self.ui.status != self.status_banner {
            self.ui.status = self.status_banner.clone();
            let current = self.ui.status.clone();
            let generation = self.generation;
            if !current.is_empty() {
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(5))
                        .await;
                    let _ = this.update(cx, |s, cx| {
                        if s.generation == generation && s.status_banner == current {
                            s.status_banner.clear();
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
        }
        if self.overlay == OverlayMode::None
            && !self.status_banner.is_empty()
            && !self.waiting_for_save
        {
            root = root.child(
                div()
                    .id("workspace-notice")
                    .role(Role::Status)
                    .aria_label(self.status_banner.clone())
                    .absolute()
                    .right(px(16.))
                    .bottom(px(44.))
                    .max_w(px(
                        (f32::from(w.viewport_size().width) - 40.).clamp(180., 580.)
                    ))
                    .text_xs()
                    .bg(theme.bg_popover)
                    .text_color(theme.fg_primary)
                    .border_1()
                    .border_color(theme.border_popover)
                    .shadow_md()
                    .rounded(px(8.))
                    .px(px(12.))
                    .py(px(8.))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|s, _, _, cx| {
                            s.status_banner.clear();
                            cx.notify();
                        }),
                    )
                    .child(self.status_banner.clone()),
            );
        }
        if self.ui.more {
            let mut menu = div()
                .id("more-menu")
                .absolute()
                .top(px(43.))
                .right(px(12.))
                .w(px(244.))
                .max_h(px((f32::from(w.viewport_size().height) - 60.).max(120.)))
                .overflow_y_scroll()
                .track_scroll(&self.ui.more_scroll)
                .p(px(6.))
                .rounded(px(12.))
                .shadow_lg()
                .bg(theme.bg_popover)
                .border_1()
                .border_color(theme.hairline);
            for t in MENU {
                menu = menu.child(self.tool(t, true, cx));
            }
            root = root.child(
                div()
                    .id("more-shield")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|s, _, w, cx| {
                            s.ui.more = false;
                            s.restore_popup_focus(w, cx);
                            cx.notify();
                        }),
                    )
                    .child(menu),
            );
        }
        if self.ui.diagnostics {
            let diagnostic = self.diagnostics_text(cx);
            root = root.child(
                div()
                    .id("diagnostic-backdrop")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(gpui_kit::rgba(0x11111155))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|s, _, w, cx| {
                            s.toggle_diagnostics(w, cx);
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .id("trace-log")
                            .occlude()
                            .overflow_y_scroll()
                            .max_h(px((f32::from(w.viewport_size().height) - 90.).max(150.)))
                            .max_w_full()
                            .p(px(18.))
                            .rounded(px(12.))
                            .shadow_md()
                            .bg(theme.bg_popover)
                            .text_sm()
                            .child(self.ui.text("Esc · Close", "Esc 关闭"))
                            .child(diagnostic),
                    ),
            );
        }
        if self.waiting_for_save {
            root = root.child(
                div()
                    .id("waiting-save")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(gpui_kit::rgba(0x11111155))
                    .child(
                        div()
                            .p(px(12.))
                            .bg(theme.bg_popover)
                            .rounded(px(10.))
                            .child(self.ui.text(
                                "Saving · Esc to cancel action",
                                "正在保存 · Esc 取消后续操作",
                            )),
                    ),
            );
        }
        root
    }
}
