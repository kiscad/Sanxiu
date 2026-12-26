//! Library queries & mutations backed directly by Plan B (`file_library`):
//! `FastView` + disposable `cache/index.sqlite` for reads, `file_library::Writer` for writes,
//! and `local/workspace.json` for device-local UI state.
use crate::file_library::{
    Action, Attachment, Receipt, Request, Snapshot, Writer,
    fast::FastView,
    index::{self, IndexUpdater},
    operations::Operation,
};
use crate::schema::StoreError;
use crate::writer_queue::now_unix_secs;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use writer_core::{
    BlockKind, GoalDirection, GroupId, InlineObject, ObjectKind, ParsedBlock, SheetId,
    SheetSnapshot, parse_xl,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupNode {
    pub id: GroupId,
    pub space_id: String,
    pub parent_id: Option<GroupId>,
    pub name: String,
    pub manual_order: i64,
    pub sort_mode: String,
    pub sheet_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SheetSummary {
    pub id: SheetId,
    pub group_id: GroupId,
    pub title: String,
    pub preview: String,
    pub manual_order: i64,
    pub material: bool,
    pub favorite: bool,
    /// Presentation metadata scoped to this sheet's current group.
    #[serde(default)]
    pub pinned: bool,
    pub glued_chain_id: Option<String>,
    pub head_rev: u64,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceState {
    pub active_group_id: GroupId,
    pub active_sheet_id: Option<SheetId>,
    pub caret_byte: usize,
    pub show_library: bool,
    pub show_sheet_list: bool,
}

impl Default for WorkspaceState {
    fn default() -> Self {
        Self {
            active_group_id: GroupId("inbox".into()),
            active_sheet_id: None,
            caret_byte: 0,
            show_library: true,
            show_sheet_list: true,
        }
    }
}

/// Optional navigation and pane layout for the same snapshot as WorkspaceState.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspaceExtras {
    pub anchors: HashMap<SheetId, writer_core::Selection>,
    pub scroll: HashMap<SheetId, f32>,
    /// Most recently opened first, separate from back/forward history.
    pub recent: Vec<SheetId>,
    /// Device-local recency hints. Opaque source IDs only.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub recent_captures: Vec<String>,
    pub nav_history: Vec<SheetId>,
    pub nav_history_index: usize,
    pub split_ratio: f32,
    pub library_width: f32,
    pub sheet_list_width: f32,
    pub dashboard_width: f32,
}

impl Default for WorkspaceExtras {
    fn default() -> Self {
        Self {
            anchors: HashMap::new(),
            scroll: HashMap::new(),
            recent: Vec::new(),
            recent_captures: Vec::new(),
            nav_history: Vec::new(),
            nav_history_index: 0,
            split_ratio: 0.5,
            library_width: 236.,
            sheet_list_width: 250.,
            dashboard_width: 244.,
        }
    }
}

impl WorkspaceExtras {
    fn normalized(mut self) -> Self {
        let mut seen = HashSet::new();
        self.recent.retain(|id| seen.insert(id.clone()));
        self.recent.truncate(100);
        let mut captures = HashSet::new();
        self.recent_captures
            .retain(|id| uuid::Uuid::try_parse(id).is_ok() && captures.insert(id.clone()));
        self.recent_captures.truncate(20);
        self.nav_history_index = self
            .nav_history_index
            .min(self.nav_history.len().saturating_sub(1));
        self.scroll.retain(|_, value| value.is_finite());
        let bounds = |x: f32, lo: f32, hi: f32, default: f32| {
            if x.is_finite() && x > 0. {
                x.clamp(lo, hi)
            } else {
                default
            }
        };
        self.split_ratio = bounds(self.split_ratio, 0.2, 0.8, 0.5);
        self.library_width = bounds(self.library_width, 150., 420., 236.);
        self.sheet_list_width = bounds(self.sheet_list_width, 190., 480., 250.);
        self.dashboard_width = bounds(self.dashboard_width, 210., 480., 244.);
        self
    }
}

#[derive(Debug, Default)]
struct ReadStats {
    summary_queries: AtomicU64,
    summary_rows: AtomicU64,
    sheet_batches: AtomicU64,
    sheet_reads: AtomicU64,
    sheet_bytes: AtomicU64,
    quick_queries: AtomicU64,
    quick_rows: AtomicU64,
    search_queries: AtomicU64,
    search_rows: AtomicU64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReadStatsSnapshot {
    pub summary_queries: u64,
    pub summary_rows: u64,
    pub sheet_batches: u64,
    pub sheet_reads: u64,
    pub sheet_bytes: u64,
    pub quick_queries: u64,
    pub quick_rows: u64,
    pub search_queries: u64,
    pub search_rows: u64,
}

impl ReadStats {
    fn snapshot(&self) -> ReadStatsSnapshot {
        let load = |v: &AtomicU64| v.load(Ordering::Relaxed);
        ReadStatsSnapshot {
            summary_queries: load(&self.summary_queries),
            summary_rows: load(&self.summary_rows),
            sheet_batches: load(&self.sheet_batches),
            sheet_reads: load(&self.sheet_reads),
            sheet_bytes: load(&self.sheet_bytes),
            quick_queries: load(&self.quick_queries),
            quick_rows: load(&self.quick_rows),
            search_queries: load(&self.search_queries),
            search_rows: load(&self.search_rows),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchScope {
    All,
    Title,
    Keywords,
}

/// Library query & mutation facade backed directly by Plan B (`file_library`).
#[derive(Debug, Clone)]
pub struct LibraryRepository {
    root: PathBuf,
    db_path: PathBuf,
    stats: Arc<ReadStats>,
    read_only: bool,
}

fn normalize_root(path: &Path) -> PathBuf {
    if path
        .file_name()
        .is_some_and(|n| n == "FORMAT" || n == "library.sqlite")
    {
        path.parent().unwrap_or(path).to_path_buf()
    } else {
        path.to_path_buf()
    }
}

impl LibraryRepository {
    pub fn new(path: impl AsRef<Path>) -> Self {
        let root = normalize_root(path.as_ref());
        let db_path = root.join("FORMAT");
        Self {
            root,
            db_path,
            stats: Arc::new(ReadStats::default()),
            read_only: false,
        }
    }

    pub fn read_only(path: impl AsRef<Path>) -> Self {
        let root = normalize_root(path.as_ref());
        let db_path = root.join("FORMAT");
        Self {
            root,
            db_path,
            stats: Arc::new(ReadStats::default()),
            read_only: true,
        }
    }

    pub fn read_stats(&self) -> ReadStatsSnapshot {
        self.stats.snapshot()
    }

    /// Returns `vault_root/FORMAT` so callers doing `.parent()` get `vault_root`.
    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn vault_root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn view(&self) -> Result<FastView, StoreError> {
        FastView::open(&self.root)
    }

    pub(crate) fn snapshot(&self) -> Result<Snapshot, StoreError> {
        if let Some(writer) = Writer::active_for(&self.root) {
            writer.snapshot()
        } else {
            Snapshot::open(&self.root)
        }
    }

    pub(crate) fn commit_op(
        &self,
        op: Operation,
        now_secs: i64,
        assets: Vec<Attachment>,
    ) -> Result<Receipt, StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        let (writer, temp_session) = if let Some(w) = Writer::active_for(&self.root) {
            let s = w.begin()?;
            (w, s)
        } else {
            let w = Writer::open(&self.root)?;
            let s = w.begin()?;
            (w, s)
        };
        let base = writer.snapshot()?.seq();
        let key = writer.next(temp_session, None)?;
        let req = Request {
            key: key.clone(),
            now: now_secs,
            action: Action::Structure { base, op },
            assets,
        };
        let res = writer.commit(&[req]);
        let _ = writer.ack(&key);
        let _ = writer.close(temp_session);
        let replies = res?;
        if let Ok(view) = FastView::open(&self.root)
            && let Ok(mut updater) = IndexUpdater::open_or_create(&view)
        {
            let _ = updater.catch_up(&view);
        }
        replies
            .into_iter()
            .next()
            .ok_or_else(|| StoreError::IntegrityFailed("missing commit receipt".into()))
    }

    pub fn list_groups(&self) -> Result<Vec<GroupNode>, StoreError> {
        let view = self.view()?;
        let mut counts: HashMap<String, usize> = HashMap::new();
        for row in view.all_note_rows()? {
            if row["deleted"] == 0
                && let Some(gid) = row["group_id"].as_str()
            {
                *counts.entry(gid.to_owned()).or_default() += 1;
            }
        }
        let mut groups = Vec::new();
        if let Some(nodes) = view.directory()["nodes"].as_array() {
            for n in nodes {
                if n["deleted"] != 0 {
                    continue;
                }
                let id = n["id"].as_str().unwrap_or_default().to_owned();
                let count = counts.get(&id).copied().unwrap_or(0);
                groups.push(GroupNode {
                    id: GroupId(id),
                    space_id: n["space_id"].as_str().unwrap_or("notes").to_owned(),
                    parent_id: n["parent_id"].as_str().map(|s| GroupId(s.to_owned())),
                    name: n["name"].as_str().unwrap_or_default().to_owned(),
                    manual_order: n["manual_order"].as_i64().unwrap_or(0),
                    sort_mode: n["sort_mode"].as_str().unwrap_or("manual").to_owned(),
                    sheet_count: count,
                });
            }
        }
        groups.sort_by(|a, b| {
            a.space_id
                .cmp(&b.space_id)
                .then_with(|| a.manual_order.cmp(&b.manual_order))
                .then_with(|| a.name.cmp(&b.name))
        });
        Ok(groups)
    }

    pub fn create_group(
        &self,
        id: GroupId,
        name: &str,
        parent_id: Option<GroupId>,
    ) -> Result<GroupNode, StoreError> {
        self.commit_op(
            Operation::CreateGroup {
                id: id.0.clone(),
                parent: parent_id.as_ref().map(|p| p.0.clone()),
                name: name.to_owned(),
            },
            now_unix_secs(),
            Vec::new(),
        )?;
        self.list_groups()?
            .into_iter()
            .find(|g| g.id == id)
            .ok_or_else(|| StoreError::NotFound(id.0))
    }

    pub fn rename_group(&self, group_id: &GroupId, new_name: &str) -> Result<(), StoreError> {
        self.commit_op(
            Operation::RenameGroup {
                id: group_id.0.clone(),
                name: new_name.to_owned(),
            },
            now_unix_secs(),
            Vec::new(),
        )?;
        Ok(())
    }

    pub fn delete_group(&self, group_id: &GroupId, now_secs: i64) -> Result<(), StoreError> {
        self.commit_op(
            Operation::DeleteGroup {
                id: group_id.0.clone(),
            },
            now_secs,
            Vec::new(),
        )?;
        Ok(())
    }

    pub fn duplicate_sheet(
        &self,
        sheet_id: &SheetId,
        now_secs: i64,
    ) -> Result<SheetId, StoreError> {
        let view = self.view()?;
        let row = view
            .note_row(&sheet_id.0)?
            .ok_or_else(|| StoreError::NotFound(sheet_id.0.clone()))?;
        let target = row["group_id"]
            .as_str()
            .ok_or_else(|| StoreError::NotFound(sheet_id.0.clone()))?
            .to_owned();
        let receipt = self.commit_op(
            Operation::Copy {
                id: sheet_id.0.clone(),
                target,
            },
            now_secs,
            Vec::new(),
        )?;
        receipt
            .created
            .into_iter()
            .next()
            .map(SheetId)
            .ok_or_else(|| StoreError::IntegrityFailed("missing duplicated sheet id".into()))
    }

    pub fn reorder_sheets(&self, group: &GroupId, ids: &[SheetId]) -> Result<(), StoreError> {
        self.commit_op(
            Operation::Reorder {
                group: group.0.clone(),
                ids: ids.iter().map(|i| i.0.clone()).collect(),
            },
            now_unix_secs(),
            Vec::new(),
        )?;
        Ok(())
    }

    pub fn load_goals(&self) -> Result<HashMap<SheetId, (usize, GoalDirection)>, StoreError> {
        let view = self.view()?;
        let mut out = HashMap::new();
        if let Some(goals) = view.relations()["sheet_goals"].as_array() {
            for g in goals {
                let Some(sid) = g["sheet_id"].as_str() else {
                    continue;
                };
                let target = g["words"]
                    .as_u64()
                    .or_else(|| g["target_words"].as_u64())
                    .unwrap_or(0) as usize;
                let dir = match g["direction"].as_str() {
                    Some("at_most") => GoalDirection::AtMost,
                    Some("about") => GoalDirection::About,
                    _ => GoalDirection::AtLeast,
                };
                out.insert(SheetId(sid.to_owned()), (target, dir));
            }
        }
        Ok(out)
    }

    pub fn set_sheet_goal(
        &self,
        id: &SheetId,
        words: usize,
        direction: GoalDirection,
    ) -> Result<(), StoreError> {
        self.commit_op(
            Operation::Goal {
                id: id.0.clone(),
                words: Some(words as i64),
                direction,
            },
            now_unix_secs(),
            Vec::new(),
        )?;
        Ok(())
    }

    pub fn clear_sheet_goal(&self, id: &SheetId) -> Result<(), StoreError> {
        self.commit_op(
            Operation::Goal {
                id: id.0.clone(),
                words: None,
                direction: GoalDirection::AtLeast,
            },
            now_unix_secs(),
            Vec::new(),
        )?;
        Ok(())
    }

    pub fn inspect_sheet_count(&self) -> Result<usize, StoreError> {
        let view = self.view()?;
        Ok(view
            .all_note_rows()?
            .into_iter()
            .filter(|r| r["deleted"] == 0)
            .count())
    }

    pub fn total_sheet_count_including_trash(&self) -> Result<usize, StoreError> {
        let view = self.view()?;
        Ok(view.all_note_rows()?.len())
    }

    pub fn list_sheets_in_group(
        &self,
        group_id: &GroupId,
    ) -> Result<Vec<SheetSummary>, StoreError> {
        self.stats.summary_queries.fetch_add(1, Ordering::Relaxed);
        let view = self.view()?;
        let (pins, chains) = relation_maps(&view);
        let sort_mode = view.directory()["nodes"]
            .as_array()
            .and_then(|arr| arr.iter().find(|n| n["id"] == group_id.0.as_str()))
            .and_then(|n| n["sort_mode"].as_str())
            .unwrap_or("manual")
            .to_owned();
        let mut summaries = Vec::new();
        for row in view.all_note_rows()? {
            if row["deleted"] != 0 || row["group_id"].as_str() != Some(group_id.0.as_str()) {
                continue;
            }
            summaries.push(summary_from_row(&view, &row, &pins, &chains)?);
        }
        sort_summaries(&mut summaries, &sort_mode);
        self.stats
            .summary_rows
            .fetch_add(summaries.len() as u64, Ordering::Relaxed);
        Ok(summaries)
    }

    pub fn sheet_summary(&self, id: &SheetId) -> Result<SheetSummary, StoreError> {
        self.stats.summary_queries.fetch_add(1, Ordering::Relaxed);
        let view = self.view()?;
        let row = view
            .note_row(&id.0)?
            .ok_or_else(|| StoreError::NotFound(id.0.clone()))?;
        if row["deleted"] != 0 {
            return Err(StoreError::NotFound(id.0.clone()));
        }
        let (pins, chains) = relation_maps(&view);
        self.stats.summary_rows.fetch_add(1, Ordering::Relaxed);
        summary_from_row(&view, &row, &pins, &chains)
    }

    pub fn list_all_sheet_summaries(&self) -> Result<Vec<SheetSummary>, StoreError> {
        self.stats.summary_queries.fetch_add(1, Ordering::Relaxed);
        let view = self.view()?;
        let (pins, chains) = relation_maps(&view);
        let mut summaries = Vec::new();
        for row in view.all_note_rows()? {
            if row["deleted"] != 0 {
                continue;
            }
            summaries.push(summary_from_row(&view, &row, &pins, &chains)?);
        }
        summaries.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.id.0.cmp(&b.id.0))
        });
        self.stats
            .summary_rows
            .fetch_add(summaries.len() as u64, Ordering::Relaxed);
        Ok(summaries)
    }

    pub fn recent_sheets(&self, ids: &[SheetId]) -> Result<Vec<SheetSummary>, StoreError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let view = self.view()?;
        let (pins, chains) = relation_maps(&view);
        let mut out = Vec::new();
        for id in ids {
            if let Some(row) = view.note_row(&id.0)?
                && row["deleted"] == 0
            {
                out.push(summary_from_row(&view, &row, &pins, &chains)?);
            }
        }
        Ok(out)
    }

    pub fn list_trashed_sheets(&self) -> Result<Vec<SheetSummary>, StoreError> {
        let view = self.view()?;
        let (pins, chains) = relation_maps(&view);
        let mut out = Vec::new();
        for row in view.all_note_rows()? {
            if row["deleted"] == 0 {
                continue;
            }
            out.push(summary_from_row(&view, &row, &pins, &chains)?);
        }
        out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        Ok(out)
    }

    pub fn load_for_export(&self, ids: &[SheetId]) -> Result<Vec<SheetSnapshot>, StoreError> {
        self.stats.sheet_batches.fetch_add(1, Ordering::Relaxed);
        let view = self.view()?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            let row = view
                .note_row(&id.0)?
                .ok_or_else(|| StoreError::NotFound(id.0.clone()))?;
            let doc = view.load_note_doc(&row)?;
            let snap = FastView::snapshot_from_doc(&row, &doc)?;
            self.stats.sheet_reads.fetch_add(1, Ordering::Relaxed);
            self.stats
                .sheet_bytes
                .fetch_add(snap.text_string().len() as u64, Ordering::Relaxed);
            out.push(snap);
        }
        Ok(out)
    }

    pub fn quick_open(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<writer_core::QuickOpenCandidate>, StoreError> {
        Ok(self
            .quick_open_scoped(query, SearchScope::All, limit)?
            .into_iter()
            .map(|(c, _)| c)
            .collect())
    }

    pub fn quick_open_scoped(
        &self,
        query: &str,
        scope: SearchScope,
        limit: usize,
    ) -> Result<Vec<(writer_core::QuickOpenCandidate, String)>, StoreError> {
        self.stats.quick_queries.fetch_add(1, Ordering::Relaxed);
        let view = self.view()?;
        let reader = index::IndexReader::open_for(&view).ok().flatten();
        let qscope = match scope {
            SearchScope::All => index::QueryScope::All,
            SearchScope::Title => index::QueryScope::Title,
            SearchScope::Keywords => index::QueryScope::Keywords,
        };
        let mut req = index::SearchRequest::new(query, qscope, limit);
        req.compute_total = false;
        let page = index::search(&view, reader.as_ref(), &req)?;
        let mut results = Vec::with_capacity(page.hits.len());
        for h in page.hits {
            results.push((
                writer_core::QuickOpenCandidate {
                    sheet_id: SheetId(h.sheet_id),
                    title: h.title,
                    group_name: h.group_label,
                    score: h.score.max(0) as u32,
                },
                h.snippet,
            ));
        }
        self.stats
            .quick_rows
            .fetch_add(results.len() as u64, Ordering::Relaxed);
        Ok(results)
    }

    pub fn search_sheets(
        &self,
        query: &str,
        scope: SearchScope,
    ) -> Result<HashMap<SheetId, String>, StoreError> {
        self.stats.search_queries.fetch_add(1, Ordering::Relaxed);
        let view = self.view()?;
        let reader = index::IndexReader::open_for(&view).ok().flatten();
        let qscope = match scope {
            SearchScope::All => index::QueryScope::All,
            SearchScope::Title => index::QueryScope::Title,
            SearchScope::Keywords => index::QueryScope::Keywords,
        };
        let mut req = index::SearchRequest::new(query, qscope, 10_000);
        req.compute_total = false;
        let page = index::search(&view, reader.as_ref(), &req)?;
        let mut map = HashMap::with_capacity(page.hits.len());
        for h in page.hits {
            map.insert(SheetId(h.sheet_id), h.snippet);
        }
        self.stats
            .search_rows
            .fetch_add(map.len() as u64, Ordering::Relaxed);
        Ok(map)
    }

    pub fn load_all_active_sheets(&self) -> Result<Vec<(SheetSnapshot, String)>, StoreError> {
        let view = self.view()?;
        let mut out = Vec::new();
        for row in view.all_note_rows()? {
            if row["deleted"] != 0 {
                continue;
            }
            let doc = view.load_note_doc(&row)?;
            let snap = FastView::snapshot_from_doc(&row, &doc)?;
            let (title, _) = derive_clean_title_and_preview(&snap);
            out.push((snap, title));
        }
        Ok(out)
    }

    pub fn list_all_glued_chains(&self) -> Result<Vec<Vec<SheetId>>, StoreError> {
        let view = self.view()?;
        let mut by_chain: HashMap<String, Vec<(i64, SheetId)>> = HashMap::new();
        if let Some(members) = view.relations()["glue_members"].as_array() {
            for m in members {
                if let (Some(cid), Some(sid)) = (m["chain_id"].as_str(), m["sheet_id"].as_str()) {
                    by_chain
                        .entry(cid.to_owned())
                        .or_default()
                        .push((m["seq"].as_i64().unwrap_or(0), SheetId(sid.to_owned())));
                }
            }
        }
        let mut chains: Vec<Vec<SheetId>> = by_chain
            .into_values()
            .map(|mut members| {
                members.sort_by_key(|(seq, _)| *seq);
                members.into_iter().map(|(_, id)| id).collect()
            })
            .collect();
        chains.sort();
        Ok(chains)
    }

    pub fn trash_sheet(&self, id: &SheetId, now_secs: i64) -> Result<(), StoreError> {
        self.trash_sheets(std::slice::from_ref(id), now_secs)
    }

    pub fn trash_sheets(&self, ids: &[SheetId], now_secs: i64) -> Result<(), StoreError> {
        self.commit_op(
            Operation::Trash {
                ids: ids.iter().map(|i| i.0.clone()).collect(),
            },
            now_secs,
            Vec::new(),
        )?;
        Ok(())
    }

    pub fn trash_if_current(
        &self,
        ids: &[SheetId],
        revs: &[u64],
        now_secs: i64,
    ) -> Result<(), StoreError> {
        if ids.len() != revs.len() {
            return Err(StoreError::IntegrityFailed(
                "revision list length mismatch".into(),
            ));
        }
        let view = self.view()?;
        for (id, &exp) in ids.iter().zip(revs.iter()) {
            let row = view
                .note_row(&id.0)?
                .ok_or_else(|| StoreError::NotFound(id.0.clone()))?;
            let actual = row["head_rev"].as_u64().unwrap_or(0);
            if actual != exp {
                return Err(StoreError::Core(writer_core::CoreError::RevisionMismatch {
                    expected: writer_core::Revision(exp),
                    actual: writer_core::Revision(actual),
                }));
            }
        }
        self.trash_sheets(ids, now_secs)
    }

    pub fn restore_trashed_sheet(
        &self,
        id: &SheetId,
        now_secs: i64,
    ) -> Result<GroupId, StoreError> {
        self.commit_op(
            Operation::Restore { id: id.0.clone() },
            now_secs,
            Vec::new(),
        )?;
        let view = self.view()?;
        let row = view
            .note_row(&id.0)?
            .ok_or_else(|| StoreError::NotFound(id.0.clone()))?;
        Ok(GroupId(
            row["group_id"].as_str().unwrap_or("inbox").to_owned(),
        ))
    }

    pub fn set_sheet_pinned(
        &self,
        _group: &GroupId,
        sheet: &SheetId,
        pinned: bool,
    ) -> Result<(), StoreError> {
        self.commit_op(
            Operation::Pin {
                id: sheet.0.clone(),
                pinned,
            },
            now_unix_secs(),
            Vec::new(),
        )?;
        Ok(())
    }

    pub fn set_sheet_flags(
        &self,
        sheet_id: &SheetId,
        favorite: Option<bool>,
        material: Option<bool>,
    ) -> Result<(), StoreError> {
        self.commit_op(
            Operation::Flags {
                id: sheet_id.0.clone(),
                favorite,
                material,
            },
            now_unix_secs(),
            Vec::new(),
        )?;
        Ok(())
    }

    pub fn read_version(
        &self,
        id: &SheetId,
        version: &str,
    ) -> Result<SheetSnapshot, StoreError> {
        let snap = self.snapshot()?;
        let doc = snap
            .version_doc(version)
            .ok_or_else(|| StoreError::NotFound(version.to_owned()))?;
        if doc["id"].as_str() != Some(id.0.as_str()) {
            return Err(StoreError::NotFound(version.to_owned()));
        }
        let row = snap
            .state()
            .notes
            .get(&id.0)
            .ok_or_else(|| StoreError::NotFound(id.0.clone()))?;
        FastView::snapshot_from_doc(row, doc)
    }

    pub fn version_source(&self, id: &SheetId, version: &str) -> Result<String, StoreError> {
        Ok(self.read_version(id, version)?.text_string())
    }

    pub fn list_versions(
        &self,
        sheet_id: &SheetId,
    ) -> Result<Vec<(String, u64, String, i64)>, StoreError> {
        let snap = self.snapshot()?;
        let mut versions: Vec<(String, u64, String, i64)> = snap
            .state()
            .history
            .iter()
            .filter(|h| h["sheet_id"].as_str() == Some(sheet_id.0.as_str()))
            .filter_map(|h| {
                Some((
                    h["id"].as_str()?.to_owned(),
                    h["rev"].as_u64()?,
                    h["label"]
                        .as_str()
                        .or_else(|| h["name"].as_str())
                        .unwrap_or_default()
                        .to_owned(),
                    h["created_at"].as_i64().unwrap_or(0),
                ))
            })
            .collect();
        versions.sort_by(|a, b| b.3.cmp(&a.3).then_with(|| b.1.cmp(&a.1)));
        Ok(versions)
    }

    pub fn list_projects(&self) -> Result<Vec<GroupNode>, StoreError> {
        Ok(self
            .list_groups()?
            .into_iter()
            .filter(|g| g.space_id == "projects" && g.parent_id.is_none())
            .collect())
    }

    pub fn save_workspace_state(&self, state: &WorkspaceState) -> Result<(), StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        persist_workspace(&self.root, state, None)
    }

    pub fn save_workspace_with_extras(
        &self,
        state: &WorkspaceState,
        extras: &WorkspaceExtras,
    ) -> Result<(), StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        persist_workspace(&self.root, state, Some(extras))
    }

    pub fn load_workspace_state(&self) -> Result<WorkspaceState, StoreError> {
        Ok(self.load_workspace_with_extras()?.0)
    }

    pub fn load_workspace_with_extras(
        &self,
    ) -> Result<(WorkspaceState, Option<WorkspaceExtras>), StoreError> {
        let path = self.root.join("local/workspace.json");
        if !path.is_file() {
            return Ok((WorkspaceState::default(), None));
        }
        let raw = std::fs::read(&path)?;
        let parsed: StoredWorkspace = match serde_json::from_slice(&raw) {
            Ok(v) => v,
            Err(_) => return Ok((WorkspaceState::default(), None)),
        };
        Ok((parsed.state, parsed.extras.map(WorkspaceExtras::normalized)))
    }
}

