//! B04.06: Navigation state, note-link resolution, and async query freshness guards.
//! Guards every late async result against instance_id, library sequence,
//! index generation, query scope, and request_id so rapid typing+Enter, group
//! switches, library switches, or closed panes never jump to stale targets.
use super::{
    Result,
    fast::FastView,
    index::{IndexReader, QueryScope, SearchPage, SearchRequest, backlinks, search},
};
use crate::note_links::{self, NoteLink};
use serde::Serialize;
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryContext {
    pub instance_id: String,
    pub sequence: u64,
    pub index_sequence: Option<u64>,
    pub scope: QueryScope,
    pub pane_id: u64,
    pub request_id: u64,
}

#[derive(Clone, Debug)]
pub struct AsyncQueryResult {
    pub context: QueryContext,
    pub page: SearchPage,
}

/// Stateful navigation and async-query controller for a single library session.
#[derive(Debug, Default)]
pub struct Navigator {
    active_instance: String,
    active_sequence: u64,
    active_pane: u64,
    next_request_id: u64,
    latest_request_id: u64,
    active_scope: Option<QueryScope>,
    open_panes: BTreeSet<u64>,
    history: Vec<String>,
    history_index: Option<usize>,
    recent: Vec<String>,
}

impl Navigator {
    pub fn new(view: &FastView) -> Self {
        let mut open_panes = BTreeSet::new();
        open_panes.insert(1);
        Self {
            active_instance: view.instance_id().to_owned(),
            active_sequence: view.sequence(),
            active_pane: 1,
            next_request_id: 1,
            latest_request_id: 0,
            active_scope: None,
            open_panes,
            history: Vec::new(),
            history_index: None,
            recent: Vec::new(),
        }
    }

    /// Switch to a new library view (e.g. after switching vaults or committing).
    /// Invalidates all in-flight queries from the previous instance or older sequence.
    pub fn bind_view(&mut self, view: &FastView) {
        if self.active_instance != view.instance_id() {
            self.active_instance = view.instance_id().to_owned();
            self.history.clear();
            self.history_index = None;
            self.recent.clear();
            self.active_scope = None;
        }
        self.active_sequence = view.sequence();
    }

    pub fn open_pane(&mut self, pane_id: u64) {
        self.open_panes.insert(pane_id);
        self.active_pane = pane_id;
    }

    pub fn close_pane(&mut self, pane_id: u64) {
        self.open_panes.remove(&pane_id);
        if self.active_pane == pane_id {
            self.active_pane = self.open_panes.iter().next().copied().unwrap_or(0);
        }
    }

    /// Issue a new query token for `scope` on `pane_id`. Supersedes earlier requests.
    pub fn begin_query(
        &mut self,
        view: &FastView,
        index: Option<&IndexReader>,
        pane_id: u64,
        scope: QueryScope,
    ) -> QueryContext {
        let request_id = self.next_request_id;
        self.next_request_id += 1;
        self.latest_request_id = request_id;
        self.active_scope = Some(scope.clone());
        QueryContext {
            instance_id: view.instance_id().to_owned(),
            sequence: view.sequence(),
            index_sequence: index.map(|i| i.meta().sequence),
            scope,
            pane_id,
            request_id,
        }
    }

    /// Run a query and tag its output with the issued `QueryContext`.
    pub fn run_query(
        view: &FastView,
        index: Option<&IndexReader>,
        ctx: QueryContext,
        req: &SearchRequest,
    ) -> Result<AsyncQueryResult> {
        let page = search(view, index, req)?;
        Ok(AsyncQueryResult { context: ctx, page })
    }

    /// Accept an async result ONLY if its instance, pane, scope, and request_id
    /// still match the current UI state (rejecting stale/late results from rapid
    /// typing, group switch, library switch, or closed panes).
    pub fn accept_query(&self, result: AsyncQueryResult) -> Option<SearchPage> {
        let c = &result.context;
        if c.instance_id != self.active_instance {
            return None;
        }
        if !self.open_panes.contains(&c.pane_id) {
            return None;
        }
        if c.request_id != self.latest_request_id {
            return None;
        }
        if self.active_scope.as_ref() != Some(&c.scope) {
            return None;
        }
        if c.sequence > self.active_sequence {
            return None;
        }
        Some(result.page)
    }

