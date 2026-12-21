//! Sanxiu · 散修 — Linux workspace for learning and writing (GPUI + Rust)
//! Features:
//! - Full Library sidebar (All, Last 7 Days, Favorites, Topics, Notes, Trash) + New Group / Topic
//! - Sheet List with Sort modes, Multi-select, Glued chains, Favorite/Trash/Put Back actions
//! - Centered Markdown XL Editor with IME, Clipboard, Drag-select, Split View & Markup Bar
//! - Real interactive Find & Replace (`Ctrl+F`) and Quick Open (`Ctrl+O`) using GPUI Kit `Input`
//! - Note sidebar (`Ctrl+4`) with outline, annotations, elements, tags and counts
//! - Export Preview & Save to Disk (Markdown / Text / HTML / RTF / EPUB 3) + library backups
mod agent;
mod brand;
mod commands;
mod delivery;
mod drive;
mod fonts;
mod history;
mod library_view;
#[cfg(feature = "frame-metrics")]
mod metrics_probe;
mod navigation;
mod saving;
mod sync;
mod toolbar;
mod vps;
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
use writer_core::{
    ByteOffset, EditTransaction, GroupId, InlineObject, MatchField, ObjectId, ObjectKind,
    SearchOptions, Selection, SheetId, SheetSnapshot, SortMode, SubDocument, find_in_sheet,
    project_multi_selection,
};
use writer_io::{
    ExportMode, ExportScope, build_export_plan,
    external_folder::{ExternalFolderMount, ExternalSyncEvent},
    html_rtf::{render_html_with_style, render_rtf},
    publish::write_epub3,
    render_export_ir,
    styles::{ExportStyleIr, parse_ulss},
};
use writer_store::library::SearchScope;
use writer_store::{
    backup::BackupManager,
    library::{GroupNode, LibraryRepository, SheetSummary, WorkspaceState},
    preferences::{ThemeMode, WriterPreferences, resolve_active_vault_dir, save_active_vault_dir},
    writer_queue::WriterStore,
};
use writer_ui::theme::metrics;
use writer_ui::{
    code_highlight::{installed_cjk_fonts, installed_code_fonts, installed_latin_fonts},
    dashboard::{DashboardAction, DashboardProps, SidebarSection, render_dashboard_panel},
    editor_element::EditorView,
    editor_session::EditorSession,
    split_view::InterfaceVisibility,
    theme::WriterTheme,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveResizeDivider {
    Library,
    SheetList,
    SplitEditor,
    Dashboard,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LibraryFilterView {
    All,
    Last7Days,
    Favorites,
    Trash,
    Group(GroupId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditorPaneSide {
    Primary,
    Secondary,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ContextMenuTarget {
    Group(GroupId),
    Sheet { id: SheetId, trashed: bool },
    Editor(EditorPaneSide),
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
    FindReplace,
    ExportDialog,
    LibraryBackups,
    NewProjectDialog,
    ExternalFolderDialog,
    PreferencesDialog,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrefsTab {
    General,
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
    changed_sheets: HashSet<SheetId>,
    secondary_id: Option<SheetId>,
    applied_prefs: Option<WriterPreferences>,
    navigation: navigation::Navigation,
    delivery: delivery::Delivery,
    list: library_view::SheetList,
    ui: toolbar::Chrome,
    keyword_undo: Option<(SheetId, String, bool)>,
    backup_panel: history::BackupPanel,
    project_layouts: HashMap<GroupId, writer_store::m04_ops::ProjectLayout>,
    prior_focus: Option<FocusHandle>,

    backup_busy: bool,
    sync: sync::Panel,

    store: Arc<WriterStore>,
    repo: LibraryRepository,
    backups: BackupManager,
    data_root: PathBuf,
    groups: Vec<GroupNode>,
    projects: Vec<GroupNode>,
    sheets: Vec<SheetSummary>,
    library_view: LibraryFilterView,
    active_group_id: GroupId,
    active_sheet_id: Option<SheetId>,
    active_editor_pane: EditorPaneSide,
    sort_mode: SortMode,
    editor_session: Entity<EditorSession>,
    editor_view: Entity<EditorView>,
    secondary_session: Option<Entity<EditorSession>>,
    secondary_view: Option<Entity<EditorView>>,
    selected_sheets: Vec<SheetId>,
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
    renaming_group: Option<GroupId>,
    collapsed_groups: std::collections::HashSet<GroupId>,
    context_menu: Option<ContextMenuState>,
    find_hit_index: Option<usize>,
    find_show_replace: bool,
    quick_open_selected: usize,
    nav_history: Vec<SheetId>,
    nav_history_index: usize,
    saved_hide_dashboard: bool,
    // Export dialog & custom ULSS style state
    export_format: ExportFormatKind,
    export_style_idx: usize,
    export_show_ulss_editor: bool,
    custom_ulss_input: Entity<InputState>,
    custom_style_override: Option<ExportStyleIr>,
    // Project management UI state
    expanded_projects: std::collections::HashSet<GroupId>,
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
        backups: BackupManager,
        data_root: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let seed = store.is_new_library();
        Self::from_store(store, repo, backups, data_root, seed, window, cx)
    }

    fn from_store(
        store: Arc<WriterStore>,
        repo: LibraryRepository,
        backups: BackupManager,
        data_root: PathBuf,
        seed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        if !store.is_read_only() {
            let cutoff = now_secs().saturating_sub(30 * 86_400);
            let _ = store.purge_trashed_sheets(cutoff);
            let _ = store.gc_orphan_assets();
        }
        let (saved, extras) = repo.load_workspace_with_extras().unwrap_or_default();
        let mut groups = repo.list_groups().unwrap_or_default();
        let projects = repo.list_projects().unwrap_or_default();
        let active_group_id = if groups.iter().any(|g| g.id == saved.active_group_id) {
            saved.active_group_id
        } else {
            GroupId("inbox".into())
        };

        let mut sheets = repo
            .list_sheets_in_group(&active_group_id)
            .unwrap_or_default();
        // B01: Only seed demo sheet on a brand-new empty library (total sheets including trash == 0).
        // If the user deleted/trashed the last sheet, NEVER re-seed or panic on restart.
        if seed
            && !store.is_read_only()
            && sheets.is_empty()
            && repo
                .total_sheet_count_including_trash()
                .is_ok_and(|n| n == 0)
        {
            seed_initial_sheet(&store, &active_group_id);
            groups = repo.list_groups().unwrap_or_default();
            sheets = repo
                .list_sheets_in_group(&active_group_id)
                .unwrap_or_default();
        }

        let mut active_sheet_id: Option<SheetId> = saved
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
                SheetSnapshot::new(
                    SheetId("empty-placeholder".into()),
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
        {
            let store_for_assets = store.clone();
            let asset_root = store_for_assets.assets().root().to_path_buf();
            editor_view.update(cx, |view, _| {
                view.asset_root = Some(asset_root);
                view.dotlottie_importer =
                    Some(std::rc::Rc::new(move |paths, sheet_id, target, cx| {
                        let store_for_task = store_for_assets.clone();
                        let target_sheet = sheet_id.clone();
                        let task = cx.background_spawn(async move {
                            paths
                                .into_iter()
                                .filter(|path| {
                                    writer_ui::preview::is_image_path(path)
                                        || writer_ui::preview::is_dotlottie_path(path)
                                })
                                .map(|path| import_editor_asset(&store_for_task, &sheet_id, &path))
                                .collect::<Result<Vec<_>, String>>()
                        });
                        cx.spawn(async move |this, cx| {
                            if let Ok(paths) = task.await {
                                let _ = this.update(cx, |view, cx| {
                                    if view.session.read(cx).snapshot.id == target_sheet {
                                        view.session.update(cx, |session, cx| {
                                            if session.insert_images_at_block(target, &paths) {
                                                cx.notify();
                                            }
                                        });
                                    }
                                    cx.notify();
                                });
                            }
                        })
                        .detach();
                    }));
            });
        }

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
        let project_name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Topic name, e.g. Circuit design"));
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
            backup_panel: Default::default(),
            project_layouts: HashMap::new(),
            prior_focus: None,
            backup_busy: false,
            sync: sync::Panel::new(&data_root, window, cx),
            store,
            repo,
            backups,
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
            library_width: writer_ui::theme::metrics::LIBRARY_DEFAULT_WIDTH_PX,
            sheet_list_width: writer_ui::theme::metrics::SHEET_LIST_DEFAULT_WIDTH_PX,
            dashboard_width: writer_ui::theme::metrics::DASHBOARD_DEFAULT_WIDTH_PX,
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
        ws.reveal_selection();
        if ws.active_sheet_id.is_some() {
            ws.focus_editor(window, cx);
        } else {
            window.focus(&ws.shell_focus, cx);
        }
        ws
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
                .filter(|s| s.created_at >= now - 7 * 86_400)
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
        let placeholder = SheetSnapshot::new(
            SheetId("empty-placeholder".into()),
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
        target: Option<GroupId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.saved(cx) || self.has_child(cx) {
            return;
        }
        let new_id = SheetId::generate();
        // L04: Brand-new sheet starts truly empty (0 words, no placeholder `# Untitled`)
        let group = target.as_ref().unwrap_or(&self.active_group_id).clone();
        let snap = SheetSnapshot::new(new_id.clone(), group.clone(), "");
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
        parent: Option<GroupId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let idx = self.groups.len() + 1;
        let gid = GroupId(format!("grp-{}", &uuid::Uuid::new_v4().to_string()[..8]));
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
        gid: GroupId,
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

    fn delete_group_node(&mut self, gid: GroupId, cx: &mut Context<Self>) {
        self.context_menu = None;
        if !self.saved(cx) || self.has_child(cx) {
            return;
        }
        match self.repo.delete_group(&gid, now_secs()) {
            Ok(()) => {
                self.refresh_lists();
                if !self.groups.iter().any(|g| g.id == self.active_group_id) {
                    self.active_group_id = GroupId("inbox".into());
                    self.library_view = LibraryFilterView::Group(self.active_group_id.clone());
                }
                self.reconcile_deleted(cx);
                self.status_banner = "Group moved to Trash".into();
            }
            Err(e) => self.status_banner = format!("Cannot delete group · {e}"),
        }
        cx.notify();
    }

    fn duplicate_sheet_action(&mut self, sid: SheetId, cx: &mut Context<Self>) {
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

    /// Build depth-first flattened list of Notes groups `(GroupNode, depth, has_children)` respecting `collapsed_groups`.
    fn flattened_notes_tree(&self) -> Vec<(GroupNode, usize, bool)> {
        let notes: Vec<&GroupNode> = self
            .groups
            .iter()
            .filter(|g| g.space_id == "notes")
            .collect();
        let mut out = Vec::new();
        fn walk(
            notes: &[&GroupNode],
            parent: Option<&GroupId>,
            depth: usize,
            collapsed: &std::collections::HashSet<GroupId>,
            out: &mut Vec<(GroupNode, usize, bool)>,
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

    fn put_back_trashed_sheet(&mut self, sheet_id: SheetId, cx: &mut Context<Self>) {
        if let Ok(target_group) = self.repo.restore_trashed_sheet(&sheet_id, now_secs()) {
            self.status_banner = format!("Restored note to '{}'", target_group.0);
            self.refresh_lists();
            cx.notify();
        }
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

    fn open_sheet_in_secondary(&mut self, sheet_id: SheetId, cx: &mut Context<Self>) {
        if self.has_child(cx) || !self.saved(cx) {
            return;
        }
        let Ok(snap) = self.store.load_sheet(&sheet_id) else {
            return;
        };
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
            cx.notify();
            return;
        }
        self.spawn_secondary_pane(snap_to_open, shared_hist, cx);
        self.active_editor_pane = EditorPaneSide::Secondary;
    }

    fn toggle_split_editor(&mut self, cx: &mut Context<Self>) {
        if !self.saved(cx) || self.has_child(cx) || self.active_sheet_id.is_none() {
            return;
        }
        if self.secondary_session.is_some() {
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
        snap: SheetSnapshot,
        initial_history: Option<writer_core::HistoryStack>,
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
        {
            let store_for_assets = self.store.clone();
            let asset_root = store_for_assets.assets().root().to_path_buf();
            sec_view.update(cx, |view, _| {
                view.asset_root = Some(asset_root);
                view.dotlottie_importer =
                    Some(std::rc::Rc::new(move |paths, sheet_id, target, cx| {
                        let store_for_task = store_for_assets.clone();
                        let target_sheet = sheet_id.clone();
                        let task = cx.background_spawn(async move {
                            paths
                                .into_iter()
                                .filter(|path| {
                                    writer_ui::preview::is_image_path(path)
                                        || writer_ui::preview::is_dotlottie_path(path)
                                })
                                .map(|path| import_editor_asset(&store_for_task, &sheet_id, &path))
                                .collect::<Result<Vec<_>, String>>()
                        });
                        cx.spawn(async move |this, cx| {
                            if let Ok(paths) = task.await {
                                let _ = this.update(cx, |view, cx| {
                                    if view.session.read(cx).snapshot.id == target_sheet {
                                        view.session.update(cx, |session, cx| {
                                            if session.insert_images_at_block(target, &paths) {
                                                cx.notify();
                                            }
                                        });
                                    }
                                    cx.notify();
                                });
                            }
                        })
                        .detach();
                    }));
            });
        }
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
        let key = event.keystroke.key.as_str();
        let ctrl = event.keystroke.modifiers.control;
        let alt = event.keystroke.modifiers.alt;
        let shift = event.keystroke.modifiers.shift;

        if self.sync.blocking() || (self.sync.busy() && self.on_sync_tab()) {
            if key == "escape" {
                self.cancel_sync(cx);
            }
            return;
        }
        if !self.waiting_for_save {
            if self.overlay == OverlayMode::LibraryBackups
                && !ctrl
                && !shift
                && !alt
                && self.backup_key(key, window, cx)
            {
                return;
            }
            if self.overlay == OverlayMode::ExportDialog && self.delivery_key(key, window, cx) {
                return;
            }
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
        if self.handle_find_key(event, window, cx) {
            return;
        }
        if self.overlay == OverlayMode::PreferencesDialog && ctrl && !alt && key == "tab" {
            self.cycle_preferences(shift, window, cx);
            return;
        }
        if self.overlay != OverlayMode::None {
            if key == "escape"
                || (ctrl
                    && matches!(
                        (self.overlay, key),
                        (OverlayMode::PreferencesDialog, ",")
                            | (OverlayMode::ExportDialog, "6")
                            | (OverlayMode::QuickOpen, "o")
                    ))
            {
                if self.open_font_picker.take().is_some() {
                    window.focus(&self.shell_focus, cx);
                    cx.notify();
                } else {
                    self.leave_overlay(window, cx);
                }
            } else if self.overlay == OverlayMode::FindReplace && ctrl && key == "g" {
                self.jump_to_find_hit(if shift { -1 } else { 1 }, cx);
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
        if ctrl && !alt && !shift && key == "w" {
            self.close_window(window, cx);
            return;
        }
        if key == "escape" && self.hidden_restore_stack.is_some() {
            self.toggle_hide_interface(window, cx);
            return;
        }
        if self
            .target_editor_session(self.active_editor_pane)
            .read(cx)
            .child_active()
        {
            return;
        }
        if self.handle_navigation_key(event, window, cx) {
            return;
        }
        if ctrl && !alt && !shift && key == "l" {
            self.show_pane(Pane::Sheets, false, window, cx);
            self.show_sheet_filter = true;
            window.focus(&self.sheet_filter_input.read(cx).focus_handle(cx), cx);
            cx.notify();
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

        // Preserve the existing section shortcuts independently of the pane toggle.
        if ctrl
            && shift
            && !alt
            && let Some(section) = SidebarSection::shortcut(key)
        {
            self.show_pane(Pane::Dashboard, false, window, cx);
            self.dashboard.reveal(section);
            cx.notify();
            return;
        }
        if ctrl && alt && !shift && key == "3" {
            self.after_save(window, cx, |s, w, cx| {
                s.toggle_split_editor(cx);
                s.focus_editor(w, cx);
            });
            return;
        }
        if ctrl && shift && !alt && key == "s" {
            self.open_sync(window, cx);
            return;
        }
        if ctrl && !shift && !alt && key == "," {
            if self.overlay == OverlayMode::PreferencesDialog {
                self.overlay = OverlayMode::None;
                cx.notify();
            } else {
                self.open_preferences_dialog(window, cx);
            }
            return;
        }
        if ctrl && !shift && !alt && key == "." {
            self.toggle_hide_interface(window, cx);
            return;
        }
        if ctrl && alt && !shift && key == "l" {
            self.prefs.theme = if self.prefs.theme == ThemeMode::Dark {
                ThemeMode::Light
            } else {
                ThemeMode::Dark
            };
            self.apply_preferences_to_ui(true, cx);
            self.status_banner = if self.dark_theme {
                self.ui
                    .text("Switched to Dark theme", "已切换至深色主题")
                    .into()
            } else {
                self.ui
                    .text("Switched to Light theme", "已切换至浅色主题")
                    .into()
            };
            cx.notify();
            return;
        }
        if ctrl && !shift && !alt && key == "1" {
            self.show_pane(Pane::Library, true, window, cx);
            return;
        }
        if ctrl && !shift && !alt && key == "2" {
            self.show_pane(Pane::Sheets, true, window, cx);
            return;
        }
        if ctrl && !shift && !alt && key == "3" {
            self.active_editor_pane = EditorPaneSide::Primary;
            self.focus_editor(window, cx);
            cx.notify();
            return;
        }
        if ctrl && !shift && !alt && key == "4" {
            self.show_pane(Pane::Dashboard, true, window, cx);
            return;
        }
        if ctrl && !shift && !alt && key == "n" {
            self.after_save(window, cx, Self::create_new_sheet);
            return;
        }
        if ctrl && shift && !alt && key == "n" {
            self.create_new_group(None, window, cx);
            return;
        }
        if ctrl && !shift && !alt && key == "[" {
            self.navigate_history(-1, cx);
            return;
        }
        if ctrl && !shift && !alt && key == "]" {
            self.navigate_history(1, cx);
            return;
        }
        if ctrl && !shift && !alt && key == "backspace" {
            self.after_save(window, cx, |s, w, cx| {
                s.trash_active_sheet(cx);
                s.focus_editor(w, cx);
            });
            return;
        }
        if ctrl && shift && !alt && key == "b" {
            self.after_save(window, cx, |s, _, cx| s.split_active_sheet(cx));
            return;
        }
        if ctrl && !shift && !alt && key == "o" {
            if self.overlay == OverlayMode::QuickOpen {
                self.overlay = OverlayMode::None;
            } else {
                self.enter_overlay(OverlayMode::QuickOpen, window, cx);
                self.quick_open_selected = 0;
                let fh = self.quick_open_input.read(cx).focus_handle(cx);
                window.focus(&fh, cx);
            }
            cx.notify();
            return;
        }
        if ctrl && !shift && !alt && (key == "f" || key == "h") {
            self.enter_overlay(OverlayMode::FindReplace, window, cx);
            self.find_hit_index = None;
            if key == "h" {
                self.find_show_replace = true;
            }
            let fh = self.find_input.read(cx).focus_handle(cx);
            window.focus(&fh, cx);
            cx.notify();
            return;
        }
        if ctrl && !alt && key == "g" {
            self.jump_to_find_hit(if shift { -1 } else { 1 }, cx);
            return;
        }
        if (ctrl && !shift && !alt && key == "6") || (ctrl && shift && !alt && key == "p") {
            self.after_save(window, cx, Self::open_export);
            cx.notify();
            return;
        }
        // Ctrl+S waits for the normal save queue. It never creates a separate snapshot.
        if ctrl
            && !shift
            && !alt
            && key == "s"
            && self.command_target().is_some()
            && !self.has_child(cx)
            && !self.store.is_read_only()
        {
            self.after_save(window, cx, |s, _, cx| {
                s.status_banner = s.ui.text("Saved", "已保存").into();
                cx.notify();
            });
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
            ActiveResizeDivider::SheetList => {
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
                .gap(px(4.0))
                .text_sm();

            let smart_items = [
                (
                    "lib-all",
                    "book-open",
                    self.ui.text("All", "全部"),
                    LibraryFilterView::All,
                ),
                (
                    "lib-7d",
                    "calendar",
                    self.ui.text("Last 7 Days", "最近七天"),
                    LibraryFilterView::Last7Days,
                ),
                (
                    "lib-fav",
                    "star",
                    self.ui.text("Favorites", "个人收藏"),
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
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(5.0))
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
                        .child(label),
                );
            }

            lib_col = self.render_projects(lib_col, window, cx);
            // NOTES section
            lib_col = lib_col.child(
                div()
                    .pt(px(10.0))
                    .pb(px(2.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_xs()
                    .text_color(muted)
                    .child(self.ui.text("NOTES", "笔记"))
                    .child(
                        div()
                            .id("btn-add-group")
                            .role(gpui_kit::Role::Button)
                            .aria_label(self.ui.text("New group", "新建组"))
                            .px(px(5.0))
                            .rounded(px(3.0))
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| {
                                    this.create_new_group(None, window, cx)
                                }),
                            )
                            .child("+"),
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
                let indent_px = 8.0 + (depth as f32) * 14.0;

                if is_renaming {
                    lib_col = lib_col.child(
                        div()
                            .pl(px(indent_px))
                            .pr(px(4.0))
                            .py(px(2.0))
                            .flex()
                            .items_center()
                            .gap(px(4.0))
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
                    .pr(px(8.0))
                    .py(px(4.0))
                    .rounded(px(5.0))
                    .bg(if is_active { sidebar_sel_bg } else { bg_lib })
                    .text_color(if is_active && self.ui.library_focus.is_focused(window) {
                        theme.active_selection_fg
                    } else {
                        fg
                    })
                    .flex()
                    .items_center()
                    .gap(px(4.0))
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
                    row = row.child(
                        div()
                            .id(gpui_kit::ElementId::Name(
                                format!("grp-exp-{}", gid_toggle.0).into(),
                            ))
                            .w(px(14.0))
                            .text_xs()
                            .text_color(muted)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    if !this.collapsed_groups.remove(&gid_toggle) {
                                        this.collapsed_groups.insert(gid_toggle.clone());
                                    }
                                    cx.notify();
                                }),
                            )
                            .child(if is_collapsed { "▸" } else { "▾" }),
                    );
                }

                let name = if g.id.0 == "inbox" && g.name == "Inbox" {
                    self.ui.text("Inbox", "收件箱")
                } else {
                    &g.name
                };
                row = row
                    .role(gpui_kit::Role::TreeItem)
                    .aria_label(name.to_owned())
                    .child(div().flex_1().min_w_0().truncate().child(name.to_owned()))
                    .child(div().text_xs().child(g.sheet_count.to_string()));
                lib_col = lib_col.child(row);
            }

            // EXTERNAL FOLDERS section (I07)
            lib_col = lib_col.child(
                div()
                    .pt(px(10.0))
                    .pb(px(2.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_xs()
                    .text_color(muted)
                    .child(self.ui.text("EXTERNAL FOLDERS", "外部文件夹"))
                    .child(
                        div()
                            .id("btn-add-external")
                            .role(gpui_kit::Role::Button)
                            .aria_label(self.ui.text("External folder", "外部文件夹"))
                            .px(px(5.0))
                            .rounded(px(3.0))
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| {
                                    this.open_external_folder_dialog(window, cx)
                                }),
                            )
                            .child("+"),
                    ),
            );
            if let Some(ext_path) = &self.external_mount_path {
                let dir_label = ext_path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| ext_path.display().to_string());
                lib_col = lib_col.child(
                    div()
                        .id("lib-external-folder")
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(5.0))
                        .text_xs()
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                this.open_external_folder_dialog(window, cx)
                            }),
                        )
                        .child(format!("📂 {dir_label} ({})", self.external_files.len())),
                );
            }

            // TRASH
            let trash_active = self.library_view == LibraryFilterView::Trash;
            lib_col = lib_col.child(
                div()
                    .id("lib-trash")
                    .mt(px(12.0))
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(5.0))
                    .bg(if trash_active { sidebar_sel_bg } else { bg_lib })
                    .text_color(
                        if trash_active && self.ui.library_focus.is_focused(window) {
                            theme.active_selection_fg
                        } else {
                            muted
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
                    .child(self.ui.text("Trash", "废纸篓")),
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
                                ActiveResizeDivider::SheetList,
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
        let primary_content = if self.active_sheet_id.is_none() {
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
            .capture_key_down(cx.listener(|s, _, _, _| s.sync.schedule.activity()))
            .capture_any_mouse_down(cx.listener(|s, _, _, _| s.sync.schedule.activity()))
            .on_scroll(cx.listener(|s, _, _, _| s.sync.schedule.activity()))
            .on_key_down(cx.listener(Self::handle_shell_key_down))
            .on_mouse_move(cx.listener(|s, event, w, cx| {
                s.sync.schedule.activity();
                s.handle_shell_mouse_move(event, w, cx);
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::handle_shell_mouse_up))
            .flex()
            .flex_col()
            .size_full()
            .text_color(fg)
            .bg(bg_editor);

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
                                                    .child("Ctrl+P"),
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
        self.sync_shield(root)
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

/// Copy a supported editor attachment into the content-addressed Vault and
/// return the stable URI that is stored in the note source. Keeping the
/// original extension in the URI lets the reader choose the correct image or
/// dotLottie decoder while the on-disk blob remains extensionless.
fn import_editor_asset(
    store: &WriterStore,
    sheet_id: &SheetId,
    path: &std::path::Path,
) -> Result<PathBuf, String> {
    let mime = writer_ui::preview::asset_mime_for_path(path)
        .ok_or_else(|| format!("unsupported editor attachment: {}", path.display()))?;
    if writer_ui::preview::is_dotlottie_path(path) {
        writer_io::dotlottie::inspect_dotlottie_path(path).map_err(|error| error.to_string())?;
    }
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| extension.to_ascii_lowercase())
        .ok_or_else(|| format!("attachment has no usable extension: {}", path.display()))?;
    let role = if writer_ui::preview::is_dotlottie_path(path) {
        "dotlottie"
    } else {
        "image"
    };
    let hash = store
        .import_asset_for_sheet(sheet_id, path, mime, role, now_secs())
        .map_err(|error| error.to_string())?;
    Ok(PathBuf::from(format!("asset://{}.{}", hash.0, extension)))
}

fn seed_initial_sheet(store: &WriterStore, group_id: &GroupId) -> SheetSnapshot {
    let demo_id = SheetId("demo-m03".into());
    let text = "# 合上书，我还记得什么？\n## 先试着讲一遍\n主动回忆(fn)时，我才发现，有些概念读着很熟，自己却讲不清楚。\n\n## 给自己出一道题\n> 如果要教朋友一个刚学会的概念，我会举什么例子？\n\n- 合上资料，用自己的话解释一次。\n- 对照原文，补上刚才漏掉的条件。\n- 明天换个例子，再试一次。";
    let fn_start = text.find("(fn)").expect("demo marker");
    let mut snap = SheetSnapshot::new(demo_id, group_id.clone(), text);
    snap.objects.push(InlineObject {
        id: ObjectId("fn-demo-1".into()),
        start: ByteOffset(fn_start),
        end: ByteOffset(fn_start + 4),
        kind: ObjectKind::Footnote {
            body: SubDocument::new("合上书，先从记忆中找答案，再翻回去核对。"),
        },
    });
    let _ = store.create_sheet(snap.clone(), now_secs());
    snap
}

fn handle_cli_args(repo: &LibraryRepository) -> Option<i32> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let first = args.first()?.as_str();
    match first {
        "new-sheet" => {
            use std::io::Read;
            let group_id = args
                .windows(2)
                .find(|w| w[0] == "--group")
                .map(|w| GroupId(w[1].clone()))
                .unwrap_or_else(|| GroupId("inbox".into()));
            let mut body = String::new();
            if let Err(e) = std::io::stdin().read_to_string(&mut body) {
                eprintln!("Cannot read UTF-8 input · {e}");
                return Some(1);
            }
            let sid = SheetId::generate();
            let snap = SheetSnapshot::new(sid.clone(), group_id, &body);
            match WriterStore::open_exclusive(data_dir())
                .and_then(|store| store.create_sheet_at_start(snap, now_secs()))
            {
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
                        let title = if s.title.is_empty() {
                            "Untitled"
                        } else {
                            &s.title
                        };
                        println!("{}\t{}", s.id.0, title);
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
            match delivery::export_cli(repo, SheetId(sid.clone())) {
                Ok(text) => {
                    println!("{text}");
                    Some(0)
                }
                Err(err) => {
                    eprintln!("Export failed · {err}");
                    Some(1)
                }
            }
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
                    eprintln!("rejected invalid or unsafe deep-link");
                    Some(1)
                }
            }
        }
        _ => {
            eprintln!("Unknown command. Use writer --help");
            Some(2)
        }
    }
}

fn main() {
    if let Err(error) = writer_store::profile::Profile::from_env() {
        eprintln!("{error}");
        std::process::exit(2);
    }
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let command = std::env::args_os().nth(1);
    if matches!(
        command.as_deref().and_then(|s| s.to_str()),
        Some("--help" | "-h")
    ) {
        println!(
            "{} — Personal learning workspace for Linux",
            brand::BILINGUAL_NAME
        );
        println!("Usage:");
        println!("  writer                             Launch desktop GUI");
        println!(
            "  writer new-sheet [--group ID]      Insert stdin at the start of the group as a new note"
        );
        println!("  writer list-sheets [--group ID]    List notes in a group (default: inbox)");
        println!("  writer export <SHEET_ID>           Export a note as Markdown to stdout");
        println!(
            "  writer restore-bundle FILE DIR     Verify and restore a sync snapshot to an empty directory"
        );
        println!("  writer export-bundle FILE OUTPUT   Export a self-contained recovery bundle");
        println!(
            "  writer verify-vault DIR            Check a local vault without opening it for editing"
        );
        println!(
            "  writer recover-assets DIR BACKUP   Repair attachments from one verified backup directory"
        );
        println!(
            "  writer list-repository DIR NAME    List snapshots for a sync name in an offline copy"
        );
        println!(
            "  writer verify-repository DIR NAME  Fully verify each snapshot in an offline copy"
        );
        println!(
            "  writer read-note <ID> [--json]     Read one saved note as Markdown or JSON (read-only)"
        );
        println!("  writer open <writer-local://...>   Validate and print local deep-link target");
        return;
    }
    // Recovery must never open the active vault or inherit its sync settings.
    if let Some(
        cmd @ ("restore-bundle" | "export-bundle" | "verify-vault" | "recover-assets"
        | "list-repository" | "verify-repository"),
    ) = command.as_deref().and_then(|s| s.to_str())
    {
        let args = std::env::args_os().skip(2).collect::<Vec<_>>();
        if args.len() != if cmd == "verify-vault" { 1 } else { 2 } {
            eprintln!("Invalid recovery arguments. See writer --help");
            std::process::exit(2);
        }
        if let Err(e) = sync::recovery_command(cmd, &args) {
            eprintln!("Recovery failed · {e}");
            std::process::exit(1);
        }
        return;
    }
    let choice = writer_store::preferences::ambiguous_vaults();
    if choice.is_some() && std::env::args_os().len() > 1 {
        eprintln!(
            "Two libraries found. Specify WRITER_DATA_DIR or choose a library in {}.",
            brand::NAME
        );
        std::process::exit(2);
    }
    // The read-only endpoint must never create, upgrade or repair a library.
    if command.as_deref() == Some(std::ffi::OsStr::new("read-note")) {
        std::process::exit(agent::read_note(&data_dir().join("library.sqlite")));
    }
    if command.is_some() {
        if command.as_deref() == Some(std::ffi::OsStr::new("new-sheet"))
            && writer_store::profile::needs_confirmation(&data_dir())
            && std::env::var_os("SANXIU_ALLOW_SHARED_VAULT").as_deref()
                != Some(std::ffi::OsStr::new("1"))
        {
            eprintln!(
                "Other users may access this vault. Review its permissions first or set SANXIU_ALLOW_SHARED_VAULT=1 for this invocation."
            );
            std::process::exit(2);
        }
        let repo = LibraryRepository::read_only(data_dir().join("library.sqlite"));
        std::process::exit(handle_cli_args(&repo).unwrap_or(2));
    }
    let paths = choice.map_or_else(|| vec![data_dir()], |(a, b)| vec![a, b]);

    tracing::info!("starting {}", brand::NAME);

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            cx.set_app_identity(brand::app_id(), brand::window_name(false));
            gpui_kit::init(cx);
            fonts::init(cx);
            writer_ui::editor_element::init_editor_keybindings(cx);
            let bounds = Bounds::centered(None, size(px(1360.0), px(840.0)), cx);
            let window_opts = WindowOptions {
                app_id: Some(brand::app_id().into()),
                icon: Some(brand::window_icon()),
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            };

            gpui_kit::open_window(window_opts, cx, move |window, cx| {
                window.set_window_title(brand::window_name(true));
                cx.new(|cx| startup::Startup::new(paths, window, cx))
            })
            .detach();
        });
}

#[cfg(test)]
mod tests;
