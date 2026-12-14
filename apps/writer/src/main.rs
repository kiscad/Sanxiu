//! M03 Desktop Workspace: 3-pane Ulysses-style shell (Library | Sheet List | Editor)
//! with live SQLite WAL persistence, new/split/trash sheet, inline find, quick open, and Markdown export.

use gpui_kit::{
    AppContext, Bounds, Context, Entity, FocusHandle, KeyDownEvent, MouseButton, MouseMoveEvent,
    MouseUpEvent, Render, Window, WindowBounds, WindowControlArea, WindowOptions, div, prelude::*,
    px, rgb, size,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use writer_core::{
    ByteOffset, GroupId, InlineObject, KeybindingRegistry, ObjectId, ObjectKind, SearchOptions,
    Selection, SheetId, SheetSnapshot, SubDocument, find_in_sheet, project_multi_selection,
    rank_quick_open,
};
use writer_io::{
    ExportScope, build_export_plan,
    html_rtf::render_html,
    render_export_ir,
    styles::{ExportStyleIr, PreviewPageLayout},
};
use writer_store::{
    library::{GroupNode, LibraryRepository, SheetSummary, WorkspaceState},
    writer_queue::WriterStore,
};
use writer_ui::{
    dashboard::{DashboardProps, DashboardTab, render_dashboard_panel},
    editor_element::EditorView,
    editor_session::EditorSession,
    split_view::InterfaceVisibility,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveResizeDivider {
    Library,
    SheetList,
    SplitEditor,
    Dashboard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FocusPane {
    Library,
    SheetList,
    Editor,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum OverlayMode {
    None,
    QuickOpen {
        query: String,
    },
    FindInSheet {
        query: String,
        hit_count: usize,
    },
    ExportPreview {
        format: String,
        style_name: String,
        page_layout: PreviewPageLayout,
        content: String,
    },
}

struct WriterWorkspace {
    store: Arc<WriterStore>,
    repo: LibraryRepository,
    groups: Vec<GroupNode>,
    sheets: Vec<SheetSummary>,
    active_group_id: GroupId,
    active_sheet_id: SheetId,
    editor_session: Entity<EditorSession>,
    editor_view: Entity<EditorView>,
    secondary_session: Option<Entity<EditorSession>>,
    secondary_view: Option<Entity<EditorView>>,
    selected_sheets: Vec<SheetId>,
    shell_focus: FocusHandle,
    focus_pane: FocusPane,
    show_library: bool,
    show_sheet_list: bool,
    show_dashboard: bool,
    library_width: f32,
    sheet_list_width: f32,
    dashboard_width: f32,
    split_ratio: f32,
    resizing: Option<(ActiveResizeDivider, f32, f32)>,
    dashboard_tab: DashboardTab,
    show_toolbar: bool,
    hidden_restore_stack: Option<InterfaceVisibility>,
    dark_theme: bool,
    keybindings: KeybindingRegistry,
    overlay: OverlayMode,
    status_banner: String,
}

impl WriterWorkspace {
    fn new(store: Arc<WriterStore>, repo: LibraryRepository, cx: &mut Context<Self>) -> Self {
        let saved = repo.load_workspace_state().unwrap_or_default();
        let groups = repo.list_groups().unwrap_or_default();
        let active_group_id = if groups.iter().any(|g| g.id == saved.active_group_id) {
            saved.active_group_id
        } else {
            GroupId("inbox".into())
        };

        let mut sheets = repo
            .list_sheets_in_group(&active_group_id)
            .unwrap_or_default();
        if sheets.is_empty() {
            let seeded = seed_initial_sheet(&store, &active_group_id);
            let _ = seeded;
            sheets = repo
                .list_sheets_in_group(&active_group_id)
                .unwrap_or_default();
        }

        let active_sheet_id = saved
            .active_sheet_id
            .filter(|id| sheets.iter().any(|s| &s.id == id))
            .unwrap_or_else(|| sheets[0].id.clone());

        let initial_snap = store.load_sheet(&active_sheet_id).unwrap_or_else(|_| {
            SheetSnapshot::new(active_sheet_id.clone(), active_group_id.clone(), "")
        });

        let editor_session = cx.new(|cx| {
            let mut s = EditorSession::new(initial_snap, cx);
            s.set_selection(Selection::caret(ByteOffset(saved.caret_byte)));
            s
        });
        let editor_view = cx.new(|_| EditorView::new(editor_session.clone(), 660.0));

        // Observe editor transactions and commit them to SQLite WAL + sync secondary split pane.
        let store_obs = store.clone();
        cx.observe(&editor_session, move |this: &mut Self, sess, cx| {
            let (pending_tx, snap_copy, caret) = sess.update(cx, |s, _| {
                (s.last_tx.take(), s.snapshot.clone(), s.selection.head.0)
            });
            if let Some(tx) = pending_tx {
                match store_obs.commit_transaction(snap_copy.id.clone(), tx, now_secs()) {
                    Ok(_) => {
                        if let Some(sec) = &this.secondary_session {
                            sec.update(cx, |s, cx| {
                                if s.snapshot.id == snap_copy.id && s.snapshot.rev < snap_copy.rev {
                                    let prev_sel = s.selection;
                                    s.snapshot = snap_copy.clone();
                                    s.set_selection(prev_sel);
                                    cx.notify();
                                }
                            });
                        }
                        this.refresh_lists();
                        this.save_state(caret);
                        cx.notify();
                    }
                    Err(err) => {
                        this.status_banner = format!("Save blocked (read-only or fault): {err}");
                        cx.notify();
                    }
                }
            }
        })
        .detach();

        Self {
            store,
            repo,
            groups,
            sheets,
            active_group_id,
            active_sheet_id: active_sheet_id.clone(),
            editor_session,
            editor_view,
            secondary_session: None,
            secondary_view: None,
            selected_sheets: vec![active_sheet_id],
            shell_focus: cx.focus_handle(),
            focus_pane: FocusPane::Editor,
            show_library: saved.show_library,
            show_sheet_list: saved.show_sheet_list,
            show_dashboard: false,
            library_width: 212.0,
            sheet_list_width: 276.0,
            dashboard_width: 288.0,
            split_ratio: 0.5,
            resizing: None,
            dashboard_tab: DashboardTab::Overview,
            show_toolbar: true,
            hidden_restore_stack: None,
            dark_theme: false,
            keybindings: KeybindingRegistry::default(),
            overlay: OverlayMode::None,
            status_banner: "Ready · Ctrl+N New Sheet · Ctrl+Alt+3 Split View · Ctrl+. Hide Interface · Ctrl+Alt+L Theme · Ctrl+O Quick Open · Ctrl+Shift+P Export".into(),
        }
    }

    fn refresh_lists(&mut self) {
        self.groups = self.repo.list_groups().unwrap_or_default();
        self.sheets = self
            .repo
            .list_sheets_in_group(&self.active_group_id)
            .unwrap_or_default();
    }

    fn save_state(&self, caret_byte: usize) {
        let state = WorkspaceState {
            active_group_id: self.active_group_id.clone(),
            active_sheet_id: Some(self.active_sheet_id.clone()),
            caret_byte,
            show_library: self.show_library,
            show_sheet_list: self.show_sheet_list,
        };
        let _ = self.repo.save_workspace_state(&state);
    }

    fn select_group(&mut self, gid: GroupId, cx: &mut Context<Self>) {
        self.active_group_id = gid;
        self.refresh_lists();
        if let Some(first) = self.sheets.first() {
            let sid = first.id.clone();
            self.open_sheet(sid, cx);
        } else {
            self.save_state(0);
            cx.notify();
        }
    }

    fn open_sheet(&mut self, sheet_id: SheetId, cx: &mut Context<Self>) {
        if let Ok(snap) = self.store.load_sheet(&sheet_id) {
            self.active_sheet_id = sheet_id;
            self.editor_session.update(cx, |sess, cx| {
                sess.switch_sheet(snap);
                cx.notify();
            });
            self.save_state(0);
            cx.notify();
        }
    }

    fn create_new_sheet(&mut self, cx: &mut Context<Self>) {
        let new_id = SheetId::generate();
        let snap = SheetSnapshot::new(new_id.clone(), self.active_group_id.clone(), "# Untitled\n");
        if self.store.create_sheet(snap, now_secs()).is_ok() {
            self.refresh_lists();
            self.open_sheet(new_id, cx);
            self.status_banner = "Created new sheet in current group".into();
        }
    }

    fn split_active_sheet(&mut self, cx: &mut Context<Self>) {
        let split_byte = self.editor_session.read(cx).selection.head.0;
        match self
            .store
            .split_sheet(&self.active_sheet_id, split_byte, true, now_secs())
        {
            Ok((left, right, chain)) => {
                self.refresh_lists();
                self.editor_session.update(cx, |sess, cx| {
                    sess.switch_sheet(left);
                    cx.notify();
                });
                self.status_banner = format!(
                    "Split & glued sheet: {} (chain={})",
                    &right.id.0[..8.min(right.id.0.len())],
                    chain.as_deref().unwrap_or("none")
                );
                cx.notify();
            }
            Err(err) => {
                self.status_banner = format!("Split failed: {err}");
                cx.notify();
            }
        }
    }

    fn toggle_split_editor(&mut self, cx: &mut Context<Self>) {
        if self.secondary_session.is_some() {
            self.secondary_session = None;
            self.secondary_view = None;
            self.status_banner = "Closed secondary editor".into();
            cx.notify();
            return;
        }
        let snap = self.editor_session.read(cx).snapshot.clone();
        let sec_session = cx.new(|cx| EditorSession::new(snap, cx));
        let sec_view = cx.new(|_| EditorView::new(sec_session.clone(), 460.0));
        self.secondary_session = Some(sec_session);
        self.secondary_view = Some(sec_view);
        self.status_banner = "Opened Split View (live synced, independent carets)".into();
        cx.notify();
    }

    fn toggle_hide_interface(&mut self, cx: &mut Context<Self>) {
        if let Some(saved) = self.hidden_restore_stack.take() {
            self.show_library = saved.show_library;
            self.show_sheet_list = saved.show_sheet_list;
            self.show_toolbar = saved.show_toolbar;
            self.status_banner = "Restored interface layout".into();
        } else {
            self.hidden_restore_stack = Some(InterfaceVisibility {
                show_library: self.show_library,
                show_sheet_list: self.show_sheet_list,
                show_toolbar: self.show_toolbar,
                split_open: self.secondary_session.is_some(),
            });
            self.show_library = false;
            self.show_sheet_list = false;
            self.show_toolbar = false;
        }
        cx.notify();
    }

    fn toggle_export_preview(&mut self, cx: &mut Context<Self>) {
        if matches!(self.overlay, OverlayMode::ExportPreview { .. }) {
            self.overlay = OverlayMode::None;
            cx.notify();
            return;
        }
        self.open_export_preview_with(
            "Markdown",
            ExportStyleIr::manuscript(),
            PreviewPageLayout::Auto,
            cx,
        );
    }

    fn open_export_preview_with(
        &mut self,
        format: &str,
        style: ExportStyleIr,
        page_layout: PreviewPageLayout,
        cx: &mut Context<Self>,
    ) {
        let all_pairs = self.repo.load_all_active_sheets().unwrap_or_default();
        let all_sheets: Vec<SheetSnapshot> = all_pairs.into_iter().map(|(s, _)| s).collect();
        let glued = self.repo.list_all_glued_chains().unwrap_or_default();
        let plan = build_export_plan(
            std::slice::from_ref(&self.active_sheet_id),
            &all_sheets,
            &glued,
            ExportScope::SingleSheet,
            format,
            &style.id,
        );
        let ir = render_export_ir(plan, &all_sheets, style.mode.into());
        let content = if format == "HTML" {
            render_html(&ir, false, "Export").content
        } else if format == "Plain Text" {
            ir.plain_text
        } else {
            ir.markdown
        };
        self.overlay = OverlayMode::ExportPreview {
            format: format.to_string(),
            style_name: style.name,
            page_layout,
            content,
        };
        cx.notify();
    }

    fn handle_shell_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let ctrl = event.keystroke.modifiers.control;
        let alt = event.keystroke.modifiers.alt;
        let shift = event.keystroke.modifiers.shift;

        if key == "escape" && self.overlay != OverlayMode::None {
            self.overlay = OverlayMode::None;
            let focus = self.editor_session.read(cx).focus_handle.clone();
            window.focus(&focus, cx);
            cx.notify();
            return;
        }

        // Ctrl+Alt+3: Split Editor (UI03)
        if ctrl && alt && key == "3" {
            self.toggle_split_editor(cx);
            return;
        }
        // Ctrl+. : Hide Interface (UI01)
        if ctrl && key == "." {
            self.toggle_hide_interface(cx);
            return;
        }
        // Ctrl+Alt+L: Dark / Light Theme toggle (UI05)
        if ctrl && alt && key == "l" {
            self.dark_theme = !self.dark_theme;
            let dark = self.dark_theme;
            self.editor_view.update(cx, |v, cx| {
                v.dark_theme = dark;
                cx.notify();
            });
            if let Some(sec) = &self.secondary_view {
                sec.update(cx, |v, cx| {
                    v.dark_theme = dark;
                    cx.notify();
                });
            }
            self.status_banner = format!(
                "Theme: {} ({} shortcuts loaded)",
                if self.dark_theme { "Dark" } else { "Light" },
                self.keybindings.bindings.len()
            );
            cx.notify();
            return;
        }

        // Ctrl+1 / Ctrl+2 / Ctrl+3 pane toggles & focus (Section 6.2)
        if ctrl && key == "1" {
            self.show_library = !self.show_library;
            self.focus_pane = FocusPane::Library;
            self.save_state(self.editor_session.read(cx).selection.head.0);
            cx.notify();
            return;
        }
        if ctrl && key == "2" {
            self.show_sheet_list = !self.show_sheet_list;
            self.focus_pane = FocusPane::SheetList;
            self.save_state(self.editor_session.read(cx).selection.head.0);
            cx.notify();
            return;
        }
        if ctrl && key == "3" {
            self.focus_pane = FocusPane::Editor;
            let focus = self.editor_session.read(cx).focus_handle.clone();
            window.focus(&focus, cx);
            cx.notify();
            return;
        }
        if ctrl && key == "4" {
            self.show_dashboard = !self.show_dashboard;
            cx.notify();
            return;
        }
        if ctrl && shift {
            let tab = match key {
                "1" => Some(DashboardTab::Overview),
                "2" => Some(DashboardTab::Progress),
                "3" => Some(DashboardTab::Outline),
                "4" => Some(DashboardTab::Attachments),
                "5" => Some(DashboardTab::Annotations),
                "6" => Some(DashboardTab::Suggestions),
                _ => None,
            };
            if let Some(t) = tab {
                self.show_dashboard = true;
                self.dashboard_tab = t;
                cx.notify();
                return;
            }
        }
        if ctrl && key == "n" && !shift {
            self.create_new_sheet(cx);
            return;
        }
        if ctrl && shift && key == "b" {
            self.split_active_sheet(cx);
            return;
        }
        if ctrl && key == "o" {
            self.overlay = match self.overlay {
                OverlayMode::QuickOpen { .. } => OverlayMode::None,
                _ => OverlayMode::QuickOpen {
                    query: String::new(),
                },
            };
            cx.notify();
            return;
        }
        if ctrl && key == "f" {
            let snap = self.editor_session.read(cx).snapshot.clone();
            let hits = find_in_sheet(&snap, "雨", SearchOptions::default());
            self.overlay = OverlayMode::FindInSheet {
                query: "雨".into(),
                hit_count: hits.len(),
            };
            cx.notify();
            return;
        }
        if ctrl && key == "6" {
            self.open_export_preview_with(
                "Markdown",
                ExportStyleIr::manuscript(),
                PreviewPageLayout::Auto,
                cx,
            );
            return;
        }
        if ctrl && shift && key == "p" {
            self.toggle_export_preview(cx);
            return;
        }
        if ctrl
            && key == "s"
            && let Ok(ver) = self
                .store
                .create_version(&self.active_sheet_id, "manual", now_secs())
        {
            self.status_banner = format!("Saved version snapshot: {}", &ver[..12.min(ver.len())]);
            cx.notify();
        }
    }
    fn handle_shell_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((divider, start_x, start_val)) = self.resizing else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            self.resizing = None;
            return;
        }
        let dx = f32::from(event.position.x) - start_x;
        match divider {
            ActiveResizeDivider::Library => {
                self.library_width = (start_val + dx).clamp(140.0, 420.0);
            }
            ActiveResizeDivider::SheetList => {
                self.sheet_list_width = (start_val + dx).clamp(180.0, 480.0);
            }
            ActiveResizeDivider::SplitEditor => {
                let win_w = f32::from(window.viewport_size().width);
                let used = if self.show_library {
                    self.library_width
                } else {
                    0.0
                } + if self.show_sheet_list {
                    self.sheet_list_width
                } else {
                    0.0
                } + if self.show_dashboard {
                    self.dashboard_width
                } else {
                    0.0
                };
                let editor_total = (win_w - used).max(320.0);
                self.split_ratio = (start_val + dx / editor_total).clamp(0.2, 0.8);
            }
            ActiveResizeDivider::Dashboard => {
                self.dashboard_width = (start_val - dx).clamp(200.0, 480.0);
            }
        }
        cx.notify();
    }

    fn handle_shell_mouse_up(
        &mut self,
        _event: &MouseUpEvent,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        self.resizing = None;
    }
}

impl Render for WriterWorkspace {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active_gid = self.active_group_id.clone();
        let active_sid = self.active_sheet_id.clone();

        // Top toolbar / custom Wayland CSD titlebar (draggable via WindowControlArea::Drag + start_window_move)
        let toolbar = div()
            .id("writer-titlebar")
            .h(px(42.0))
            .px(px(14.0))
            .bg(rgb(0xf0efe9))
            .border_b_1()
            .border_color(rgb(0xd8d6ce))
            .flex()
            .items_center()
            .justify_between()
            .window_control_area(WindowControlArea::Drag)
            .on_mouse_down(MouseButton::Left, |_, window, _| {
                window.start_window_move();
            })
            .child(
                div()
                    .flex()
                    .gap(px(10.0))
                    .items_center()
                    .child(
                        div()
                            .id("btn-new-sheet")
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(4.0))
                            .bg(rgb(0xe5e3db))
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.create_new_sheet(cx);
                                }),
                            )
                            .child("+ New Sheet"),
                    )
                    .child(
                        div()
                            .id("btn-split-sheet")
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(4.0))
                            .bg(rgb(0xe5e3db))
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.split_active_sheet(cx);
                                }),
                            )
                            .child("Split Sheet"),
                    )
                    .child(
                        div()
                            .id("btn-insert-fn")
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(4.0))
                            .bg(rgb(0xe5e3db))
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.editor_session.update(cx, |s, cx| {
                                        s.insert_footnote();
                                        cx.notify();
                                    });
                                }),
                            )
                            .child("Footnote"),
                    )
                    .child(
                        div()
                            .id("btn-split-view")
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(4.0))
                            .bg(rgb(0xe5e3db))
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_split_editor(cx);
                                }),
                            )
                            .child("Split View"),
                    )
                    .child(
                        div()
                            .id("btn-export")
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(4.0))
                            .bg(rgb(0xe5e3db))
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_export_preview(cx);
                                }),
                            )
                            .child("Export"),
                    )
                    .child(
                        div()
                            .id("btn-dashboard")
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(4.0))
                            .bg(if self.show_dashboard {
                                rgb(0xdbeafe)
                            } else {
                                rgb(0xe5e3db)
                            })
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.show_dashboard = !this.show_dashboard;
                                    cx.notify();
                                }),
                            )
                            .child("Dashboard"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.0))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0x57606a))
                            .child(self.status_banner.clone()),
                    )
                    .child(
                        div()
                            .id("btn-win-close")
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(rgb(0xe5e3db))
                            .cursor_pointer()
                            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                cx.stop_propagation();
                                window.remove_window();
                            })
                            .child("✕"),
                    ),
            );

        // Main 3-pane row
        let mut panes = div().flex().flex_1().min_h_0().w_full();

        let hairline_color = if self.dark_theme {
            rgb(0x363b47)
        } else {
            rgb(0xe2e0d8)
        };

        if self.show_library {
            let mut lib_col = div()
                .id("pane-library-scroll")
                .w(px(self.library_width))
                .flex_shrink_0()
                .h_full()
                .min_h_0()
                .overflow_y_scroll()
                .bg(rgb(0xf4f3ee))
                .p(px(12.0))
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(div().text_xs().text_color(rgb(0x6e7781)).child("LIBRARY"));

            for g in &self.groups {
                let gid = g.id.clone();
                let is_active = gid == active_gid;
                lib_col = lib_col.child(
                    div()
                        .id(gpui_kit::ElementId::Name(format!("grp-{}", gid.0).into()))
                        .px(px(8.0))
                        .py(px(5.0))
                        .rounded(px(5.0))
                        .bg(if is_active {
                            rgb(0xdbeafe)
                        } else {
                            rgb(0xf4f3ee)
                        })
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| this.select_group(gid.clone(), cx)),
                        )
                        .child(format!("{} ({})", g.name, g.sheet_count)),
                );
            }
            panes = panes.child(lib_col).child(
                div()
                    .id("divider-library")
                    .w(px(5.0))
                    .flex_shrink_0()
                    .h_full()
                    .flex()
                    .justify_center()
                    .cursor_col_resize()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, ev: &gpui_kit::MouseDownEvent, _, _| {
                            this.resizing = Some((
                                ActiveResizeDivider::Library,
                                f32::from(ev.position.x),
                                this.library_width,
                            ));
                        }),
                    )
                    .child(div().w(px(1.0)).h_full().bg(hairline_color)),
            );
        }

        if self.show_sheet_list {
            let mut list_col = div()
                .id("pane-sheets-scroll")
                .w(px(self.sheet_list_width))
                .flex_shrink_0()
                .h_full()
                .min_h_0()
                .overflow_y_scroll()
                .bg(rgb(0xf8f7f3))
                .p(px(10.0))
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(0x6e7781))
                        .child(format!("SHEETS · {}", self.sheets.len())),
                );

            for s in &self.sheets {
                let sid = s.id.clone();
                let is_active = sid == active_sid;
                let glue_bar = if s.glued_chain_id.is_some() {
                    "┃ "
                } else {
                    ""
                };
                list_col = list_col.child(
                    div()
                        .id(gpui_kit::ElementId::Name(format!("sheet-{}", sid.0).into()))
                        .px(px(8.0))
                        .py(px(6.0))
                        .rounded(px(5.0))
                        .bg(if is_active {
                            rgb(0xe0ecff)
                        } else {
                            rgb(0xf8f7f3)
                        })
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| this.open_sheet(sid.clone(), cx)),
                        )
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(format!("{glue_bar}{}", s.title))
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(0x6e7781))
                                .child(format!("rev {} · {}", s.head_rev, s.preview)),
                        ),
                );
            }
            panes = panes.child(list_col).child(
                div()
                    .id("divider-sheets")
                    .w(px(5.0))
                    .flex_shrink_0()
                    .h_full()
                    .flex()
                    .justify_center()
                    .cursor_col_resize()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, ev: &gpui_kit::MouseDownEvent, _, _| {
                            this.resizing = Some((
                                ActiveResizeDivider::SheetList,
                                f32::from(ev.position.x),
                                this.sheet_list_width,
                            ));
                        }),
                    )
                    .child(div().w(px(1.0)).h_full().bg(hairline_color)),
            );
        }

        let multi_proj = project_multi_selection(&self.selected_sheets);
        let editor_bg = if self.dark_theme {
            rgb(0x1e222a)
        } else {
            rgb(0xfaf9f5)
        };

        let editor_area = if let Some(sec_view) = &self.secondary_view {
            let left_pct = self.split_ratio;
            let right_pct = 1.0 - self.split_ratio;
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .h_full()
                .bg(editor_bg)
                .child(
                    div()
                        .flex_grow(left_pct)
                        .flex_basis(px(0.0))
                        .min_w_0()
                        .min_h_0()
                        .h_full()
                        .child(self.editor_view.clone()),
                )
                .child(
                    div()
                        .id("divider-split-editor")
                        .w(px(5.0))
                        .flex_shrink_0()
                        .h_full()
                        .flex()
                        .justify_center()
                        .cursor_col_resize()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, ev: &gpui_kit::MouseDownEvent, _, cx| {
                                if ev.click_count >= 2 {
                                    this.split_ratio = 0.5;
                                    this.resizing = None;
                                    cx.notify();
                                } else {
                                    this.resizing = Some((
                                        ActiveResizeDivider::SplitEditor,
                                        f32::from(ev.position.x),
                                        this.split_ratio,
                                    ));
                                }
                            }),
                        )
                        .child(div().w(px(1.0)).h_full().bg(hairline_color)),
                )
                .child(
                    div()
                        .flex_grow(right_pct)
                        .flex_basis(px(0.0))
                        .min_w_0()
                        .min_h_0()
                        .h_full()
                        .child(sec_view.clone()),
                )
        } else {
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .h_full()
                .bg(editor_bg)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .h_full()
                        .child(self.editor_view.clone()),
                )
        };
        panes = panes.child(editor_area);

        if self.show_dashboard {
            let (snap, sel) = {
                let s = self.editor_session.read(cx);
                (s.snapshot.clone(), s.selection)
            };
            let kws = self
                .repo
                .keywords_for_sheet(&self.active_sheet_id)
                .unwrap_or_default();
            let ws_entity = cx.entity().clone();
            panes = panes
                .child(
                    div()
                        .id("divider-dashboard")
                        .w(px(5.0))
                        .flex_shrink_0()
                        .h_full()
                        .flex()
                        .justify_center()
                        .cursor_col_resize()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, ev: &gpui_kit::MouseDownEvent, _, _| {
                                this.resizing = Some((
                                    ActiveResizeDivider::Dashboard,
                                    f32::from(ev.position.x),
                                    this.dashboard_width,
                                ));
                            }),
                        )
                        .child(div().w(px(1.0)).h_full().bg(hairline_color)),
                )
                .child(
                    div()
                        .w(px(self.dashboard_width))
                        .flex_shrink_0()
                        .h_full()
                        .child(render_dashboard_panel(
                            DashboardProps {
                                active_tab: self.dashboard_tab,
                                snapshot: &snap,
                                selection: sel,
                                keywords: &kws,
                                suggestions: &[],
                                dark_theme: self.dark_theme,
                            },
                            move |tab, _w, cx| {
                                ws_entity.update(cx, |ws, cx| {
                                    ws.dashboard_tab = tab;
                                    cx.notify();
                                });
                            },
                        )),
                );
        }

        let mut root = div()
            .id("writer-workspace-shell")
            .track_focus(&self.shell_focus)
            .on_key_down(cx.listener(Self::handle_shell_key_down))
            .on_mouse_move(cx.listener(Self::handle_shell_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::handle_shell_mouse_up))
            .flex()
            .flex_col()
            .size_full()
            .text_color(if self.dark_theme {
                rgb(0xe6edf3)
            } else {
                rgb(0x1f2328)
            });

        if self.show_toolbar {
            root = root.child(toolbar);
        }
        if let Some(banner) = multi_proj.banner {
            root = root.child(
                div()
                    .px(px(12.0))
                    .py(px(4.0))
                    .bg(rgb(0xdbeafe))
                    .text_xs()
                    .child(banner),
            );
        }
        root = root.child(panes);

        // Modal / bottom overlay for QuickOpen, Find, or ExportPreview
        match &self.overlay {
            OverlayMode::None => {}
            OverlayMode::QuickOpen { query } => {
                let all_pairs = self.repo.load_all_active_sheets().unwrap_or_default();
                let candidates = rank_quick_open(&all_pairs, query);
                let mut box_el = div()
                    .p(px(12.0))
                    .bg(rgb(0xffffff))
                    .border_t_1()
                    .border_color(rgb(0x3b82f6))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(format!(
                        "Quick Open (Esc to close) · {} matches",
                        candidates.len()
                    ));
                for c in candidates.into_iter().take(6) {
                    let sid = c.sheet_id.clone();
                    box_el = box_el.child(
                        div()
                            .id(gpui_kit::ElementId::Name(format!("qo-{}", sid.0).into()))
                            .px(px(6.0))
                            .py(px(3.0))
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.overlay = OverlayMode::None;
                                    this.open_sheet(sid.clone(), cx);
                                }),
                            )
                            .child(format!("[{}] {}", c.group_name, c.title)),
                    );
                }
                root = root.child(box_el);
            }
            OverlayMode::FindInSheet { query, hit_count } => {
                root = root.child(
                    div()
                        .p(px(10.0))
                        .bg(rgb(0xfffbeb))
                        .border_t_1()
                        .border_color(rgb(0xd97706))
                        .child(format!(
                            "Find in Sheet: \"{query}\" · {hit_count} matches (incl. footnotes) · Esc to close"
                        )),
                );
            }
            OverlayMode::ExportPreview {
                format,
                style_name,
                page_layout,
                content,
            } => {
                let layout_label = match page_layout {
                    PreviewPageLayout::Auto => "Auto",
                    PreviewPageLayout::SinglePage => "Single Page",
                    PreviewPageLayout::TwoPageSpread => "Two-Page Spread",
                };
                root = root.child(
                    div()
                        .id("export-preview-scroll")
                        .max_h(px(260.0))
                        .overflow_y_scroll()
                        .p(px(12.0))
                        .bg(rgb(0xf6f8fa))
                        .border_t_1()
                        .border_color(rgb(0x8b949e))
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(format!(
                                    "Export Preview · {format} · Style: {style_name} · Layout: {layout_label} (Esc to close)"
                                ))
                                .child(
                                    div()
                                        .flex()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .id("exp-fmt-md")
                                                .px(px(6.0))
                                                .py(px(2.0))
                                                .rounded(px(4.0))
                                                .bg(rgb(0xe5e3db))
                                                .cursor_pointer()
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, _, cx| {
                                                        this.open_export_preview_with(
                                                            "Markdown",
                                                            ExportStyleIr::manuscript(),
                                                            PreviewPageLayout::Auto,
                                                            cx,
                                                        );
                                                    }),
                                                )
                                                .child("Markdown"),
                                        )
                                        .child(
                                            div()
                                                .id("exp-fmt-html")
                                                .px(px(6.0))
                                                .py(px(2.0))
                                                .rounded(px(4.0))
                                                .bg(rgb(0xe5e3db))
                                                .cursor_pointer()
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, _, cx| {
                                                        this.open_export_preview_with(
                                                            "HTML",
                                                            ExportStyleIr::book(),
                                                            PreviewPageLayout::SinglePage,
                                                            cx,
                                                        );
                                                    }),
                                                )
                                                .child("HTML · Book"),
                                        )
                                        .child(
                                            div()
                                                .id("exp-fmt-rev")
                                                .px(px(6.0))
                                                .py(px(2.0))
                                                .rounded(px(4.0))
                                                .bg(rgb(0xe5e3db))
                                                .cursor_pointer()
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, _, cx| {
                                                        this.open_export_preview_with(
                                                            "Markdown",
                                                            ExportStyleIr::revision(),
                                                            PreviewPageLayout::TwoPageSpread,
                                                            cx,
                                                        );
                                                    }),
                                                )
                                                .child("Revision"),
                                        ),
                                ),
                        )
                        .child(content.clone()),
                );
            }
        }

        root
    }
}

