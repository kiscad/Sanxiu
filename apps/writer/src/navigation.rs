//! Navigation anchors and a bounded window over the ordered document list.
use super::*;
use std::collections::VecDeque;
use writer_store::capture::{CaptureStore, Filter as CaptureFilter, Summary as CaptureSummary};

#[derive(Default)]
pub(super) struct CaptureSearch {
    pub(super) rows: Arc<[CaptureSummary]>,
    pub(super) loading: bool,
    pub(super) failed: bool,
    cancel: Option<Arc<AtomicBool>>,
    task: Option<gpui_kit::Task<()>>,
}
impl Drop for CaptureSearch {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.store(true, Ordering::Release);
        }
    }
}

type Results = Arc<[find::ResultRow]>;
type Page = (String, SearchScope, Results);

#[derive(Default)]
pub(super) struct Navigation {
    pub(super) anchors: HashMap<SheetId, Selection>,
    pub(super) scroll: HashMap<SheetId, f32>,
    pub(super) recent: Vec<SheetId>,
    pub(super) recent_captures: Vec<String>,
    quick: Option<Page>,
    recent_pages: VecDeque<Page>,
    query_task: Option<gpui_kit::Task<()>>,
    pub(super) captures: CaptureSearch,
    pub(super) request: u64,
    stream_request: u64,
}
impl WriterWorkspace {
    pub(super) fn invalidate_quick_open(&mut self) {
        self.navigation.quick = None;
        self.navigation.recent_pages.clear();
        self.navigation.request += 1;
        self.navigation.query_task = None;
        self.navigation.captures = CaptureSearch::default();
        self.search.open_pending = None;
    }

    // Notes can be opened immediately once their own query finishes. Keeping
    // capture rows after them also keeps the active note's index stable.
    pub(super) fn choose_quick(
        &mut self,
        index: usize,
        reveal: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((query, scope, notes)) = &self.navigation.quick else {
            return;
        };
        if self.overlay != OverlayMode::QuickOpen
            || &*self.quick_open_input.read(cx).value() != query.as_str()
            || self.search.quick_scope.unwrap_or(SearchScope::All) != *scope
        {
            return;
        }
        let captures = &self.navigation.captures;
        if self.search.loading || (notes.is_empty() && captures.loading) {
            self.search.open_pending = Some(reveal);
        } else if let Some((row, _)) = notes.get(index) {
            self.activate_quick_result(row.sheet_id.clone(), reveal, w, cx);
        } else if self.note_links.picker.is_none()
            && !self.has_child(cx)
            && let Some(row) = captures.rows.get(index - notes.len())
        {
            self.open_capture_hit(row.clone(), w, cx);
        }
    }