#[derive(Serialize, Deserialize)]
struct StoredWorkspace {
    state: WorkspaceState,
    #[serde(default)]
    extras: Option<WorkspaceExtras>,
}

pub(crate) fn persist_workspace(
    root: &Path,
    state: &WorkspaceState,
    extras: Option<&WorkspaceExtras>,
) -> Result<(), StoreError> {
    let dir = root.join("local");
    if !dir.is_dir() {
        crate::profile::create_private_dir(&dir)?;
    }
    let payload = StoredWorkspace {
        state: state.clone(),
        extras: extras.cloned().map(WorkspaceExtras::normalized),
    };
    let bytes = serde_json::to_vec(&payload)?;
    let mut tmp = tempfile::Builder::new()
        .prefix(".workspace-")
        .tempfile_in(&dir)?;
    tmp.write_all(&bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(dir.join("workspace.json"))
        .map_err(|e| e.error)?;
    Ok(())
}

fn relation_maps(view: &FastView) -> (HashSet<String>, HashMap<String, String>) {
    let pins: HashSet<String> = view.relations()["sheet_pins"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p["sheet_id"].as_str().map(str::to_owned))
        .collect();
    let chains: HashMap<String, String> = view.relations()["glue_members"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| {
            Some((
                m["sheet_id"].as_str()?.to_owned(),
                m["chain_id"].as_str()?.to_owned(),
            ))
        })
        .collect();
    (pins, chains)
}

fn summary_from_row(
    view: &FastView,
    row: &Value,
    pins: &HashSet<String>,
    chains: &HashMap<String, String>,
) -> Result<SheetSummary, StoreError> {
    let id = row["id"].as_str().unwrap_or_default().to_owned();
    let doc = view.load_note_doc(row)?;
    let snap = FastView::snapshot_from_doc(row, &doc)?;
    let (title, preview) = derive_clean_title_and_preview(&snap);
    Ok(SheetSummary {
        id: SheetId(id.clone()),
        group_id: GroupId(row["group_id"].as_str().unwrap_or("inbox").to_owned()),
        title,
        preview,
        manual_order: row["manual_order"].as_i64().unwrap_or(0),
        material: row["material"] == 1,
        favorite: row["favorite"] == 1,
        pinned: pins.contains(&id),
        glued_chain_id: chains.get(&id).cloned(),
        head_rev: row["head_rev"].as_u64().unwrap_or(0),
        created_at: row["created_at"].as_i64().unwrap_or(0),
        updated_at: row["updated_at"].as_i64().unwrap_or(0),
    })
}

fn sort_summaries(items: &mut [SheetSummary], mode: &str) {
    items.sort_by(|a, b| {
        b.pinned.cmp(&a.pinned).then_with(|| match mode {
            "title_asc" | "title" => a
                .title
                .to_lowercase()
                .cmp(&b.title.to_lowercase())
                .then_with(|| a.id.0.cmp(&b.id.0)),
            "title_desc" => b
                .title
                .to_lowercase()
                .cmp(&a.title.to_lowercase())
                .then_with(|| a.id.0.cmp(&b.id.0)),
            "updated_asc" => a
                .updated_at
                .cmp(&b.updated_at)
                .then_with(|| a.manual_order.cmp(&b.manual_order))
                .then_with(|| a.id.0.cmp(&b.id.0)),
            "updated_desc" | "updated" => b
                .updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.manual_order.cmp(&b.manual_order))
                .then_with(|| a.id.0.cmp(&b.id.0)),
            "created_asc" => a
                .created_at
                .cmp(&b.created_at)
                .then_with(|| a.manual_order.cmp(&b.manual_order))
                .then_with(|| a.id.0.cmp(&b.id.0)),
            "created_desc" | "created" => b
                .created_at
                .cmp(&a.created_at)
                .then_with(|| a.manual_order.cmp(&b.manual_order))
                .then_with(|| a.id.0.cmp(&b.id.0)),
            _ => a
                .manual_order
                .cmp(&b.manual_order)
                .then_with(|| a.id.0.cmp(&b.id.0)),
        })
    });
}