fn data_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME")
        && !xdg.is_empty()
    {
        return PathBuf::from(xdg).join("writer");
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join(".local/share/writer");
    }
    PathBuf::from("./writer-data")
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn seed_initial_sheet(store: &WriterStore, group_id: &GroupId) -> SheetSnapshot {
    let demo_id = SheetId("demo-m03".into());
    let text = "# 雨天手记\n## 清晨靠岸\n中A🙂尾：雨(fn)停之后，**清晨的船**靠了岸，海风里带着 _微凉的盐味_ 与 ::柔和的光::。\n> 引用一段航行日志，以及 `inline_code`、[内部链接] 与 ++内部评论++。\n第二段用于测试鼠标按住拖拽选择文字、中文 Fcitx5 输入、拆张胶合与重启恢复。";
    let fn_start = text.find("(fn)").expect("demo marker");
    let mut snap = SheetSnapshot::new(demo_id, group_id.clone(), text);
    snap.objects.push(InlineObject {
        id: ObjectId("fn-demo-1".into()),
        start: ByteOffset(fn_start),
        end: ByteOffset(fn_start + 4),
        kind: ObjectKind::Footnote {
            body: SubDocument::new("清晨港口记录"),
        },
    });
    let _ = store.create_sheet(snap.clone(), now_secs());
    snap
}

