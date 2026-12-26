//! Sanxiu · 散修 — Linux workspace for learning and writing (GPUI + Rust)
//! Features:
//! - Full Library sidebar (All, Last 7 Days, Favorites, Projects, Notes, Trash) + New Group / Project
//! - Sheet List with Sort modes, Multi-select, Glued chains, Favorite/Trash/Put Back actions
//! - Centered Markdown XL Editor with IME, Clipboard, Drag-select, Split View & Markup Bar
//! - Real interactive Find & Replace (`Ctrl+F`) and Quick Open (`Ctrl+O`) using GPUI Kit `Input`
//! - Note sidebar (`Ctrl+4`) with outline, annotations, elements, tags and counts
//! - Export Preview & Save to Disk (Markdown / Text / HTML / RTF / EPUB 3) + library backups
mod agent;
mod attachments;
mod brand;
mod build_info;
mod capture;
mod cli;
mod commands;
mod delivery;
mod fonts;
mod history;
mod library_view;
mod mac;
mod markdown;
#[cfg(feature = "frame-metrics")]
mod metrics_probe;
mod navigation;
mod note_links;
mod recent;
mod recovery;
mod saving;
mod shortcuts;
mod sync;
mod toolbar;
mod updater_ui;
use toolbar::Pane;
mod dashboard;
mod diagnostics;
mod find;
mod preferences_view;
mod projects;
mod startup;
mod vault;
use gpui_kit::{
    AppContext, Bounds, ClipboardItem, Context, Entity, FocusHandle, Focusable, KeyDownEvent,
    MouseButton, MouseMoveEvent, MouseUpEvent, Render, ResizeEdge, Window, WindowBounds,
    WindowControlArea, WindowOptions,
    component::{
        input::{Input, InputState},
        scroll::ScrollableElement,
    },
    div,
    prelude::*,
    px, rgb, size,
};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use sanxiu_core::CommandId as Cmd;
use sanxiu_core::{
    ByteOffset, EditTransaction, FolderId, InlineObject, MatchField, ObjectId, ObjectKind,
    SearchOptions, Selection, NoteId, NoteSnapshot, SortMode, find_in_note,
    project_multi_selection,
};
use sanxiu_export::{
    ExportMode, ExportScope, build_export_plan,
    external_folder::{ExternalFolderMount, ExternalSyncEvent},
    html_rtf::{render_html_with_style, render_rtf},
    publish::write_epub3,
    render_export_ir,
    styles::{ExportStyleIr, parse_ulss},
};
use sanxiu_store::library::SearchScope;
use sanxiu_store::{
    library::{FolderNode, LibraryRepository, NoteSummary, WorkspaceState},
    preferences::{ThemeMode, WriterPreferences, resolve_active_vault_dir, save_active_vault_dir},
    writer_queue::WriterStore,
};
use sanxiu_ui::shortcuts as keys;
use sanxiu_ui::theme::metrics;
use sanxiu_ui::{
    code_highlight::{installed_cjk_fonts, installed_code_fonts, installed_latin_fonts},
    dashboard::{DashboardAction, DashboardProps, SidebarSection, render_dashboard_panel},
    editor_element::EditorView,
    editor_session::{DraftResolved, EditorSession},
    split_view::InterfaceVisibility,
    theme::WriterTheme,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveResizeDivider {
    Library,
    NoteList,
    SplitEditor,
    Dashboard,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LibraryFilterView {
    All,
    Last7Days,
    Favorites,
    Trash,
    Group(FolderId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditorPaneSide {
    Primary,
    Secondary,
}

#[cfg(test)]
use sanxiu_core::SubDocument;

#[derive(Debug, Clone, PartialEq, Eq)]
enum ContextMenuTarget {
    Group(FolderId),
    Sheet { id: NoteId, trashed: bool },
    Editor(EditorPaneSide),
    Trash,
}

#[derive(Debug, Clone)]
struct ContextMenuState {
    position: gpui_kit::Point<gpui_kit::Pixels>,
    target: ContextMenuTarget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OverlayMode {
    None,
    QuickOpen,
    Palette,
    FindReplace,
    ExportDialog,
    LibraryBackups,
    Capture,
    NoteRelations,
    Recent,
    MarkdownFolder,
    NewProjectDialog,
    ExternalFolderDialog,
    PreferencesDialog,
    UpdateDialog,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrefsTab {
    General,
    Shortcuts,
    FontsTheme,
    Markdown,
    Sync,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FontPickerSlot {
    Cjk,
    Latin,
    Code,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExportFormatKind {
    Markdown,
    PlainText,
    Html,
    Rtf,
    Epub3,
}

impl ExportFormatKind {
    fn label(self) -> &'static str {
        match self {
            Self::Markdown => "Markdown",
            Self::PlainText => "Plain Text",
            Self::Html => "HTML",
            Self::Rtf => "RTF",
            Self::Epub3 => "EPUB 3",
        }
    }

    fn preference_key(self) -> &'static str {
        match self {
            Self::Markdown => "markdown",
            _ => self.ext(),
        }
    }

    fn ext(self) -> &'static str {
        match self {
            Self::Markdown => "md",
            Self::PlainText => "txt",
            Self::Html => "html",
            Self::Rtf => "rtf",
            Self::Epub3 => "epub",
        }
    }
}

struct WriterWorkspace {
    generation: u64,
    trace: diagnostics::Trace,
    barrier_seq: u64,
    saves: saving::Saves,
    search: find::SearchState,
    dashboard: dashboard::Dashboard,
    waiting_for_save: bool,
    changed_sheets: HashSet<NoteId>,
    secondary_id: Option<NoteId>,
    applied_prefs: Option<WriterPreferences>,
    navigation: navigation::Navigation,
    delivery: delivery::Delivery,
    list: library_view::NoteList,
    ui: toolbar::Chrome,
    keyword_undo: Option<(NoteId, String, bool)>,
    attachments: attachments::Attachments,
    capture: capture::Panel,
    note_links: note_links::State,
    recent_panel: recent::Panel,
    markdown_panel: markdown::Panel,
    project_layouts: HashMap<FolderId, sanxiu_store::m04_ops::ProjectLayout>,
    prior_focus: Option<FocusHandle>,

    sync: sync::Panel,
    updater: updater_ui::State,

    store: Arc<WriterStore>,
    repo: LibraryRepository,
    data_root: PathBuf,
    groups: Vec<FolderNode>,
    projects: Vec<FolderNode>,
    sheets: Vec<NoteSummary>,
    library_view: LibraryFilterView,
    active_group_id: FolderId,
    active_sheet_id: Option<NoteId>,
    active_editor_pane: EditorPaneSide,
    sort_mode: SortMode,
    editor_session: Entity<EditorSession>,
    editor_view: Entity<EditorView>,
    secondary_session: Option<Entity<EditorSession>>,
    secondary_view: Option<Entity<EditorView>>,
    selected_sheets: Vec<NoteId>,
    shell_focus: FocusHandle,
    show_library: bool,
    show_sheet_list: bool,
    show_dashboard: bool,
    library_width: f32,
    sheet_list_width: f32,
    dashboard_width: f32,
    split_ratio: f32,
    resizing: Option<(ActiveResizeDivider, f32, f32)>,
    sheet_filter_input: Entity<InputState>,
    show_sheet_filter: bool,
    show_toolbar: bool,
    hidden_restore_stack: Option<InterfaceVisibility>,
    dark_theme: bool,
    overlay: OverlayMode,
    // Real interactive GPUI Kit InputState controls
    quick_open_input: Entity<InputState>,
    find_input: Entity<InputState>,
    replace_input: Entity<InputState>,
    rename_input: Entity<InputState>,
    renaming_group: Option<FolderId>,
    collapsed_groups: std::collections::HashSet<FolderId>,
    context_menu: Option<ContextMenuState>,
    find_hit_index: Option<usize>,
    find_show_replace: bool,
    quick_open_selected: usize,
    nav_history: Vec<NoteId>,
    nav_history_index: usize,
    saved_hide_dashboard: bool,
    // Export dialog & custom ULSS style state
    export_format: ExportFormatKind,
    export_style_idx: usize,
    export_show_ulss_editor: bool,
    custom_ulss_input: Entity<InputState>,
    custom_style_override: Option<ExportStyleIr>,
    // Project management UI state
    expanded_projects: std::collections::HashSet<FolderId>,
    project_name_input: Entity<InputState>,
    // External Folder sync UI state (I07)
    external_folder_input: Entity<InputState>,
    external_mount: Option<ExternalFolderMount>,
    external_mount_path: Option<PathBuf>,
    external_files: Vec<PathBuf>,
    external_sync_status: String,
    project_ui: projects::ProjectUi,
    // Vault-scoped Preferences (`<vault>/preferences.json`)
    prefs: WriterPreferences,
    prefs_tab: PrefsTab,
    prefs_scroll: gpui_kit::ScrollHandle,
    shortcuts: shortcuts::Panel,
    palette: shortcuts::Palette,
    open_font_picker: Option<FontPickerSlot>,
    font_search_input: Entity<InputState>,
    vault_path_input: Entity<InputState>,
    prefs_notice: String,
    confirm_shared_vault: Option<PathBuf>,
    /// Debounced background task that refreshes sidebar summaries & workspace state after rapid typing pauses.
    sidebar_sync_task: Option<gpui_kit::Task<()>>,
    /// B08: Persistent durability error banner (never overwritten by transient status messages).
    save_error: Option<String>,
    status_banner: String,
}

impl WriterWorkspace {
    fn new(
        store: Arc<WriterStore>,
        repo: LibraryRepository,
        data_root: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let seed = store.is_new_library();
        Self::from_store(store, repo, data_root, seed, window, cx)
    }

    fn from_store(
        store: Arc<WriterStore>,
        repo: LibraryRepository,
        data_root: PathBuf,
        seed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        if !store.is_read_only() {
            let cutoff = now_secs().saturating_sub(30 * 86_400);
            let _ = store.expire_trash(cutoff);
            let _ = sanxiu_sync::purge_legacy_demo_conflicts(&store);
            let _ = store.compact_now();
        }
        let (saved, extras) = repo.load_workspace_with_extras().unwrap_or_default();
        let groups = repo.list_groups().unwrap_or_default();
        let projects = repo.list_projects().unwrap_or_default();
        let active_group_id = if groups.iter().any(|g| g.id == saved.active_group_id) {
            saved.active_group_id
        } else {
            FolderId("inbox".into())
        };

        let sheets = repo
            .list_sheets_in_group(&active_group_id)
            .unwrap_or_default();
        let _ = seed;

        let mut active_sheet_id: Option<NoteId> = saved
            .active_sheet_id
            .filter(|id| sheets.iter().any(|s| &s.id == id))
            .or_else(|| sheets.first().map(|s| s.id.clone()));

        let mut initial_error = String::new();
        let initial_snap = active_sheet_id
            .as_ref()
            .and_then(|id| match store.load_sheet(id) {
                Ok(snap) => Some(snap),
                Err(e) => {
                    initial_error = format!("Cannot open saved note · {e}");
                    None
                }
            })
            .unwrap_or_else(|| {
                active_sheet_id = None;
                NoteSnapshot::new(
                    NoteId("empty-placeholder".into()),
                    active_group_id.clone(),
                    "",
                )
            });

        let editor_session = cx.new(|cx| {
            let mut s = EditorSession::new(initial_snap, cx);
            s.clipboard_scope = data_root.to_string_lossy().into_owned();
            let selection = extras
                .as_ref()
                .and_then(|saved| saved.anchors.get(&s.snapshot.id))
                .copied()
                .unwrap_or_else(|| Selection::caret(ByteOffset(saved.caret_byte)));
            s.set_selection(selection);
            s
        });
        let editor_view = cx.new(|cx| {
            EditorView::new_observing(editor_session.clone(), metrics::EDITOR_BODY_WIDTH_PX, cx)
        });
        editor_view.update(cx, |view, _| {
            view.asset_root = Some(store.assets().root().to_path_buf());
        });
        Self::install_note_links(&editor_view, EditorPaneSide::Primary, cx);
        cx.subscribe(&editor_session, Self::request_drop).detach();

        let quick_open_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Type title or text to Quick Open...")
        });
        let find_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Find in current note..."));
        let replace_input = cx.new(|cx| InputState::new(window, cx).placeholder("Replace with..."));
        let rename_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Enter new group name..."));
        let sheet_filter_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter notes in group..."));
        let project_name_input = cx
            .new(|cx| InputState::new(window, cx).placeholder("Project name, e.g. Circuit design"));
        let external_folder_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Absolute folder path (e.g. /home/user/notes)...")
        });
        let custom_ulss_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("ULSS e.g. defaults { font-size: 11pt; line-height: 1.6; }")
        });
        let vault_path_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx)
                .placeholder("Vault directory path (e.g. /home/user/MyVault)");
            st.set_value(data_root.display().to_string(), window, cx);
            st
        });
        let font_search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter installed fonts..."));
        let prefs = WriterPreferences::load_from_vault(&data_root);
        // Ensure `<vault>/preferences.json` exists on disk so the user can inspect/backup it right away
        if !store.is_read_only() && !WriterPreferences::file_path(&data_root).exists() {
            let _ = prefs.save_to_vault(&data_root);
        }

        cx.subscribe(&editor_session, Self::paste_images).detach();
        cx.subscribe(&editor_session, Self::draft_resolved).detach();
        cx.observe(&editor_session, Self::observe_edits).detach();
        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |w, cx| {
            weak.update(cx, |s, cx| s.close_window(w, cx)).is_err()
        });
        // Wire seamless Continuous Group Stream click/boundary activation from EditorView
        let weak_ws = cx.entity().downgrade();
        let editor_id = editor_session.entity_id();
        editor_view.update(cx, |ev, _| {
            ev.set_on_activate_sheet(move |target_id, caret_at_end, window, app| {
                let _ = weak_ws.update(app, |ws, cx| {
                    if ws.editor_session.entity_id() != editor_id {
                        return;
                    }
                    ws.activate_stream_sheet(target_id, caret_at_end, window, cx);
                });
            });
        });

        let mut ws = Self {
            attachments: Default::default(),
            capture: Default::default(),
            note_links: Default::default(),
            recent_panel: Default::default(),
            markdown_panel: Default::default(),
            generation: 0,
            trace: Default::default(),
            barrier_seq: 0,
            saves: Default::default(),
            waiting_for_save: false,
            changed_sheets: HashSet::new(),
            secondary_id: None,
            applied_prefs: None,
            navigation: Default::default(),
            delivery: Default::default(),
            list: Default::default(),
            ui: toolbar::Chrome::new(cx),
            search: Default::default(),
            dashboard: dashboard::Dashboard::new(window, cx),
            keyword_undo: None,
            project_layouts: HashMap::new(),
            prior_focus: None,
            sync: sync::Panel::new(&data_root, window, cx),
            updater: updater_ui::State::new(),
            store,
            repo,
            data_root,
            groups,
            projects,
            sheets,
            library_view: LibraryFilterView::Group(active_group_id.clone()),
            active_group_id,
            active_sheet_id: active_sheet_id.clone(),
            active_editor_pane: EditorPaneSide::Primary,
            sort_mode: SortMode::Manual,
            editor_session,
            editor_view,
            secondary_session: None,
            secondary_view: None,
            selected_sheets: active_sheet_id.clone().into_iter().collect(),
            shell_focus: cx.focus_handle(),
            show_library: saved.show_library,
            show_sheet_list: saved.show_sheet_list,
            show_dashboard: false,
            library_width: sanxiu_ui::theme::metrics::LIBRARY_DEFAULT_WIDTH_PX,
            sheet_list_width: sanxiu_ui::theme::metrics::SHEET_LIST_DEFAULT_WIDTH_PX,
            dashboard_width: sanxiu_ui::theme::metrics::DASHBOARD_DEFAULT_WIDTH_PX,
            split_ratio: 0.5,
            resizing: None,
            sheet_filter_input,
            show_sheet_filter: false,
            show_toolbar: true,
            hidden_restore_stack: None,
            dark_theme: false,
            overlay: OverlayMode::None,
            quick_open_input,
            find_input,
            replace_input,
            rename_input,
            renaming_group: None,
            collapsed_groups: std::collections::HashSet::new(),
            context_menu: None,
            find_hit_index: None,
            find_show_replace: false,
            quick_open_selected: 0,
            nav_history: active_sheet_id.clone().into_iter().collect(),
            nav_history_index: 0,
            saved_hide_dashboard: false,
            export_format: ExportFormatKind::Markdown,
            export_style_idx: 0,
            export_show_ulss_editor: false,
            custom_ulss_input,
            custom_style_override: None,
            expanded_projects: std::collections::HashSet::new(),
            project_name_input,
            external_folder_input,
            external_mount: None,
            external_mount_path: None,
            external_files: Vec::new(),
            external_sync_status: String::new(),
            project_ui: Default::default(),
            prefs: prefs.clone(),
            prefs_tab: PrefsTab::General,
            prefs_scroll: Default::default(),
            shortcuts: shortcuts::Panel::new(window, cx),
            palette: shortcuts::Palette::new(window, cx),
            open_font_picker: None,
            font_search_input,
            vault_path_input,
            prefs_notice: String::new(),
            confirm_shared_vault: None,
            sidebar_sync_task: None,
            save_error: None,
            status_banner: initial_error,
        };
        if let Some(extra) = extras {
            ws.restore_layout(extra, cx);
        } else if let Some(id) = ws.active_sheet_id.clone() {
            ws.remember_opened(&id);
        }
        ws.init_search(cx);
        let mut continuous = prefs.continuous_mode;
        cx.observe(&ws.editor_view, move |s, view, cx| {
            if s.editor_view == view && continuous != view.read(cx).continuous_mode {
                continuous = view.read(cx).continuous_mode;
                s.sync_continuous_stream(cx);
            }
        })
        .detach();
        ws.rebuild_project_layouts();
        ws.sort_mode = ws
            .groups
            .iter()
            .find(|g| g.id == ws.active_group_id)
            .map_or(SortMode::Manual, |g| SortMode::from_db_str(&g.sort_mode));
        ws.resort();
        ws.apply_preferences_to_ui(false, cx);
        ws.localize_window(window, cx);
        ws.sync_continuous_stream(cx);
        ws.start_sync_timer(window, cx);
        ws.start_capture_timer(window, cx);
        ws.start_update_check_timer(cx);
        ws.reveal_selection();
        if ws.active_sheet_id.is_some() {
            ws.focus_editor(window, cx);
        } else {
            window.focus(&ws.shell_focus, cx);
        }
        ws
    }

    /// Shared disclosure chevron button for collapsible groups and projects.
    pub(crate) fn disclosure_toggle(
        element_id: String,
        expanded: bool,
        aria_label: String,
        on_active_row: bool,
        theme: sanxiu_ui::theme::WriterTheme,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        let icon_color = if on_active_row {
            theme.active_selection_fg.opacity(0.9)
        } else {
            theme.fg_secondary
        };
        let hover_bg = if on_active_row {
            theme.active_selection_fg.opacity(0.16)
        } else {
            theme.bg_button_hover
        };
        let hover_fg = if on_active_row {
            theme.active_selection_fg
        } else {
            theme.fg_primary
        };
        let active_bg = if on_active_row {
            theme.active_selection_fg.opacity(0.26)
        } else {
            theme.bg_button
        };
        let group_name: gpui_kit::SharedString = format!("disc-{element_id}").into();
        div()
            .id(gpui_kit::ElementId::Name(element_id.into()))
            .group(group_name.clone())
            .role(gpui_kit::Role::Button)
            .aria_expanded(expanded)
            .aria_label(aria_label)
            .w(px(22.0))
            .h(px(22.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(5.0))
            .cursor_pointer()
            .text_color(icon_color)
            .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
            .active(move |s| s.bg(active_bg))
            .child(
                gpui_kit::svg()
                    .path(if expanded {
                        "icons/chevron-down.svg"
                    } else {
                        "icons/chevron-right.svg"
                    })
                    .size(px(14.0))
                    .text_color(icon_color)
                    .group_hover(group_name, move |s| s.text_color(hover_fg)),
            )
    }

    /// Reserve the same horizontal slot as a disclosure button on leaf rows.
    /// This keeps every sibling label aligned instead of letting leaves drift left.
    pub(crate) fn disclosure_spacer() -> gpui_kit::Div {
        div().w(px(22.0)).h(px(22.0)).flex_shrink_0()
    }

    fn refresh_lists(&mut self) {
        self.groups = self.repo.list_groups().unwrap_or_default();
        self.projects = self.repo.list_projects().unwrap_or_default();
        let now = now_secs();
        let list = match &self.library_view {
            LibraryFilterView::All => self.repo.list_all_sheet_summaries().unwrap_or_default(),
            LibraryFilterView::Last7Days => self
                .repo
                .list_all_sheet_summaries()
                .unwrap_or_default()
                .into_iter()
                .filter(|s| s.updated_at >= now - 7 * 86_400)
                .collect(),
            LibraryFilterView::Favorites => self
                .repo
                .list_all_sheet_summaries()
                .unwrap_or_default()
                .into_iter()
                .filter(|s| s.favorite)
                .collect(),
            LibraryFilterView::Trash => self.repo.list_trashed_sheets().unwrap_or_default(),
            LibraryFilterView::Group(gid) => {
                // A group context-menu action can change the destination without
                // selecting it first. Always use that group's own saved ordering.
                self.sort_mode = self
                    .groups
                    .iter()
                    .find(|g| &g.id == gid)
                    .map_or(SortMode::Manual, |g| SortMode::from_db_str(&g.sort_mode));
                self.repo.list_sheets_in_group(gid).unwrap_or_default()
            }
        };

        self.sheets = list;
        self.rebuild_project_layouts();
        self.list.invalidate();
        self.resort();
    }

    fn resort(&mut self) {
        let list = &mut self.sheets;
        match self.sort_mode {
            SortMode::Manual => {}
            SortMode::Title { reversed } => {
                list.sort_by(|a, b| {
                    let ord = a.title.to_lowercase().cmp(&b.title.to_lowercase());
                    if reversed { ord.reverse() } else { ord }
                });
            }
            SortMode::CreatedAt { reversed } => {
                list.sort_by(|a, b| {
                    let ord = a.created_at.cmp(&b.created_at);
                    if reversed { ord.reverse() } else { ord }
                });
            }
            SortMode::UpdatedAt { reversed } => {
                list.sort_by(|a, b| {
                    let ord = a.updated_at.cmp(&b.updated_at);
                    if reversed { ord.reverse() } else { ord }
                });
            }
        }
        // The repository already partitions manual order. Keep the same
        // boundary for every other sort, independent of its direction.
        if matches!(self.library_view, LibraryFilterView::Group(_))
            && self.sort_mode != SortMode::Manual
        {
            list.sort_by_key(|row| !row.pinned);
        }
        if self.selected_sheets.len() > 1 {
            let selected = self.selected_sheets.drain(..).collect::<HashSet<_>>();
            self.selected_sheets = list
                .iter()
                .filter(|r| selected.contains(&r.id))
                .map(|r| r.id.clone())
                .collect();
        }
    }

    fn save_state(&self, cx: &Context<Self>) {
        let caret_byte = self.editor_session.read(cx).selection.head.0;
        let state = WorkspaceState {
            active_group_id: self.active_group_id.clone(),
            active_sheet_id: self.active_sheet_id.clone(),
            caret_byte,
            show_library: self
                .hidden_restore_stack
                .as_ref()
                .map_or(self.show_library, |s| s.show_library),
            show_sheet_list: self
                .hidden_restore_stack
                .as_ref()
                .map_or(self.show_sheet_list, |s| s.show_sheet_list),
        };
        if !self.store.is_read_only()
            && let Err(e) = self
                .store
                .enqueue_workspace(state, self.layout_snapshot(cx))
        {
            tracing::warn!(error=?std::mem::discriminant(&e),"workspace queue unavailable");
        }
    }

    fn clear_active_sheet(&mut self, cx: &mut Context<Self>) {
        self.active_sheet_id = None;
        self.active_editor_pane = EditorPaneSide::Primary;
        self.selected_sheets.clear();
        let placeholder = NoteSnapshot::new(
            NoteId("empty-placeholder".into()),
            self.active_group_id.clone(),
            "",
        );
        self.editor_session.update(cx, |sess, cx| {
            sess.switch_sheet(placeholder);
            sess.read_only = true;
            cx.notify();
        });
        self.save_state(cx);
        cx.notify();
    }

    fn create_new_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.create_sheet_in_group(None, window, cx);
    }

    fn create_sheet_in_group(
        &mut self,
        target: Option<FolderId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.saved(cx) || self.has_child(cx) {
            return;
        }
        let new_id = NoteId::generate();
        // L04: Brand-new sheet starts truly empty (0 words, no placeholder `# Untitled`)
        let group = target.as_ref().unwrap_or(&self.active_group_id).clone();
        let snap = NoteSnapshot::new(new_id.clone(), group.clone(), "");
        if let Err(e) = self.store.create_sheet_at_start(snap, now_secs()) {
            self.status_banner = format!("New note failed · {e}");
            cx.notify();
        } else {
            let filtered = self.show_sheet_filter;
            self.sheet_filter_off();
            if target.is_some()
                || matches!(
                    self.library_view,
                    LibraryFilterView::Trash | LibraryFilterView::Favorites
                )
            {
                self.active_group_id = group.clone();
                self.library_view = LibraryFilterView::Group(group);
            }
            self.refresh_lists();
            self.open_sheet(new_id, cx);
            self.focus_editor(window, cx);
            self.status_banner = if filtered {
                self.ui
                    .text(
                        "Filter cleared to show the new note",
                        "已清除筛选并显示新笔记",
                    )
                    .into()
            } else {
                String::new()
            };
        }
    }

    fn create_new_group(
        &mut self,
        parent: Option<FolderId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let idx = self.groups.len() + 1;
        let gid = FolderId(format!("grp-{}", &uuid::Uuid::new_v4().to_string()[..8]));
        let name = if parent.is_some() {
            format!("Subgroup {idx}")
        } else {
            format!("Group {idx}")
        };
        if self
            .repo
            .create_group(gid.clone(), &name, parent.clone())
            .is_ok()
        {
            if let Some(pid) = parent {
                self.collapsed_groups.remove(&pid);
            }
            self.status_banner = format!("Created '{name}' — type name & press Enter");
            self.select_library_view(LibraryFilterView::Group(gid.clone()), cx);
            self.begin_rename_group(gid, &name, window, cx);
        }
    }

    fn begin_rename_group(
        &mut self,
        gid: FolderId,
        current_name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.context_menu = None;
        self.renaming_group = Some(gid);
        let name_owned = current_name.to_string();
        self.rename_input.update(cx, |inp, cx| {
            inp.set_value(name_owned, window, cx);
        });
        let fh = self.rename_input.read(cx).focus_handle(cx);
        window.focus(&fh, cx);
        cx.notify();
    }

    fn commit_rename_group(&mut self, cx: &mut Context<Self>) {
        let Some(gid) = self.renaming_group.take() else {
            return;
        };
        let new_name = self.rename_input.read(cx).value().to_string();
        match self.repo.rename_group(&gid, &new_name) {
            Ok(()) => {
                self.refresh_lists();
                self.status_banner = format!("Renamed group to '{}'", new_name.trim());
            }
            Err(err) => {
                self.status_banner = format!("Rename failed: {err}");
            }
        }
        cx.notify();
    }

    fn delete_group_node(&mut self, gid: FolderId, cx: &mut Context<Self>) {
        self.context_menu = None;
        if !self.saved(cx) || self.has_child(cx) {
            return;
        }
        match self.repo.delete_group(&gid, now_secs()) {
            Ok(()) => {
                self.refresh_lists();
                if !self.groups.iter().any(|g| g.id == self.active_group_id) {
                    self.active_group_id = FolderId("inbox".into());
                    self.library_view = LibraryFilterView::Group(self.active_group_id.clone());
                }
                self.reconcile_deleted(cx);
                self.status_banner = "Group moved to Trash".into();
            }
            Err(e) => self.status_banner = format!("Cannot delete group · {e}"),
        }
        cx.notify();
    }

    fn duplicate_sheet_action(&mut self, sid: NoteId, cx: &mut Context<Self>) {
        self.context_menu = None;
        if !self.saved(cx) {
            return;
        }
        match self.repo.duplicate_sheet(&sid, now_secs()) {
            Ok(new_id) => {
                self.refresh_lists();
                self.open_sheet(new_id, cx);
                self.status_banner = self.ui.text("Duplicated note", "已复制笔记").into();
            }
            Err(e) => self.status_banner = format!("Cannot duplicate · {e}"),
        }
        cx.notify();
    }

    /// Build depth-first flattened list of Notes groups `(FolderNode, depth, has_children)` respecting `collapsed_groups`.
    fn flattened_notes_tree(&self) -> Vec<(FolderNode, usize, bool)> {
        let notes: Vec<&FolderNode> = self
            .groups
            .iter()
            .filter(|g| g.space_id == "notes")
            .collect();
        let mut out = Vec::new();
        fn walk(
            notes: &[&FolderNode],
            parent: Option<&FolderId>,
            depth: usize,
            collapsed: &std::collections::HashSet<FolderId>,
            out: &mut Vec<(FolderNode, usize, bool)>,
        ) {
            for &g in notes {
                if g.parent_id.as_ref() == parent {
                    let has_children = notes
                        .iter()
                        .any(|child| child.parent_id.as_ref() == Some(&g.id));
                    out.push((g.clone(), depth, has_children));
                    if has_children && !collapsed.contains(&g.id) {
                        walk(notes, Some(&g.id), depth + 1, collapsed, out);
                    }
                }
            }
        }
        walk(&notes, None, 0, &self.collapsed_groups, &mut out);
        out
    }

    fn apply_custom_ulss(&mut self, cx: &mut Context<Self>) {
        let src = self.custom_ulss_input.read(cx).value().to_string();
        if src.trim().is_empty() {
            self.custom_style_override = None;
            self.status_banner = self
                .ui
                .text("Reset to built-in export style", "已恢复内置导出样式")
                .into();
            cx.notify();
            return;
        }
        let parsed = parse_ulss("custom-ulss", "Custom ULSS", &src);
        let warn_n = parsed.warnings.len();
        self.custom_style_override = Some(parsed.style);
        self.status_banner = if warn_n > 0 {
            if self.ui.chinese {
                format!("已应用自定义 ULSS，保留 {warn_n} 条警告")
            } else {
                format!("Applied custom ULSS ({warn_n} warnings preserved)")
            }
        } else {
            self.ui
                .text("Applied custom ULSS style", "已应用自定义 ULSS 样式")
                .into()
        };
        cx.notify();
    }

    fn adjust_custom_export_font(&mut self, delta: f32, cx: &mut Context<Self>) {
        let mut st = self.current_export_style();
        st.font_size_pt = (st.font_size_pt + delta).clamp(8.0, 20.0);
        st.name = format!("{} (Custom)", st.name.trim_end_matches(" (Custom)"));
        self.custom_style_override = Some(st);
        cx.notify();
    }

    fn put_back_trashed_sheet(&mut self, sheet_id: NoteId, cx: &mut Context<Self>) {
        if let Ok(target_group) = self.repo.restore_trashed_sheet(&sheet_id, now_secs()) {
            self.status_banner = format!("Restored note to '{}'", target_group.0);
            self.refresh_lists();
            cx.notify();
        }
    }

    fn empty_trash(&mut self, cx: &mut Context<Self>) {
        if self.store.is_read_only() {
            self.status_banner = self
                .ui
                .text("Vault is read-only", "文库为只读模式")
                .into();
            cx.notify();
            return;
        }
        match self.store.expire_trash(i64::MAX) {
            Ok(0) => {
                self.status_banner = self
                    .ui
                    .text("Trash is already empty", "废纸篓已为空")
                    .into();
            }
            Ok(purged) => {
                let _ = self.store.compact_now();
                if self.library_view == LibraryFilterView::Trash {
                    self.selected_sheets.clear();
                    self.active_sheet_id = None;
                }
                self.refresh_lists();
                self.status_banner = if self.ui.chinese {
                    format!("已清空废纸篓（永久删除 {purged} 篇笔记）")
                } else {
                    format!("Emptied Trash ({purged} notes permanently deleted)")
                };
            }
            Err(err) => {
                self.status_banner = if self.ui.chinese {
                    format!("清空废纸篓失败：{err}")
                } else {
                    format!("Failed to empty Trash: {err}")
                };
            }
        }
        cx.notify();
    }

    fn target_editor_session(&self, side: EditorPaneSide) -> Entity<EditorSession> {
        match side {
            EditorPaneSide::Secondary => self
                .secondary_session
                .clone()
                .unwrap_or_else(|| self.editor_session.clone()),
            EditorPaneSide::Primary => self.editor_session.clone(),
        }
    }

    fn open_sheet_in_secondary(&mut self, sheet_id: NoteId, cx: &mut Context<Self>) {
        if self.has_child(cx) || !self.saved(cx) {
            return;
        }
        let Ok(snap) = self.store.load_sheet(&sheet_id) else {
            return;
        };
        self.remember_secondary(cx);
        self.remember_opened(&sheet_id);
        self.secondary_id = Some(sheet_id.clone());
        // If primary is already editing the exact same sheet, share its in-memory snapshot & history
        let (snap_to_open, shared_hist) = {
            let p = self.editor_session.read(cx);
            if p.snapshot.id == sheet_id {
                (p.snapshot.clone(), Some(p.history.clone()))
            } else {
                (snap, None)
            }
        };
        if let Some(sec) = &self.secondary_session {
            sec.update(cx, |s, cx| {
                s.switch_sheet(snap_to_open);
                if let Some(h) = shared_hist {
                    s.history = h;
                }
                cx.notify();
            });
            self.active_editor_pane = EditorPaneSide::Secondary;
            self.status_banner = self
                .ui
                .text("Opened note in Secondary Editor", "已在副编辑器打开笔记")
                .into();
            self.save_state(cx);
            cx.notify();
            return;
        }
        self.spawn_secondary_pane(snap_to_open, shared_hist, cx);
        self.active_editor_pane = EditorPaneSide::Secondary;
        self.save_state(cx);
    }

    fn toggle_split_editor(&mut self, cx: &mut Context<Self>) {
        if !self.saved(cx) || self.has_child(cx) || self.active_sheet_id.is_none() {
            return;
        }
        if self.secondary_session.is_some() {
            self.remember_secondary(cx);
            self.drain_edits(cx);
            self.secondary_id = None;
            self.secondary_session = None;
            self.secondary_view = None;
            self.active_editor_pane = EditorPaneSide::Primary;
            self.status_banner = self.ui.text("Closed Split View", "已退出分屏").into();
            cx.notify();
            return;
        }
        let (snap, hist) = {
            let p = self.editor_session.read(cx);
            (p.snapshot.clone(), p.history.clone())
        };
        self.spawn_secondary_pane(snap, Some(hist), cx);
    }

    fn spawn_secondary_pane(
        &mut self,
        snap: NoteSnapshot,
        initial_history: Option<sanxiu_core::HistoryStack>,
        cx: &mut Context<Self>,
    ) {
        let dark = self.dark_theme;
        let sec_session = cx.new(|cx| {
            let mut s = EditorSession::new(snap, cx);
            s.clipboard_scope = self.data_root.to_string_lossy().into_owned();
            if let Some(h) = initial_history {
                s.history = h;
            }
            s
        });
        let sec_view = cx.new(|cx| {
            let mut v = EditorView::new_observing(sec_session.clone(), 520.0, cx);
            v.dark_theme = dark;
            v
        });
        sec_view.update(cx, |view, _| {
            view.asset_root = Some(self.store.assets().root().to_path_buf());
        });
        Self::install_note_links(&sec_view, EditorPaneSide::Secondary, cx);
        cx.subscribe(&sec_session, Self::request_drop).detach();
        cx.subscribe(&sec_session, Self::paste_images).detach();
        cx.subscribe(&sec_session, Self::draft_resolved).detach();
        cx.observe(&sec_session, Self::observe_edits).detach();
        self.secondary_id = Some(sec_session.read(cx).snapshot.id.clone());
        self.secondary_session = Some(sec_session);
        self.secondary_view = Some(sec_view);
        self.apply_to_secondary(cx);
        self.status_banner = "Split view".into();
        cx.notify();
    }

    fn toggle_hide_interface(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ui.peek = false;
        if let Some(saved) = self.hidden_restore_stack.take() {
            self.show_library = saved.show_library;
            self.show_sheet_list = saved.show_sheet_list;
            self.show_toolbar = saved.show_toolbar;
            self.show_dashboard = self.saved_hide_dashboard;
            self.editor_view.update(cx, |v, cx| {
                v.hide_chrome = false;
                cx.notify();
            });
            if let Some(sec) = &self.secondary_view {
                sec.update(cx, |v, cx| {
                    v.hide_chrome = false;
                    cx.notify();
                });
            }
        } else {
            // A hidden pane cannot receive Escape or any subsequent key events.
            // Move focus before the library, list and sidebar leave the tree.
            self.focus_editor(window, cx);
            self.hidden_restore_stack = Some(InterfaceVisibility {
                show_library: self.show_library,
                show_sheet_list: self.show_sheet_list,
                show_toolbar: self.show_toolbar,
                split_open: self.secondary_session.is_some(),
            });
            self.saved_hide_dashboard = self.show_dashboard;
            self.show_library = false;
            self.show_sheet_list = false;
            self.show_toolbar = false;
            self.show_dashboard = false;
            self.editor_view.update(cx, |v, cx| {
                v.hide_chrome = true;
                cx.notify();
            });
            if let Some(sec) = &self.secondary_view {
                sec.update(cx, |v, cx| {
                    v.hide_chrome = true;
                    cx.notify();
                });
            }
        }
        cx.notify();
    }

    fn current_export_style(&self) -> ExportStyleIr {
        if let Some(custom) = &self.custom_style_override {
            return custom.clone();
        }
        let styles = ExportStyleIr::builtins();
        styles[self.export_style_idx % styles.len()].clone()
    }

    fn handle_shell_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.prefer_character_input {
            return;
        }
        let key = event.keystroke.key.as_str();
        let ctrl = keys::primary(event.keystroke.modifiers, cx);
        let command = keys::command(event, cx);
        let alt = event.keystroke.modifiers.alt;
        let shift = event.keystroke.modifiers.shift;

        if !self.waiting_for_save {
            if self.overlay == OverlayMode::ExportDialog && self.delivery_key(key, window, cx) {
                return;
            }
        }
        // The citation acknowledgement belongs to an already-applied edit.
        // Escape must not cancel the saved-note callback before it confirms.
        if self.overlay == OverlayMode::Capture {
            return;
        }
        if self.waiting_for_save {
            if key == "escape" {
                self.barrier_seq += 1;
                self.waiting_for_save = false;
                if let Some(f) = self.ui.wait_focus.take() {
                    window.focus(&f, cx);
                }
                cx.notify();
            }
            return;
        }
        if self.overlay == OverlayMode::Palette
            || (self.overlay == OverlayMode::None && self.has_child(cx))
        {
            return;
        }
        if self.ui.diagnostics {
            if matches!(key, "escape" | "f12") {
                self.toggle_diagnostics(window, cx);
                cx.notify();
            }
            return;
        }
        if self.overlay == OverlayMode::None && !self.ui.more && key == "f12" {
            self.toggle_diagnostics(window, cx);
            cx.notify();
            return;
        }
        if self.overlay == OverlayMode::None && self.handle_more_key(key, window, cx) {
            return;
        }
        if key == "escape" && self.context_menu.is_some() {
            self.context_menu = None;
            cx.notify();
            return;
        }
        if self.renaming_group.is_some() {
            if key == "enter" {
                self.commit_rename_group(cx);
                return;
            }
            if key == "escape" {
                self.renaming_group = None;
                cx.notify();
                return;
            }
        }

        if self.project_key(key, window, cx) {
            return;
        }
        if self.dashboard_input_key(key, window, cx) {
            return;
        }
        if self.overlay == OverlayMode::Recent && self.recent_key(key, window, cx) {
            return;
        }
        if self.overlay == OverlayMode::NoteRelations && self.relation_key(key, window, cx) {
            return;
        }
        if self.handle_find_key(event, window, cx) {
            return;
        }
        if self.overlay == OverlayMode::PreferencesDialog
            && !ctrl
            && !alt
            && !shift
            && matches!(key, "pageup" | "pagedown")
            && self.open_font_picker.is_none()
        {
            let scroll = &self.prefs_scroll;
            let mut pos = scroll.offset();
            let delta = (scroll.bounds().size.height - px(26.)).max(px(32.));
            pos.y = (if key == "pageup" {
                pos.y + delta
            } else {
                pos.y - delta
            })
            .clamp(-scroll.max_offset().y, px(0.));
            scroll.set_offset(pos);
            cx.notify();
            return;
        }
        if self.overlay == OverlayMode::PreferencesDialog && ctrl && !alt && key == "tab" {
            self.cycle_preferences(shift, window, cx);
            return;
        }
        if self.overlay != OverlayMode::None {
            if key == "escape"
                || matches!(
                    (self.overlay, command),
                    (OverlayMode::PreferencesDialog, Some(Cmd::Prefs))
                        | (OverlayMode::ExportDialog, Some(Cmd::Export))
                        | (OverlayMode::QuickOpen, Some(Cmd::Quick))
                )
            {
                if self.open_font_picker.take().is_some() {
                    window.focus(&self.shell_focus, cx);
                    cx.notify();
                } else {
                    self.leave_overlay(window, cx);
                }
            } else if key == "tab" {
                self.tab_overlay(shift, window, cx);
            } else if key == "enter" {
                self.confirm_overlay(window, cx);
            }
            return;
        }
        if self.renaming_group.is_some() {
            return;
        }
        if self.context_menu.is_some() {
            self.context_menu = None;
            cx.notify();
            return;
        }
        if key == "escape" && self.hidden_restore_stack.is_some() {
            self.toggle_hide_interface(window, cx);
            return;
        }
        if self
            .sheet_filter_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
        {
            if key == "escape" {
                self.sheet_filter_off();
                window.focus(&self.ui.list_focus, cx);
                cx.notify();
            }
            if key == "enter" {
                window.focus(&self.ui.list_focus, cx);
                cx.notify();
            }
            return;
        }

        if self.handle_navigation_key(event, window, cx) {
            return;
        }
        if let Some(command) = command
            && !event.is_held
            && !command.is_editor()
        {
            self.run_command(command, window, cx);
            cx.stop_propagation();
        }
    }

    fn handle_shell_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.hidden_restore_stack.is_some() && self.overlay == OverlayMode::None && !self.ui.more
        {
            let threshold = if self.ui.peek {
                metrics::TOOLBAR_HEIGHT_PX + 4.
            } else {
                6.
            };
            let peek = f32::from(event.position.y) <= threshold && event.pressed_button.is_none();
            if peek != self.ui.peek {
                self.ui.peek = peek;
                cx.notify();
            }
        }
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
                self.library_width = (start_val + dx).clamp(150.0, 420.0);
            }
            ActiveResizeDivider::NoteList => {
                self.sheet_list_width = (start_val + dx).clamp(190.0, 480.0);
            }
            ActiveResizeDivider::SplitEditor => {
                let win_w = f32::from(window.viewport_size().width);
                let used = self.ui.layout.reserved();
                let editor_total = (win_w - used).max(320.0);
                self.split_ratio = (start_val + dx / editor_total).clamp(0.2, 0.8);
            }
            ActiveResizeDivider::Dashboard => {
                self.dashboard_width = (start_val - dx).clamp(210.0, 480.0);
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(feature = "frame-metrics")]
        metrics_probe::record(window, &self.repo);
        self.refresh_query(cx);
        let theme = self.theme();

        let bg_lib = theme.bg_library;
        let bg_list = theme.bg_sheet_list;
        let bg_editor = theme.bg_editor;
        let btn_bg = theme.bg_button;
        let active_bg = theme.active_selection_bg;
        let inactive_group_bg = theme.inactive_group_bg;
        let hairline = theme.hairline;
        let muted = theme.fg_muted;
        let fg = theme.fg_primary;

        let sidebar_sel_bg = if !self.ui.library_focus.is_focused(window) {
            inactive_group_bg
        } else {
            active_bg
        };
        // B11: Responsive pane budget — derive effective pane visibility from actual viewport width
        // so the editor NEVER collapses to 46px in narrow windows (e.g. 880x620) while preserving
        // requested user layout when resized back wider.
        let viewport_w = f32::from(window.viewport_size().width).max(320.0);
        let is_split = self.secondary_view.is_some();
        let layout = self.fit_panes(viewport_w);
        let stack_split_vertically = is_split && viewport_w - layout.reserved() < 680.;
        // Top toolbar / Wayland CSD titlebar (W01/V04: clean pane-aligned groups, subtle controls)

        let mut panes = div().flex().flex_1().min_h_0().w_full();

        // 1. LIBRARY PANE (All, Last 7 Days, Favorites, Projects, Notes, Trash)
        if layout.library > 0. {
            let mut lib_col = div()
                .debug_selector(|| "library-pane".into())
                .id("pane-library-scroll")
                .role(gpui_kit::Role::Tree)
                .aria_label(self.ui.text("Library", "文库"))
                .track_focus(&self.ui.library_focus)
                .w(px(layout.library))
                .flex_shrink_0()
                .h_full()
                .min_h_0()
                .bg(bg_lib)
                .p(px(10.0))
                .flex()
                .flex_col()
                .gap(px(3.0))
                .text_sm();

            lib_col = lib_col
                .child(
                    div()
                        .h(px(46.0))
                        .px(px(4.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_lg()
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(fg)
                                .child(self.ui.text("Library", "文库")),
                        )
                        .child(
                            div()
                                .id("lib-new-note")
                                .group("lib-new-note")
                                .debug_selector(|| "lib-new-note".into())
                                .role(gpui_kit::Role::Button)
                                .aria_label(self.ui.text("New note", "新建笔记"))
                                .w(px(28.0))
                                .h(px(28.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(6.0))
                                .text_color(theme.fg_secondary)
                                .cursor_pointer()
                                .hover(move |h| h.bg(theme.bg_button_hover).text_color(fg))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.after_save(window, cx, Self::create_new_sheet);
                                    }),
                                )
                                .child(
                                    gpui_kit::svg()
                                        .path("icons/plus.svg")
                                        .size(px(17.0))
                                        .text_color(theme.fg_secondary)
                                        .group_hover("lib-new-note", move |s| s.text_color(fg)),
                                ),
                        ),
                )
                .child({
                    let quick_key = keys::label(Cmd::Quick, cx);
                    div()
                        .id("lib-search")
                        .group("lib-search")
                        .debug_selector(|| "lib-search".into())
                        .role(gpui_kit::Role::Button)
                        .aria_label(self.ui.text("Search library", "搜索文库"))
                        .h(px(32.0))
                        .mx(px(4.0))
                        .mb(px(8.0))
                        .px(px(10.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .rounded(px(7.0))
                        .border_1()
                        .border_color(hairline)
                        .bg(theme.bg_editor)
                        .text_color(muted)
                        .cursor_pointer()
                        .hover(move |h| h.bg(theme.bg_button_hover).text_color(fg))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                cx.stop_propagation();
                                this.run_command(Cmd::Quick, window, cx);
                            }),
                        )
                        .child(
                            gpui_kit::svg()
                                .path("icons/search.svg")
                                .size(px(14.0))
                                .text_color(muted)
                                .group_hover("lib-search", move |s| s.text_color(fg)),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .child(self.ui.text("Search library", "搜索文库")),
                        )
                        .when(!quick_key.is_empty(), |row| {
                            row.child(div().text_xs().text_color(muted).child(quick_key))
                        })
                });

            let smart_items = [
                (
                    "lib-all",
                    "book-open",
                    self.ui.text("All notes", "全部笔记"),
                    LibraryFilterView::All,
                ),
                (
                    "lib-7d",
                    "calendar",
                    self.ui.text("Recent edits", "最近编辑"),
                    LibraryFilterView::Last7Days,
                ),
                (
                    "lib-fav",
                    "star",
                    self.ui.text("Favorites", "收藏"),
                    LibraryFilterView::Favorites,
                ),
            ];
            for (id, icon, label, view) in smart_items {
                let is_active = self.library_view == view;
                lib_col = lib_col.child(
                    div()
                        .id(id)
                        .role(gpui_kit::Role::TreeItem)
                        .aria_label(label)
                        .flex_shrink_0()
                        .px(px(8.0))
                        .py(px(4.0))
                        .min_h(px(32.0))
                        .rounded(px(6.0))
                        .bg(if is_active { sidebar_sel_bg } else { bg_lib })
                        .when(!is_active, |row| row.hover(|h| h.bg(theme.bg_button_hover)))
                        .text_color(if is_active && self.ui.library_focus.is_focused(window) {
                            theme.active_selection_fg
                        } else {
                            fg
                        })
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, w, cx| {
                                w.focus(&this.ui.library_focus, cx);
                                this.after_save(w, cx, {
                                    let view = view.clone();
                                    move |s, _, cx| s.select_library_view(view, cx)
                                });
                            }),
                        )
                        .flex()
                        .items_center()
                        .gap(px(9.))
                        .child(
                            gpui_kit::svg()
                                .path(format!("icons/{icon}.svg"))
                                .size(px(15.))
                                .text_color(
                                    if is_active && self.ui.library_focus.is_focused(window) {
                                        theme.active_selection_fg
                                    } else {
                                        theme.fg_secondary
                                    },
                                ),
                        )
                        .child(div().min_w_0().flex_1().truncate().child(label)),
                );
            }

            lib_col = lib_col.child(self.capture_entry(cx));
            lib_col = self.render_projects(lib_col, window, cx);
            // NOTES section
            lib_col = lib_col.child(
                div()
                    .mt(px(6.0))
                    .pt(px(10.0))
                    .pb(px(2.0))
                    .pl(px(8.0))
                    .pr(px(4.0))
                    .border_t_1()
                    .border_color(hairline)
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_xs()
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .text_color(muted)
                    .child(self.ui.text("NOTES", "笔记"))
                    .child(
                        div()
                            .id("btn-add-group")
                            .group("btn-add-group")
                            .role(gpui_kit::Role::Button)
                            .aria_label(self.ui.text("New group", "新建组"))
                            .w(px(22.0))
                            .h(px(22.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(5.0))
                            .cursor_pointer()
                            .hover(move |h| h.bg(theme.bg_button_hover))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| {
                                    this.create_new_group(None, window, cx)
                                }),
                            )
                            .child(
                                gpui_kit::svg()
                                    .path("icons/plus.svg")
                                    .size(px(14.0))
                                    .text_color(theme.fg_secondary)
                                    .group_hover("btn-add-group", move |s| s.text_color(fg)),
                            ),
                    ),
            );
            for (g, depth, has_children) in self.flattened_notes_tree() {
                let gid = g.id.clone();
                let gid_ctx = g.id.clone();
                let gid_dbl = g.id.clone();
                let gid_toggle = g.id.clone();
                let gname_dbl = g.name.clone();
                let is_active = self.library_view == LibraryFilterView::Group(gid.clone());
                let is_collapsed = self.collapsed_groups.contains(&gid);
                let is_renaming = self.renaming_group.as_ref() == Some(&gid);
                let indent_px = 4.0 + (depth.min(8) as f32) * 22.0;

                if is_renaming {
                    lib_col = lib_col.child(
                        div()
                            .pl(px(indent_px))
                            .pr(px(4.0))
                            .py(px(2.0))
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(Self::disclosure_spacer())
                            .child(
                                gpui_kit::svg()
                                    .path("icons/folder.svg")
                                    .size(px(16.0))
                                    .text_color(theme.fg_secondary),
                            )
                            .child(div().flex_1().child(Input::new(&self.rename_input)))
                            .child(
                                div()
                                    .id("btn-rename-ok")
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(3.0))
                                    .bg(theme.active_selection_bg)
                                    .text_color(theme.active_selection_fg)
                                    .text_xs()
                                    .cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.commit_rename_group(cx);
                                        }),
                                    )
                                    .child("OK"),
                            ),
                    );
                    continue;
                }

                let mut row = self
                    .group_drop(
                        div().id(gpui_kit::ElementId::Name(format!("grp-{}", gid.0).into())),
                        gid.clone(),
                        cx,
                    )
                    .pl(px(indent_px))
                    .pr(px(4.0))
                    .py(px(4.0))
                    .min_h(px(32.0))
                    .rounded(px(6.0))
                    .bg(if is_active { sidebar_sel_bg } else { bg_lib })
                    .when(!is_active, |row| row.hover(|h| h.bg(theme.bg_button_hover)))
                    .text_color(if is_active && self.ui.library_focus.is_focused(window) {
                        theme.active_selection_fg
                    } else {
                        fg
                    })
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &gpui_kit::MouseDownEvent, window, cx| {
                            this.context_menu = None;
                            if ev.click_count >= 2 && gid_dbl.0 != "inbox" {
                                this.begin_rename_group(gid_dbl.clone(), &gname_dbl, window, cx);
                            } else {
                                window.focus(&this.ui.library_focus, cx);
                                let target = gid.clone();
                                this.after_save(window, cx, move |s, _, cx| {
                                    s.select_library_view(LibraryFilterView::Group(target), cx)
                                });
                            }
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, ev: &gpui_kit::MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.context_menu = Some(ContextMenuState {
                                position: ev.position,
                                target: ContextMenuTarget::Group(gid_ctx.clone()),
                            });
                            cx.notify();
                        }),
                    );

                if has_children {
                    let row_focused = is_active && self.ui.library_focus.is_focused(window);
                    row = row.child(
                        Self::disclosure_toggle(
                            format!("grp-exp-{}", gid_toggle.0),
                            !is_collapsed,
                            format!(
                                "{} · {}",
                                self.ui.text("Toggle subgroups", "展开或收起子组"),
                                g.name
                            ),
                            row_focused,
                            theme,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                if !this.collapsed_groups.remove(&gid_toggle) {
                                    this.collapsed_groups.insert(gid_toggle.clone());
                                }
                                cx.notify();
                            }),
                        ),
                    );
                } else {
                    row = row.child(Self::disclosure_spacer());
                }

                let name = if g.id.0 == "inbox" && g.name == "Inbox" {
                    self.ui.text("Inbox", "收件箱")
                } else {
                    &g.name
                };
                let label_debug = format!("grp-label-{}", g.id.0);
                let row_focused = is_active && self.ui.library_focus.is_focused(window);
                row = row
                    .flex_shrink_0()
                    .role(gpui_kit::Role::TreeItem)
                    .aria_label(name.to_owned())
                    .child(
                        gpui_kit::svg()
                            .path(if has_children && !is_collapsed {
                                "icons/folder-open.svg"
                            } else {
                                "icons/folder.svg"
                            })
                            .size(px(16.0))
                            .text_color(if row_focused {
                                theme.active_selection_fg
                            } else {
                                theme.fg_secondary
                            }),
                    )
                    .child(
                        div()
                            .debug_selector(move || label_debug.clone())
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(name.to_owned()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(if row_focused {
                                theme.active_selection_fg.opacity(0.85)
                            } else {
                                muted
                            })
                            .child(g.sheet_count.to_string()),
                    );
                lib_col = lib_col.child(row);
            }

            // TRASH
            let trash_active = self.library_view == LibraryFilterView::Trash;
            lib_col = lib_col.child(
                div()
                    .mt(px(8.0))
                    .pt(px(8.0))
                    .border_t_1()
                    .border_color(hairline)
                    .flex_shrink_0()
                    .child(
                        div()
                            .id("lib-trash")
                            .role(gpui_kit::Role::TreeItem)
                            .aria_label(self.ui.text("Trash", "废纸篓"))
                            .px(px(8.0))
                            .py(px(4.0))
                            .min_h(px(32.0))
                            .rounded(px(6.0))
                            .bg(if trash_active { sidebar_sel_bg } else { bg_lib })
                            .when(!trash_active, |row| {
                                row.hover(|h| h.bg(theme.bg_button_hover))
                            })
                            .text_color(
                                if trash_active && self.ui.library_focus.is_focused(window) {
                                    theme.active_selection_fg
                                } else {
                                    fg
                                },
                            )
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, w, cx| {
                                    w.focus(&this.ui.library_focus, cx);
                                    this.after_save(w, cx, |s, _, cx| {
                                        s.select_library_view(LibraryFilterView::Trash, cx)
                                    });
                                }),
                            )
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(|this, ev: &gpui_kit::MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    this.context_menu = Some(ContextMenuState {
                                        position: ev.position,
                                        target: ContextMenuTarget::Trash,
                                    });
                                    cx.notify();
                                }),
                            )
                            .flex()
                            .items_center()
                            .gap(px(9.0))
                            .child(
                                gpui_kit::svg()
                                    .path("icons/trash.svg")
                                    .size(px(15.0))
                                    .text_color(
                                        if trash_active && self.ui.library_focus.is_focused(window)
                                        {
                                            theme.active_selection_fg
                                        } else {
                                            theme.fg_secondary
                                        },
                                    ),
                            )
                            .child(self.ui.text("Trash", "废纸篓")),
                    ),
            );

            panes = panes.child(lib_col.overflow_y_scrollbar()).child(
                div()
                    .id("divider-library")
                    .w(px(metrics::DIVIDER_HIT_WIDTH_PX))
                    .flex_shrink_0()
                    .h_full()
                    .flex()
                    .justify_center()
                    .cursor_col_resize()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, ev: &gpui_kit::MouseDownEvent, _, cx| {
                            if ev.click_count >= 2 {
                                this.library_width = metrics::LIBRARY_DEFAULT_WIDTH_PX;
                                this.resizing = None;
                                cx.notify();
                                return;
                            }
                            this.resizing = Some((
                                ActiveResizeDivider::Library,
                                f32::from(ev.position.x),
                                this.library_width,
                            ));
                        }),
                    )
                    .child(div().w(px(1.0)).h_full().bg(hairline)),
            );
        }

        // 2. SHEETS LIST PANE
        if layout.sheets > 0. {
            let sort_label = match self.sort_mode {
                SortMode::Manual => self.ui.text("Sort: Manual", "手动排序"),
                SortMode::Title { .. } => self.ui.text("Sort: Title", "按标题"),
                SortMode::CreatedAt { .. } => self.ui.text("Sort: Created", "按创建时间"),
                SortMode::UpdatedAt { .. } => self.ui.text("Sort: Modified", "按修改时间"),
            };

            let mut list_col = div()
                .debug_selector(|| "sheets-pane".into())
                .id("pane-sheets-scroll")
                .role(gpui_kit::Role::ListBox)
                .aria_label(self.ui.text("Notes", "笔记列表"))
                .track_focus(&self.ui.list_focus)
                .w(px(layout.sheets))
                .flex_shrink_0()
                .h_full()
                .min_h_0()
                .bg(bg_list)
                .p(px(10.0))
                .flex()
                .flex_col()
                .gap(px(6.0))
                .when_some(self.capture_project_id(), |el, project| {
                    el.child(self.capture_project_button(project, cx))
                })
                .when(!self.show_sheet_filter, |el| {
                    el.child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .text_xs()
                            .text_color(muted)
                            .child(format!(
                                "{} · {}",
                                self.ui.text("NOTES", "笔记"),
                                self.list.visible.len()
                            ))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .id("btn-toggle-sheet-filter")
                                            .role(gpui_kit::Role::Button)
                                            .aria_label(self.ui.text("Filter notes", "筛选笔记"))
                                            .px(px(6.0))
                                            .py(px(2.0))
                                            .rounded(px(3.0))
                                            .bg(if self.show_sheet_filter {
                                                active_bg
                                            } else {
                                                btn_bg
                                            })
                                            .text_color(if self.show_sheet_filter {
                                                theme.active_selection_fg
                                            } else {
                                                fg
                                            })
                                            .cursor_pointer()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, window, cx| {
                                                    this.show_sheet_filter =
                                                        !this.show_sheet_filter;
                                                    this.list.invalidate();
                                                    if !this.show_sheet_filter {
                                                        window.focus(&this.ui.list_focus, cx);
                                                    }
                                                    if this.show_sheet_filter {
                                                        let fh = this
                                                            .sheet_filter_input
                                                            .read(cx)
                                                            .focus_handle(cx);
                                                        window.focus(&fh, cx);
                                                    }
                                                    cx.notify();
                                                }),
                                            )
                                            .child(self.ui.text("Filter", "筛选")),
                                    )
                                    .child(
                                        div()
                                            .id("btn-cycle-sort")
                                            .role(gpui_kit::Role::Button)
                                            .aria_label(self.ui.text("Sort notes", "笔记排序"))
                                            .px(px(6.0))
                                            .py(px(2.0))
                                            .rounded(px(3.0))
                                            .bg(btn_bg)
                                            .cursor_pointer()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    this.sort_mode = match this.sort_mode {
                                                        SortMode::Manual => {
                                                            SortMode::Title { reversed: false }
                                                        }
                                                        SortMode::Title { .. } => {
                                                            SortMode::UpdatedAt { reversed: true }
                                                        }
                                                        SortMode::UpdatedAt { .. } => {
                                                            SortMode::CreatedAt { reversed: true }
                                                        }
                                                        SortMode::CreatedAt { .. } => {
                                                            SortMode::Manual
                                                        }
                                                    };
                                                    if let LibraryFilterView::Group(g) =
                                                        &this.library_view
                                                        && let Err(e) = this
                                                            .repo
                                                            .set_group_sort_mode(g, this.sort_mode)
                                                    {
                                                        this.status_banner = e.to_string();
                                                    }
                                                    this.refresh_lists();
                                                    this.sync_continuous_stream(cx);
                                                    cx.notify();
                                                }),
                                            )
                                            .child(sort_label),
                                    ),
                            ),
                    )
                });
            if self.show_sheet_filter {
                list_col = list_col.child(self.render_filter(cx));
            }
            list_col = list_col.child(self.render_sheet_rows(window, cx));

            panes = panes.child(list_col).child(
                div()
                    .id("divider-sheets")
                    .w(px(metrics::DIVIDER_HIT_WIDTH_PX))
                    .flex_shrink_0()
                    .h_full()
                    .flex()
                    .justify_center()
                    .cursor_col_resize()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, ev: &gpui_kit::MouseDownEvent, _, cx| {
                            if ev.click_count >= 2 {
                                this.sheet_list_width = metrics::SHEET_LIST_DEFAULT_WIDTH_PX;
                                this.resizing = None;
                                cx.notify();
                                return;
                            }
                            this.resizing = Some((
                                ActiveResizeDivider::NoteList,
                                f32::from(ev.position.x),
                                this.sheet_list_width,
                            ));
                        }),
                    )
                    .child(div().w(px(1.0)).h_full().bg(hairline)),
            );
        }

        // 3. EDITOR AREA (Empty State, Single, or Resizable Split View with per-pane routing)
        let multi_proj = project_multi_selection(&self.selected_sheets);
        let primary_content = if self.active_sheet_id.is_none()
            && self.editor_session.read(cx).interrupted_draft.is_none()
        {
            div()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .size_full()
                .gap(px(10.0))
                .bg(bg_editor)
                .child(
                    div()
                        .text_sm()
                        .text_color(muted)
                        .child(self.ui.text("No Note Selected", "未选择笔记")),
                )
                .child(
                    div()
                        .id("btn-empty-new-sheet")
                        .px(px(12.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .bg(btn_bg)
                        .text_xs()
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                cx.stop_propagation();
                                this.after_save(window, cx, Self::create_new_sheet);
                            }),
                        )
                        .child(self.ui.text("+ New Note", "＋ 新建笔记")),
                )
                .into_any_element()
        } else {
            self.editor_view.clone().into_any_element()
        };

        let editor_area = if let Some(sec_view) = &self.secondary_view {
            let left_pct = self.split_ratio;
            let right_pct = 1.0 - self.split_ratio;
            let mut split_container = div()
                .flex()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .h_full()
                .bg(bg_editor);
            if stack_split_vertically {
                split_container = split_container.flex_col();
            }
            split_container
                .child(
                    div()
                        .flex_grow(left_pct)
                        .flex_basis(px(0.0))
                        .min_w_0()
                        .min_h_0()
                        .size_full()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.active_editor_pane = EditorPaneSide::Primary;
                                cx.notify();
                            }),
                        )
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(|this, ev: &gpui_kit::MouseDownEvent, w, cx| {
                                cx.stop_propagation();
                                this.active_editor_pane = EditorPaneSide::Primary;
                                this.focus_editor(w, cx);
                                this.context_menu = Some(ContextMenuState {
                                    position: ev.position,
                                    target: ContextMenuTarget::Editor(EditorPaneSide::Primary),
                                });
                                cx.notify();
                            }),
                        )
                        .child(primary_content),
                )
                .child(if stack_split_vertically {
                    div()
                        .id("divider-split-editor")
                        .h(px(metrics::DIVIDER_HIT_WIDTH_PX))
                        .w_full()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .child(div().h(px(1.0)).w_full().bg(hairline))
                        .into_any_element()
                } else {
                    div()
                        .id("divider-split-editor")
                        .w(px(metrics::DIVIDER_HIT_WIDTH_PX))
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
                        .child(div().w(px(1.0)).h_full().bg(hairline))
                        .into_any_element()
                })
                .child(
                    div()
                        .flex_grow(right_pct)
                        .flex_basis(px(0.0))
                        .min_w_0()
                        .min_h_0()
                        .size_full()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.active_editor_pane = EditorPaneSide::Secondary;
                                cx.notify();
                            }),
                        )
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(|this, ev: &gpui_kit::MouseDownEvent, w, cx| {
                                cx.stop_propagation();
                                this.active_editor_pane = EditorPaneSide::Secondary;
                                this.focus_editor(w, cx);
                                this.context_menu = Some(ContextMenuState {
                                    position: ev.position,
                                    target: ContextMenuTarget::Editor(EditorPaneSide::Secondary),
                                });
                                cx.notify();
                            }),
                        )
                        .child(sec_view.clone()),
                )
        } else {
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .h_full()
                .bg(bg_editor)
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, ev: &gpui_kit::MouseDownEvent, w, cx| {
                        cx.stop_propagation();
                        this.active_editor_pane = EditorPaneSide::Primary;
                        this.focus_editor(w, cx);
                        this.context_menu = Some(ContextMenuState {
                            position: ev.position,
                            target: ContextMenuTarget::Editor(EditorPaneSide::Primary),
                        });
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .h_full()
                        .child(primary_content),
                )
        };
        panes = panes.child(
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .h_full()
                .child(editor_area),
        );

        // 4. INTERACTIVE DASHBOARD PANE (Hidden by default; auto-hidden on narrow windows)
        if layout.dashboard > 0. && self.command_target().is_some() {
            panes = panes
                .child(
                    div()
                        .id("divider-dashboard")
                        .w(px(metrics::DIVIDER_HIT_WIDTH_PX))
                        .flex_shrink_0()
                        .h_full()
                        .flex()
                        .justify_center()
                        .cursor_col_resize()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, ev: &gpui_kit::MouseDownEvent, _, cx| {
                                if ev.click_count >= 2 {
                                    this.dashboard_width = metrics::DASHBOARD_DEFAULT_WIDTH_PX;
                                    this.resizing = None;
                                    cx.notify();
                                    return;
                                }
                                this.resizing = Some((
                                    ActiveResizeDivider::Dashboard,
                                    f32::from(ev.position.x),
                                    this.dashboard_width,
                                ));
                            }),
                        )
                        .child(div().w(px(1.0)).h_full().bg(hairline)),
                )
                .child(
                    div()
                        .debug_selector(|| "dashboard-pane".into())
                        .w(px(layout.dashboard))
                        .flex_shrink_0()
                        .h_full()
                        .child(self.render_dashboard(cx)),
                );
        }

        let mut root = div()
            .id("writer-workspace-shell")
            .track_focus(&self.shell_focus)
            .on_action(cx.listener(Self::menu_command))
            .on_action(cx.listener(|s, _: &mac::RequestQuit, w, cx| {
                s.close_when_safe(saving::CloseAction::Quit, w, cx);
            }))
            .on_action(cx.listener(|s, _: &mac::Diagnostics, w, cx| {
                if !s.waiting_for_save
                    && !s.has_child(cx)
                    && !s.sync.blocking()
                    && s.overlay == OverlayMode::None
                {
                    s.toggle_diagnostics(w, cx);
                }
            }))
            .capture_key_down(cx.listener(|s, e, window, cx| {
                s.sync.activity();
                if s.waiting_for_save || s.sync.blocking() || s.sync.waiting_to_leave() {
                    return;
                }
                if s.overlay == OverlayMode::Capture {
                    if s.capture_key(e, window, cx) {
                        cx.stop_propagation();
                        window.prevent_default();
                    }
                    return;
                }
                if s.attachment_key(e, window, cx)
                    || s.shortcut_key(e, window, cx)
                    || s.mac_close_key(e, window, cx)
                    || s.palette_key(e, window, cx)
                {
                    cx.stop_propagation();
                    window.prevent_default();
                }
            }))
            .capture_any_mouse_down(cx.listener(|s, _, _, _| s.sync.activity()))
            .on_scroll(cx.listener(|s, _, _, _| s.sync.activity()))
            .on_key_down(cx.listener(Self::handle_shell_key_down))
            .on_mouse_move(cx.listener(|s, event, w, cx| {
                s.sync.activity();
                s.handle_shell_mouse_move(event, w, cx);
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::handle_shell_mouse_up))
            .flex()
            .flex_col()
            .size_full()
            .text_color(fg)
            .bg(bg_editor);

        if self.overlay == OverlayMode::Capture {
            let root = self
                .render_save_status(root, cx)
                .child(self.render_capture(window, cx));
            let root = self.render_frontmost(root, window, cx);
            let root = self.render_attachments(root, window, cx);
            return self.sync_shield(root, cx);
        }
        if self.show_toolbar {
            root = root.child(self.render_toolbar(viewport_w, window, cx));
        }
        // B08: Persistent durability error banner — never overwritten by transient status text
        root = self.render_save_status(root, cx);
        if let Some(banner) = multi_proj.banner
            && self.hidden_restore_stack.is_none()
        {
            root = root.child(
                div()
                    .px(px(12.0))
                    .py(px(4.0))
                    .bg(active_bg)
                    .text_color(theme.active_selection_fg)
                    .text_xs()
                    .child(banner),
            );
        }

        // Panels are layered over the workspace below. Opening them does not reflow the document.

        // Main panes + bottom-right Wayland window resize handle
        root = root.relative().child(panes).child(
            div()
                .h(px(6.0))
                .w_full()
                .flex()
                .justify_end()
                .bg(bg_editor)
                .child(
                    div()
                        .id("win-resize-se")
                        .w(px(14.0))
                        .h(px(6.0))
                        .cursor_nwse_resize()
                        .on_mouse_down(MouseButton::Left, |_, window, _| {
                            window.start_window_resize(ResizeEdge::BottomRight);
                        }),
                ),
        );

        if !self.show_toolbar && self.ui.peek {
            root = root.child(
                self.render_toolbar(viewport_w, window, cx)
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .occlude()
                    .shadow_sm(),
            );
        }
        root = self.render_overlays(root, window, cx);
        root = self.render_search(root, window, cx);
        root = self.render_project_dialogs(root, window, cx);
        if self.overlay == OverlayMode::PreferencesDialog {
            root = self.render_preferences(root, window, cx);
        }
        // Floating Right-Click Context Menu overlay (Group / Sheet / Editor)
        if let Some(ctx_menu) = self.context_menu.clone() {
            let menu_bg = theme.bg_popover;
            let menu_hover = theme.bg_button_hover;
            let menu_border = theme.border_popover;
            let menu_x = f32::from(ctx_menu.position.x).clamp(8., (viewport_w - 230.).max(8.));
            let menu_y = f32::from(ctx_menu.position.y).clamp(
                8.,
                (f32::from(window.viewport_size().height) - 273.).max(8.),
            );

            let mut menu_box = div()
                .id("floating-context-menu")
                .role(gpui_kit::Role::Menu)
                .max_h(px(
                    (f32::from(window.viewport_size().height) - menu_y - 6.).max(60.)
                ))
                .overflow_y_scroll()
                .absolute()
                .left(px(menu_x))
                .top(px(menu_y))
                .w(px(218.0))
                .py(px(4.0))
                .rounded(px(6.0))
                .bg(menu_bg)
                .border_1()
                .border_color(menu_border)
                .shadow_md()
                .flex()
                .flex_col()
                .text_xs()
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                });

            match ctx_menu.target {
                ContextMenuTarget::Group(gid) => {
                    let g_name = self
                        .groups
                        .iter()
                        .find(|g| g.id == gid)
                        .map(|g| g.name.clone())
                        .unwrap_or_else(|| "Group".into());
                    let is_inbox = gid.0 == "inbox"
                        || self.project_layouts.values().any(|l| {
                            l.main_group_id == gid
                                || l.pending_group_id == gid
                                || l.templates_group_id == gid
                        });
                    let gid_sub = gid.clone();
                    let gid_sheet = gid.clone();
                    let gid_ren = gid.clone();
                    let gid_del = gid.clone();

                    menu_box = menu_box
                        .child(
                            div()
                                .id("ctx-grp-new-sheet")
                                .role(gpui_kit::Role::MenuItem)
                                .flex_shrink_0()
                                .px(px(10.0))
                                .py(px(6.0))
                                .cursor_pointer()
                                .hover(move |s| s.bg(menu_hover))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.context_menu = None;
                                        let gid = gid_sheet.clone();
                                        this.after_save(window, cx, move |s, w, cx| {
                                            s.create_sheet_in_group(Some(gid), w, cx);
                                        });
                                    }),
                                )
                                .child(self.ui.text("New Note", "新建笔记")),
                        )
                        .child(
                            div()
                                .id("ctx-grp-new-sub")
                                .role(gpui_kit::Role::MenuItem)
                                .flex_shrink_0()
                                .px(px(10.0))
                                .py(px(6.0))
                                .cursor_pointer()
                                .hover(move |s| s.bg(menu_hover))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.context_menu = None;
                                        this.create_new_group(Some(gid_sub.clone()), window, cx);
                                    }),
                                )
                                .child(self.ui.text("New Subgroup", "新建子组")),
                        );

                    if !is_inbox {
                        menu_box = menu_box
                            .child(
                                div()
                                    .id("ctx-grp-rename")
                                    .role(gpui_kit::Role::MenuItem)
                                    .flex_shrink_0()
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(menu_hover))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.begin_rename_group(
                                                gid_ren.clone(),
                                                &g_name,
                                                window,
                                                cx,
                                            );
                                        }),
                                    )
                                    .child(self.ui.text("Rename...", "重新命名…")),
                            )
                            .child(div().h(px(1.0)).my(px(2.0)).bg(hairline))
                            .child(
                                div()
                                    .id("ctx-grp-delete")
                                    .role(gpui_kit::Role::MenuItem)
                                    .flex_shrink_0()
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .text_color(theme.danger)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(menu_hover))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, w, cx| {
                                            cx.stop_propagation();
                                            this.context_menu = None;
                                            let gid = gid_del.clone();
                                            this.after_save(w, cx, move |s, _, cx| {
                                                s.delete_group_node(gid, cx)
                                            });
                                        }),
                                    )
                                    .child(self.ui.text("Delete Group", "删除组")),
                            );
                    }
                }
                ContextMenuTarget::Trash => {
                    menu_box = menu_box.child(
                        div()
                            .id("ctx-trash-empty")
                            .role(gpui_kit::Role::MenuItem)
                            .flex_shrink_0()
                            .px(px(10.0))
                            .py(px(6.0))
                            .text_color(theme.danger)
                            .cursor_pointer()
                            .hover(move |s| s.bg(menu_hover))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, w, cx| {
                                    cx.stop_propagation();
                                    this.context_menu = None;
                                    this.after_save(w, cx, |s, _, cx| s.empty_trash(cx));
                                }),
                            )
                            .child(self.ui.text("Empty Trash", "清空废纸篓")),
                    );
                }
                ContextMenuTarget::Sheet { id, trashed } => {
                    if trashed {
                        menu_box = menu_box.child(
                            div()
                                .id("ctx-sheet-putback")
                                .role(gpui_kit::Role::MenuItem)
                                .flex_shrink_0()
                                .px(px(10.0))
                                .py(px(6.0))
                                .cursor_pointer()
                                .hover(move |s| s.bg(menu_hover))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.context_menu = None;
                                        this.put_back_trashed_sheet(id.clone(), cx);
                                    }),
                                )
                                .child(self.ui.text("Put Back", "放回")),
                        );
                    } else {
                        let id_dup = id.clone();
                        let id_fav = id.clone();
                        let id_split = id.clone();
                        let id_trash = id.clone();
                        let in_selection = self.selected_sheets.contains(&id);
                        let summary = self.sheets.iter().find(|s| s.id == id).cloned();
                        let is_fav = summary.as_ref().is_some_and(|s| s.favorite);

                        menu_box = menu_box
                            .child(
                                div()
                                    .id("ctx-sheet-dup")
                                    .role(gpui_kit::Role::MenuItem)
                                    .flex_shrink_0()
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(menu_hover))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.duplicate_sheet_action(id_dup.clone(), cx);
                                        }),
                                    )
                                    .child(self.ui.text("Duplicate", "制作副本")),
                            )
                            .child(
                                div()
                                    .id("ctx-sheet-fav")
                                    .debug_selector(|| "ctx-sheet-fav".into())
                                    .role(gpui_kit::Role::MenuItem)
                                    .flex_shrink_0()
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(menu_hover))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.context_menu = None;
                                            this.set_favorite(&id_fav, !is_fav, cx);
                                            cx.notify();
                                        }),
                                    )
                                    .child(if is_fav {
                                        self.ui.text("Remove from Favorites", "从收藏中移除")
                                    } else {
                                        self.ui.text("Mark as Favorite", "加入收藏")
                                    }),
                            )
                            .child(
                                div()
                                    .id("ctx-sheet-split")
                                    .role(gpui_kit::Role::MenuItem)
                                    .flex_shrink_0()
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(menu_hover))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.context_menu = None;
                                            // B10: Open target sheet in secondary pane WITHOUT replacing primary!
                                            let target = id_split.clone();
                                            this.after_save(window, cx, move |s, w, cx| {
                                                s.open_sheet_in_secondary(target, cx);
                                                s.focus_editor(w, cx);
                                            });
                                        }),
                                    )
                                    .child(self.ui.text("Open in Split View", "在分屏中打开")),
                            )
                            .when(
                                in_selection
                                    && self.selected_sheets.len() == 1
                                    && self
                                        .sheets
                                        .iter()
                                        .any(|s| s.id == id && s.glued_chain_id.is_some()),
                                |el| {
                                    el.child(
                                        div()
                                            .id("ctx-unglue-one")
                                            .role(gpui_kit::Role::MenuItem)
                                            .flex_shrink_0()
                                            .px(px(10.))
                                            .py(px(6.))
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(menu_hover))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|s, _, w, cx| {
                                                    cx.stop_propagation();
                                                    s.context_menu = None;
                                                    s.after_save(w, cx, |s, _, cx| {
                                                        s.detach_member(cx)
                                                    });
                                                }),
                                            )
                                            .child(
                                                self.ui.text(
                                                    "Remove from glued notes",
                                                    "从接合中移除",
                                                ),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id("ctx-unglue-all")
                                            .role(gpui_kit::Role::MenuItem)
                                            .flex_shrink_0()
                                            .px(px(10.))
                                            .py(px(6.))
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(menu_hover))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|s, _, w, cx| {
                                                    cx.stop_propagation();
                                                    s.context_menu = None;
                                                    s.after_save(w, cx, |s, _, cx| {
                                                        s.glue_selected_sheets(cx)
                                                    });
                                                }),
                                            )
                                            .child(
                                                self.ui.text("Unglue entire chain", "解除整组接合"),
                                            ),
                                    )
                                },
                            )
                            .when(in_selection && self.selected_sheets.len() >= 2, |el| {
                                el.child(
                                    div()
                                        .id("ctx-sheet-glue")
                                        .role(gpui_kit::Role::MenuItem)
                                        .flex_shrink_0()
                                        .px(px(10.0))
                                        .py(px(6.0))
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(menu_hover))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, window, cx| {
                                                cx.stop_propagation();
                                                this.context_menu = None;
                                                this.after_save(window, cx, |s, _, cx| {
                                                    s.glue_selected_sheets(cx)
                                                });
                                            }),
                                        )
                                        .child(if self.ui.chinese {
                                            format!(
                                                "接合所选 {} 篇笔记",
                                                self.selected_sheets.len()
                                            )
                                        } else {
                                            format!(
                                                "Glue {} Selected Notes",
                                                self.selected_sheets.len()
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .id("ctx-sheet-merge")
                                        .role(gpui_kit::Role::MenuItem)
                                        .flex_shrink_0()
                                        .px(px(10.0))
                                        .py(px(6.0))
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(menu_hover))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, window, cx| {
                                                cx.stop_propagation();
                                                this.context_menu = None;
                                                this.after_save(window, cx, |s, w, cx| {
                                                    s.merge_selected_sheets(cx);
                                                    s.focus_editor(w, cx);
                                                });
                                            }),
                                        )
                                        .child(if self.ui.chinese {
                                            format!(
                                                "将 {} 篇合并成一篇",
                                                self.selected_sheets.len()
                                            )
                                        } else {
                                            format!(
                                                "Merge {} into one note",
                                                self.selected_sheets.len()
                                            )
                                        }),
                                )
                            })
                            .when(
                                matches!(self.library_view, LibraryFilterView::Group(_)),
                                |el| {
                                    let pinned = summary.as_ref().is_some_and(|s| s.pinned);
                                    el.child(
                                        div()
                                            .id("ctx-sheet-pin")
                                            .debug_selector(|| "ctx-sheet-pin".into())
                                            .role(gpui_kit::Role::MenuItem)
                                            .flex_shrink_0()
                                            .px(px(10.))
                                            .py(px(6.))
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .hover(move |s| s.bg(menu_hover))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |s, _, w, cx| {
                                                    cx.stop_propagation();
                                                    s.request_pin(id.clone(), !pinned, w, cx);
                                                }),
                                            )
                                            .child(self.pin_action_label(pinned))
                                            .child(
                                                div()
                                                    .text_color(self.theme().fg_muted)
                                                    .child(keys::label(Cmd::Pin, cx)),
                                            ),
                                    )
                                },
                            )
                            .child(div().h(px(1.0)).my(px(2.0)).bg(hairline))
                            .child(
                                div()
                                    .id("ctx-sheet-trash")
                                    .role(gpui_kit::Role::MenuItem)
                                    .flex_shrink_0()
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .text_color(theme.danger)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(menu_hover))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.context_menu = None;
                                            let ids = if this.selected_sheets.contains(&id_trash) {
                                                this.selected_sheets.clone()
                                            } else {
                                                vec![id_trash.clone()]
                                            };
                                            this.after_save(window, cx, move |s, _, cx| {
                                                s.trash_ids(ids, cx)
                                            });
                                        }),
                                    )
                                    .child({
                                        let count = if in_selection {
                                            self.selected_sheets.len()
                                        } else {
                                            1
                                        };
                                        if self.ui.chinese {
                                            format!("将 {count} 篇移入废纸篓")
                                        } else {
                                            format!("Move {count} to Trash")
                                        }
                                    }),
                            );
                    }
                }
                ContextMenuTarget::Editor(side) => {
                    menu_box = menu_box
                        .child(
                            div()
                                .id("ctx-ed-cut")
                                .role(gpui_kit::Role::MenuItem)
                                .flex_shrink_0()
                                .px(px(10.0))
                                .py(px(6.0))
                                .cursor_pointer()
                                .hover(move |s| s.bg(menu_hover))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.context_menu = None;
                                        let target = this.target_editor_session(side);
                                        target.update(cx, |s, cx| s.copy_or_cut(true, cx));
                                        cx.notify();
                                    }),
                                )
                                .child(self.ui.text("Cut", "剪切")),
                        )
                        .child(
                            div()
                                .id("ctx-ed-copy")
                                .role(gpui_kit::Role::MenuItem)
                                .flex_shrink_0()
                                .px(px(10.0))
                                .py(px(6.0))
                                .cursor_pointer()
                                .hover(move |s| s.bg(menu_hover))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.context_menu = None;
                                        let target = this.target_editor_session(side);
                                        target.update(cx, |s, cx| s.copy_or_cut(false, cx));
                                        cx.notify();
                                    }),
                                )
                                .child(self.ui.text("Copy", "复制")),
                        )
                        .child(
                            div()
                                .id("ctx-ed-paste")
                                .role(gpui_kit::Role::MenuItem)
                                .flex_shrink_0()
                                .px(px(10.0))
                                .py(px(6.0))
                                .cursor_pointer()
                                .hover(move |s| s.bg(menu_hover))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.context_menu = None;
                                        this.target_editor_session(side)
                                            .update(cx, |s, cx| s.paste(false, cx));
                                        cx.notify();
                                    }),
                                )
                                .child(self.ui.text("Paste", "粘贴")),
                        )
                        .child(div().h(px(1.0)).my(px(2.0)).bg(hairline))
                        .child(
                            div()
                                .id("ctx-ed-bold")
                                .role(gpui_kit::Role::MenuItem)
                                .flex_shrink_0()
                                .px(px(10.0))
                                .py(px(6.0))
                                .cursor_pointer()
                                .hover(move |s| s.bg(menu_hover))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.context_menu = None;
                                        let target = this.target_editor_session(side);
                                        target.update(cx, |s, cx| {
                                            s.toggle_inline_wrapper("**", "**", "toggle bold");
                                            cx.notify();
                                        });
                                        cx.notify();
                                    }),
                                )
                                .child(self.ui.text("Strong (**text**)", "加粗（**文字**）")),
                        )
                        .child(
                            div()
                                .id("ctx-ed-fn")
                                .role(gpui_kit::Role::MenuItem)
                                .flex_shrink_0()
                                .px(px(10.0))
                                .py(px(6.0))
                                .cursor_pointer()
                                .hover(move |s| s.bg(menu_hover))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.context_menu = None;
                                        let target = this.target_editor_session(side);
                                        target.update(cx, |s, cx| {
                                            s.insert_footnote();
                                            cx.notify();
                                        });
                                        cx.notify();
                                    }),
                                )
                                .child(self.ui.text("Insert Footnote", "插入脚注")),
                        )
                        .child(
                            div()
                                .id("ctx-ed-split")
                                .role(gpui_kit::Role::MenuItem)
                                .flex_shrink_0()
                                .px(px(10.0))
                                .py(px(6.0))
                                .cursor_pointer()
                                .hover(move |s| s.bg(menu_hover))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.context_menu = None;
                                        this.after_save(window, cx, |s, _, cx| {
                                            s.split_active_sheet(cx)
                                        });
                                    }),
                                )
                                .child(self.ui.text("Split Note Here", "在此分断笔记")),
                        );
                }
            }

            // Full-screen transparent backdrop to dismiss context menu when clicking outside
            root = root.child(
                div()
                    .id("context-menu-backdrop")
                    .occlude()
                    .absolute()
                    .inset_0()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.context_menu = None;
                            cx.notify();
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, _, _, cx| {
                            this.context_menu = None;
                            cx.notify();
                        }),
                    )
                    .child(menu_box),
            );
        }

        let root = self.render_frontmost(root, window, cx);
        let root = self.render_attachments(root, window, cx);
        self.sync_shield(root, cx)
    }
}

fn data_dir() -> PathBuf {
    resolve_active_vault_dir()
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn main() {
    if let Err(error) = sanxiu_store::profile::Profile::from_env() {
        eprintln!("{error}");
        std::process::exit(2);
    }
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    if !args.is_empty() {
        std::process::exit(cli::run(&args));
    }
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    tracing::info!("starting {}", brand::NAME);
    let app = gpui_kit::application().with_assets(gpui_kit::assets::Assets);
    if cfg!(target_os = "macos") {
        app.on_reopen(startup::reopen);
    }
    app.run(move |cx| {
        cx.set_app_identity(brand::app_id(), brand::window_name(false));
        gpui_kit::init(cx);
        fonts::init(cx);
        shortcuts::init(cx);
        sanxiu_ui::editor_element::init_editor_keybindings(cx);
        mac::init(cx);
        startup::reopen(cx);
    });
}

#[cfg(test)]
mod tests;