/// Derive a clean display title (heading-first) and short preview from a sheet snapshot.
pub(crate) fn derive_clean_title_and_preview(sheet: &SheetSnapshot) -> (String, String) {
    let src = sheet.text_string();
    let parsed = parse_xl(sheet);
    let body = |blk: &ParsedBlock| -> &str {
        let range = blk.source_range.clone();
        src.get(range).unwrap_or("")
    };

    let mut title_block_idx = None;
    let title = if let Some(h) = parsed.headings.first() {
        let t = src[h.byte_range.clone()].trim();
        if !t.is_empty() {
            title_block_idx = parsed
                .blocks
                .iter()
                .find(|b| {
                    b.source_range.start <= h.byte_range.start
                        && h.byte_range.end <= b.source_range.end
                })
                .map(|b| b.block_index);
            t.to_string()
        } else {
            "Untitled".to_string()
        }
    } else {
        let mut first = "Untitled".to_string();
        for blk in &parsed.blocks {
            if matches!(
                blk.kind,
                BlockKind::CodeBlock {
                    role: writer_core::CodeLineRole::FenceOpen
                        | writer_core::CodeLineRole::FenceClose,
                    ..
                }
            ) {
                continue;
            }
            let trimmed = body(blk).trim();
            if !trimmed.is_empty() && trimmed != "(toc)" {
                title_block_idx = Some(blk.block_index);
                first = trimmed.trim_start_matches('#').trim().to_string();
                break;
            }
        }
        first
    };

    let mut preview_parts = Vec::new();
    for blk in &parsed.blocks {
        if Some(blk.block_index) == title_block_idx {
            continue;
        }
        if matches!(
            blk.kind,
            BlockKind::LineComment
                | BlockKind::Divider
                | BlockKind::CodeBlock {
                    role: writer_core::CodeLineRole::FenceOpen
                        | writer_core::CodeLineRole::FenceClose,
                    ..
                }
        ) {
            continue;
        }
        let raw = body(blk).trim();
        if raw.is_empty() || raw == "(toc)" {
            continue;
        }
        let cleaned = strip_preview_markup(raw);
        if !cleaned.is_empty() {
            preview_parts.push(cleaned);
            if preview_parts.len() >= 2 {
                break;
            }
        }
    }

    let mut preview = preview_parts.join(" ");
    if preview.chars().count() > 110 {
        preview = preview.chars().take(108).collect::<String>() + "…";
    }
    (title, preview)
}