fn handle_cli_args(store: &WriterStore, repo: &LibraryRepository) -> Option<i32> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let first = args.first()?.as_str();
    match first {
        "--help" | "-h" => {
            println!("writer — Offline Linux Writing App (GPUI + Rust)");
            println!("Usage:");
            println!("  writer                             Launch desktop GUI");
            println!(
                "  writer new-sheet [--group ID]      Create a new sheet reading body from stdin"
            );
            println!(
                "  writer list-sheets [--group ID]    List sheets in a group (default: inbox)"
            );
            println!("  writer export <SHEET_ID>           Export a sheet as Markdown to stdout");
            println!(
                "  writer open <writer-local://...>   Validate and print local deep-link target"
            );
            Some(0)
        }
        "new-sheet" => {
            use std::io::Read;
            let group_id = args
                .windows(2)
                .find(|w| w[0] == "--group")
                .map(|w| GroupId(w[1].clone()))
                .unwrap_or_else(|| GroupId("inbox".into()));
            let mut body = String::new();
            let _ = std::io::stdin().read_to_string(&mut body);
            let sid = SheetId::generate();
            let snap = SheetSnapshot::new(sid.clone(), group_id, &body);
            match store.create_sheet(snap, now_secs()) {
                Ok(_) => {
                    println!("{}", sid.0);
                    Some(0)
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    Some(1)
                }
            }
        }
        "list-sheets" => {
            let group_id = args
                .windows(2)
                .find(|w| w[0] == "--group")
                .map(|w| GroupId(w[1].clone()))
                .unwrap_or_else(|| GroupId("inbox".into()));
            match repo.list_sheets_in_group(&group_id) {
                Ok(list) => {
                    for s in list {
                        println!("{}\t{}", s.id.0, s.title);
                    }
                    Some(0)
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    Some(1)
                }
            }
        }
        "export" => {
            let Some(sid) = args.get(1) else {
                eprintln!("usage: writer export <SHEET_ID>");
                return Some(2);
            };
            let target_id = SheetId(sid.clone());
            let all_pairs = repo.load_all_active_sheets().unwrap_or_default();
            let all_sheets: Vec<SheetSnapshot> = all_pairs.into_iter().map(|(s, _)| s).collect();
            let glued = repo.list_all_glued_chains().unwrap_or_default();
            let plan = build_export_plan(
                &[target_id],
                &all_sheets,
                &glued,
                ExportScope::SingleSheet,
                "markdown",
                "manuscript",
            );
            let ir = render_export_ir(plan, &all_sheets, writer_io::ExportMode::Final);
            println!("{}", ir.markdown);
            Some(0)
        }
        "open" => {
            let Some(uri) = args.get(1) else {
                eprintln!("usage: writer open <writer-local://sheet/<id> | group/<id>>");
                return Some(2);
            };
            match writer_store::sync_privacy::parse_deep_link(uri) {
                Some(target) => {
                    println!("{target:?}");
                    Some(0)
                }
                None => {
                    eprintln!("rejected invalid or unsafe deep-link: {uri}");
                    Some(1)
                }
            }
        }
        _ => None,
    }
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let session_type = std::env::var("XDG_SESSION_TYPE").unwrap_or_else(|_| "unknown".into());
    let wayland = std::env::var("WAYLAND_DISPLAY").unwrap_or_default();
    let x11 = std::env::var("DISPLAY").unwrap_or_default();
    let root = data_dir();

    let store = Arc::new(WriterStore::open(&root).expect("open writer SQLite store"));
    let repo = LibraryRepository::new(store.db_path());

    if let Some(code) = handle_cli_args(&store, &repo) {
        std::process::exit(code);
    }

    tracing::info!(
        "starting writer | session={session_type} wayland={wayland} display={x11} data={}",
        root.display()
    );

    gpui_kit::application().run(move |cx| {
        gpui_kit::init(cx);
        let bounds = Bounds::centered(None, size(px(1280.0), px(800.0)), cx);
        let window_opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..Default::default()
        };

        let store_ref = store.clone();
        gpui_kit::open_window(window_opts, cx, move |_window, cx| {
            cx.new(|cx| WriterWorkspace::new(store_ref.clone(), repo, cx))
        })
        .detach();
    });
}
