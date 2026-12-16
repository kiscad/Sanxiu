//! Ulysses-style Linux Desktop Workspace (GPUI + Rust)
//! Features:
//! - Full Library sidebar (All, Last 7 Days, Favorites, Projects, Notes, Trash) + New Group / Project
//! - Sheet List with Sort modes, Multi-select, Glued chains, Favorite/Material/Trash/Put Back actions
//! - Centered Ulysses Markdown XL Editor with IME, Clipboard, Drag-select, Split View & Markup Bar
//! - Real interactive Find & Replace (`Ctrl+F`) and Quick Open (`Ctrl+O`) using GPUI Kit `Input`
//! - Interactive 6-tab Dashboard (`Ctrl+4`) with Favorite/Material/Keywords/Goals/Outline jump
//! - Export Preview & Save to Disk (Markdown / HTML / RTF / EPUB 3) + Versions & Online Backups UI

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
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use writer_core::{
    ByteOffset, EditTransaction, GoalDirection, GroupId, InlineObject, MatchField, ObjectId,
    ObjectKind, SearchOptions, Selection, SheetId, SheetSnapshot, SortMode, SubDocument,
    build_replace_all_edits, find_in_sheet, project_multi_selection, rank_quick_open,
};
use writer_io::{
    ExportMode, ExportScope, build_export_plan,
    external_folder::{ExternalFolderMount, ExternalSyncEvent},
    html_rtf::{render_html, render_rtf},
    publish::{export_via_pandoc_docx, export_via_typst_pdf, write_epub3},
    render_export_ir,
    styles::{ExportStyleIr, PageSize, parse_ulss},
};
use writer_store::{
    backup::{BackupManager, BackupManifest},
    library::{GroupNode, LibraryRepository, SheetSummary, WorkspaceState},
    preferences::{ThemeMode, WriterPreferences, resolve_active_vault_dir, save_active_vault_dir},
    writer_queue::WriterStore,
};
use writer_ui::{
    code_highlight::{installed_cjk_fonts, installed_code_fonts, installed_latin_fonts},
    dashboard::{DashboardAction, DashboardProps, DashboardTab, render_dashboard_panel},
    editor_element::{ContinuousSheetItem, EditorView},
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
    VersionsBackups,
    NewProjectDialog,
    ExternalFolderDialog,
    PreferencesDialog,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrefsTab {
    General,
    FontsTheme,
    Markdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FontPickerSlot {
    Cjk,
    Latin,
    Code,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HistorySubTab {
    Versions,
    Backups,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProjectTemplateKind {
    Blank,
    Novel,
    NonFiction,
    AcademicPaper,
}

impl ProjectTemplateKind {
    const ALL: [Self; 4] = [
        Self::Blank,
        Self::Novel,
        Self::NonFiction,
        Self::AcademicPaper,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Blank => "Blank Project",
            Self::Novel => "Novel (Chapters + Characters)",
            Self::NonFiction => "Non-Fiction (Outline + Research)",
            Self::AcademicPaper => "Paper (Abstract + Sections)",
        }
    }

    fn seed_sheets(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::Blank => &[("main", "")],
            Self::Novel => &[
                ("main", "# Chapter 1\n\nBegin your story here.\n"),
                (
                    "pending",
                    "# Scene Ideas\n\n- Opening hook\n- Inciting incident\n",
                ),
                (
                    "templates",
                    "# Character Sheet\n\n## Name\n\n## Motivation\n\n## Arc\n",
                ),
            ],
            Self::NonFiction => &[
                ("main", "# Introduction\n\nState the core thesis.\n"),
                ("pending", "# Research Notes\n\n- Key sources\n- Quotes\n"),
                (
                    "templates",
                    "# Chapter Template\n\n## Key Takeaway\n\n## Evidence\n",
                ),
            ],
            Self::AcademicPaper => &[
                (
                    "main",
                    "# Title\n\n## Abstract\n\n## 1. Introduction\n\n## 2. Method\n\n## 3. Results\n",
                ),
                ("pending", "# References & Citations\n\n"),
                ("templates", "# Literature Note\n\n- Author:\n- Finding:\n"),
            ],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExportFormatKind {
    Markdown,
    PlainText,
    Html,
    Rtf,
    Epub3,
    Pdf,
    Docx,
}

impl ExportFormatKind {
    fn label(self) -> &'static str {
        match self {
            Self::Markdown => "Markdown",
            Self::PlainText => "Plain Text",
            Self::Html => "HTML",
            Self::Rtf => "RTF",
            Self::Epub3 => "EPUB 3",
            Self::Pdf => "PDF (Typst)",
            Self::Docx => "DOCX (Pandoc)",
        }
    }

    fn ext(self) -> &'static str {
        match self {
            Self::Markdown => "md",
            Self::PlainText => "txt",
            Self::Html => "html",
            Self::Rtf => "rtf",
            Self::Epub3 => "epub",
            Self::Pdf => "pdf",
            Self::Docx => "docx",
        }
    }
}

struct WriterWorkspace {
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
    dashboard_tab: DashboardTab,
    goal_words: usize,
    goal_direction: GoalDirection,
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
    saved_hide_markup_bar: bool,
    // Export dialog & custom ULSS style state
    export_format: ExportFormatKind,
    export_style_idx: usize,
    export_show_ulss_editor: bool,
    custom_ulss_input: Entity<InputState>,
    custom_style_override: Option<ExportStyleIr>,
    // Project management UI state
    expanded_projects: std::collections::HashSet<GroupId>,
    project_name_input: Entity<InputState>,
    project_template: ProjectTemplateKind,
    // External Folder sync UI state (I07)
    external_folder_input: Entity<InputState>,
    external_mount: Option<ExternalFolderMount>,
    external_mount_path: Option<PathBuf>,
    external_files: Vec<PathBuf>,
    external_sync_status: String,
    // Vault-scoped Preferences (`<vault>/preferences.json`)
    prefs: WriterPreferences,
    prefs_tab: PrefsTab,
    open_font_picker: Option<FontPickerSlot>,
    font_search_input: Entity<InputState>,
    vault_path_input: Entity<InputState>,
    prefs_notice: String,
    // Versions & Backups cache
    history_tab: HistorySubTab,
    cached_versions: Vec<(String, u64, String, i64)>,
    cached_backups: Vec<BackupManifest>,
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
        let saved = repo.load_workspace_state().unwrap_or_default();
        let groups = repo.list_groups().unwrap_or_default();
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
        if sheets.is_empty() && repo.total_sheet_count_including_trash().unwrap_or(0) == 0 {
            let _ = seed_initial_sheet(&store, &active_group_id);
            sheets = repo
                .list_sheets_in_group(&active_group_id)
                .unwrap_or_default();
        }

        let active_sheet_id: Option<SheetId> = saved
            .active_sheet_id
            .filter(|id| sheets.iter().any(|s| &s.id == id))
            .or_else(|| sheets.first().map(|s| s.id.clone()));

        let initial_snap = active_sheet_id
            .as_ref()
            .and_then(|sid| store.load_sheet(sid).ok())
            .unwrap_or_else(|| {
                SheetSnapshot::new(
                    SheetId("empty-placeholder".into()),
                    active_group_id.clone(),
                    "",
                )
            });

        let editor_session = cx.new(|cx| {
            let mut s = EditorSession::new(initial_snap, cx);
            s.set_selection(Selection::caret(ByteOffset(saved.caret_byte)));
            s
        });
        let editor_view = cx.new(|cx| EditorView::new_observing(editor_session.clone(), 680.0, cx));

        let quick_open_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Type title or text to Quick Open...")
        });
        let find_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Find in current sheet..."));
        let replace_input = cx.new(|cx| InputState::new(window, cx).placeholder("Replace with..."));
        let rename_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Enter new group name..."));
        let sheet_filter_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter sheets in group..."));
        let project_name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Project name (e.g. My Novel)..."));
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
        if !WriterPreferences::file_path(&data_root).exists() {
            let _ = prefs.save_to_vault(&data_root);
        }

        // Observe primary editor transactions -> non-blocking SQLite WAL queue + B05 shared-history split sync
        cx.observe(&editor_session, move |this: &mut Self, sess, cx| {
            let (pending_tx, snap_copy, hist_copy, caret) = sess.update(cx, |s, _| {
                (
                    s.last_tx.take(),
                    s.snapshot.clone(),
                    s.history.clone(),
                    s.selection.head.0,
                )
            });
            if let Some(tx) = pending_tx {
                if let Some(sec) = &this.secondary_session {
                    sec.update(cx, |s, cx| {
                        if s.snapshot.id == snap_copy.id && s.snapshot.rev < snap_copy.rev {
                            s.apply_peer_sync(snap_copy.clone(), hist_copy.clone(), &tx);
                            cx.notify();
                        }
                    });
                }
                match this
                    .store
                    .commit_transaction_async(snap_copy.id.clone(), tx, now_secs())
                {
                    Ok(_pending) => {
                        this.save_error = None;
                        this.schedule_debounced_sidebar_sync(caret, cx);
                    }
                    Err(err) => {
                        this.save_error =
                            Some(format!("Unsaved changes — database write blocked ({err})"));
                        cx.notify();
                    }
                }
            }
        })
        .detach();

        // Wire seamless Continuous Group Stream click/boundary activation from EditorView
        let weak_ws = cx.entity().downgrade();
        editor_view.update(cx, |ev, _| {
            ev.set_on_activate_sheet(move |target_id, caret_at_end, window, app| {
                let _ = weak_ws.update(app, |ws, cx| {
                    ws.activate_stream_sheet(target_id, caret_at_end, window, cx);
                });
            });
        });

        let mut ws = Self {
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
            dashboard_tab: DashboardTab::Overview,
            goal_words: 500,
            goal_direction: GoalDirection::AtLeast,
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
            saved_hide_markup_bar: true,
            export_format: ExportFormatKind::Markdown,
            export_style_idx: 0,
            export_show_ulss_editor: false,
            custom_ulss_input,
            custom_style_override: None,
            expanded_projects: std::collections::HashSet::new(),
            project_name_input,
            project_template: ProjectTemplateKind::Novel,
            external_folder_input,
            external_mount: None,
            external_mount_path: None,
            external_files: Vec::new(),
            external_sync_status: String::new(),
            prefs: prefs.clone(),
            prefs_tab: PrefsTab::General,
            open_font_picker: None,
            font_search_input,
            vault_path_input,
            prefs_notice: String::new(),
            history_tab: HistorySubTab::Versions,
            cached_versions: Vec::new(),
            cached_backups: Vec::new(),
            sidebar_sync_task: None,
            save_error: None,
            status_banner: String::new(),
        };
        ws.apply_preferences_to_ui(false, cx);
        ws.sync_continuous_stream(cx);
        ws
    }

    fn open_preferences_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cur = self.data_root.display().to_string();
        self.vault_path_input.update(cx, |inp, cx| {
            inp.set_value(cur, window, cx);
        });
        self.prefs_notice.clear();
        self.open_font_picker = None;
        self.overlay = OverlayMode::PreferencesDialog;
        cx.notify();
    }

    /// Apply `self.prefs` to workspace state & editor views, and optionally persist to `<vault>/preferences.json`.
    fn apply_preferences_to_ui(&mut self, persist: bool, cx: &mut Context<Self>) {
        self.prefs = self.prefs.clone().clamped();
        let p = self.prefs.clone();
        self.dark_theme = p.theme == ThemeMode::Dark;
        self.goal_words = p.daily_word_goal as usize;
        self.export_format = match p.default_export_format.as_str() {
            "txt" | "plaintext" => ExportFormatKind::PlainText,
            "html" => ExportFormatKind::Html,
            "rtf" => ExportFormatKind::Rtf,
            "epub" => ExportFormatKind::Epub3,
            "pdf" => ExportFormatKind::Pdf,
            "docx" => ExportFormatKind::Docx,
            _ => ExportFormatKind::Markdown,
        };

        let apply_to_view = |v: &mut EditorView, p: &WriterPreferences| {
            v.dark_theme = p.theme == ThemeMode::Dark;
            v.font_size_px = p.font_size_px;
            v.line_height = p.line_height;
            v.editor_width_px = p.editor_width_px;
            v.font_latin = Some(p.font_latin.clone());
            v.font_cjk = Some(p.font_cjk.clone());
            v.font_code = Some(p.font_code.clone());
            v.code_ligatures = p.code_ligatures;
            v.continuous_mode = p.continuous_mode;
            v.focus_mode_dimming = p.focus_mode_dimming;
            v.show_markup_bar = p.show_markup_bar;
            v.show_math_image_preview = p.show_math_image_preview;
        };

        self.editor_view.update(cx, |v, cx| {
            apply_to_view(v, &p);
            cx.notify();
        });
        if let Some(sec) = &self.secondary_view {
            sec.update(cx, |v, cx| {
                apply_to_view(v, &p);
                cx.notify();
            });
        }

        if persist {
            match self.prefs.save_to_vault(&self.data_root) {
                Ok(path) => {
                    self.prefs_notice = format!("Saved to {}", path.display());
                    self.status_banner = "Preferences saved to Vault".into();
                }
                Err(err) => {
                    self.prefs_notice = format!("Failed to save preferences: {err}");
                }
            }
        }
        cx.notify();
    }

    /// Switch the active Vault directory live without restarting: opens/creates SQLite DB + backups
    /// + `<vault>/preferences.json` in the chosen folder and updates the global Vault pointer.
    fn switch_vault_directory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.vault_path_input.read(cx).value().trim().to_string();
        if raw.is_empty() {
            self.prefs_notice = "Vault directory path cannot be empty".into();
            cx.notify();
            return;
        }
        let expanded = if let Some(rest) = raw.strip_prefix("~/")
            && let Ok(home) = std::env::var("HOME")
        {
            PathBuf::from(home).join(rest)
        } else {
            PathBuf::from(&raw)
        };
        if let Err(err) = std::fs::create_dir_all(&expanded) {
            self.prefs_notice = format!("Cannot create Vault directory: {err}");
            cx.notify();
            return;
        }
        let new_store = match WriterStore::open(&expanded) {
            Ok(s) => Arc::new(s),
            Err(err) => {
                self.prefs_notice = format!("Failed to open Vault database: {err}");
                cx.notify();
                return;
            }
        };
        let new_repo = LibraryRepository::new(new_store.db_path());
        let new_backups = match BackupManager::new(expanded.join("backups")) {
            Ok(b) => b,
            Err(err) => {
                self.prefs_notice = format!("Failed to initialize Vault backups: {err}");
                cx.notify();
                return;
            }
        };
        if let Err(err) = save_active_vault_dir(&expanded) {
            self.prefs_notice = format!("Opened Vault, but failed to save default pointer: {err}");
        }

        // Load preferences from the new Vault (or copy current preferences if brand new Vault)
        let new_prefs = if WriterPreferences::file_path(&expanded).exists() {
            WriterPreferences::load_from_vault(&expanded)
        } else {
            let _ = self.prefs.save_to_vault(&expanded);
            self.prefs.clone()
        };

        self.store = new_store.clone();
        self.repo = new_repo;
        self.backups = new_backups;
        self.data_root = expanded.clone();
        self.prefs = new_prefs;
        self.secondary_session = None;
        self.secondary_view = None;
        self.nav_history.clear();
        self.nav_history_index = 0;

        let saved = self.repo.load_workspace_state().unwrap_or_default();
        self.groups = self.repo.list_groups().unwrap_or_default();
        self.projects = self.repo.list_projects().unwrap_or_default();
        self.active_group_id = if self.groups.iter().any(|g| g.id == saved.active_group_id) {
            saved.active_group_id
        } else {
            GroupId("inbox".into())
        };
        self.library_view = LibraryFilterView::Group(self.active_group_id.clone());
        self.refresh_lists();

        if self.sheets.is_empty() && self.repo.total_sheet_count_including_trash().unwrap_or(0) == 0
        {
            let _ = seed_initial_sheet(&self.store, &self.active_group_id);
            self.refresh_lists();
        }

        if let Some(first_sid) = saved
            .active_sheet_id
            .filter(|id| self.sheets.iter().any(|s| &s.id == id))
            .or_else(|| self.sheets.first().map(|s| s.id.clone()))
        {
            self.active_sheet_id = None;
            self.open_sheet(first_sid, cx);
        } else {
            self.clear_active_sheet(cx);
        }

        self.vault_path_input.update(cx, |inp, cx| {
            inp.set_value(expanded.display().to_string(), window, cx);
        });
        self.apply_preferences_to_ui(false, cx);
        self.sync_continuous_stream(cx);
        self.prefs_notice = format!(
            "Active Vault switched to {} (preferences at preferences.json)",
            expanded.display()
        );
        self.status_banner = format!("Vault: {}", expanded.display());
        cx.notify();
    }

    /// Build the ordered continuous sheet stream for the active group/view so `EditorView`
    /// renders neighboring sheets seamlessly above and below the active sheet.
    fn sync_continuous_stream(&mut self, cx: &mut Context<Self>) {
        if self.library_view == LibraryFilterView::Trash {
            self.editor_view.update(cx, |ev, _| {
                ev.set_stream_sheets(Vec::new());
            });
            return;
        }
        let mut items = Vec::with_capacity(self.sheets.len());
        for summary in &self.sheets {
            let source = if self.active_sheet_id.as_ref() == Some(&summary.id) {
                self.editor_session.read(cx).snapshot.text_string()
            } else {
                self.store
                    .load_sheet(&summary.id)
                    .map(|snap| snap.text_string())
                    .unwrap_or_default()
            };
            items.push(ContinuousSheetItem {
                id: summary.id.clone(),
                title: summary.title.clone(),
                source,
                is_material: summary.material,
            });
        }
        self.editor_view.update(cx, |ev, cx| {
            ev.set_stream_sheets(items);
            cx.notify();
        });
    }

    /// Seamlessly activate a neighboring sheet from the continuous stream (click or Up/Down/Left/Right
    /// boundary transition), placing the caret at the end when moving upward or at the start when moving downward.
    fn activate_stream_sheet(
        &mut self,
        target_id: SheetId,
        caret_at_end: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_sheet(target_id, cx);
        self.editor_session.update(cx, |sess, cx| {
            let pos = if caret_at_end {
                sess.snapshot.len_bytes()
            } else {
                0
            };
            sess.set_selection(Selection::caret(ByteOffset(pos)));
            cx.notify();
        });
        let focus = self.editor_session.read(cx).focus_handle.clone();
        window.focus(&focus, cx);
        self.sync_continuous_stream(cx);
    }

    /// Debounce sidebar list refresh & workspace state save during rapid typing / key-repeat
    /// (e.g. holding Backspace or holding a character key) so the UI thread stays at 60+ FPS.
    fn schedule_debounced_sidebar_sync(&mut self, caret: usize, cx: &mut Context<Self>) {
        self.sidebar_sync_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(250))
                .await;
            let _ = this.update(cx, |this, cx| {
                this.refresh_lists();
                this.sync_continuous_stream(cx);
                this.save_state(caret);
                cx.notify();
            });
        }));
    }

    fn refresh_lists(&mut self) {
        self.groups = self.repo.list_groups().unwrap_or_default();
        self.projects = self.repo.list_projects().unwrap_or_default();
        let now = now_secs();
        let mut list = match &self.library_view {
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
                self.repo.list_sheets_in_group(gid).unwrap_or_default()
            }
        };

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
        self.sheets = list;
    }

    fn save_state(&self, caret_byte: usize) {
        let state = WorkspaceState {
            active_group_id: self.active_group_id.clone(),
            active_sheet_id: self.active_sheet_id.clone(),
            caret_byte,
            show_library: self.show_library,
            show_sheet_list: self.show_sheet_list,
        };
        let _ = self.repo.save_workspace_state(&state);
    }

    fn clear_active_sheet(&mut self, cx: &mut Context<Self>) {
        self.active_sheet_id = None;
        self.selected_sheets.clear();
        let placeholder = SheetSnapshot::new(
            SheetId("empty-placeholder".into()),
            self.active_group_id.clone(),
            "",
        );
        self.editor_session.update(cx, |sess, cx| {
            sess.switch_sheet(placeholder);
            cx.notify();
        });
        self.save_state(0);
        cx.notify();
    }

    fn select_library_view(&mut self, view: LibraryFilterView, cx: &mut Context<Self>) {
        if let LibraryFilterView::Group(ref gid) = view {
            self.active_group_id = gid.clone();
        }
        self.library_view = view;
        self.refresh_lists();
        if self.library_view != LibraryFilterView::Trash {
            if let Some(first) = self.sheets.first() {
                let sid = first.id.clone();
                self.open_sheet(sid, cx);
                self.sync_continuous_stream(cx);
                return;
            } else {
                // B01: Empty group / empty favorites / new empty project must clear stale sheet
                self.clear_active_sheet(cx);
                self.sync_continuous_stream(cx);
                return;
            }
        }
        self.sync_continuous_stream(cx);
        cx.notify();
    }

    fn open_sheet(&mut self, sheet_id: SheetId, cx: &mut Context<Self>) {
        // W04: Clicking already-active sheet must NOT reload and wipe undo history
        if self.active_sheet_id.as_ref() == Some(&sheet_id) {
            return;
        }
        if let Ok(snap) = self.store.load_sheet(&sheet_id) {
            self.active_sheet_id = Some(sheet_id.clone());
            self.selected_sheets = vec![sheet_id.clone()];
            self.find_hit_index = None;
            // Push onto navigation back/forward history
            if self.nav_history.get(self.nav_history_index) != Some(&sheet_id) {
                if self.nav_history_index + 1 < self.nav_history.len() {
                    self.nav_history.truncate(self.nav_history_index + 1);
                }
                self.nav_history.push(sheet_id);
                self.nav_history_index = self.nav_history.len().saturating_sub(1);
            }
            self.editor_session.update(cx, |sess, cx| {
                sess.switch_sheet(snap);
                cx.notify();
            });
            self.sync_continuous_stream(cx);
            self.save_state(0);
            cx.notify();
        }
    }

    fn navigate_history(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.nav_history.is_empty() {
            return;
        }
        let target_idx = (self.nav_history_index as isize + delta)
            .clamp(0, (self.nav_history.len() - 1) as isize) as usize;
        if target_idx == self.nav_history_index {
            return;
        }
        let target_sid = self.nav_history[target_idx].clone();
        if let Ok(snap) = self.store.load_sheet(&target_sid) {
            self.nav_history_index = target_idx;
            self.active_sheet_id = Some(target_sid.clone());
            self.selected_sheets = vec![target_sid];
            self.find_hit_index = None;
            self.editor_session.update(cx, |sess, cx| {
                sess.switch_sheet(snap);
                cx.notify();
            });
            cx.notify();
        }
    }

    fn create_new_sheet(&mut self, cx: &mut Context<Self>) {
        let new_id = SheetId::generate();
        // L04: Brand-new sheet starts truly empty (0 words, no placeholder `# Untitled`)
        let snap = SheetSnapshot::new(new_id.clone(), self.active_group_id.clone(), "");
        if self.store.create_sheet(snap, now_secs()).is_ok() {
            if matches!(
                self.library_view,
                LibraryFilterView::Trash | LibraryFilterView::Favorites
            ) {
                self.library_view = LibraryFilterView::Group(self.active_group_id.clone());
            }
            self.refresh_lists();
            self.open_sheet(new_id, cx);
            self.status_banner.clear();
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
        match self.repo.delete_group(&gid, now_secs()) {
            Ok(()) => {
                self.status_banner = "Deleted group (sheets moved to Trash)".into();
                if self.active_group_id == gid {
                    self.active_group_id = GroupId("inbox".into());
                    self.library_view = LibraryFilterView::Group(GroupId("inbox".into()));
                }
                self.refresh_lists();
                cx.notify();
            }
            Err(err) => {
                self.status_banner = format!("Cannot delete group: {err}");
                cx.notify();
            }
        }
    }

    fn duplicate_sheet_action(&mut self, sid: SheetId, cx: &mut Context<Self>) {
        self.context_menu = None;
        if let Ok(new_id) = self.repo.duplicate_sheet(&sid, now_secs()) {
            self.refresh_lists();
            self.open_sheet(new_id, cx);
            self.status_banner = "Duplicated sheet".into();
        }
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

    fn open_new_project_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let idx = self.projects.len() + 1;
        let default_name = format!("Project {idx}");
        self.project_name_input.update(cx, |inp, cx| {
            inp.set_value(default_name, window, cx);
        });
        self.overlay = OverlayMode::NewProjectDialog;
        let fh = self.project_name_input.read(cx).focus_handle(cx);
        window.focus(&fh, cx);
        cx.notify();
    }

    fn confirm_create_project(&mut self, cx: &mut Context<Self>) {
        let raw_name = self.project_name_input.read(cx).value().trim().to_string();
        let name = if raw_name.is_empty() {
            format!("Project {}", self.projects.len() + 1)
        } else {
            raw_name
        };
        let pid = GroupId(format!("proj-{}", &uuid::Uuid::new_v4().to_string()[..8]));
        if let Ok(layout) = self.repo.create_project(pid.clone(), &name) {
            let ts = now_secs();
            for (slot, content) in self.project_template.seed_sheets() {
                let target_gid = match *slot {
                    "pending" => layout.pending_group_id.clone(),
                    "templates" => layout.templates_group_id.clone(),
                    _ => layout.main_group_id.clone(),
                };
                let snap = SheetSnapshot::new(SheetId::generate(), target_gid, content);
                let _ = self.store.create_sheet(snap, ts);
            }
            self.expanded_projects.insert(pid);
            self.overlay = OverlayMode::None;
            self.status_banner = format!(
                "Created {} '{}' (Main + Pending + Templates)",
                self.project_template.label(),
                name
            );
            self.select_library_view(LibraryFilterView::Group(layout.main_group_id), cx);
        }
    }

    fn open_external_folder_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(p) = &self.external_mount_path {
            let s = p.display().to_string();
            self.external_folder_input.update(cx, |inp, cx| {
                inp.set_value(s, window, cx);
            });
        }
        self.overlay = OverlayMode::ExternalFolderDialog;
        let fh = self.external_folder_input.read(cx).focus_handle(cx);
        window.focus(&fh, cx);
        cx.notify();
    }

    fn mount_external_folder(&mut self, cx: &mut Context<Self>) {
        let raw = self
            .external_folder_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        if raw.is_empty() {
            self.external_sync_status = "Please enter an absolute directory path".into();
            cx.notify();
            return;
        }
        let path = PathBuf::from(&raw);
        match ExternalFolderMount::open(&path, "md") {
            Ok(mut mount) => {
                let files = mount.scan().unwrap_or_default();
                let count = files.len();
                self.external_files = files;
                self.external_mount_path = Some(path.clone());
                self.external_mount = Some(mount);
                self.external_sync_status =
                    format!("Mounted {} ({count} .md files)", path.display());
                self.status_banner = self.external_sync_status.clone();
            }
            Err(err) => {
                self.external_sync_status = format!("Mount failed: {err}");
            }
        }
        cx.notify();
    }

    fn rescan_external_folder(&mut self, cx: &mut Context<Self>) {
        let Some(mount) = &mut self.external_mount else {
            return;
        };
        match mount.scan() {
            Ok(files) => {
                let mut reloaded = 0usize;
                let mut conflicts = 0usize;
                for f in &files {
                    if let Ok(ev) = mount.poll_external_change(f) {
                        match ev {
                            ExternalSyncEvent::ReloadedClean(_) => reloaded += 1,
                            ExternalSyncEvent::ConflictDetected { .. } => conflicts += 1,
                            _ => {}
                        }
                    }
                }
                let total = files.len();
                self.external_files = files;
                self.external_sync_status =
                    format!("Synced {total} files ({reloaded} reloaded, {conflicts} conflicts)");
                self.status_banner = self.external_sync_status.clone();
            }
            Err(err) => {
                self.external_sync_status = format!("Sync error: {err}");
            }
        }
        cx.notify();
    }

    fn import_external_file_as_sheet(&mut self, rel: PathBuf, cx: &mut Context<Self>) {
        let content = self
            .external_mount
            .as_ref()
            .and_then(|m| m.get(&rel))
            .map(|st| st.content.clone());
        let Some(src) = content else {
            return;
        };
        let sid = SheetId::generate();
        let snap = SheetSnapshot::new(sid.clone(), self.active_group_id.clone(), &src);
        if self.store.create_sheet(snap, now_secs()).is_ok() {
            self.overlay = OverlayMode::None;
            self.refresh_lists();
            self.open_sheet(sid, cx);
            self.status_banner = format!("Imported {} into active group", rel.display());
            cx.notify();
        }
    }

    fn apply_custom_ulss(&mut self, cx: &mut Context<Self>) {
        let src = self.custom_ulss_input.read(cx).value().to_string();
        if src.trim().is_empty() {
            self.custom_style_override = None;
            self.status_banner = "Reset to built-in export style".into();
            cx.notify();
            return;
        }
        let parsed = parse_ulss("custom-ulss", "Custom ULSS", &src);
        let warn_n = parsed.warnings.len();
        self.custom_style_override = Some(parsed.style);
        self.status_banner = if warn_n > 0 {
            format!("Applied custom ULSS ({warn_n} warnings preserved)")
        } else {
            "Applied custom ULSS style".into()
        };
        cx.notify();
    }

    fn cycle_custom_page_size(&mut self, cx: &mut Context<Self>) {
        let mut st = self.current_export_style();
        st.page_size = match st.page_size {
            PageSize::A4 => PageSize::Letter,
            PageSize::Letter => PageSize::Trade6x9,
            PageSize::Trade6x9 => PageSize::A4,
        };
        st.name = format!("{} (Custom)", st.name.trim_end_matches(" (Custom)"));
        self.custom_style_override = Some(st);
        cx.notify();
    }

    fn adjust_custom_export_font(&mut self, delta: f32, cx: &mut Context<Self>) {
        let mut st = self.current_export_style();
        st.font_size_pt = (st.font_size_pt + delta).clamp(8.0, 20.0);
        st.name = format!("{} (Custom)", st.name.trim_end_matches(" (Custom)"));
        self.custom_style_override = Some(st);
        cx.notify();
    }

    fn trash_active_sheet(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.active_sheet_id.clone() else {
            return;
        };
        if self.repo.trash_sheet(&target, now_secs()).is_ok() {
            self.status_banner = "Moved sheet to Trash".into();
            self.refresh_lists();
            if let Some(next) = self.sheets.first() {
                let sid = next.id.clone();
                self.open_sheet(sid, cx);
            } else {
                // B01: Clear stale active sheet when last sheet in group is trashed
                self.clear_active_sheet(cx);
            }
        }
    }

    fn put_back_trashed_sheet(&mut self, sheet_id: SheetId, cx: &mut Context<Self>) {
        if let Ok(target_group) = self.repo.restore_trashed_sheet(&sheet_id, now_secs()) {
            self.status_banner = format!("Restored sheet to '{}'", target_group.0);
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

    fn split_active_sheet(&mut self, cx: &mut Context<Self>) {
        let sess = self.target_editor_session(self.active_editor_pane);
        let (target_sheet_id, split_byte) = {
            let s = sess.read(cx);
            (s.snapshot.id.clone(), s.selection.head.0)
        };
        if self.active_sheet_id.is_none() {
            return;
        }
        match self
            .store
            .split_sheet(&target_sheet_id, split_byte, true, now_secs())
        {
            Ok((left, right, _chain)) => {
                self.refresh_lists();
                sess.update(cx, |s, cx| {
                    s.switch_sheet(left);
                    cx.notify();
                });
                self.status_banner = format!(
                    "Split & glued sheet ({})",
                    &right.id.0[..8.min(right.id.0.len())]
                );
                cx.notify();
            }
            Err(err) => {
                self.status_banner = format!("Split failed: {err}");
                cx.notify();
            }
        }
    }

    /// Open a specific sheet in the secondary split pane WITHOUT overwriting the primary pane (B10).
    fn open_sheet_in_secondary(&mut self, sheet_id: SheetId, cx: &mut Context<Self>) {
        let Ok(snap) = self.store.load_sheet(&sheet_id) else {
            return;
        };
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
            self.status_banner = "Opened sheet in Secondary Editor".into();
            cx.notify();
            return;
        }
        self.spawn_secondary_pane(snap_to_open, shared_hist, cx);
    }

    fn toggle_split_editor(&mut self, cx: &mut Context<Self>) {
        if self.secondary_session.is_some() {
            self.secondary_session = None;
            self.secondary_view = None;
            self.active_editor_pane = EditorPaneSide::Primary;
            self.status_banner = "Closed Split View".into();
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

        // Bidirectional sync (B05): share snapshot + unified undo/redo history when both panes view the same sheet
        let store_sec = self.store.clone();
        cx.observe(&sec_session, move |this: &mut Self, sess, cx| {
            let (pending_tx, snap_copy, hist_copy, caret) = sess.update(cx, |s, _| {
                (
                    s.last_tx.take(),
                    s.snapshot.clone(),
                    s.history.clone(),
                    s.selection.head.0,
                )
            });
            if let Some(tx) = pending_tx {
                this.editor_session.update(cx, |p, cx| {
                    if p.snapshot.id == snap_copy.id && p.snapshot.rev < snap_copy.rev {
                        p.apply_peer_sync(snap_copy.clone(), hist_copy.clone(), &tx);
                        cx.notify();
                    }
                });
                match store_sec.commit_transaction_async(snap_copy.id.clone(), tx, now_secs()) {
                    Ok(_pending) => {
                        this.schedule_debounced_sidebar_sync(caret, cx);
                    }
                    Err(err) => {
                        this.status_banner = format!("Save blocked (read-only or fault): {err}");
                        cx.notify();
                    }
                }
            }
        })
        .detach();

        self.secondary_session = Some(sec_session);
        self.secondary_view = Some(sec_view);
        self.status_banner = "Opened Split View (live bidirectional sync)".into();
        cx.notify();
    }

    fn toggle_hide_interface(&mut self, cx: &mut Context<Self>) {
        if let Some(saved) = self.hidden_restore_stack.take() {
            self.show_library = saved.show_library;
            self.show_sheet_list = saved.show_sheet_list;
            self.show_toolbar = saved.show_toolbar;
            self.show_dashboard = self.saved_hide_dashboard;
            let restore_markup = self.saved_hide_markup_bar;
            self.editor_view.update(cx, |v, cx| {
                v.show_markup_bar = restore_markup;
                cx.notify();
            });
            if let Some(sec) = &self.secondary_view {
                sec.update(cx, |v, cx| {
                    v.show_markup_bar = restore_markup;
                    cx.notify();
                });
            }
        } else {
            self.hidden_restore_stack = Some(InterfaceVisibility {
                show_library: self.show_library,
                show_sheet_list: self.show_sheet_list,
                show_toolbar: self.show_toolbar,
                split_open: self.secondary_session.is_some(),
            });
            self.saved_hide_dashboard = self.show_dashboard;
            self.saved_hide_markup_bar = self.editor_view.read(cx).show_markup_bar;
            self.show_library = false;
            self.show_sheet_list = false;
            self.show_toolbar = false;
            self.show_dashboard = false;
            self.editor_view.update(cx, |v, cx| {
                v.show_markup_bar = false;
                cx.notify();
            });
            if let Some(sec) = &self.secondary_view {
                sec.update(cx, |v, cx| {
                    v.show_markup_bar = false;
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

    fn build_current_export_preview(&self) -> (writer_io::ExportIr, String, Vec<String>) {
        let all_pairs = self.repo.load_all_active_sheets().unwrap_or_default();
        let all_sheets: Vec<SheetSnapshot> = all_pairs.into_iter().map(|(s, _)| s).collect();
        let glued = self.repo.list_all_glued_chains().unwrap_or_default();
        let style = self.current_export_style();
        let targets = if self.selected_sheets.is_empty() {
            self.active_sheet_id.clone().into_iter().collect()
        } else {
            self.selected_sheets.clone()
        };
        let scope = if targets.len() == 1 {
            ExportScope::SingleSheet
        } else {
            ExportScope::Collection
        };
        let plan = build_export_plan(
            &targets,
            &all_sheets,
            &glued,
            scope,
            self.export_format.label(),
            &style.id,
        );
        let ir = render_export_ir(plan, &all_sheets, style.mode.into());
        match self.export_format {
            ExportFormatKind::Markdown => (ir.clone(), ir.markdown, Vec::new()),
            ExportFormatKind::PlainText => {
                let plain = ir
                    .markdown
                    .lines()
                    .map(|l| l.trim_start_matches('#').trim_start())
                    .collect::<Vec<_>>()
                    .join("\n");
                (ir, plain, Vec::new())
            }
            ExportFormatKind::Html => {
                let res = render_html(&ir, true, "Export");
                (ir, res.content, res.warnings)
            }
            ExportFormatKind::Rtf => {
                let res = render_rtf(&ir, &all_sheets);
                (ir, res.content, res.warnings)
            }
            ExportFormatKind::Epub3 => {
                let summary = format!(
                    "[EPUB 3 Package Ready]\nTitle: Export\nStyle: {}\nIncluded sheets: {}\nTOC items: {}\nFootnotes: {}\n\nClick 'Save to File' to write .epub archive.",
                    style.name,
                    ir.plan.included_ids.len(),
                    ir.toc_titles.len(),
                    ir.footnotes.len()
                );
                (ir, summary, Vec::new())
            }
            ExportFormatKind::Pdf => {
                let typ = writer_io::publish::render_typst_source("Export", &ir, &style);
                (ir, typ, Vec::new())
            }
            ExportFormatKind::Docx => {
                let summary = format!(
                    "[DOCX via Pandoc]\nIncluded sheets: {}\nFootnotes: {}\n\nRequires `pandoc` on PATH. Click 'Save to File' to export .docx.",
                    ir.plan.included_ids.len(),
                    ir.footnotes.len()
                );
                (ir, summary, Vec::new())
            }
        }
    }

    fn save_export_to_disk(&mut self, cx: &mut Context<Self>) {
        let (ir, content, _) = self.build_current_export_preview();
        let style = self.current_export_style();
        let export_dir = std::env::var("HOME")
            .map(|h| PathBuf::from(h).join("Downloads"))
            .ok()
            .filter(|p| p.is_dir())
            .unwrap_or_else(|| self.data_root.join("exports"));
        let _ = std::fs::create_dir_all(&export_dir);
        // P06: Prevent same-second filename collisions with unique suffix if path exists
        let ts = now_secs();
        let ext = self.export_format.ext();
        let mut out_path = export_dir.join(format!("writer-export-{ts}.{ext}"));
        let mut seq = 1u32;
        while out_path.exists() {
            out_path = export_dir.join(format!("writer-export-{ts}-{seq}.{ext}"));
            seq += 1;
        }

        let res = match self.export_format {
            ExportFormatKind::Epub3 => {
                write_epub3(&out_path, "Writer Export", "Author", &ir, &style, None)
                    .map_err(|e| e.to_string())
            }
            ExportFormatKind::Pdf => {
                export_via_typst_pdf(&out_path, "Writer Export", &ir, &style, None)
                    .map_err(|e| e.to_string())
            }
            ExportFormatKind::Docx => {
                export_via_pandoc_docx(&out_path, &ir, None).map_err(|e| e.to_string())
            }
            _ => std::fs::write(&out_path, content.as_bytes()).map_err(|e| e.to_string()),
        };

        match res {
            Ok(()) => {
                self.status_banner = format!("Saved export to {}", out_path.display());
            }
            Err(e) => {
                self.status_banner = format!("Export failed: {e}");
            }
        }
        cx.notify();
    }

    fn open_versions_backups(&mut self, cx: &mut Context<Self>) {
        self.cached_versions = self
            .active_sheet_id
            .as_ref()
            .and_then(|sid| self.repo.list_versions(sid).ok())
            .unwrap_or_default();
        self.cached_backups = self.backups.list_backups().unwrap_or_default();
        self.overlay = OverlayMode::VersionsBackups;
        cx.notify();
    }

    fn jump_to_find_hit(&mut self, delta: isize, cx: &mut Context<Self>) {
        let query = self.find_input.read(cx).value().to_string();
        if query.is_empty() {
            return;
        }
        let target_sess = self.target_editor_session(self.active_editor_pane);
        let (snap, caret_pos) = {
            let s = target_sess.read(cx);
            (s.snapshot.clone(), s.selection.ordered_range().start.0)
        };
        let hits = find_in_sheet(&snap, &query, SearchOptions::default());
        if hits.is_empty() {
            self.find_hit_index = None;
            self.status_banner = format!("No matches for '{query}'");
            cx.notify();
            return;
        }
        let len = hits.len() as isize;
        // F02: First Next/Prev from unpositioned state lands on the FIRST match >= caret (or last <= caret)
        let next = match self.find_hit_index {
            None => {
                if delta >= 0 {
                    hits.iter()
                        .position(|h| h.byte_range.start >= caret_pos)
                        .unwrap_or(0)
                } else {
                    hits.iter()
                        .rposition(|h| h.byte_range.start <= caret_pos)
                        .unwrap_or(hits.len() - 1)
                }
            }
            Some(cur) => (cur as isize + delta).rem_euclid(len) as usize,
        };
        self.find_hit_index = Some(next);
        let hit = &hits[next];
        target_sess.update(cx, |sess, cx| match &hit.field {
            MatchField::Body => {
                sess.set_selection(Selection::range(
                    ByteOffset(hit.byte_range.start),
                    ByteOffset(hit.byte_range.end),
                ));
                cx.notify();
            }
            MatchField::Footnote(oid) => {
                sess.open_footnote(oid);
                cx.notify();
            }
        });
        self.status_banner = format!("Match {} / {}", next + 1, hits.len());
        cx.notify();
    }

    fn replace_all_in_sheet(&mut self, cx: &mut Context<Self>) {
        let query = self.find_input.read(cx).value().to_string();
        let replacement = self.replace_input.read(cx).value().to_string();
        if query.is_empty() {
            return;
        }
        let target_sess = self.target_editor_session(self.active_editor_pane);
        let (replaced_count, skipped_footnotes) = target_sess.update(cx, |sess, cx| {
            let all_hits = find_in_sheet(&sess.snapshot, &query, SearchOptions::default());
            let fn_hits = all_hits
                .iter()
                .filter(|h| matches!(h.field, MatchField::Footnote(_)))
                .count();
            let edits = build_replace_all_edits(
                &sess.snapshot,
                &query,
                &replacement,
                SearchOptions::default(),
            );
            let count = edits.len();
            if count > 0 {
                let tx = EditTransaction {
                    id: writer_core::TransactionId::generate(),
                    base_rev: sess.snapshot.rev,
                    edits,
                    object_ops: Vec::new(),
                    selection_before: sess.selection,
                    selection_after: Selection::caret(ByteOffset::ZERO),
                    mergeable: false,
                    label: "replace all".into(),
                };
                if sess.commit_transaction(tx) {
                    cx.notify();
                    return (count, fn_hits);
                }
            }
            (0, fn_hits)
        });
        // F04: Report both replaced count and any skipped footnote occurrences
        if skipped_footnotes > 0 {
            self.status_banner = format!(
                "Replaced {replaced_count} in body ({skipped_footnotes} in footnotes skipped)"
            );
        } else {
            self.status_banner = format!("Replaced {replaced_count} occurrences");
        }
        cx.notify();
    }

    fn glue_selected_sheets(&mut self, cx: &mut Context<Self>) {
        if self.selected_sheets.len() < 2 {
            self.status_banner = "Select 2+ sheets (Shift/Ctrl+Click) to Glue".into();
            cx.notify();
            return;
        }
        // Check if active sheet is already in a glued chain -> unglue; otherwise glue selected
        if let Some(first) = self.selected_sheets.first()
            && let Some(summary) = self.sheets.iter().find(|s| &s.id == first)
            && let Some(chain_id) = &summary.glued_chain_id
            && self.store.unglue_chain(chain_id).is_ok()
        {
            self.refresh_lists();
            self.status_banner = "Unglued sheet chain".into();
            cx.notify();
            return;
        }
        self.status_banner =
            "Use Split Sheet (Ctrl+Shift+B) to create a glued chain, or Merge to combine".into();
        cx.notify();
    }

    fn merge_selected_sheets(&mut self, cx: &mut Context<Self>) {
        if self.selected_sheets.len() < 2 {
            self.status_banner = "Select 2+ sheets (Shift/Ctrl+Click) to Merge".into();
            cx.notify();
            return;
        }
        let ids = self.selected_sheets.clone();
        let mut current = ids[0].clone();
        let mut last_merged = None;
        for next_id in &ids[1..] {
            match self
                .store
                .merge_sheets(&current, next_id, "\n\n", now_secs())
            {
                Ok(merged) => {
                    current = merged.id.clone();
                    last_merged = Some(merged);
                }
                Err(err) => {
                    self.status_banner = format!("Merge failed: {err}");
                    cx.notify();
                    return;
                }
            }
        }
        if let Some(merged) = last_merged {
            let mid = merged.id.clone();
            self.refresh_lists();
            self.open_sheet(mid, cx);
            self.status_banner = format!("Merged {} sheets", ids.len());
            cx.notify();
        }
    }

    fn handle_dashboard_action(&mut self, action: DashboardAction, cx: &mut Context<Self>) {
        match action {
            DashboardAction::SelectTab(tab) => {
                self.dashboard_tab = tab;
            }
            DashboardAction::ToggleFavorite => {
                if let Some(sid) = self.active_sheet_id.clone() {
                    let next = !self.editor_session.read(cx).snapshot.favorite;
                    let _ = self.repo.set_sheet_flags(&sid, Some(next), None);
                    self.editor_session.update(cx, |s, cx| {
                        s.snapshot.favorite = next;
                        cx.notify();
                    });
                    self.refresh_lists();
                }
            }
            DashboardAction::ToggleMaterial => {
                if let Some(sid) = self.active_sheet_id.clone() {
                    let next = !self.editor_session.read(cx).snapshot.material;
                    let _ = self.repo.set_sheet_flags(&sid, None, Some(next));
                    self.editor_session.update(cx, |s, cx| {
                        s.snapshot.material = next;
                        cx.notify();
                    });
                    self.refresh_lists();
                }
            }
            DashboardAction::AddQuickKeyword(kw) => {
                if let Some(sid) = self.active_sheet_id.clone() {
                    let _ = self
                        .repo
                        .add_keyword_to_sheet("notes", &sid, &kw, "#3b82f6");
                    self.status_banner = format!("Added keyword '{kw}'");
                }
            }
            DashboardAction::RemoveKeyword(_kw) => {}
            DashboardAction::JumpToOffset(off) => {
                self.editor_session.update(cx, |s, cx| {
                    s.set_selection(Selection::caret(off));
                    cx.notify();
                });
            }
            DashboardAction::AdjustGoalWords(delta) => {
                self.goal_words = (self.goal_words as isize + delta).clamp(100, 100_000) as usize;
            }
            DashboardAction::CycleGoalDirection => {
                self.goal_direction = match self.goal_direction {
                    GoalDirection::AtLeast => GoalDirection::About,
                    GoalDirection::About => GoalDirection::AtMost,
                    GoalDirection::AtMost => GoalDirection::AtLeast,
                };
            }
        }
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

        // F01: Keyboard navigation inside Quick Open overlay (Up / Down / Enter)
        if self.overlay == OverlayMode::QuickOpen {
            let query = self.quick_open_input.read(cx).value().to_string();
            let all_pairs = self.repo.load_all_active_sheets().unwrap_or_default();
            let candidates = rank_quick_open(&all_pairs, &query);
            let total = candidates.len().min(12);
            if key == "down" && total > 0 {
                self.quick_open_selected = (self.quick_open_selected + 1) % total;
                cx.notify();
                return;
            }
            if key == "up" && total > 0 {
                self.quick_open_selected = if self.quick_open_selected == 0 {
                    total - 1
                } else {
                    self.quick_open_selected - 1
                };
                cx.notify();
                return;
            }
            if key == "enter" {
                if let Some(target) =
                    candidates.get(self.quick_open_selected.min(total.saturating_sub(1)))
                {
                    let sid = target.sheet_id.clone();
                    self.overlay = OverlayMode::None;
                    self.open_sheet(sid, cx);
                    let focus = self.editor_session.read(cx).focus_handle.clone();
                    window.focus(&focus, cx);
                }
                return;
            }
        }

        // F02: Enter / Shift+Enter inside Find & Replace jumps to next/prev match
        if self.overlay == OverlayMode::FindReplace && key == "enter" {
            self.jump_to_find_hit(if shift { -1 } else { 1 }, cx);
            return;
        }

        if key == "escape" && self.overlay != OverlayMode::None {
            self.overlay = OverlayMode::None;
            let focus = self.editor_session.read(cx).focus_handle.clone();
            window.focus(&focus, cx);
            cx.notify();
            return;
        }

        // Exact modifier matching for all shell shortcuts (B12: Ctrl+Shift+1..6 checked BEFORE Ctrl+1..4)
        if ctrl && shift && !alt {
            let tab = match key {
                "1" | "!" => Some(DashboardTab::Overview),
                "2" | "@" => Some(DashboardTab::Progress),
                "3" | "#" => Some(DashboardTab::Outline),
                "4" | "$" => Some(DashboardTab::Attachments),
                "5" | "%" => Some(DashboardTab::Annotations),
                "6" | "^" => Some(DashboardTab::Suggestions),
                _ => None,
            };
            if let Some(t) = tab {
                self.show_dashboard = true;
                self.dashboard_tab = t;
                cx.notify();
                return;
            }
        }
        if ctrl && alt && !shift && key == "3" {
            self.toggle_split_editor(cx);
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
            self.toggle_hide_interface(cx);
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
                "Switched to Dark theme".into()
            } else {
                "Switched to Light theme".into()
            };
            cx.notify();
            return;
        }
        if ctrl && !shift && !alt && key == "1" {
            self.show_library = !self.show_library;
            self.save_state(self.editor_session.read(cx).selection.head.0);
            cx.notify();
            return;
        }
        if ctrl && !shift && !alt && key == "2" {
            self.show_sheet_list = !self.show_sheet_list;
            self.save_state(self.editor_session.read(cx).selection.head.0);
            cx.notify();
            return;
        }
        if ctrl && !shift && !alt && key == "3" {
            let focus = self.editor_session.read(cx).focus_handle.clone();
            window.focus(&focus, cx);
            cx.notify();
            return;
        }
        if ctrl && !shift && !alt && key == "4" {
            self.show_dashboard = !self.show_dashboard;
            cx.notify();
            return;
        }
        if ctrl && !shift && !alt && key == "n" {
            self.create_new_sheet(cx);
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
            self.trash_active_sheet(cx);
            return;
        }
        if ctrl && shift && !alt && key == "b" {
            self.split_active_sheet(cx);
            return;
        }
        if ctrl && !shift && !alt && key == "o" {
            if self.overlay == OverlayMode::QuickOpen {
                self.overlay = OverlayMode::None;
            } else {
                self.overlay = OverlayMode::QuickOpen;
                self.quick_open_selected = 0;
                let fh = self.quick_open_input.read(cx).focus_handle(cx);
                window.focus(&fh, cx);
            }
            cx.notify();
            return;
        }
        if ctrl && !shift && !alt && (key == "f" || key == "h") {
            self.overlay = OverlayMode::FindReplace;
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
            self.overlay = if self.overlay == OverlayMode::ExportDialog {
                OverlayMode::None
            } else {
                OverlayMode::ExportDialog
            };
            cx.notify();
            return;
        }
        if ctrl && !shift && !alt && key == "s" {
            let target_sess = self.target_editor_session(self.active_editor_pane);
            let sid = target_sess.read(cx).snapshot.id.clone();
            if self.active_sheet_id.is_some()
                && let Ok(ver) = self.store.create_version(&sid, "manual", now_secs())
            {
                self.status_banner =
                    format!("Saved version snapshot {}", &ver[..12.min(ver.len())]);
                cx.notify();
            }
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
                self.library_width = (start_val + dx).clamp(150.0, 420.0);
            }
            ActiveResizeDivider::SheetList => {
                self.sheet_list_width = (start_val + dx).clamp(190.0, 480.0);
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
        let dark = self.dark_theme;
        let theme = WriterTheme::for_mode(dark);
        let bg_chrome = theme.bg_toolbar;
        let bg_lib = theme.bg_library;
        let bg_list = theme.bg_sheet_list;
        let bg_editor = theme.bg_editor;
        let btn_bg = theme.bg_button;
        let active_bg = theme.active_selection_bg;
        let inactive_group_bg = theme.inactive_group_bg;
        let inactive_sheet_bg = theme.inactive_sheet_bg;
        let hairline = theme.hairline;
        let muted = theme.fg_muted;
        let fg = theme.fg_primary;

        let editor_focused = self.editor_session.read(cx).focus_handle.is_focused(window)
            || self
                .secondary_session
                .as_ref()
                .is_some_and(|s| s.read(cx).focus_handle.is_focused(window));
        let sidebar_sel_bg = if editor_focused {
            inactive_group_bg
        } else {
            active_bg
        };
        let sheet_sel_bg = if editor_focused {
            inactive_sheet_bg
        } else {
            active_bg
        };
        let sheet_sel_fg = if editor_focused {
            fg
        } else {
            theme.active_selection_fg
        };

        let active_sid = self.active_sheet_id.clone();

        // B11: Responsive pane budget — derive effective pane visibility from actual viewport width
        // so the editor NEVER collapses to 46px in narrow windows (e.g. 880x620) while preserving
        // requested user layout when resized back wider.
        let viewport_w = f32::from(window.viewport_size().width).max(320.0);
        let is_split = self.secondary_view.is_some();
        let min_editor_budget = if is_split { 720.0 } else { 480.0 };
        let mut eff_dashboard = self.show_dashboard;
        let mut eff_library = self.show_library;
        let mut eff_sheet_list = self.show_sheet_list;

        let used_width = |lib: bool, list: bool, dash: bool| -> f32 {
            (if lib { self.library_width + 5.0 } else { 0.0 })
                + (if list {
                    self.sheet_list_width + 5.0
                } else {
                    0.0
                })
                + (if dash {
                    self.dashboard_width + 5.0
                } else {
                    0.0
                })
        };
        if viewport_w - used_width(eff_library, eff_sheet_list, eff_dashboard) < min_editor_budget {
            eff_dashboard = false;
        }
        if viewport_w - used_width(eff_library, eff_sheet_list, eff_dashboard) < min_editor_budget {
            eff_library = false;
        }
        if viewport_w - used_width(eff_library, eff_sheet_list, eff_dashboard) < min_editor_budget {
            eff_sheet_list = false;
        }
        let stack_split_vertically = is_split
            && (viewport_w - used_width(eff_library, eff_sheet_list, eff_dashboard)) < 680.0;

        // Top toolbar / Wayland CSD titlebar (W01/V04: clean pane-aligned groups, subtle controls)
        let can_back = self.nav_history_index > 0;
        let can_fwd = self.nav_history_index + 1 < self.nav_history.len();
        let toolbar = div()
            .id("writer-titlebar")
            .h(px(38.0))
            .px(px(10.0))
            .bg(bg_chrome)
            .border_b_1()
            .border_color(hairline)
            .flex()
            .items_center()
            .justify_between()
            .window_control_area(WindowControlArea::Drag)
            .on_mouse_down(MouseButton::Left, |ev, window, _| {
                if ev.click_count >= 2 {
                    window.zoom_window();
                } else {
                    window.start_window_move();
                }
            })
            .child(
                div()
                    .flex()
                    .gap(px(5.0))
                    .items_center()
                    .text_xs()
                    .child(
                        div()
                            .id("btn-toggle-lib")
                            .px(px(7.0))
                            .py(px(3.0))
                            .rounded(px(4.0))
                            .bg(if self.show_library { btn_bg } else { bg_chrome })
                            .text_color(if self.show_library { fg } else { muted })
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.show_library = !this.show_library;
                                    this.save_state(this.editor_session.read(cx).selection.head.0);
                                    cx.notify();
                                }),
                            )
                            .child("Library"),
                    )
                    .child(
                        div()
                            .id("btn-nav-back")
                            .px(px(6.0))
                            .py(px(3.0))
                            .rounded(px(4.0))
                            .text_color(if can_back { fg } else { muted })
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.navigate_history(-1, cx);
                                }),
                            )
                            .child("‹"),
                    )
                    .child(
                        div()
                            .id("btn-nav-fwd")
                            .px(px(6.0))
                            .py(px(3.0))
                            .rounded(px(4.0))
                            .text_color(if can_fwd { fg } else { muted })
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.navigate_history(1, cx);
                                }),
                            )
                            .child("›"),
                    )
                    .child(div().w(px(1.0)).h(px(14.0)).mx(px(2.0)).bg(hairline))
                    .child(
                        div()
                            .id("btn-new-sheet")
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(4.0))
                            .bg(btn_bg)
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.create_new_sheet(cx);
                                }),
                            )
                            .child("+ Sheet"),
                    )
                    .child(
                        div()
                            .id("btn-quick-open")
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(4.0))
                            .bg(if self.overlay == OverlayMode::QuickOpen {
                                active_bg
                            } else {
                                bg_chrome
                            })
                            .text_color(if self.overlay == OverlayMode::QuickOpen {
                                theme.active_selection_fg
                            } else {
                                fg
                            })
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.overlay = OverlayMode::QuickOpen;
                                    this.quick_open_selected = 0;
                                    let fh = this.quick_open_input.read(cx).focus_handle(cx);
                                    window.focus(&fh, cx);
                                    cx.notify();
                                }),
                            )
                            .child("Quick Open"),
                    )
                    .child(
                        div()
                            .id("btn-find")
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(4.0))
                            .bg(if self.overlay == OverlayMode::FindReplace {
                                active_bg
                            } else {
                                bg_chrome
                            })
                            .text_color(if self.overlay == OverlayMode::FindReplace {
                                theme.active_selection_fg
                            } else {
                                fg
                            })
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.overlay = OverlayMode::FindReplace;
                                    this.find_hit_index = None;
                                    let fh = this.find_input.read(cx).focus_handle(cx);
                                    window.focus(&fh, cx);
                                    cx.notify();
                                }),
                            )
                            .child("Find"),
                    )
                    .child(div().w(px(1.0)).h(px(14.0)).mx(px(2.0)).bg(hairline))
                    .child(
                        div()
                            .id("btn-split-view")
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(4.0))
                            .bg(if self.secondary_view.is_some() {
                                btn_bg
                            } else {
                                bg_chrome
                            })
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
                            .bg(if self.overlay == OverlayMode::ExportDialog {
                                btn_bg
                            } else {
                                bg_chrome
                            })
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.overlay = if this.overlay == OverlayMode::ExportDialog {
                                        OverlayMode::None
                                    } else {
                                        OverlayMode::ExportDialog
                                    };
                                    cx.notify();
                                }),
                            )
                            .child("Export"),
                    )
                    .child(
                        div()
                            .id("btn-history")
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(4.0))
                            .bg(if self.overlay == OverlayMode::VersionsBackups {
                                btn_bg
                            } else {
                                bg_chrome
                            })
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.open_versions_backups(cx);
                                }),
                            )
                            .child("History"),
                    )
                    .child(
                        div()
                            .id("btn-dashboard")
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(4.0))
                            .bg(if self.show_dashboard {
                                btn_bg
                            } else {
                                bg_chrome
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
                    )
                    .child(
                        div()
                            .id("btn-preferences")
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(4.0))
                            .bg(if self.overlay == OverlayMode::PreferencesDialog {
                                btn_bg
                            } else {
                                bg_chrome
                            })
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| {
                                    cx.stop_propagation();
                                    if this.overlay == OverlayMode::PreferencesDialog {
                                        this.overlay = OverlayMode::None;
                                        cx.notify();
                                    } else {
                                        this.open_preferences_dialog(window, cx);
                                    }
                                }),
                            )
                            .child("Preferences"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .when(!self.status_banner.is_empty(), |el| {
                        el.child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .pr(px(4.0))
                                .child(self.status_banner.clone()),
                        )
                    })
                    .child(
                        div()
                            .id("btn-win-min")
                            .px(px(7.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .text_color(muted)
                            .text_xs()
                            .cursor_pointer()
                            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                cx.stop_propagation();
                                window.minimize_window();
                            })
                            .child("─"),
                    )
                    .child(
                        div()
                            .id("btn-win-max")
                            .px(px(7.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .text_color(muted)
                            .text_xs()
                            .cursor_pointer()
                            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                cx.stop_propagation();
                                window.zoom_window();
                            })
                            .child("□"),
                    )
                    .child(
                        div()
                            .id("btn-win-close")
                            .px(px(7.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .text_color(muted)
                            .text_xs()
                            .cursor_pointer()
                            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                cx.stop_propagation();
                                window.remove_window();
                            })
                            .child("✕"),
                    ),
            );

        let mut panes = div().flex().flex_1().min_h_0().w_full();

        // 1. LIBRARY PANE (All, Last 7 Days, Favorites, Projects, Notes, Trash)
        if eff_library {
            let mut lib_col = div()
                .id("pane-library-scroll")
                .w(px(self.library_width))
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
                ("lib-all", "All", LibraryFilterView::All),
                ("lib-7d", "Last 7 Days", LibraryFilterView::Last7Days),
                ("lib-fav", "Favorites", LibraryFilterView::Favorites),
            ];
            for (id, label, view) in smart_items {
                let is_active = self.library_view == view;
                lib_col = lib_col.child(
                    div()
                        .id(id)
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(5.0))
                        .bg(if is_active { sidebar_sel_bg } else { bg_lib })
                        .text_color(if is_active && !editor_focused {
                            theme.active_selection_fg
                        } else {
                            fg
                        })
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.select_library_view(view.clone(), cx);
                            }),
                        )
                        .child(label),
                );
            }

            // PROJECTS section (expandable Main / Pending / Templates + New Project modal)
            lib_col = lib_col.child(
                div()
                    .pt(px(10.0))
                    .pb(px(2.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_xs()
                    .text_color(muted)
                    .child("PROJECTS")
                    .child(
                        div()
                            .id("btn-add-project")
                            .px(px(5.0))
                            .rounded(px(3.0))
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| {
                                    this.open_new_project_dialog(window, cx)
                                }),
                            )
                            .child("+"),
                    ),
            );
            for p in &self.projects {
                let pid = p.id.clone();
                let pid_toggle = pid.clone();
                let main_gid = GroupId(format!("{}-main", p.id.0));
                let pending_gid = GroupId(format!("{}-pending", p.id.0));
                let templates_gid = GroupId(format!("{}-templates", p.id.0));
                let is_expanded = self.expanded_projects.contains(&pid);
                let is_main_active =
                    self.library_view == LibraryFilterView::Group(main_gid.clone());
                lib_col = lib_col.child(
                    div()
                        .id(gpui_kit::ElementId::Name(format!("proj-{}", p.id.0).into()))
                        .px(px(6.0))
                        .py(px(4.0))
                        .rounded(px(5.0))
                        .bg(if is_main_active {
                            sidebar_sel_bg
                        } else {
                            bg_lib
                        })
                        .text_color(if is_main_active && !editor_focused {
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
                            cx.listener(move |this, _, _, cx| {
                                this.expanded_projects.insert(pid.clone());
                                this.select_library_view(
                                    LibraryFilterView::Group(main_gid.clone()),
                                    cx,
                                );
                            }),
                        )
                        .child(
                            div()
                                .id(gpui_kit::ElementId::Name(
                                    format!("proj-exp-{}", p.id.0).into(),
                                ))
                                .w(px(14.0))
                                .text_xs()
                                .text_color(muted)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        if !this.expanded_projects.remove(&pid_toggle) {
                                            this.expanded_projects.insert(pid_toggle.clone());
                                        }
                                        cx.notify();
                                    }),
                                )
                                .child(if is_expanded { "▾" } else { "▸" }),
                        )
                        .child(format!("📘 {} ({})", p.name, p.sheet_count)),
                );
                if is_expanded {
                    let sub_rows = [
                        ("main", "Main", GroupId(format!("{}-main", p.id.0))),
                        ("pending", "Pending", pending_gid),
                        ("templates", "Templates", templates_gid),
                    ];
                    for (suffix, label, sub_gid) in sub_rows {
                        let sub_active =
                            self.library_view == LibraryFilterView::Group(sub_gid.clone());
                        lib_col = lib_col.child(
                            div()
                                .id(gpui_kit::ElementId::Name(
                                    format!("proj-{}-{suffix}", p.id.0).into(),
                                ))
                                .pl(px(24.0))
                                .pr(px(8.0))
                                .py(px(3.0))
                                .rounded(px(5.0))
                                .text_xs()
                                .bg(if sub_active { sidebar_sel_bg } else { bg_lib })
                                .text_color(if sub_active && !editor_focused {
                                    theme.active_selection_fg
                                } else {
                                    muted
                                })
                                .cursor_pointer()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.select_library_view(
                                            LibraryFilterView::Group(sub_gid.clone()),
                                            cx,
                                        );
                                    }),
                                )
                                .child(label),
                        );
                    }
                }
            }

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
                    .child("NOTES")
                    .child(
                        div()
                            .id("btn-add-group")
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
                                    .bg(rgb(0x2563eb))
                                    .text_color(rgb(0xffffff))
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

                let mut row = div()
                    .id(gpui_kit::ElementId::Name(format!("grp-{}", gid.0).into()))
                    .pl(px(indent_px))
                    .pr(px(8.0))
                    .py(px(4.0))
                    .rounded(px(5.0))
                    .bg(if is_active { sidebar_sel_bg } else { bg_lib })
                    .text_color(if is_active && !editor_focused {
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
                                this.select_library_view(LibraryFilterView::Group(gid.clone()), cx);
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

                row = row.child(format!("{} ({})", g.name, g.sheet_count));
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
                    .child("EXTERNAL FOLDERS")
                    .child(
                        div()
                            .id("btn-add-external")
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
                    .text_color(if trash_active && !editor_focused {
                        theme.active_selection_fg
                    } else {
                        muted
                    })
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.select_library_view(LibraryFilterView::Trash, cx);
                        }),
                    )
                    .child("Trash"),
            );

            panes = panes.child(lib_col.overflow_y_scrollbar()).child(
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
                    .child(div().w(px(1.0)).h_full().bg(hairline)),
            );
        }

        // 2. SHEETS LIST PANE
        if eff_sheet_list {
            let sort_label = match self.sort_mode {
                SortMode::Manual => "Sort: Manual",
                SortMode::Title { .. } => "Sort: Title",
                SortMode::CreatedAt { .. } => "Sort: Created",
                SortMode::UpdatedAt { .. } => "Sort: Modified",
            };
            let is_trash_view = self.library_view == LibraryFilterView::Trash;

            let mut list_col = div()
                .id("pane-sheets-scroll")
                .w(px(self.sheet_list_width))
                .flex_shrink_0()
                .h_full()
                .min_h_0()
                .bg(bg_list)
                .p(px(10.0))
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_xs()
                        .text_color(muted)
                        .child(format!("SHEETS · {}", self.sheets.len()))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .id("btn-toggle-sheet-filter")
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
                                                this.show_sheet_filter = !this.show_sheet_filter;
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
                                        .child("Filter"),
                                )
                                .child(
                                    div()
                                        .id("btn-cycle-sort")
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
                                                    SortMode::CreatedAt { .. } => SortMode::Manual,
                                                };
                                                this.refresh_lists();
                                                cx.notify();
                                            }),
                                        )
                                        .child(sort_label),
                                ),
                        ),
                );

            // F03: Sheet-list Group Filter bar
            if self.show_sheet_filter {
                list_col =
                    list_col.child(div().w_full().child(Input::new(&self.sheet_filter_input)));
            }
            let filter_q = if self.show_sheet_filter {
                self.sheet_filter_input
                    .read(cx)
                    .value()
                    .trim()
                    .to_lowercase()
            } else {
                String::new()
            };

            let visible_sheets: Vec<SheetSummary> = self
                .sheets
                .iter()
                .filter(|s| {
                    filter_q.is_empty()
                        || s.title.to_lowercase().contains(&filter_q)
                        || s.preview.to_lowercase().contains(&filter_q)
                })
                .cloned()
                .collect();

            for s in &visible_sheets {
                let sid = s.id.clone();
                let click_sid = sid.clone();
                let ctx_sid = sid.clone();
                let is_selected =
                    self.selected_sheets.contains(&sid) || active_sid.as_ref() == Some(&sid);
                let glue_bar = if s.glued_chain_id.is_some() && self.sort_mode.shows_glue_lines() {
                    "┃ "
                } else {
                    ""
                };
                let badges = format!(
                    "{}{}",
                    if s.favorite { "★ " } else { "" },
                    if s.material { "[Material] " } else { "" }
                );

                let mut card = div()
                    .id(gpui_kit::ElementId::Name(format!("sheet-{}", sid.0).into()))
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(6.0))
                    .bg(if is_selected { sheet_sel_bg } else { bg_list })
                    .text_color(if is_selected { sheet_sel_fg } else { fg })
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &gpui_kit::MouseDownEvent, _, cx| {
                            this.context_menu = None;
                            if is_trash_view {
                                return;
                            }
                            if ev.modifiers.shift {
                                // L06: Shift+Click selects contiguous range from active sheet to clicked sheet
                                let anchor_id = this
                                    .active_sheet_id
                                    .clone()
                                    .or_else(|| this.selected_sheets.first().cloned());
                                if let Some(aid) = anchor_id
                                    && let Some(a_idx) =
                                        this.sheets.iter().position(|x| x.id == aid)
                                    && let Some(b_idx) =
                                        this.sheets.iter().position(|x| x.id == click_sid)
                                {
                                    let (lo, hi) = if a_idx <= b_idx {
                                        (a_idx, b_idx)
                                    } else {
                                        (b_idx, a_idx)
                                    };
                                    this.selected_sheets =
                                        this.sheets[lo..=hi].iter().map(|x| x.id.clone()).collect();
                                    cx.notify();
                                    return;
                                }
                            }
                            if ev.modifiers.control {
                                // L06: Ctrl+Click toggles membership in multi-selection
                                if let Some(pos) =
                                    this.selected_sheets.iter().position(|x| x == &click_sid)
                                {
                                    if this.selected_sheets.len() > 1 {
                                        this.selected_sheets.remove(pos);
                                    }
                                } else {
                                    this.selected_sheets.push(click_sid.clone());
                                }
                                cx.notify();
                            } else {
                                this.open_sheet(click_sid.clone(), cx);
                            }
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, ev: &gpui_kit::MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.context_menu = Some(ContextMenuState {
                                position: ev.position,
                                target: ContextMenuTarget::Sheet {
                                    id: ctx_sid.clone(),
                                    trashed: is_trash_view,
                                },
                            });
                            cx.notify();
                        }),
                    )
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_sm()
                            .child(format!("{glue_bar}{badges}{}", s.title)),
                    );

                if !s.preview.is_empty() {
                    card = card.child(
                        div()
                            .text_xs()
                            .text_color(if is_selected && !editor_focused {
                                theme.active_selection_fg
                            } else {
                                muted
                            })
                            .child(s.preview.clone()),
                    );
                }

                // V05: Never insert an inline "Move to Trash" button on selected cards (causes height jump);
                // Trash stays in right-click menu. Put Back remains in Trash view.
                if is_trash_view {
                    let restore_sid = s.id.clone();
                    card = card.child(
                        div()
                            .id(gpui_kit::ElementId::Name(
                                format!("putback-{}", restore_sid.0).into(),
                            ))
                            .mt(px(4.0))
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(3.0))
                            .bg(btn_bg)
                            .text_xs()
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.put_back_trashed_sheet(restore_sid.clone(), cx);
                                }),
                            )
                            .child("Put Back"),
                    );
                }

                list_col = list_col.child(card);
            }

            panes = panes.child(list_col.overflow_y_scrollbar()).child(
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
                .child(div().text_sm().text_color(muted).child("No Sheet Selected"))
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
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.create_new_sheet(cx);
                            }),
                        )
                        .child("+ New Sheet"),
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
                            cx.listener(|this, _, _, _| {
                                this.active_editor_pane = EditorPaneSide::Primary;
                            }),
                        )
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(|this, ev: &gpui_kit::MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                this.active_editor_pane = EditorPaneSide::Primary;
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
                        .h(px(5.0))
                        .w_full()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .child(div().h(px(1.0)).w_full().bg(hairline))
                        .into_any_element()
                } else {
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
                            cx.listener(|this, _, _, _| {
                                this.active_editor_pane = EditorPaneSide::Secondary;
                            }),
                        )
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(|this, ev: &gpui_kit::MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                this.active_editor_pane = EditorPaneSide::Secondary;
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
                    cx.listener(|this, ev: &gpui_kit::MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.active_editor_pane = EditorPaneSide::Primary;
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
        if eff_dashboard {
            let active_sess = self.target_editor_session(self.active_editor_pane);
            let (snap, sel) = {
                let s = active_sess.read(cx);
                (s.snapshot.clone(), s.selection)
            };
            let kws = self
                .active_sheet_id
                .as_ref()
                .and_then(|sid| self.repo.keywords_for_sheet(sid).ok())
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
                        .child(div().w(px(1.0)).h_full().bg(hairline)),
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
                                goal_words: self.goal_words,
                                goal_direction: self.goal_direction,
                                dark_theme: dark,
                            },
                            move |action, _w, cx| {
                                ws_entity.update(cx, |ws, cx| {
                                    ws.handle_dashboard_action(action, cx);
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
            .text_color(fg)
            .bg(bg_editor);

        if self.show_toolbar {
            root = root.child(toolbar);
        }
        // B08: Persistent durability error banner — never overwritten by transient status text
        if let Some(err_msg) = &self.save_error {
            root = root.child(
                div()
                    .px(px(12.0))
                    .py(px(6.0))
                    .bg(theme.danger)
                    .text_color(theme.active_selection_fg)
                    .text_xs()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(format!("⚠ {err_msg}"))
                    .child(
                        div()
                            .id("btn-dismiss-save-err")
                            .px(px(6.0))
                            .py(px(1.0))
                            .rounded(px(3.0))
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.save_error = None;
                                    cx.notify();
                                }),
                            )
                            .child("Dismiss"),
                    ),
            );
        }
        if let Some(banner) = multi_proj.banner {
            root = root.child(
                div()
                    .px(px(12.0))
                    .py(px(4.0))
                    .bg(active_bg)
                    .text_xs()
                    .child(banner),
            );
        }

        // INTERACTIVE OVERLAYS:
        // ExportDialog & VersionsBackups remain top sheets for now;
        // QuickOpen (F01/V07) and FindReplace (F02) are rendered as FLOATING overlays over `panes`
        // so opening them never shifts the editor layout vertically.
        match self.overlay {
            OverlayMode::None
            | OverlayMode::QuickOpen
            | OverlayMode::FindReplace
            | OverlayMode::NewProjectDialog
            | OverlayMode::ExternalFolderDialog
            | OverlayMode::PreferencesDialog => {}
            OverlayMode::ExportDialog => {
                let (_ir, preview, warnings) = self.build_current_export_preview();
                let style = self.current_export_style();
                let copy_text = preview.clone();
                root = root.child(
                    div()
                        .id("export-dialog-scroll")
                        .max_h(px(280.0))
                        .overflow_y_scroll()
                        .p(px(12.0))
                        .bg(bg_chrome)
                        .border_b_1()
                        .border_color(hairline)
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .text_xs()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .flex()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .id("exp-md")
                                                .px(px(8.0))
                                                .py(px(3.0))
                                                .rounded(px(4.0))
                                                .bg(
                                                    if self.export_format
                                                        == ExportFormatKind::Markdown
                                                    {
                                                        active_bg
                                                    } else {
                                                        btn_bg
                                                    },
                                                )
                                                .cursor_pointer()
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, _, cx| {
                                                        this.export_format =
                                                            ExportFormatKind::Markdown;
                                                        cx.notify();
                                                    }),
                                                )
                                                .child("Markdown"),
                                        )
                                        .child(
                                            div()
                                                .id("exp-txt")
                                                .px(px(8.0))
                                                .py(px(3.0))
                                                .rounded(px(4.0))
                                                .bg(
                                                    if self.export_format
                                                        == ExportFormatKind::PlainText
                                                    {
                                                        active_bg
                                                    } else {
                                                        btn_bg
                                                    },
                                                )
                                                .text_color(
                                                    if self.export_format
                                                        == ExportFormatKind::PlainText
                                                    {
                                                        theme.active_selection_fg
                                                    } else {
                                                        fg
                                                    },
                                                )
                                                .cursor_pointer()
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, _, cx| {
                                                        this.export_format =
                                                            ExportFormatKind::PlainText;
                                                        cx.notify();
                                                    }),
                                                )
                                                .child("Text"),
                                        )
                                        .child(
                                            div()
                                                .id("exp-html")
                                                .px(px(8.0))
                                                .py(px(3.0))
                                                .rounded(px(4.0))
                                                .bg(
                                                    if self.export_format == ExportFormatKind::Html
                                                    {
                                                        active_bg
                                                    } else {
                                                        btn_bg
                                                    },
                                                )
                                                .cursor_pointer()
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, _, cx| {
                                                        this.export_format = ExportFormatKind::Html;
                                                        cx.notify();
                                                    }),
                                                )
                                                .child("HTML"),
                                        )
                                        .child(
                                            div()
                                                .id("exp-rtf")
                                                .px(px(8.0))
                                                .py(px(3.0))
                                                .rounded(px(4.0))
                                                .bg(
                                                    if self.export_format == ExportFormatKind::Rtf {
                                                        active_bg
                                                    } else {
                                                        btn_bg
                                                    },
                                                )
                                                .cursor_pointer()
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, _, cx| {
                                                        this.export_format = ExportFormatKind::Rtf;
                                                        cx.notify();
                                                    }),
                                                )
                                                .child("RTF"),
                                        )
                                        .child(
                                            div()
                                                .id("exp-epub")
                                                .px(px(8.0))
                                                .py(px(3.0))
                                                .rounded(px(4.0))
                                                .bg(
                                                    if self.export_format == ExportFormatKind::Epub3
                                                    {
                                                        active_bg
                                                    } else {
                                                        btn_bg
                                                    },
                                                )
                                                .cursor_pointer()
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, _, cx| {
                                                        this.export_format =
                                                            ExportFormatKind::Epub3;
                                                        cx.notify();
                                                    }),
                                                )
                                                .child("EPUB 3"),
                                        )
                                        .child(
                                            div()
                                                .id("exp-pdf")
                                                .px(px(8.0))
                                                .py(px(3.0))
                                                .rounded(px(4.0))
                                                .bg(
                                                    if self.export_format == ExportFormatKind::Pdf {
                                                        active_bg
                                                    } else {
                                                        btn_bg
                                                    },
                                                )
                                                .text_color(
                                                    if self.export_format == ExportFormatKind::Pdf {
                                                        theme.active_selection_fg
                                                    } else {
                                                        fg
                                                    },
                                                )
                                                .cursor_pointer()
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, _, cx| {
                                                        this.export_format = ExportFormatKind::Pdf;
                                                        cx.notify();
                                                    }),
                                                )
                                                .child("PDF"),
                                        )
                                        .child(
                                            div()
                                                .id("exp-docx")
                                                .px(px(8.0))
                                                .py(px(3.0))
                                                .rounded(px(4.0))
                                                .bg(
                                                    if self.export_format == ExportFormatKind::Docx
                                                    {
                                                        active_bg
                                                    } else {
                                                        btn_bg
                                                    },
                                                )
                                                .text_color(
                                                    if self.export_format == ExportFormatKind::Docx
                                                    {
                                                        theme.active_selection_fg
                                                    } else {
                                                        fg
                                                    },
                                                )
                                                .cursor_pointer()
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, _, cx| {
                                                        this.export_format = ExportFormatKind::Docx;
                                                        cx.notify();
                                                    }),
                                                )
                                                .child("DOCX"),
                                        )
                                        .child(
                                            div()
                                                .id("exp-style-cycle")
                                                .px(px(8.0))
                                                .py(px(3.0))
                                                .rounded(px(4.0))
                                                .bg(btn_bg)
                                                .cursor_pointer()
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, _, cx| {
                                                        this.custom_style_override = None;
                                                        this.export_style_idx =
                                                            (this.export_style_idx + 1) % 3;
                                                        cx.notify();
                                                    }),
                                                )
                                                .child(format!("Style: {}", style.name)),
                                        )
                                        .child(
                                            div()
                                                .id("exp-ulss-toggle")
                                                .px(px(8.0))
                                                .py(px(3.0))
                                                .rounded(px(4.0))
                                                .bg(if self.export_show_ulss_editor {
                                                    active_bg
                                                } else {
                                                    btn_bg
                                                })
                                                .text_color(if self.export_show_ulss_editor {
                                                    theme.active_selection_fg
                                                } else {
                                                    fg
                                                })
                                                .cursor_pointer()
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, window, cx| {
                                                        this.export_show_ulss_editor =
                                                            !this.export_show_ulss_editor;
                                                        if this.export_show_ulss_editor {
                                                            let fh = this
                                                                .custom_ulss_input
                                                                .read(cx)
                                                                .focus_handle(cx);
                                                            window.focus(&fh, cx);
                                                        }
                                                        cx.notify();
                                                    }),
                                                )
                                                .child("Customize ULSS"),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .id("exp-copy")
                                                .px(px(8.0))
                                                .py(px(3.0))
                                                .rounded(px(4.0))
                                                .bg(btn_bg)
                                                .cursor_pointer()
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        cx.write_to_clipboard(
                                                            ClipboardItem::new_string(
                                                                copy_text.clone(),
                                                            ),
                                                        );
                                                        this.status_banner =
                                                            "Copied export to clipboard".into();
                                                        cx.notify();
                                                    }),
                                                )
                                                .child("Copy"),
                                        )
                                        .child(
                                            div()
                                                .id("exp-save")
                                                .px(px(10.0))
                                                .py(px(3.0))
                                                .rounded(px(4.0))
                                                .bg(rgb(0x2563eb))
                                                .text_color(rgb(0xffffff))
                                                .cursor_pointer()
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, _, cx| {
                                                        this.save_export_to_disk(cx);
                                                    }),
                                                )
                                                .child("Save to File"),
                                        ),
                                ),
                        )
                        .when(self.export_show_ulss_editor, |el| {
                            let page_label = match style.page_size {
                                PageSize::A4 => "A4",
                                PageSize::Letter => "Letter",
                                PageSize::Trade6x9 => "6×9 Trade",
                            };
                            el.child(
                                div()
                                    .p(px(8.0))
                                    .rounded(px(5.0))
                                    .bg(bg_editor)
                                    .border_1()
                                    .border_color(hairline)
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(
                                                div()
                                                    .id("ulss-page-size")
                                                    .px(px(6.0))
                                                    .py(px(2.0))
                                                    .rounded(px(4.0))
                                                    .bg(btn_bg)
                                                    .cursor_pointer()
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(|this, _, _, cx| {
                                                            this.cycle_custom_page_size(cx);
                                                        }),
                                                    )
                                                    .child(format!("Page: {page_label}")),
                                            )
                                            .child(
                                                div()
                                                    .id("ulss-font-minus")
                                                    .px(px(6.0))
                                                    .py(px(2.0))
                                                    .rounded(px(4.0))
                                                    .bg(btn_bg)
                                                    .cursor_pointer()
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(|this, _, _, cx| {
                                                            this.adjust_custom_export_font(
                                                                -0.5, cx,
                                                            );
                                                        }),
                                                    )
                                                    .child("A-"),
                                            )
                                            .child(
                                                div()
                                                    .text_color(muted)
                                                    .child(format!("{:.1}pt", style.font_size_pt)),
                                            )
                                            .child(
                                                div()
                                                    .id("ulss-font-plus")
                                                    .px(px(6.0))
                                                    .py(px(2.0))
                                                    .rounded(px(4.0))
                                                    .bg(btn_bg)
                                                    .cursor_pointer()
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(|this, _, _, cx| {
                                                            this.adjust_custom_export_font(0.5, cx);
                                                        }),
                                                    )
                                                    .child("A+"),
                                            )
                                            .child(
                                                div()
                                                    .text_color(muted)
                                                    .child(format!("Font: {}", style.font_family)),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .child(Input::new(&self.custom_ulss_input)),
                                            )
                                            .child(
                                                div()
                                                    .id("ulss-apply")
                                                    .px(px(8.0))
                                                    .py(px(3.0))
                                                    .rounded(px(4.0))
                                                    .bg(active_bg)
                                                    .text_color(theme.active_selection_fg)
                                                    .cursor_pointer()
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(|this, _, _, cx| {
                                                            this.apply_custom_ulss(cx);
                                                        }),
                                                    )
                                                    .child("Apply ULSS"),
                                            ),
                                    ),
                            )
                        })
                        .when(!warnings.is_empty(), |el| {
                            el.child(
                                div()
                                    .text_color(rgb(0xd97706))
                                    .child(format!("Warnings: {}", warnings.join("; "))),
                            )
                        })
                        .child(
                            div()
                                .p(px(8.0))
                                .rounded(px(4.0))
                                .bg(bg_editor)
                                .child(preview),
                        ),
                );
            }
            OverlayMode::VersionsBackups => {
                let mut panel = div()
                    .id("backups-dialog-scroll")
                    .max_h(px(260.0))
                    .overflow_y_scroll()
                    .p(px(12.0))
                    .bg(if dark { rgb(0x2e2a1f) } else { rgb(0xfffbeb) })
                    .border_b_2()
                    .border_color(rgb(0xd97706))
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .text_xs()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .id("hist-tab-versions")
                                            .px(px(8.0))
                                            .py(px(3.0))
                                            .rounded(px(4.0))
                                            .bg(if self.history_tab == HistorySubTab::Versions {
                                                active_bg
                                            } else {
                                                btn_bg
                                            })
                                            .text_color(
                                                if self.history_tab == HistorySubTab::Versions {
                                                    theme.active_selection_fg
                                                } else {
                                                    fg
                                                },
                                            )
                                            .cursor_pointer()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    this.history_tab = HistorySubTab::Versions;
                                                    cx.notify();
                                                }),
                                            )
                                            .child(format!(
                                                "Sheet Versions ({})",
                                                self.cached_versions.len()
                                            )),
                                    )
                                    .child(
                                        div()
                                            .id("hist-tab-backups")
                                            .px(px(8.0))
                                            .py(px(3.0))
                                            .rounded(px(4.0))
                                            .bg(if self.history_tab == HistorySubTab::Backups {
                                                active_bg
                                            } else {
                                                btn_bg
                                            })
                                            .text_color(
                                                if self.history_tab == HistorySubTab::Backups {
                                                    theme.active_selection_fg
                                                } else {
                                                    fg
                                                },
                                            )
                                            .cursor_pointer()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    this.history_tab = HistorySubTab::Backups;
                                                    cx.notify();
                                                }),
                                            )
                                            .child(format!(
                                                "Library Backups ({})",
                                                self.cached_backups.len()
                                            )),
                                    )
                                    .child(div().text_color(muted).child("Read-Only · Esc close")),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .id("btn-save-version-now")
                                            .px(px(8.0))
                                            .py(px(3.0))
                                            .rounded(px(4.0))
                                            .bg(btn_bg)
                                            .cursor_pointer()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    if let Some(sid) = this.active_sheet_id.clone()
                                                    {
                                                        let _ = this.store.create_version(
                                                            &sid,
                                                            "manual",
                                                            now_secs(),
                                                        );
                                                        this.open_versions_backups(cx);
                                                    }
                                                }),
                                            )
                                            .child("+ Save Version"),
                                    )
                                    .child(
                                        div()
                                            .id("btn-backup-now")
                                            .px(px(8.0))
                                            .py(px(3.0))
                                            .rounded(px(4.0))
                                            .bg(rgb(0xd97706))
                                            .text_color(rgb(0xffffff))
                                            .cursor_pointer()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    if let Ok(m) = this.backups.create_backup(
                                                        &this.store,
                                                        now_secs(),
                                                        true,
                                                    ) {
                                                        this.status_banner = format!(
                                                            "Created locked backup {}",
                                                            m.id
                                                        );
                                                    }
                                                    this.open_versions_backups(cx);
                                                }),
                                            )
                                            .child("+ Create Backup Now"),
                                    ),
                            ),
                    );

                if self.history_tab == HistorySubTab::Versions {
                    if self.cached_versions.is_empty() {
                        panel = panel.child(
                            div()
                                .text_color(muted)
                                .child("No saved versions for this sheet yet. Click '+ Save Version' or press Ctrl+S."),
                        );
                    }
                    for (ver_id, rev, label, _) in &self.cached_versions {
                        let vid = ver_id.clone();
                        panel = panel.child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(format!(
                                    "Version rev {rev} ({label}) · {}",
                                    &vid[..12.min(vid.len())]
                                ))
                                .child(
                                    div()
                                        .id(gpui_kit::ElementId::Name(
                                            format!("rest-ver-{vid}").into(),
                                        ))
                                        .px(px(6.0))
                                        .py(px(2.0))
                                        .rounded(px(3.0))
                                        .bg(btn_bg)
                                        .cursor_pointer()
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                if let Some(sid) = this.active_sheet_id.clone()
                                                    && let Ok(restored) = this
                                                        .store
                                                        .restore_version(&sid, &vid, now_secs())
                                                {
                                                    this.editor_session.update(cx, |s, cx| {
                                                        s.switch_sheet(restored);
                                                        cx.notify();
                                                    });
                                                    this.status_banner =
                                                        "Restored version to new revision".into();
                                                    this.overlay = OverlayMode::None;
                                                    cx.notify();
                                                }
                                            }),
                                        )
                                        .child("Restore"),
                                ),
                        );
                    }
                } else {
                    if self.cached_backups.is_empty() {
                        panel = panel.child(
                            div()
                                .text_color(muted)
                                .child("No backups created yet. Click '+ Create Backup Now'."),
                        );
                    }
                    for bk in &self.cached_backups {
                        let bk_id = bk.id.clone();
                        panel = panel.child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(format!("Backup {} (locked={})", bk.id, bk.manual_locked))
                                .child(
                                    div()
                                        .id(gpui_kit::ElementId::Name(
                                            format!("rest-bk-{bk_id}").into(),
                                        ))
                                        .px(px(6.0))
                                        .py(px(2.0))
                                        .rounded(px(3.0))
                                        .bg(btn_bg)
                                        .cursor_pointer()
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                let Some(target_sid) = this.active_sheet_id.clone()
                                                else {
                                                    this.status_banner =
                                                        "Select a sheet to restore from backup"
                                                            .into();
                                                    cx.notify();
                                                    return;
                                                };
                                                match this.backups.restore_sheet_as_copy(
                                                    &bk_id,
                                                    &target_sid,
                                                    GroupId("inbox".into()),
                                                ) {
                                                    Ok(copy) => {
                                                        let cid = copy.id.clone();
                                                        match this
                                                            .store
                                                            .create_sheet(copy, now_secs())
                                                        {
                                                            Ok(_) => {
                                                                match this.store.load_sheet(&cid) {
                                                                    Ok(_) => {
                                                                        this.refresh_lists();
                                                                        this.open_sheet(cid, cx);
                                                                        this.status_banner =
                                                                            "Restored sheet copy into Inbox"
                                                                                .into();
                                                                        this.overlay =
                                                                            OverlayMode::None;
                                                                    }
                                                                    Err(err) => {
                                                                        this.status_banner =
                                                                            format!(
                                                                                "Restore read-back failed: {err}"
                                                                            );
                                                                    }
                                                                }
                                                            }
                                                            Err(err) => {
                                                                this.status_banner = format!(
                                                                    "Restore copy failed: {err}"
                                                                );
                                                            }
                                                        }
                                                    }
                                                    Err(err) => {
                                                        this.status_banner = format!(
                                                            "Backup restore failed: {err}"
                                                        );
                                                    }
                                                }
                                                cx.notify();
                                            }),
                                        )
                                        .child("Restore Copy to Inbox"),
                                ),
                        );
                    }
                }
                root = root.child(panel);
            }
        }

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

        // F01/V07: Floating centered Quick Open modal (does NOT push editor content down)
        if self.overlay == OverlayMode::QuickOpen {
            let query = self.quick_open_input.read(cx).value().to_string();
            let all_pairs = self.repo.load_all_active_sheets().unwrap_or_default();
            let candidates = rank_quick_open(&all_pairs, &query);
            let total = candidates.len().min(12);
            let sel_idx = self.quick_open_selected.min(total.saturating_sub(1));
            let modal_w = (viewport_w - 48.0).clamp(320.0, 540.0);
            let modal_left = ((viewport_w - modal_w) * 0.5).max(16.0);

            let mut list_box = div()
                .id("qo-results-scroll")
                .max_h(px(340.0))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(2.0));

            if total == 0 {
                list_box = list_box.child(
                    div()
                        .px(px(10.0))
                        .py(px(12.0))
                        .text_xs()
                        .text_color(muted)
                        .child("No matching sheets"),
                );
            } else {
                for (idx, c) in candidates.into_iter().take(12).enumerate() {
                    let sid = c.sheet_id.clone();
                    let is_sel = idx == sel_idx;
                    list_box = list_box.child(
                        div()
                            .id(gpui_kit::ElementId::Name(format!("qo-{}", sid.0).into()))
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(5.0))
                            .bg(if is_sel { active_bg } else { theme.bg_popover })
                            .text_color(if is_sel {
                                theme.active_selection_fg
                            } else {
                                fg
                            })
                            .flex()
                            .items_center()
                            .justify_between()
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.overlay = OverlayMode::None;
                                    this.open_sheet(sid.clone(), cx);
                                    let focus = this.editor_session.read(cx).focus_handle.clone();
                                    window.focus(&focus, cx);
                                }),
                            )
                            .child(div().text_sm().child(c.title))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(if is_sel {
                                        theme.active_selection_fg
                                    } else {
                                        muted
                                    })
                                    .child(c.group_name),
                            ),
                    );
                }
            }

            root = root.child(
                div()
                    .id("floating-quick-open")
                    .absolute()
                    .top(px(52.0))
                    .left(px(modal_left))
                    .w(px(modal_w))
                    .p(px(10.0))
                    .rounded(px(10.0))
                    .bg(theme.bg_popover)
                    .border_1()
                    .border_color(theme.border_popover)
                    .shadow_md()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(div().flex_1().child(Input::new(&self.quick_open_input)))
                            .child(div().text_xs().text_color(muted).child("↑↓ · Enter · Esc")),
                    )
                    .child(list_box),
            );
        }

        // F02: Floating compact Find & Replace bar (top-right, single-line by default, toggleable Replace row)
        if self.overlay == OverlayMode::FindReplace {
            let query = self.find_input.read(cx).value().to_string();
            let target_sess = self.target_editor_session(self.active_editor_pane);
            let snap = target_sess.read(cx).snapshot.clone();
            let hits = find_in_sheet(&snap, &query, SearchOptions::default());
            let count_label = if query.is_empty() {
                "0 / 0".to_string()
            } else if hits.is_empty() {
                "No matches".to_string()
            } else if let Some(idx) = self.find_hit_index {
                format!("{} / {}", (idx + 1).min(hits.len()), hits.len())
            } else {
                format!("{} matches", hits.len())
            };

            let mut find_box = div()
                .id("floating-find-bar")
                .absolute()
                .top(px(46.0))
                .right(px(16.0))
                .p(px(8.0))
                .rounded(px(8.0))
                .bg(theme.bg_popover)
                .border_1()
                .border_color(theme.border_popover)
                .shadow_md()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .text_xs()
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(div().w(px(210.0)).child(Input::new(&self.find_input)))
                        .child(div().min_w(px(64.0)).text_color(muted).child(count_label))
                        .child(
                            div()
                                .id("btn-find-prev")
                                .px(px(6.0))
                                .py(px(3.0))
                                .rounded(px(4.0))
                                .bg(btn_bg)
                                .cursor_pointer()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| this.jump_to_find_hit(-1, cx)),
                                )
                                .child("‹"),
                        )
                        .child(
                            div()
                                .id("btn-find-next")
                                .px(px(6.0))
                                .py(px(3.0))
                                .rounded(px(4.0))
                                .bg(btn_bg)
                                .cursor_pointer()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| this.jump_to_find_hit(1, cx)),
                                )
                                .child("›"),
                        )
                        .child(
                            div()
                                .id("btn-toggle-replace")
                                .px(px(6.0))
                                .py(px(3.0))
                                .rounded(px(4.0))
                                .bg(if self.find_show_replace {
                                    active_bg
                                } else {
                                    btn_bg
                                })
                                .text_color(if self.find_show_replace {
                                    theme.active_selection_fg
                                } else {
                                    fg
                                })
                                .cursor_pointer()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.find_show_replace = !this.find_show_replace;
                                        cx.notify();
                                    }),
                                )
                                .child("Replace"),
                        )
                        .child(
                            div()
                                .id("btn-close-find")
                                .px(px(6.0))
                                .py(px(3.0))
                                .rounded(px(4.0))
                                .text_color(muted)
                                .cursor_pointer()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, window, cx| {
                                        this.overlay = OverlayMode::None;
                                        let focus =
                                            this.editor_session.read(cx).focus_handle.clone();
                                        window.focus(&focus, cx);
                                        cx.notify();
                                    }),
                                )
                                .child("✕"),
                        ),
                );

            if self.find_show_replace {
                find_box = find_box.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(div().w(px(210.0)).child(Input::new(&self.replace_input)))
                        .child(
                            div()
                                .id("btn-replace-all")
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded(px(4.0))
                                .bg(btn_bg)
                                .cursor_pointer()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| this.replace_all_in_sheet(cx)),
                                )
                                .child("Replace All"),
                        ),
                );
            }

            root = root.child(find_box);
        }

        // L10: Floating New Project dialog with template picker
        if self.overlay == OverlayMode::NewProjectDialog {
            let modal_w = (viewport_w - 48.0).clamp(320.0, 460.0);
            let modal_left = ((viewport_w - modal_w) * 0.5).max(16.0);
            let mut tpl_col = div().flex().flex_col().gap(px(4.0));
            for tpl in ProjectTemplateKind::ALL {
                let is_sel = self.project_template == tpl;
                tpl_col = tpl_col.child(
                    div()
                        .id(gpui_kit::ElementId::Name(
                            format!("proj-tpl-{tpl:?}").into(),
                        ))
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(5.0))
                        .bg(if is_sel { active_bg } else { btn_bg })
                        .text_color(if is_sel {
                            theme.active_selection_fg
                        } else {
                            fg
                        })
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.project_template = tpl;
                                cx.notify();
                            }),
                        )
                        .child(tpl.label()),
                );
            }

            root = root.child(
                div()
                    .id("floating-new-project")
                    .absolute()
                    .top(px(64.0))
                    .left(px(modal_left))
                    .w(px(modal_w))
                    .p(px(14.0))
                    .rounded(px(10.0))
                    .bg(theme.bg_popover)
                    .border_1()
                    .border_color(theme.border_popover)
                    .shadow_md()
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .text_xs()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .text_sm()
                                    .child("New Project"),
                            )
                            .child(div().text_color(muted).child("Esc close")),
                    )
                    .child(Input::new(&self.project_name_input))
                    .child(div().text_color(muted).child("TEMPLATE"))
                    .child(tpl_col)
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .id("btn-proj-cancel")
                                    .px(px(10.0))
                                    .py(px(4.0))
                                    .rounded(px(5.0))
                                    .bg(btn_bg)
                                    .cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.overlay = OverlayMode::None;
                                            cx.notify();
                                        }),
                                    )
                                    .child("Cancel"),
                            )
                            .child(
                                div()
                                    .id("btn-proj-create")
                                    .px(px(12.0))
                                    .py(px(4.0))
                                    .rounded(px(5.0))
                                    .bg(active_bg)
                                    .text_color(theme.active_selection_fg)
                                    .cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.confirm_create_project(cx);
                                        }),
                                    )
                                    .child("Create Project"),
                            ),
                    ),
            );
        }

        // I07 / R03: Floating External Folder attach & sync wizard
        if self.overlay == OverlayMode::ExternalFolderDialog {
            let modal_w = (viewport_w - 48.0).clamp(360.0, 560.0);
            let modal_left = ((viewport_w - modal_w) * 0.5).max(16.0);
            let mut file_list = div()
                .id("ext-files-scroll")
                .max_h(px(220.0))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(4.0));

            if self.external_files.is_empty() {
                file_list = file_list.child(
                    div()
                        .py(px(8.0))
                        .text_color(muted)
                        .child("No .md files scanned yet. Enter a folder path and click Attach."),
                );
            } else {
                for rel in &self.external_files {
                    let rel_clone = rel.clone();
                    file_list = file_list.child(
                        div()
                            .id(gpui_kit::ElementId::Name(
                                format!("ext-file-{}", rel.display()).into(),
                            ))
                            .px(px(8.0))
                            .py(px(5.0))
                            .rounded(px(4.0))
                            .bg(bg_editor)
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(rel.display().to_string())
                            .child(
                                div()
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(3.0))
                                    .bg(btn_bg)
                                    .cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.import_external_file_as_sheet(
                                                rel_clone.clone(),
                                                cx,
                                            );
                                        }),
                                    )
                                    .child("Import to Group"),
                            ),
                    );
                }
            }

            root = root.child(
                div()
                    .id("floating-external-folder")
                    .absolute()
                    .top(px(60.0))
                    .left(px(modal_left))
                    .w(px(modal_w))
                    .p(px(14.0))
                    .rounded(px(10.0))
                    .bg(theme.bg_popover)
                    .border_1()
                    .border_color(theme.border_popover)
                    .shadow_md()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .text_xs()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .text_sm()
                                    .child("External Folder Sync (.md)"),
                            )
                            .child(div().text_color(muted).child("Esc close")),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex_1()
                                    .child(Input::new(&self.external_folder_input)),
                            )
                            .child(
                                div()
                                    .id("btn-ext-attach")
                                    .px(px(10.0))
                                    .py(px(4.0))
                                    .rounded(px(4.0))
                                    .bg(active_bg)
                                    .text_color(theme.active_selection_fg)
                                    .cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.mount_external_folder(cx);
                                        }),
                                    )
                                    .child("Attach"),
                            )
                            .when(self.external_mount.is_some(), |el| {
                                el.child(
                                    div()
                                        .id("btn-ext-rescan")
                                        .px(px(8.0))
                                        .py(px(4.0))
                                        .rounded(px(4.0))
                                        .bg(btn_bg)
                                        .cursor_pointer()
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.rescan_external_folder(cx);
                                            }),
                                        )
                                        .child("Sync Now"),
                                )
                            }),
                    )
                    .when(!self.external_sync_status.is_empty(), |el| {
                        el.child(
                            div()
                                .text_color(muted)
                                .child(self.external_sync_status.clone()),
                        )
                    })
                    .child(file_list),
            );
        }

        // Preferences modal (Vault directory, Fonts, Theme, Markdown & Editor behavior — persisted in <vault>/preferences.json)
        if self.overlay == OverlayMode::PreferencesDialog {
            let modal_w = (viewport_w - 48.0).clamp(440.0, 660.0);
            let modal_left = ((viewport_w - modal_w) * 0.5).max(16.0);

            let tab_btn = |id: &'static str, label: &'static str, tab: PrefsTab| {
                let active = self.prefs_tab == tab;
                div()
                    .id(id)
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded(px(5.0))
                    .bg(if active { active_bg } else { btn_bg })
                    .text_color(if active {
                        theme.active_selection_fg
                    } else {
                        fg
                    })
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.prefs_tab = tab;
                            cx.notify();
                        }),
                    )
                    .child(label)
            };

            let mut body = div()
                .id("prefs-body-scroll")
                .max_h(px(460.0))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(12.0));

            match self.prefs_tab {
                PrefsTab::General => {
                    let prefs_file = WriterPreferences::file_path(&self.data_root);
                    body = body
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .child("Vault Directory"),
                                )
                                .child(
                                    div()
                                        .text_color(muted)
                                        .child("All sheets, backups, assets, and preferences.json are stored inside your Vault directory."),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .flex_1()
                                                .child(Input::new(&self.vault_path_input)),
                                        )
                                        .child(
                                            div()
                                                .id("btn-prefs-switch-vault")
                                                .px(px(10.0))
                                                .py(px(4.0))
                                                .rounded(px(5.0))
                                                .bg(active_bg)
                                                .text_color(theme.active_selection_fg)
                                                .cursor_pointer()
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, window, cx| {
                                                        cx.stop_propagation();
                                                        this.switch_vault_directory(window, cx);
                                                    }),
                                                )
                                                .child("Use Vault"),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_color(muted)
                                        .child(format!("Config file: {}", prefs_file.display())),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .pt(px(6.0))
                                .border_t_1()
                                .border_color(hairline)
                                .child("Default Daily Word Goal")
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .id("prefs-goal-minus")
                                                .px(px(8.0))
                                                .py(px(2.0))
                                                .rounded(px(4.0))
                                                .bg(btn_bg)
                                                .cursor_pointer()
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.prefs.daily_word_goal = this
                                                            .prefs
                                                            .daily_word_goal
                                                            .saturating_sub(100)
                                                            .max(100);
                                                        this.apply_preferences_to_ui(true, cx);
                                                    }),
                                                )
                                                .child("-100"),
                                        )
                                        .child(format!("{} words", self.prefs.daily_word_goal))
                                        .child(
                                            div()
                                                .id("prefs-goal-plus")
                                                .px(px(8.0))
                                                .py(px(2.0))
                                                .rounded(px(4.0))
                                                .bg(btn_bg)
                                                .cursor_pointer()
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.prefs.daily_word_goal =
                                                            (this.prefs.daily_word_goal + 100)
                                                                .min(50_000);
                                                        this.apply_preferences_to_ui(true, cx);
                                                    }),
                                                )
                                                .child("+100"),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child("Default Export Format")
                                .child({
                                    let mut fmt_row = div().flex().flex_wrap().gap(px(4.0));
                                    for (key, lbl) in [
                                        ("markdown", "Markdown"),
                                        ("html", "HTML"),
                                        ("pdf", "PDF"),
                                        ("docx", "DOCX"),
                                        ("epub", "EPUB"),
                                        ("txt", "Text"),
                                    ] {
                                        let sel = self.prefs.default_export_format == key;
                                        fmt_row = fmt_row.child(
                                            div()
                                                .id(gpui_kit::ElementId::Name(
                                                    format!("prefs-exp-{key}").into(),
                                                ))
                                                .px(px(7.0))
                                                .py(px(2.0))
                                                .rounded(px(4.0))
                                                .bg(if sel { active_bg } else { btn_bg })
                                                .text_color(if sel {
                                                    theme.active_selection_fg
                                                } else {
                                                    fg
                                                })
                                                .cursor_pointer()
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.prefs.default_export_format =
                                                            key.to_string();
                                                        this.apply_preferences_to_ui(true, cx);
                                                    }),
                                                )
                                                .child(lbl),
                                        );
                                    }
                                    fmt_row
                                }),
                        );
                }
                PrefsTab::FontsTheme => {
                    let filter_q = self
                        .font_search_input
                        .read(cx)
                        .value()
                        .trim()
                        .to_ascii_lowercase();

                    let render_font_picker_row =
                        |slot: FontPickerSlot,
                         id_prefix: &'static str,
                         title: &'static str,
                         subtitle: &'static str,
                         default_label: &'static str,
                         current: &str,
                         installed: &[String],
                         show_ligature_check: bool,
                         code_ligatures: bool| {
                            let is_open = self.open_font_picker == Some(slot);
                            let mut right_controls = div().flex().items_center().gap(px(8.0));

                            if show_ligature_check {
                                right_controls = right_controls.child(
                                    div()
                                        .id("prefs-code-ligatures")
                                        .px(px(7.0))
                                        .py(px(3.0))
                                        .rounded(px(4.0))
                                        .border_1()
                                        .border_color(if code_ligatures {
                                            active_bg
                                        } else {
                                            hairline
                                        })
                                        .bg(if code_ligatures { active_bg } else { btn_bg })
                                        .text_color(if code_ligatures {
                                            theme.active_selection_fg
                                        } else {
                                            fg
                                        })
                                        .cursor_pointer()
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.prefs.code_ligatures =
                                                    !this.prefs.code_ligatures;
                                                this.apply_preferences_to_ui(true, cx);
                                            }),
                                        )
                                        .child(if code_ligatures {
                                            "☑ Ligatures"
                                        } else {
                                            "☐ Ligatures"
                                        }),
                                );
                            }

                            right_controls = right_controls.child(
                                div()
                                    .id(gpui_kit::ElementId::Name(
                                        format!("prefs-picker-btn-{id_prefix}").into(),
                                    ))
                                    .min_w(px(210.0))
                                    .max_w(px(280.0))
                                    .px(px(9.0))
                                    .py(px(4.0))
                                    .rounded(px(5.0))
                                    .border_1()
                                    .border_color(if is_open { active_bg } else { hairline })
                                    .bg(btn_bg)
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.0))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            if this.open_font_picker == Some(slot) {
                                                this.open_font_picker = None;
                                            } else {
                                                this.open_font_picker = Some(slot);
                                                this.font_search_input.update(cx, |inp, cx| {
                                                    inp.set_value(String::new(), window, cx);
                                                });
                                            }
                                            cx.notify();
                                        }),
                                    )
                                    .child(
                                        div()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .child(current.to_string()),
                                    )
                                    .child(div().text_color(muted).child(if is_open {
                                        "▴"
                                    } else {
                                        "▾"
                                    })),
                            );

                            let mut wrap = div().flex().flex_col().gap(px(6.0)).child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .child(div().child(title))
                                            .child(div().text_color(muted).child(subtitle)),
                                    )
                                    .child(right_controls),
                            );

                            if is_open {
                                let mut options: Vec<String> =
                                    Vec::with_capacity(installed.len() + 1);
                                options.push(default_label.to_string());
                                for fam in installed {
                                    if filter_q.is_empty()
                                        || fam.to_ascii_lowercase().contains(&filter_q)
                                    {
                                        options.push(fam.clone());
                                    }
                                }

                                let mut list_box = div()
                                    .id(gpui_kit::ElementId::Name(
                                        format!("prefs-picker-list-{id_prefix}").into(),
                                    ))
                                    .max_h(px(180.0))
                                    .overflow_y_scroll()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0));

                                for (opt_idx, fam) in options.into_iter().enumerate() {
                                    let is_sel = current.eq_ignore_ascii_case(&fam);
                                    let fam_pick = fam.clone();
                                    let preview_sample = match slot {
                                        FontPickerSlot::Cjk => "中文排版 Aa 123",
                                        FontPickerSlot::Latin => "The quick brown fox",
                                        FontPickerSlot::Code => "fn main() => !=",
                                    };
                                    let is_default_opt = opt_idx == 0;
                                    list_box = list_box.child(
                                        div()
                                            .id(gpui_kit::ElementId::Name(
                                                format!("prefs-opt-{id_prefix}-{opt_idx}").into(),
                                            ))
                                            .px(px(8.0))
                                            .py(px(4.0))
                                            .rounded(px(4.0))
                                            .bg(if is_sel { active_bg } else { theme.bg_popover })
                                            .text_color(if is_sel {
                                                theme.active_selection_fg
                                            } else {
                                                fg
                                            })
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(8.0))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    match slot {
                                                        FontPickerSlot::Cjk => {
                                                            this.prefs.font_cjk = fam_pick.clone();
                                                        }
                                                        FontPickerSlot::Latin => {
                                                            this.prefs.font_latin =
                                                                fam_pick.clone();
                                                        }
                                                        FontPickerSlot::Code => {
                                                            this.prefs.font_code = fam_pick.clone();
                                                        }
                                                    }
                                                    this.open_font_picker = None;
                                                    this.apply_preferences_to_ui(true, cx);
                                                }),
                                            )
                                            .child(fam.clone())
                                            .child(
                                                div()
                                                    .text_color(if is_sel {
                                                        theme.active_selection_fg
                                                    } else {
                                                        muted
                                                    })
                                                    .when(!is_default_opt, |el| el.font_family(fam))
                                                    .when(
                                                        slot == FontPickerSlot::Code,
                                                        |el| {
                                                            el.font_features(if code_ligatures {
                                                                writer_ui::code_highlight::code_ligature_features()
                                                            } else {
                                                                writer_ui::code_highlight::code_no_ligature_features()
                                                            })
                                                        },
                                                    )
                                                    .child(preview_sample),
                                            ),
                                    );
                                }

                                wrap = wrap.child(
                                    div()
                                        .p(px(8.0))
                                        .rounded(px(6.0))
                                        .border_1()
                                        .border_color(hairline)
                                        .bg(bg_chrome)
                                        .flex()
                                        .flex_col()
                                        .gap(px(6.0))
                                        .child(Input::new(&self.font_search_input))
                                        .child(list_box),
                                );
                            }

                            wrap
                        };

                    let cjk_fonts = installed_cjk_fonts();
                    let latin_fonts = installed_latin_fonts();
                    let code_fonts = installed_code_fonts();

                    body = body
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child("Theme")
                                .child(
                                    div()
                                        .flex()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .id("prefs-theme-light")
                                                .px(px(10.0))
                                                .py(px(3.0))
                                                .rounded(px(4.0))
                                                .bg(if self.prefs.theme == ThemeMode::Light {
                                                    active_bg
                                                } else {
                                                    btn_bg
                                                })
                                                .text_color(
                                                    if self.prefs.theme == ThemeMode::Light {
                                                        theme.active_selection_fg
                                                    } else {
                                                        fg
                                                    },
                                                )
                                                .cursor_pointer()
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.prefs.theme = ThemeMode::Light;
                                                        this.apply_preferences_to_ui(true, cx);
                                                    }),
                                                )
                                                .child("Light"),
                                        )
                                        .child(
                                            div()
                                                .id("prefs-theme-dark")
                                                .px(px(10.0))
                                                .py(px(3.0))
                                                .rounded(px(4.0))
                                                .bg(if self.prefs.theme == ThemeMode::Dark {
                                                    active_bg
                                                } else {
                                                    btn_bg
                                                })
                                                .text_color(
                                                    if self.prefs.theme == ThemeMode::Dark {
                                                        theme.active_selection_fg
                                                    } else {
                                                        fg
                                                    },
                                                )
                                                .cursor_pointer()
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.prefs.theme = ThemeMode::Dark;
                                                        this.apply_preferences_to_ui(true, cx);
                                                    }),
                                                )
                                                .child("Dark"),
                                        ),
                                ),
                        )
                        .child(render_font_picker_row(
                            FontPickerSlot::Cjk,
                            "cjk",
                            "Chinese / CJK Font (Primary)",
                            "Takes top priority in the editor for CJK & mixed text",
                            "System Default",
                            &self.prefs.font_cjk,
                            cjk_fonts,
                            false,
                            false,
                        ))
                        .child(render_font_picker_row(
                            FontPickerSlot::Latin,
                            "latin",
                            "English / Latin Font (Fallback)",
                            "Used as fallback or when CJK Font is System Default",
                            "System Default",
                            &self.prefs.font_latin,
                            latin_fonts,
                            false,
                            false,
                        ))
                        .child(render_font_picker_row(
                            FontPickerSlot::Code,
                            "code",
                            "Code Monospace Font",
                            "Used for fenced code blocks & inline code spans",
                            "Auto",
                            &self.prefs.font_code,
                            code_fonts,
                            true,
                            self.prefs.code_ligatures,
                        ))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .pt(px(6.0))
                                .border_t_1()
                                .border_color(hairline)
                                .child("Font Size")
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .id("prefs-fsize-dec")
                                                .px(px(8.0))
                                                .py(px(2.0))
                                                .rounded(px(4.0))
                                                .bg(btn_bg)
                                                .cursor_pointer()
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.prefs.font_size_px =
                                                            (this.prefs.font_size_px - 0.5)
                                                                .clamp(12.0, 28.0);
                                                        this.apply_preferences_to_ui(true, cx);
                                                    }),
                                                )
                                                .child("A-"),
                                        )
                                        .child(format!("{:.1} px", self.prefs.font_size_px))
                                        .child(
                                            div()
                                                .id("prefs-fsize-inc")
                                                .px(px(8.0))
                                                .py(px(2.0))
                                                .rounded(px(4.0))
                                                .bg(btn_bg)
                                                .cursor_pointer()
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.prefs.font_size_px =
                                                            (this.prefs.font_size_px + 0.5)
                                                                .clamp(12.0, 28.0);
                                                        this.apply_preferences_to_ui(true, cx);
                                                    }),
                                                )
                                                .child("A+"),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child("Line Spacing & Editor Width")
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .id("prefs-lh-cycle")
                                                .px(px(8.0))
                                                .py(px(2.0))
                                                .rounded(px(4.0))
                                                .bg(btn_bg)
                                                .cursor_pointer()
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.prefs.line_height =
                                                            if this.prefs.line_height < 1.5 {
                                                                1.6
                                                            } else if this.prefs.line_height < 1.75
                                                            {
                                                                1.8
                                                            } else {
                                                                1.4
                                                            };
                                                        this.apply_preferences_to_ui(true, cx);
                                                    }),
                                                )
                                                .child(format!(
                                                    "Line: {:.1}x",
                                                    self.prefs.line_height
                                                )),
                                        )
                                        .child(
                                            div()
                                                .id("prefs-width-cycle")
                                                .px(px(8.0))
                                                .py(px(2.0))
                                                .rounded(px(4.0))
                                                .bg(btn_bg)
                                                .cursor_pointer()
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.prefs.editor_width_px =
                                                            if this.prefs.editor_width_px < 660.0 {
                                                                680.0
                                                            } else if this.prefs.editor_width_px
                                                                < 780.0
                                                            {
                                                                800.0
                                                            } else {
                                                                600.0
                                                            };
                                                        this.apply_preferences_to_ui(true, cx);
                                                    }),
                                                )
                                                .child(format!(
                                                    "Width: {:.0}px",
                                                    self.prefs.editor_width_px
                                                )),
                                        ),
                                ),
                        );
                }
                PrefsTab::Markdown => {
                    let toggle_row = |id: &'static str,
                                      label: &'static str,
                                      desc: &'static str,
                                      enabled: bool,
                                      field_idx: u8| {
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .child(div().child(label))
                                    .child(div().text_color(muted).child(desc)),
                            )
                            .child(
                                div()
                                    .id(id)
                                    .px(px(10.0))
                                    .py(px(3.0))
                                    .rounded(px(4.0))
                                    .bg(if enabled { active_bg } else { btn_bg })
                                    .text_color(if enabled {
                                        theme.active_selection_fg
                                    } else {
                                        fg
                                    })
                                    .cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            match field_idx {
                                                0 => {
                                                    this.prefs.continuous_mode =
                                                        !this.prefs.continuous_mode;
                                                }
                                                1 => {
                                                    this.prefs.show_math_image_preview =
                                                        !this.prefs.show_math_image_preview;
                                                }
                                                2 => {
                                                    this.prefs.show_markup_bar =
                                                        !this.prefs.show_markup_bar;
                                                }
                                                3 => {
                                                    this.prefs.focus_mode_dimming =
                                                        !this.prefs.focus_mode_dimming;
                                                }
                                                4 => {
                                                    this.prefs.smart_list_continuation =
                                                        !this.prefs.smart_list_continuation;
                                                }
                                                5 => {
                                                    this.prefs.auto_pair_brackets =
                                                        !this.prefs.auto_pair_brackets;
                                                }
                                                _ => {}
                                            }
                                            this.apply_preferences_to_ui(true, cx);
                                        }),
                                    )
                                    .child(if enabled { "On" } else { "Off" }),
                            )
                    };

                    body = body
                        .child(toggle_row(
                            "prefs-md-continuous",
                            "Continuous Group Stream",
                            "Seamlessly scroll and transition between sheets in the same group",
                            self.prefs.continuous_mode,
                            0,
                        ))
                        .child(toggle_row(
                            "prefs-md-preview",
                            "Live Math & Image Preview",
                            "Render $$...$$ equations and images when cursor is outside the block",
                            self.prefs.show_math_image_preview,
                            1,
                        ))
                        .child(toggle_row(
                            "prefs-md-bar",
                            "Show Markup Bar",
                            "Display quick Markdown formatting bar at the bottom of the editor",
                            self.prefs.show_markup_bar,
                            2,
                        ))
                        .child(toggle_row(
                            "prefs-md-focus",
                            "Paragraph Focus Dimming",
                            "Dim surrounding paragraphs while editing the active block",
                            self.prefs.focus_mode_dimming,
                            3,
                        ))
                        .child(toggle_row(
                            "prefs-md-lists",
                            "Smart List Continuation",
                            "Automatically continue bullet and numbered lists on Enter",
                            self.prefs.smart_list_continuation,
                            4,
                        ))
                        .child(toggle_row(
                            "prefs-md-pairs",
                            "Auto-Pair Code Brackets",
                            "Automatically close (), [], {} and quotes inside fenced code blocks",
                            self.prefs.auto_pair_brackets,
                            5,
                        ))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .pt(px(6.0))
                                .border_t_1()
                                .border_color(hairline)
                                .child("Tab Indentation Width")
                                .child(
                                    div()
                                        .id("prefs-md-tabwidth")
                                        .px(px(10.0))
                                        .py(px(3.0))
                                        .rounded(px(4.0))
                                        .bg(btn_bg)
                                        .cursor_pointer()
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.prefs.tab_width =
                                                    if this.prefs.tab_width == 2 { 4 } else { 2 };
                                                this.apply_preferences_to_ui(true, cx);
                                            }),
                                        )
                                        .child(format!("{} spaces", self.prefs.tab_width)),
                                ),
                        );
                }
            }

            root = root.child(
                div()
                    .id("floating-preferences")
                    .absolute()
                    .top(px(52.0))
                    .left(px(modal_left))
                    .w(px(modal_w))
                    .p(px(16.0))
                    .rounded(px(10.0))
                    .bg(theme.bg_popover)
                    .border_1()
                    .border_color(theme.border_popover)
                    .shadow_md()
                    .occlude()
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .text_xs()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_scroll(|_, _, cx| {
                        cx.stop_propagation();
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .text_sm()
                                    .child("Preferences (Ctrl+,)"),
                            )
                            .child(
                                div()
                                    .id("btn-prefs-close")
                                    .px(px(7.0))
                                    .py(px(2.0))
                                    .rounded(px(4.0))
                                    .text_color(muted)
                                    .cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.overlay = OverlayMode::None;
                                            cx.notify();
                                        }),
                                    )
                                    .child("✕"),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .pb(px(6.0))
                            .border_b_1()
                            .border_color(hairline)
                            .child(tab_btn(
                                "prefs-tab-general",
                                "General & Vault",
                                PrefsTab::General,
                            ))
                            .child(tab_btn(
                                "prefs-tab-fonts",
                                "Fonts & Theme",
                                PrefsTab::FontsTheme,
                            ))
                            .child(tab_btn(
                                "prefs-tab-md",
                                "Markdown & Editor",
                                PrefsTab::Markdown,
                            )),
                    )
                    .child(body)
                    .when(!self.prefs_notice.is_empty(), |el| {
                        el.child(
                            div()
                                .pt(px(6.0))
                                .border_t_1()
                                .border_color(hairline)
                                .text_color(muted)
                                .child(self.prefs_notice.clone()),
                        )
                    }),
            );
        }

        // Floating Right-Click Context Menu overlay (Group / Sheet / Editor)
        if let Some(ctx_menu) = self.context_menu.clone() {
            let menu_bg = if dark { rgb(0x282d37) } else { rgb(0xffffff) };
            let menu_hover = if dark { rgb(0x363d4a) } else { rgb(0xeef2ff) };
            let menu_border = if dark { rgb(0x404857) } else { rgb(0xd0d7de) };
            let menu_x = f32::from(ctx_menu.position.x).max(8.0);
            let menu_y = f32::from(ctx_menu.position.y).max(8.0);

            let mut menu_box = div()
                .id("floating-context-menu")
                .absolute()
                .left(px(menu_x))
                .top(px(menu_y))
                .w(px(196.0))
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
                    let is_inbox = gid.0 == "inbox";
                    let gid_sub = gid.clone();
                    let gid_sheet = gid.clone();
                    let gid_ren = gid.clone();
                    let gid_del = gid.clone();

                    menu_box = menu_box
                        .child(
                            div()
                                .id("ctx-grp-new-sheet")
                                .px(px(10.0))
                                .py(px(6.0))
                                .cursor_pointer()
                                .hover(move |s| s.bg(menu_hover))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.context_menu = None;
                                        this.active_group_id = gid_sheet.clone();
                                        this.create_new_sheet(cx);
                                    }),
                                )
                                .child("New Sheet"),
                        )
                        .child(
                            div()
                                .id("ctx-grp-new-sub")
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
                                .child("New Subgroup"),
                        );

                    if !is_inbox {
                        menu_box = menu_box
                            .child(
                                div()
                                    .id("ctx-grp-rename")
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
                                    .child("Rename..."),
                            )
                            .child(div().h(px(1.0)).my(px(2.0)).bg(hairline))
                            .child(
                                div()
                                    .id("ctx-grp-delete")
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .text_color(rgb(0xdc2626))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(menu_hover))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.delete_group_node(gid_del.clone(), cx);
                                        }),
                                    )
                                    .child("Delete Group"),
                            );
                    }
                }
                ContextMenuTarget::Sheet { id, trashed } => {
                    if trashed {
                        menu_box = menu_box.child(
                            div()
                                .id("ctx-sheet-putback")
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
                                .child("Put Back"),
                        );
                    } else {
                        let id_dup = id.clone();
                        let id_fav = id.clone();
                        let id_mat = id.clone();
                        let id_split = id.clone();
                        let id_trash = id.clone();
                        let summary = self.sheets.iter().find(|s| s.id == id).cloned();
                        let is_fav = summary.as_ref().is_some_and(|s| s.favorite);
                        let is_mat = summary.as_ref().is_some_and(|s| s.material);

                        menu_box = menu_box
                            .child(
                                div()
                                    .id("ctx-sheet-dup")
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
                                    .child("Duplicate"),
                            )
                            .child(
                                div()
                                    .id("ctx-sheet-fav")
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(menu_hover))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.context_menu = None;
                                            let _ = this.repo.set_sheet_flags(
                                                &id_fav,
                                                Some(!is_fav),
                                                None,
                                            );
                                            if this.active_sheet_id.as_ref() == Some(&id_fav) {
                                                this.editor_session.update(cx, |s, cx| {
                                                    s.snapshot.favorite = !is_fav;
                                                    cx.notify();
                                                });
                                            }
                                            this.refresh_lists();
                                            cx.notify();
                                        }),
                                    )
                                    .child(if is_fav {
                                        "Remove from Favorites"
                                    } else {
                                        "Mark as Favorite"
                                    }),
                            )
                            .child(
                                div()
                                    .id("ctx-sheet-mat")
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(menu_hover))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.context_menu = None;
                                            let _ = this.repo.set_sheet_flags(
                                                &id_mat,
                                                None,
                                                Some(!is_mat),
                                            );
                                            if this.active_sheet_id.as_ref() == Some(&id_mat) {
                                                this.editor_session.update(cx, |s, cx| {
                                                    s.snapshot.material = !is_mat;
                                                    cx.notify();
                                                });
                                            }
                                            this.refresh_lists();
                                            cx.notify();
                                        }),
                                    )
                                    .child(if is_mat {
                                        "Unmark Material"
                                    } else {
                                        "Mark as Material"
                                    }),
                            )
                            .child(
                                div()
                                    .id("ctx-sheet-split")
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(menu_hover))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.context_menu = None;
                                            // B10: Open target sheet in secondary pane WITHOUT replacing primary!
                                            this.open_sheet_in_secondary(id_split.clone(), cx);
                                        }),
                                    )
                                    .child("Open in Split View"),
                            )
                            .when(self.selected_sheets.len() >= 2, |el| {
                                el.child(
                                    div()
                                        .id("ctx-sheet-glue")
                                        .px(px(10.0))
                                        .py(px(6.0))
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(menu_hover))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.context_menu = None;
                                                this.glue_selected_sheets(cx);
                                            }),
                                        )
                                        .child(format!(
                                            "Glue {} Selected Sheets",
                                            self.selected_sheets.len()
                                        )),
                                )
                                .child(
                                    div()
                                        .id("ctx-sheet-merge")
                                        .px(px(10.0))
                                        .py(px(6.0))
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(menu_hover))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.context_menu = None;
                                                this.merge_selected_sheets(cx);
                                            }),
                                        )
                                        .child(format!(
                                            "Merge {} Selected Sheets",
                                            self.selected_sheets.len()
                                        )),
                                )
                            })
                            .child(div().h(px(1.0)).my(px(2.0)).bg(hairline))
                            .child(
                                div()
                                    .id("ctx-sheet-trash")
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .text_color(rgb(0xdc2626))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(menu_hover))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.context_menu = None;
                                            if this.repo.trash_sheet(&id_trash, now_secs()).is_ok()
                                            {
                                                this.refresh_lists();
                                                if this.active_sheet_id.as_ref() == Some(&id_trash)
                                                {
                                                    if let Some(first) = this.sheets.first() {
                                                        let next_id = first.id.clone();
                                                        this.open_sheet(next_id, cx);
                                                    } else {
                                                        this.clear_active_sheet(cx);
                                                    }
                                                }
                                                this.status_banner = "Moved sheet to Trash".into();
                                                cx.notify();
                                            }
                                        }),
                                    )
                                    .child("Move to Trash"),
                            );
                    }
                }
                ContextMenuTarget::Editor(side) => {
                    menu_box = menu_box
                        .child(
                            div()
                                .id("ctx-ed-cut")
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
                                        let cut = target.update(cx, |s, cx| {
                                            let r = s.cut_selection();
                                            if r.is_some() {
                                                cx.notify();
                                            }
                                            r
                                        });
                                        if let Some(t) = cut {
                                            cx.write_to_clipboard(ClipboardItem::new_string(t));
                                        }
                                        cx.notify();
                                    }),
                                )
                                .child("Cut"),
                        )
                        .child(
                            div()
                                .id("ctx-ed-copy")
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
                                        let sel = target.read(cx).selected_text();
                                        if !sel.is_empty() {
                                            cx.write_to_clipboard(ClipboardItem::new_string(sel));
                                        }
                                        cx.notify();
                                    }),
                                )
                                .child("Copy"),
                        )
                        .child(
                            div()
                                .id("ctx-ed-paste")
                                .px(px(10.0))
                                .py(px(6.0))
                                .cursor_pointer()
                                .hover(move |s| s.bg(menu_hover))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.context_menu = None;
                                        if let Some(t) =
                                            cx.read_from_clipboard().and_then(|c| c.text())
                                        {
                                            let target = this.target_editor_session(side);
                                            target.update(cx, |s, cx| {
                                                if s.insert_text_plain(&t, "paste") {
                                                    cx.notify();
                                                }
                                            });
                                        }
                                        cx.notify();
                                    }),
                                )
                                .child("Paste"),
                        )
                        .child(div().h(px(1.0)).my(px(2.0)).bg(hairline))
                        .child(
                            div()
                                .id("ctx-ed-bold")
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
                                .child("Strong (**text**)"),
                        )
                        .child(
                            div()
                                .id("ctx-ed-fn")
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
                                .child("Insert Footnote"),
                        )
                        .child(
                            div()
                                .id("ctx-ed-split")
                                .px(px(10.0))
                                .py(px(6.0))
                                .cursor_pointer()
                                .hover(move |s| s.bg(menu_hover))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.context_menu = None;
                                        this.split_active_sheet(cx);
                                    }),
                                )
                                .child("Split Sheet Here"),
                        );
                }
            }

            // Full-screen transparent backdrop to dismiss context menu when clicking outside
            root = root.child(
                div()
                    .id("context-menu-backdrop")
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

        root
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

fn seed_initial_sheet(store: &WriterStore, group_id: &GroupId) -> SheetSnapshot {
    let demo_id = SheetId("demo-m03".into());
    let text = "# 雨天手记\n## 清晨靠岸\n中A🙂尾：雨(fn)停之后，**清晨的船**靠了岸，海风里带着 _微凉的盐味_ 与 ::柔和的光::。\n> 引用一段航行日志，以及 `inline_code`、[内部链接] 与 ++内部评论++。\n- 试试按 Enter 自动延续列表项\n- 试试双击脚注徽标直接打字编辑\n第二段用于测试鼠标按住拖拽选择文字、Ctrl+C/V 剪贴板、Ctrl+F 查找替换与 Ctrl+O 快速打开。";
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
            let ir = render_export_ir(plan, &all_sheets, ExportMode::Final);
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
    let backups = BackupManager::new(root.join("backups")).expect("init backups dir");

    if let Some(code) = handle_cli_args(&store, &repo) {
        std::process::exit(code);
    }

    tracing::info!(
        "starting writer | session={session_type} wayland={wayland} display={x11} data={}",
        root.display()
    );

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            let loaded_user_fonts = writer_ui::code_highlight::register_user_xdg_fonts(cx);
            tracing::info!("registered {loaded_user_fonts} user XDG font files into GPUI");
            writer_ui::editor_element::init_editor_keybindings(cx);
            let bounds = Bounds::centered(None, size(px(1360.0), px(840.0)), cx);
            let window_opts = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            };

            let store_ref = store.clone();
            let root_ref = root.clone();
            gpui_kit::open_window(window_opts, cx, move |window, cx| {
                cx.new(|cx| {
                    WriterWorkspace::new(store_ref.clone(), repo, backups, root_ref, window, cx)
                })
            })
            .detach();
        });
}