    fn start_capture_search(
        &mut self,
        query: &str,
        scope: SearchScope,
        w: &Window,
        cx: &mut Context<Self>,
    ) {
        self.navigation.captures = CaptureSearch::default();
        if self.note_links.picker.is_some()
            || scope == SearchScope::Keywords
            || self.store.is_read_only()
        {
            return;
        }
        let seq = self.navigation.request;
        let generation = self.generation;
        let root = self.data_root.clone();
        let filter = CaptureFilter {
            query: query.trim().to_owned(),
            view: if scope == SearchScope::Title {
                "titles"
            } else {
                "all"
            }
            .into(),
            limit: 40,
            ..Default::default()
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let captures = &mut self.navigation.captures;
        captures.loading = true;
        captures.cancel = Some(cancel.clone());
        captures.task = Some(cx.spawn_in(w, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    if cancel.load(Ordering::Acquire) {
                        return Ok(Vec::new());
                    }
                    match CaptureStore::open_existing(&root)? {
                        Some(db) => db.list_cancellable(&filter, cancel),
                        None => Ok(Vec::new()),
                    }
                })
                .await;
            let _ = cx.update(|w, cx| {
                this.update(cx, |s, cx| {
                    if s.generation != generation
                        || s.navigation.request != seq
                        || s.overlay != OverlayMode::QuickOpen
                        || s.note_links.picker.is_some()
                    {
                        return;
                    }
                    let captures = &mut s.navigation.captures;
                    captures.loading = false;
                    match result {
                        Ok(rows) => captures.rows = rows.into(),
                        Err(_) => captures.failed = true,
                    }
                    if let Some(reveal) = s.search.open_pending.take() {
                        s.choose_quick(s.quick_open_selected, reveal, w, cx);
                    }
                    cx.notify();
                })
            });
        }));
    }
    /// Query keys include both the scope and the query, never the active row.
    /// A delayed result may only activate the query that received Enter.
    pub(super) fn quick_results(
        &mut self,
        query: &str,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Results {
        let scope = self.search.quick_scope.unwrap_or(SearchScope::All);
        if let Some((q, mode, items)) = &self.navigation.quick
            && q == query
            && *mode == scope
        {
            return items.clone();
        }
        self.navigation.request += 1;
        let seq = self.navigation.request;
        let generation = self.generation;
        self.navigation.query_task = None;
        self.start_capture_search(query, scope, window, cx);
        // Retain only completed pages from this dialog. Keep both an entry
        // limit and a byte budget for unusually long titles or folder names.
        let pages = &mut self.navigation.recent_pages;
        if let Some(page) = self.navigation.quick.take()
            && !self.search.loading
            && self.search.quick_error.is_none()
            && page.0.len() <= 1024
            && page
                .2
                .iter()
                .map(|(row, text)| {
                    row.title.len() + row.group_name.len() + row.sheet_id.0.len() + text.len()
                })
                .sum::<usize>()
                <= 128 * 1024
        {
            pages.push_front(page);
            pages.truncate(16);
        }
        self.quick_open_selected = 0;
        self.search.loading = true;
        self.search.quick_error = None;
        self.search.open_pending = None;
        self.search
            .quick_scroll
            .scroll_to_item(0, gpui_kit::ScrollStrategy::Top);
        if let Some(index) = pages
            .iter()
            .position(|(q, mode, _)| q == query && *mode == scope)
            && let Some(page) = pages.remove(index)
        {
            let results = page.2.clone();
            self.navigation.quick = Some(page);
            self.search.loading = false;
            return results;
        }
        self.navigation.quick = Some((query.to_owned(), scope, Arc::default()));
        let repo = self.repo.clone();
        let q = query.trim().to_owned();
        let recent = self
            .navigation
            .recent
            .iter()
            .take(50)
            .cloned()
            .collect::<Vec<_>>();
        self.navigation.query_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let mut results = repo.quick_open_scoped(&q, scope, 100)?;
                    if q.is_empty() {
                        results.sort_by_key(|(item, _)| {
                            recent
                                .iter()
                                .position(|id| *id == item.sheet_id)
                                .unwrap_or(usize::MAX)
                        });
                    }
                    Ok::<_, writer_store::schema::StoreError>(results)
                })
                .await;
            let _ = cx.update(|w, cx| {
                this.update(cx, |s, cx| {
                    if s.generation != generation || s.navigation.request != seq {
                        return;
                    }
                    s.search.loading = false;
                    let Some((_, _, items)) = &mut s.navigation.quick else {
                        return;
                    };
                    match result {
                        Ok(rows) => *items = rows.into(),
                        Err(e) => s.search.quick_error = Some(e.to_string()),
                    }
                    if let Some(reveal) = s.search.open_pending.take() {
                        s.choose_quick(s.quick_open_selected, reveal, w, cx);
                    }
                    cx.notify();
                })
            });
        }));
        Arc::default()
    }

    pub(super) fn schedule_debounced_sidebar_sync(
        &mut self,
        _caret: usize,
        cx: &mut Context<Self>,
    ) {
        let generation = self.generation;
        self.sidebar_sync_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(120))
                .await;
            let Ok(Some((repo, ids))) = this.update(cx, |s, cx| {
                if generation != s.generation || s.saves.pending() {
                    return None;
                }
                s.save_state(cx);
                Some((
                    s.repo.clone(),
                    s.changed_sheets.iter().cloned().collect::<Vec<_>>(),
                ))
            }) else {
                return;
            };
            let summaries = cx
                .background_spawn(async move {
                    ids.into_iter()
                        .filter_map(|id| repo.sheet_summary(&id).ok())
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                if generation != s.generation {
                    return;
                }
                for row in summaries {
                    if let Some(old) = s.sheets.iter_mut().find(|item| item.id == row.id)
                        && row.head_rev >= old.head_rev
                    {
                        if s.active_sheet_id.as_ref() == Some(&row.id) {
                            s.list.refresh_after_edit(&row.id);
                        }
                        s.changed_sheets.remove(&row.id);
                        *old = row;
                    }
                }
                if s.show_sheet_filter || s.sort_mode != SortMode::Manual {
                    s.list.invalidate();
                }
                if s.sort_mode != SortMode::Manual {
                    s.resort();
                    s.sync_continuous_stream(cx);
                }
                cx.notify();
            });
        }));
    }

    pub(super) fn rebuild_project_layouts(&mut self) {
        self.project_layouts = self
            .projects
            .iter()
            .filter_map(|p| {
                self.repo
                    .project_layout(&p.id)
                    .ok()
                    .map(|l| (p.id.clone(), l))
            })
            .collect();
        if let Some(p) = self
            .groups
            .iter()
            .find(|g| g.id == self.active_group_id)
            .and_then(|g| g.parent_id.clone())
        {
            self.expanded_projects.insert(p);
        }
        let mut parent = Some(&self.active_group_id);
        for _ in 0..self.groups.len() {
            let Some(id) = parent else {
                break;
            };
            if self.project_layouts.contains_key(id) {
                self.expanded_projects.insert(id.clone());
                break;
            }
            parent = self
                .groups
                .iter()
                .find(|g| g.id == *id)
                .and_then(|g| g.parent_id.as_ref());
        }
        self.invalidate_quick_open();
    }

    /// Render only a few neighbours. Use cached edited snapshots for visible
    /// windows and issue one ordered read, never N independent writer calls.
    pub(super) fn sync_continuous_stream(&mut self, cx: &mut Context<Self>) {
        self.navigation.stream_request += 1;
        let seq = self.navigation.stream_request;
        let generation = self.generation;
        let Some(active) = self.active_sheet_id.as_ref() else {
            self.editor_view.update(cx, |v, cx| {
                v.set_stream_snapshots(vec![]);
                cx.notify();
            });
            return;
        };
        let multi = self.selected_sheets.len() > 1;
        let continuous = self.editor_view.read(cx).continuous_mode;
        let chain = self
            .sheets
            .iter()
            .find(|r| &r.id == active)
            .and_then(|r| r.glued_chain_id.clone());
        let linked = chain.is_some() && self.sort_mode == SortMode::Manual && !continuous;
        self.editor_view.update(cx, |v, cx| {
            v.stream_available = self.sheets.len() > 1;
            v.linked_stream = multi || linked;
            cx.notify();
        });
        let ids = if linked && !multi {
            self.sheets
                .iter()
                .filter(|s| {
                    s.glued_chain_id == chain
                        && (!self.show_sheet_filter || self.list.includes(&s.id))
                })
                .map(|s| s.id.clone())
                .collect()
        } else if !continuous && !multi {
            Vec::new()
        } else if multi {
            self.selected_sheets
                .iter()
                .take(writer_core::MULTI_SELECT_VIEW_CAP)
                .cloned()
                .collect::<Vec<_>>()
        } else {
            // Manual glue order is stored in the same sequence as the group.
            // A split inserts a member without hiding the following sheets.
            let pos = self
                .sheets
                .iter()
                .position(|s| &s.id == active)
                .unwrap_or(0);
            let mut rows = self.sheets[..pos]
                .iter()
                .rev()
                .filter(|s| !self.show_sheet_filter || self.list.includes(&s.id))
                .take(2)
                .map(|s| s.id.clone())
                .collect::<Vec<_>>();
            rows.reverse();
            rows.extend(
                self.sheets[pos..]
                    .iter()
                    .filter(|s| !self.show_sheet_filter || self.list.includes(&s.id))
                    .take(4)
                    .map(|s| s.id.clone()),
            );
            rows
        };
        if ids.is_empty() || !ids.contains(active) {
            self.editor_view.update(cx, |v, cx| {
                v.set_stream_snapshots(vec![]);
                cx.notify();
            });
            return;
        }
        let repo = self.repo.clone();
        let fill = move |s: &mut Self, mut items: Vec<SheetSnapshot>, cx: &mut Context<Self>| {
            if generation != s.generation || seq != s.navigation.stream_request {
                return;
            }
            for snap in &mut items {
                if let Some(draft) = s.saves.drafts.get(&snap.id) {
                    *snap = draft.clone();
                }
                if s.active_sheet_id.as_ref() == Some(&snap.id) {
                    *snap = s.editor_session.read(cx).snapshot.clone();
                }
            }
            s.editor_view.update(cx, |v, cx| {
                v.set_stream_snapshots(items);
                cx.notify();
            });
        };
        if self.sheets.len() <= 50 && ids.len() <= 8 {
            match repo.load_for_export(&ids) {
                Ok(items) => fill(self, items, cx),
                Err(e) => {
                    self.status_banner = e.to_string();
                    fill(self, Vec::new(), cx);
                }
            }
        } else {
            self.editor_view.update(cx, |v, cx| {
                v.set_stream_snapshots(vec![]);
                cx.notify();
            });
            let job = cx.background_spawn(async move { repo.load_for_export(&ids) });
            cx.spawn(async move |this, cx| {
                let result = job.await;
                let _ = this.update(cx, |s, cx| {
                    if generation == s.generation && seq == s.navigation.stream_request {
                        match result {
                            Ok(items) => fill(s, items, cx),
                            Err(e) => s.status_banner = e.to_string(),
                        }
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }

    pub(super) fn activate_stream_sheet(
        &mut self,
        id: SheetId,
        end: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.overlay != OverlayMode::None
            || !self
                .editor_view
                .read(cx)
                .stream_sheets
                .iter()
                .any(|row| row.id == id)
        {
            return;
        }
        let selection = (self.selected_sheets.len() > 1 && self.selected_sheets.contains(&id))
            .then(|| {
                (
                    self.selected_sheets.clone(),
                    self.list.anchor.clone(),
                    self.list.lead.clone(),
                )
            });
        self.open_sheet(id.clone(), cx);
        if let Some((ids, anchor, lead)) = selection {
            self.list.lead = lead;
            self.selected_sheets = ids;
            self.list.anchor = anchor;
            self.sync_continuous_stream(cx);
        }
        if self.active_sheet_id.as_ref() != Some(&id) {
            return;
        }
        self.editor_session.update(cx, |s, cx| {
            s.set_selection(Selection::caret(ByteOffset(if end {
                s.snapshot.len_bytes()
            } else {
                0
            })));
            cx.notify();
        });
        self.focus_editor(window, cx);
    }

    pub(super) fn select_library_view(&mut self, view: LibraryFilterView, cx: &mut Context<Self>) {
        if !self.saved(cx) || self.has_child(cx) {
            return;
        }
        if let LibraryFilterView::Group(g) = &view {
            self.active_group_id = g.clone();
        }
        self.sheet_filter_off();
        if view == LibraryFilterView::Trash {
            self.secondary_id = None;
            self.secondary_session = None;
            self.secondary_view = None;
            self.active_editor_pane = EditorPaneSide::Primary;
        }
        self.library_view = view;
        self.sort_mode = SortMode::Manual;
        self.refresh_lists();
        if let Some(first) = self.sheets.first()
            && self.library_view != LibraryFilterView::Trash
        {
            self.open_sheet(first.id.clone(), cx);
        } else {
            self.remember_anchor(cx);
            self.clear_active_sheet(cx);
            self.sync_continuous_stream(cx);
        }
        cx.notify();
    }

    pub(super) fn remember_anchor(&mut self, cx: &Context<Self>) {
        if let Some(id) = &self.active_sheet_id {
            self.navigation
                .anchors
                .insert(id.clone(), self.editor_session.read(cx).selection);
            self.navigation
                .scroll
                .insert(id.clone(), self.editor_view.read(cx).scroll_offset());
        }
    }

    pub(super) fn open_sheet(&mut self, id: SheetId, cx: &mut Context<Self>) {
        if self.editor_session.read(cx).has_pending_input()
            && self.active_sheet_id.as_ref() != Some(&id)
        {
            self.status_banner = self
                .ui
                .text(
                    "Finish editing or resolve the unsaved draft first",
                    "请先完成编辑或处理未保存的草稿",
                )
                .into();
            cx.notify();
            return;
        }
        self.drain_edits(cx);
        let same = self.active_sheet_id.as_ref() == Some(&id);
        if same && self.editor_session.read(cx).snapshot.id != id {
            return;
        }
        let current = if same {
            None
        } else {
            let snapshot = if let Some(draft) = self.saves.drafts.get(&id) {
                draft.clone()
            } else {
                match self.repo.load_for_export(std::slice::from_ref(&id)) {
                    Ok(mut items) if items.len() == 1 => items.remove(0),
                    _ => {
                        self.status_banner = "Cannot open note · missing or damaged data".into();
                        cx.notify();
                        return;
                    }
                }
            };
            if !self.sheets.iter().any(|row| row.id == id)
                || self.library_view == LibraryFilterView::Trash
            {
                self.active_group_id = snapshot.group_id.clone();
                self.library_view = LibraryFilterView::Group(snapshot.group_id.clone());
                self.sheet_filter_off();
                self.refresh_lists();
            }
            Some(snapshot)
        };
        self.active_editor_pane = EditorPaneSide::Primary;
        if let Some(snapshot) = current {
            self.remember_anchor(cx);
            self.active_sheet_id = Some(id.clone());
            self.find_hit_index = None;
            let selection = self
                .navigation
                .anchors
                .get(&id)
                .copied()
                .unwrap_or_else(|| Selection::caret(ByteOffset::ZERO));
            let hist = self
                .secondary_session
                .as_ref()
                .map(|e| e.read(cx))
                .filter(|s| s.snapshot.id == id)
                .map(|s| s.history.clone());
            self.editor_session.update(cx, |s, cx| {
                s.switch_sheet(snapshot);
                s.read_only = self.store.is_read_only();
                s.set_selection(selection);
                if let Some(h) = hist {
                    s.history = h;
                }
                cx.notify();
            });
        }
        self.remember_opened(&id);
        self.trace_command(diagnostics::Action::Open, cx);
        self.selected_sheets = vec![id.clone()];
        self.list.anchor = Some(id.clone());
        self.list.lead = Some(id.clone());
        if self.nav_history.get(self.nav_history_index) != Some(&id) {
            self.nav_history.truncate(self.nav_history_index + 1);
            self.nav_history.push(id);
            if self.nav_history.len() > 256 {
                self.nav_history.remove(0);
            }
            self.nav_history_index = self.nav_history.len() - 1;
        }
        self.sync_continuous_stream(cx);
        self.reveal_selection();
        self.save_state(cx);
        cx.notify();
    }

    pub(super) fn navigate_history(&mut self, delta: isize, cx: &mut Context<Self>) {
        let mut index = self.nav_history_index as isize + delta;
        while let Some(id) = self.nav_history.get(index as usize).cloned() {
            if self.repo.sheet_summary(&id).is_ok() {
                self.nav_history_index = index as usize;
                self.sheet_filter_off();
                self.open_sheet(id.clone(), cx);
                if self.active_sheet_id.as_ref() == Some(&id)
                    && let Some(&offset) = self.navigation.scroll.get(&id)
                {
                    self.editor_view.update(cx, |v, cx| {
                        v.restore_scroll_offset(offset);
                        cx.notify();
                    });
                }
                return;
            }
            index += delta;
        }
    }
}

impl WriterWorkspace {
    pub(super) fn restore_layout(
        &mut self,
        e: writer_store::library::WorkspaceExtras,
        cx: &mut Context<Self>,
    ) {
        self.navigation.recent = e.recent;
        self.navigation.recent_captures = e.recent_captures;
        self.navigation.anchors = e.anchors;
        self.navigation.scroll = e.scroll;
        if e.nav_history.get(e.nav_history_index) == self.active_sheet_id.as_ref() {
            self.nav_history = e.nav_history;
            self.nav_history_index = e.nav_history_index;
        }
        self.split_ratio = e.split_ratio.clamp(0.2, 0.8);
        self.library_width = e.library_width.clamp(150., 420.);
        self.sheet_list_width = e.sheet_list_width.clamp(190., 480.);
        self.dashboard_width = e.dashboard_width.clamp(210., 480.);
        if let Some(off) = self
            .active_sheet_id
            .as_ref()
            .and_then(|id| self.navigation.scroll.get(id))
        {
            self.editor_view
                .update(cx, |v, _| v.restore_scroll_offset(*off));
        }
    }
    pub(super) fn layout_snapshot(
        &self,
        cx: &Context<Self>,
    ) -> writer_store::library::WorkspaceExtras {
        let keep = self
            .nav_history
            .iter()
            .chain(&self.navigation.recent)
            .collect::<HashSet<_>>();
        let mut anchors = self
            .navigation
            .anchors
            .iter()
            .filter(|(id, _)| keep.contains(id))
            .map(|(k, v)| (k.clone(), *v))
            .collect::<HashMap<_, _>>();
        let mut scroll = self
            .navigation
            .scroll
            .iter()
            .filter(|(id, _)| keep.contains(id))
            .map(|(k, v)| (k.clone(), *v))
            .collect::<HashMap<_, _>>();
        if let Some(id) = &self.active_sheet_id {
            anchors.insert(id.clone(), self.editor_session.read(cx).selection);
            scroll.insert(id.clone(), self.editor_view.read(cx).scroll_offset());
        }
        if let (Some(peer), Some(view)) = (&self.secondary_session, &self.secondary_view) {
            let session = peer.read(cx);
            if self.active_sheet_id.as_ref() != Some(&session.snapshot.id) {
                anchors.insert(session.snapshot.id.clone(), session.selection);
                scroll.insert(session.snapshot.id.clone(), view.read(cx).scroll_offset());
            }
        }
        writer_store::library::WorkspaceExtras {
            recent: self.navigation.recent.clone(),
            recent_captures: self.navigation.recent_captures.clone(),
            anchors,
            scroll,
            nav_history: self.nav_history.clone(),
            nav_history_index: self.nav_history_index,
            split_ratio: self.split_ratio,
            library_width: self.library_width,
            sheet_list_width: self.sheet_list_width,
            dashboard_width: self.dashboard_width,
        }
    }
}