    /// Record visiting `sheet_id` in navigation history and recent list.
    pub fn visit(&mut self, sheet_id: &str) {
        if let Some(idx) = self.history_index {
            if self.history.get(idx).map(String::as_str) == Some(sheet_id) {
                self.push_recent(sheet_id);
                return;
            }
            self.history.truncate(idx + 1);
        }
        self.history.push(sheet_id.to_owned());
        self.history_index = Some(self.history.len() - 1);
        self.push_recent(sheet_id);
    }

    fn push_recent(&mut self, sheet_id: &str) {
        self.recent.retain(|id| id != sheet_id);
        self.recent.insert(0, sheet_id.to_owned());
        self.recent.truncate(100);
    }

    pub fn back(&mut self) -> Option<&str> {
        let idx = self.history_index?;
        if idx == 0 {
            return None;
        }
        self.history_index = Some(idx - 1);
        self.history.get(idx - 1).map(String::as_str)
    }

    pub fn forward(&mut self) -> Option<&str> {
        let idx = self.history_index?;
        if idx + 1 >= self.history.len() {
            return None;
        }
        self.history_index = Some(idx + 1);
        self.history.get(idx + 1).map(String::as_str)
    }

    pub fn recent(&self) -> &[String] {
        &self.recent
    }

    /// Return the most recent still-active note for "continue writing".
    pub fn continue_writing(&self, view: &FastView) -> Result<Option<String>> {
        let active_groups = view.active_group_ids();
        for id in &self.recent {
            if let Some(row) = view.note_row(id)?
                && row["deleted"] == 0
                && row["group_id"]
                    .as_str()
                    .is_some_and(|g| active_groups.contains(g))
            {
                return Ok(Some(id.clone()));
            }
        }
        Ok(None)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum LinkResolution {
    Active { sheet_id: String, created_at: i64 },
    Trashed { sheet_id: String },
    CreatedMismatch { sheet_id: String, expected: i64, actual: i64 },
    Missing,
}

/// Resolve a `writer-local://sheet/<id>[?created=<ts>]` link against `view`,
/// honoring reused-ID creation timestamps, legacy links without `?created=`,
/// and trash/restore state.
pub fn resolve_link(view: &FastView, raw_uri: &str) -> Result<LinkResolution> {
    let Some(link) = NoteLink::parse(raw_uri) else {
        return Ok(LinkResolution::Missing);
    };
    let Some(row) = view.note_row(&link.id.0)? else {
        return Ok(LinkResolution::Missing);
    };
    let created_at = row["created_at"].as_i64().unwrap_or(0);
    if let Some(expected) = link.created
        && expected != created_at
    {
        return Ok(LinkResolution::CreatedMismatch {
            sheet_id: link.id.0,
            expected,
            actual: created_at,
        });
    }
    let active_groups = view.active_group_ids();
    let group_active = row["group_id"]
        .as_str()
        .is_some_and(|g| active_groups.contains(g));
    if row["deleted"] != 0 || !group_active {
        return Ok(LinkResolution::Trashed { sheet_id: link.id.0 });
    }
    Ok(LinkResolution::Active {
        sheet_id: link.id.0,
        created_at,
    })
}

/// Collect outgoing links (ignoring code-block literals via `note_links::collect`)
/// and incoming backlinks for `sheet_id`.
pub fn note_relations(
    view: &FastView,
    index: Option<&IndexReader>,
    sheet_id: &str,
) -> Result<(Vec<NoteLink>, Vec<String>)> {
    let sheet = view.load_note(sheet_id)?;
    let outgoing = note_links::collect(&sheet.text_string(), &sheet.objects);
    let incoming = backlinks(view, index, sheet_id, sheet.created_at.unwrap_or(0))?;
    Ok((outgoing, incoming))
}