fn strip_preview_markup(line: &str) -> String {
    let mut s = line.trim_start_matches('#').trim().to_string();
    s = s.trim_start_matches("> ").trim().to_string();
    while let Some(start) = s.find("++") {
        if let Some(end_rel) = s[start + 2..].find("++") {
            let end = start + 2 + end_rel + 2;
            s.replace_range(start..end, "");
        } else {
            break;
        }
    }
    s = s
        .replace("**", "")
        .replace("::", "")
        .replace("||", "")
        .replace("(fn)", "∗")
        .replace("(tbl)", "[Table]");
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn excerpt(value: &str, needle: &str) -> String {
    let folded = value.to_lowercase();
    let offset = folded.find(needle).unwrap_or_default();
    let mut bytes = 0;
    let prefix = value
        .chars()
        .take_while(|c| {
            if bytes >= offset {
                return false;
            }
            bytes += c.to_lowercase().map(char::len_utf8).sum::<usize>();
            true
        })
        .count();
    let start = prefix.saturating_sub(24);
    let mut chars = value.chars().skip(start);
    let sample = chars
        .by_ref()
        .take(72.max(needle.chars().count() + 24))
        .collect::<String>();
    let mut result = sample.split_whitespace().collect::<Vec<_>>().join(" ");
    if start > 0 {
        result.insert(0, '…');
    }
    if chars.next().is_some() {
        result.push('…');
    }
    result
}

pub(crate) fn append_object_text(body: &mut String, objects: &[InlineObject]) {
    for object in objects {
        body.push('\n');
        match &object.kind {
            ObjectKind::Footnote { body: note } | ObjectKind::Annotation { note } => {
                body.push_str(&note.source);
                append_object_text(body, &note.objects);
            }
            ObjectKind::Table { caption, rows } => {
                body.push_str(caption);
                for cell in rows.iter().flatten().filter(|c| !c.is_placeholder) {
                    body.push('\n');
                    body.push_str(&cell.text);
                }
            }
            ObjectKind::Image { caption, .. } | ObjectKind::Video { caption, .. } => {
                body.push_str(caption)
            }
            ObjectKind::Equation { latex, .. } => body.push_str(latex),
            ObjectKind::Link { fallback_label, .. } => body.push_str(fallback_label),
        }
    }
}
