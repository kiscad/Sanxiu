//! Resolve commands against a pane or an explicit ordered list. A missing
//! secondary pane must never redirect a destructive action to the primary.
use super::*;

impl WriterWorkspace {
    pub(super) fn command_target(&self) -> Option<SheetId> {
        match self.active_editor_pane {
            EditorPaneSide::Primary => self.active_sheet_id.clone(),
            EditorPaneSide::Secondary => self.secondary_id.clone(),
        }
    }
    pub(super) fn has_child(&self, cx: &Context<Self>) -> bool {
        self.attachment_modal()
            || self.importing_attachments()
            || std::iter::once(&self.editor_session)
                .chain(&self.secondary_session)
                .any(|e| e.read(cx).has_pending_input())
    }
    pub(super) fn has_interrupted_draft(&self, cx: &Context<Self>) -> bool {
        std::iter::once(&self.editor_session)
            .chain(&self.secondary_session)
            .any(|e| e.read(cx).interrupted_draft.is_some())
    }
    pub(super) fn focus_editor(&self, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.target_editor_session(self.active_editor_pane);
        let handle = if self.command_target().is_some() {
            &target.read(cx).focus_handle
        } else {
            &self.shell_focus
        };
        window.focus(&handle.clone(), cx);
    }
    pub(super) fn enter_overlay(
        &mut self,
        mode: OverlayMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.overlay == OverlayMode::None {
            self.prior_focus = window.focused(cx);
        }
        if mode == OverlayMode::QuickOpen {
            self.note_links.picker = None;
            self.invalidate_quick_open();
        }
        if mode == OverlayMode::ExportDialog {
            self.trace_command(diagnostics::Action::Export, cx);
        }
        if mode == OverlayMode::LibraryBackups {
            self.trace_command(diagnostics::Action::Backup, cx);
        }
        self.overlay = mode;
        self.context_menu = None;
        self.ui.more = false;
        window.focus(&self.shell_focus, cx);
        cx.notify();
    }
    pub(super) fn leave_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.on_sync_tab() && self.sync.busy() {
            self.cancel_sync(cx);
            return;
        }
        if self.overlay == OverlayMode::PreferencesDialog {
            self.sync.clear_preference_selection();
        }
        if self.overlay == OverlayMode::QuickOpen {
            self.note_links.picker = None;
            self.search.open_pending = None;
            self.invalidate_quick_open();
        }
        if self.overlay == OverlayMode::FindReplace {
            self.clear_search_highlights(cx);
        }
        if self.overlay == OverlayMode::MarkdownFolder {
            if self.markdown_panel.applying {
                return;
            }
            self.markdown_panel = Default::default();
        }
        if self.overlay == OverlayMode::LibraryBackups {
            self.backup_panel = Default::default();
            self.status_banner.clear();
        }
        self.open_font_picker = None;
        if self.overlay == OverlayMode::ExportDialog {
            self.remember_delivery(cx);
            self.delivery.cancel();
        }
        self.shortcuts.cancel();
        self.overlay = OverlayMode::None;
        if let Some(f) = self.prior_focus.take() {
            window.focus(&f, cx);
        } else {
            self.focus_editor(window, cx);
        }
        cx.notify();
    }
    pub(super) fn tab_overlay(&self, reverse: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.overlay == OverlayMode::PreferencesDialog && self.open_font_picker.is_none() {
            if reverse {
                window.focus_prev(cx);
            } else {
                window.focus_next(cx);
            }
            return;
        }
        let mut handles = vec![self.shell_focus.clone()];
        match self.overlay {
            OverlayMode::PreferencesDialog if self.open_font_picker.is_some() => {
                handles.push(self.font_search_input.read(cx).focus_handle(cx))
            }
            OverlayMode::PreferencesDialog if self.prefs_tab == PrefsTab::General => {
                handles.push(self.vault_path_input.read(cx).focus_handle(cx))
            }
            OverlayMode::FindReplace => {
                handles.push(self.find_input.read(cx).focus_handle(cx));
                if self.find_show_replace {
                    handles.push(self.replace_input.read(cx).focus_handle(cx));
                }
            }
            OverlayMode::QuickOpen => handles.push(self.quick_open_input.read(cx).focus_handle(cx)),
            OverlayMode::NewProjectDialog => {
                handles.push(self.project_name_input.read(cx).focus_handle(cx))
            }
            OverlayMode::ExternalFolderDialog => {
                handles.push(self.external_folder_input.read(cx).focus_handle(cx))
            }
            OverlayMode::ExportDialog if self.export_show_ulss_editor => {
                handles.push(self.custom_ulss_input.read(cx).focus_handle(cx))
            }
            _ => {}
        }
        let n = handles.len();
        let i = handles
            .iter()
            .position(|h| h.is_focused(window))
            .unwrap_or(0);
        window.focus(&handles[(i + if reverse { n - 1 } else { 1 }) % n], cx);
    }
    pub(super) fn confirm_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.overlay {
            OverlayMode::ExternalFolderDialog => self.mount_external_folder(cx),
            OverlayMode::NewProjectDialog => self.confirm_project_from_dialog(window, cx),
            OverlayMode::ExportDialog if self.export_show_ulss_editor => {
                self.apply_delivery_style(cx)
            }
            OverlayMode::ExportDialog => self.save_export_to_disk(cx),
            OverlayMode::PreferencesDialog
                if self
                    .vault_path_input
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window) =>
            {
                self.after_save(window, cx, Self::switch_vault_directory)
            }
            _ => {}
        }
    }

    fn target_revisions(&self, ids: &[SheetId], cx: &Context<Self>) -> Option<Vec<u64>> {
        let wanted = ids.iter().collect::<HashSet<_>>();
        let mut revisions = self
            .sheets
            .iter()
            .filter(|row| wanted.contains(&row.id))
            .map(|row| (&row.id, row.head_rev))
            .collect::<HashMap<_, _>>();
        for e in std::iter::once(&self.editor_session).chain(&self.secondary_session) {
            let snap = &e.read(cx).snapshot;
            revisions.insert(&snap.id, snap.rev.0);
        }
        ids.iter().map(|id| revisions.get(id).copied()).collect()
    }
    pub(super) fn trash_active_sheet(&mut self, cx: &mut Context<Self>) {
        let Some(sid) = self.command_target() else {
            return;
        };
        self.trash_ids(vec![sid], cx);
    }
    pub(super) fn trash_ids(&mut self, ids: Vec<SheetId>, cx: &mut Context<Self>) {
        if ids.is_empty() || !self.saved(cx) || self.has_child(cx) {
            return;
        }
        self.trace_command(diagnostics::Action::Trash, cx);
        let Some(revs) = self.target_revisions(&ids, cx) else {
            return;
        };
        match self.repo.trash_if_current(&ids, &revs, now_secs()) {
            Ok(()) => {
                self.reconcile_deleted(cx);
                self.status_banner = format!("Moved {} to Trash · Put Back to restore", ids.len());
            }
            Err(e) => self.status_banner = format!("Cannot move to Trash · {e}"),
        }
        cx.notify();
    }
    pub(super) fn reconcile_deleted(&mut self, cx: &mut Context<Self>) {
        self.refresh_lists();
        if self.secondary_id.as_ref().is_some_and(|id| {
            matches!(
                self.repo.sheet_summary(id),
                Err(writer_store::schema::StoreError::NotFound(_))
            )
        }) {
            self.secondary_id = None;
            self.secondary_view = None;
            self.secondary_session = None;
            self.active_editor_pane = EditorPaneSide::Primary;
        }
        self.selected_sheets
            .retain(|id| self.sheets.iter().any(|s| s.id == *id));
        if !self
            .sheets
            .iter()
            .any(|s| Some(&s.id) == self.active_sheet_id.as_ref())
        {
            if let Some(next) = self.sheets.first()
                && self.library_view != LibraryFilterView::Trash
            {
                self.open_sheet(next.id.clone(), cx);
            } else {
                self.clear_active_sheet(cx);
            }
        }
        self.sync_continuous_stream(cx);
        cx.notify();
    }

    pub(super) fn replace_snapshot(&mut self, snap: SheetSnapshot, cx: &mut Context<Self>) {
        for e in std::iter::once(&self.editor_session).chain(&self.secondary_session) {
            if e.read(cx).snapshot.id == snap.id {
                e.update(cx, |s, cx| {
                    let sel = s.selection;
                    s.switch_sheet(snap.clone());
                    s.set_selection(sel);
                    cx.notify();
                });
            }
        }
    }
    pub(super) fn split_active_sheet(&mut self, cx: &mut Context<Self>) {
        if !self.saved(cx) || self.has_child(cx) {
            return;
        }
        let Some(id) = self.command_target() else {
            return;
        };
        let target = self.target_editor_session(self.active_editor_pane);
        let s = target.read(cx);
        if s.snapshot.id != id || s.read_only {
            return;
        }
        let at = s.selection.head.0;
        let rev = s.snapshot.rev.0;
        let manual = self
            .groups
            .iter()
            .find(|g| g.id == s.snapshot.group_id)
            .map_or(self.sort_mode.allows_manual_reorder(), |g| {
                g.sort_mode == "manual"
            });
        self.trace_command(diagnostics::Action::Split, cx);
        match self
            .store
            .split_if_current(&id, rev, at, manual, now_secs())
        {
            Ok((left, _, chain)) => {
                self.replace_snapshot(left, cx);
                if self.active_sheet_id.as_ref() == Some(&id) {
                    self.selected_sheets = vec![id];
                }
                self.refresh_lists();
                self.sync_continuous_stream(cx);
                self.status_banner = if chain.is_some() {
                    "Split and glued notes"
                } else {
                    "Split note"
                }
                .into();
            }
            Err(e) => self.status_banner = format!("Split failed · {e}"),
        }
        cx.notify();
    }

    pub(super) fn detach_member(&mut self, cx: &mut Context<Self>) {
        if let [id] = &self.selected_sheets[..] {
            self.status_banner = match self.store.unglue_sheet(id) {
                Ok(_) => {
                    self.refresh_lists();
                    self.sync_continuous_stream(cx);
                    "Removed from glued notes".into()
                }
                Err(e) => e.to_string(),
            };
            cx.notify();
        }
    }
    pub(super) fn glue_selected_sheets(&mut self, cx: &mut Context<Self>) {
        if !self.saved(cx) {
            return;
        }
        if self.sort_mode != SortMode::Manual {
            self.status_banner = "Switch to manual order to glue notes".into();
            cx.notify();
            return;
        }
        let ids = &self.selected_sheets;
        let existing = self
            .sheets
            .iter()
            .filter(|s| ids.contains(&s.id))
            .find_map(|s| s.glued_chain_id.as_ref());
        let result = if let Some(chain) = existing
            && ids.len() == 1
        {
            self.store.unglue_chain(chain).map(|_| "Unglued notes")
        } else if let Some(chain) = existing {
            self.store
                .extend_glue_chain(chain, ids)
                .map(|_| "Extended glued notes")
        } else {
            self.store.glue_sheets(ids).map(|_| "Glued selected notes")
        };
        self.status_banner = match result {
            Ok(msg) => {
                self.refresh_lists();
                self.sync_continuous_stream(cx);
                msg.into()
            }
            Err(e) => format!("Cannot change glue · {e}"),
        };
        cx.notify();
    }
    pub(super) fn merge_selected_sheets(&mut self, cx: &mut Context<Self>) {
        if !self.saved(cx) || self.has_child(cx) || self.selected_sheets.len() < 2 {
            return;
        }
        let ids = self.selected_sheets.clone();
        self.trace_command(diagnostics::Action::Merge, cx);
        let Some(revs) = self.target_revisions(&ids, cx) else {
            return;
        };
        match self
            .store
            .merge_many_if_current(&ids, &revs, "\n\n", now_secs())
        {
            Ok(merged) => {
                let mid = merged.id.clone();
                self.replace_snapshot(merged, cx);
                if self
                    .secondary_id
                    .as_ref()
                    .is_some_and(|id| ids[1..].contains(id))
                {
                    self.open_sheet_in_secondary(mid.clone(), cx);
                }
                self.nav_history.retain(|id| !ids[1..].contains(id));
                self.nav_history_index = self
                    .nav_history_index
                    .min(self.nav_history.len().saturating_sub(1));
                self.refresh_lists();
                self.open_sheet(mid, cx);
                self.status_banner = if self.ui.chinese {
                    format!("已合并 {} 篇笔记", ids.len())
                } else {
                    format!("Merged {} notes", ids.len())
                };
            }
            Err(e) => self.status_banner = format!("Merge failed · {e}"),
        }
        cx.notify();
    }
    pub(super) fn set_favorite(&mut self, id: &SheetId, favorite: bool, cx: &mut Context<Self>) {
        // Leaving Favorites may switch to the next note or clear the editor.
        // Check before changing either the persisted flag or the visible list.
        let removing = self.library_view == LibraryFilterView::Favorites && !favorite;
        if removing && self.active_sheet_id.as_ref() == Some(id) {
            if !self.saved(cx) {
                return;
            }
            if self.has_child(cx) {
                self.status_banner = self
                    .ui
                    .text(
                        "Finish editing before removing this favorite",
                        "请先完成编辑，再取消收藏",
                    )
                    .into();
                cx.notify();
                return;
            }
        }
        if let Err(e) = self.repo.set_sheet_flags(id, Some(favorite), None) {
            self.status_banner = e.to_string();
            cx.notify();
            return;
        }
        for sess in std::iter::once(&self.editor_session).chain(&self.secondary_session) {
            if sess.read(cx).snapshot.id == *id {
                sess.update(cx, |s, cx| {
                    s.snapshot.favorite = favorite;
                    cx.notify();
                });
            }
        }
        if removing {
            self.reconcile_deleted(cx);
        } else {
            self.refresh_lists();
        }
        cx.notify();
    }
}
