//! M03 library queries & mutations built directly on SQLite:
//! groups, sheet listing/summaries, glued chains, trash/restore, and workspace state persistence.

use crate::schema::StoreError;
use crate::schema::write_transaction;
use crate::writer_queue::{
    check_revisions, copy_sheet, ensure_group_writable, ensure_sheet_writable,
    load_sheet_from_conn, ordered_ids, resolve_object_conflicts, save_revision, set_order,
    trash_one,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::Path;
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
/// Selection direction and affinity are preserved in both forward and back history.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspaceExtras {
    pub anchors: HashMap<SheetId, writer_core::Selection>,
    pub scroll: HashMap<SheetId, f32>,
    /// Most recently opened first, separate from back/forward history.
    pub recent: Vec<SheetId>,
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

/// Cumulative high-level repository reads. Clones share counters. Source bytes
/// exclude object payloads, SQLite pages and the writer's own reads for commits.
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

/// Read-only or short-transaction library helper backed by the same SQLite WAL database.
#[derive(Debug, Clone)]
pub struct LibraryRepository {
    db_path: std::path::PathBuf,
    stats: Arc<ReadStats>,
    read_only: bool,
}

// Hold the same lease through the last SQLite operation, even for callers
// that use a standalone repository rather than an editor's store.
pub(crate) struct RepoConnection {
    db: Connection,
    _lease: Option<Arc<crate::vault_lock::Lease>>,
}
impl std::ops::Deref for RepoConnection {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        &self.db
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchScope {
    All,
    Title,
    Keywords,
}

impl LibraryRepository {
    pub fn new(db_path: impl AsRef<Path>) -> Self {
        Self {
            db_path: db_path.as_ref().to_path_buf(),
            stats: Arc::new(ReadStats::default()),
            read_only: false,
        }
    }

    /// Return bounded, anonymous read counters for a measurement window.
    /// Counters contain no sheet IDs, text, paths, or query terms.
    pub fn read_stats(&self) -> ReadStatsSnapshot {
        self.stats.snapshot()
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn read_only(db: impl AsRef<Path>) -> Self {
        Self {
            read_only: true,
            ..Self::new(db)
        }
    }

    pub(crate) fn open_conn(&self) -> Result<RepoConnection, StoreError> {
        if self.read_only {
            let db = Connection::open_with_flags(
                &self.db_path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )?;
            db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON")?;
            return Ok(RepoConnection { db, _lease: None });
        }
        let root = self
            .db_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let lease = crate::vault_lock::acquire(root, false)?;
        let db = Connection::open(&self.db_path)?;
        crate::schema::configure_connection(&db)?;
        Ok(RepoConnection {
            db,
            _lease: Some(lease),
        })
    }

    /// List all non-deleted groups ordered by `manual_order`, including active sheet counts.
    pub fn list_groups(&self) -> Result<Vec<GroupNode>, StoreError> {
        let conn = self.open_conn()?;
        let mut stmt = conn.prepare(
            "SELECT n.id, n.space_id, n.parent_id, n.name, n.manual_order, n.sort_mode,
                    (SELECT COUNT(*) FROM sheets s WHERE s.group_id = n.id AND s.deleted = 0)
             FROM nodes n
             WHERE n.deleted = 0 AND n.kind IN ('group','extras_pending','extras_templates',
                                                'study_sources','study_notes','study_practice')
             ORDER BY n.manual_order ASC, n.name ASC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(GroupNode {
                    id: GroupId(r.get(0)?),
                    space_id: r.get(1)?,
                    parent_id: r.get::<_, Option<String>>(2)?.map(GroupId),
                    name: r.get(3)?,
                    manual_order: r.get(4)?,
                    sort_mode: r.get(5)?,
                    sheet_count: r.get::<_, i64>(6)? as usize,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Create a new group under `space_id` (default `'notes'`).
    pub fn create_group(
        &self,
        id: GroupId,
        name: &str,
        parent_id: Option<GroupId>,
    ) -> Result<GroupNode, StoreError> {
        let conn = self.open_conn()?;
        let txn = write_transaction(&conn)?;
        let space = if let Some(parent) = parent_id.as_ref() {
            ensure_group_writable(&txn, parent)?;
            txn.query_row("SELECT space_id FROM nodes WHERE id=?1", [&parent.0], |r| {
                r.get::<_, String>(0)
            })?
        } else {
            "notes".to_owned()
        };
        let next_order: i64 = conn.query_row(
            "SELECT COALESCE(MAX(manual_order), -1) + 1 FROM nodes",
            [],
            |r| r.get(0),
        )?;
        conn.execute(
            "INSERT INTO nodes (id, space_id, parent_id, kind, name, manual_order, sort_mode, archived, deleted)
             VALUES (?1, ?5, ?2, 'group', ?3, ?4, 'manual', 0, 0)",
            params![id.0, parent_id.as_ref().map(|p| &p.0), name, next_order, space],
        )?;
        txn.commit()?;
        Ok(GroupNode {
            id,
            space_id: space,
            parent_id,
            name: name.to_string(),
            manual_order: next_order,
            sort_mode: "manual".into(),
            sheet_count: 0,
        })
    }

    /// Rename an existing group or project node (rejects empty names).
    pub fn rename_group(&self, group_id: &GroupId, new_name: &str) -> Result<(), StoreError> {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return Err(StoreError::IntegrityFailed(
                "group name cannot be empty".into(),
            ));
        }
        let conn = self.open_conn()?;
        let txn = write_transaction(&conn)?;
        ensure_group_writable(&txn, group_id)?;
        conn.execute(
            "UPDATE nodes SET name = ?1 WHERE id = ?2",
            params![trimmed, group_id.0],
        )?;
        txn.commit()?;
        Ok(())
    }

    /// Soft-delete a group and all its descendant subgroups + sheets (moving sheets to Trash).
    /// Protects built-in `inbox`.
    pub fn delete_group(&self, group_id: &GroupId, now_secs: i64) -> Result<(), StoreError> {
        if group_id.0 == "inbox" {
            return Err(StoreError::ReadOnly);
        }
        let conn = self.open_conn()?;
        let txn = write_transaction(&conn)?;
        ensure_group_writable(&txn, group_id)?;
        let descendants=txn.prepare(
            "WITH RECURSIVE tree(id) AS (
                SELECT ?1 UNION SELECT nodes.id FROM nodes JOIN tree ON nodes.parent_id=tree.id WHERE nodes.deleted=0
            ) SELECT id FROM tree"
        )?.query_map([&group_id.0],|r|Ok(GroupId(r.get(0)?)))?.collect::<Result<Vec<_>,_>>()?;
        let batch = uuid::Uuid::new_v4().to_string();
        for gid in &descendants {
            ensure_group_writable(&txn, gid)?;
            for sid in ordered_ids(&txn, gid)? {
                trash_one(&txn, &sid, &batch, now_secs)?;
            }
        }
        for gid in &descendants {
            txn.execute("UPDATE nodes SET deleted=1 WHERE id=?1", [&gid.0])?;
        }
        txn.commit()?;
        Ok(())
    }

    /// Duplicate a sheet within the same group, preserving text and inline objects with fresh
    /// `SheetId` and freshly minted `ObjectId`s (B06: prevents `objects.id` UNIQUE collisions).
    pub fn duplicate_sheet(
        &self,
        sheet_id: &SheetId,
        now_secs: i64,
    ) -> Result<SheetId, StoreError> {
        let conn = self.open_conn()?;
        let txn = write_transaction(&conn)?;
        let group = ensure_sheet_writable(&txn, sheet_id)?;
        let new_id = copy_sheet(&txn, sheet_id, &group, now_secs)?;
        txn.commit()?;
        Ok(new_id)
    }

    /// Reorder an exact projection without changing the positions of hidden rows.
    pub fn reorder_sheets(&self, group: &GroupId, ids: &[SheetId]) -> Result<(), StoreError> {
        let conn = self.open_conn()?;
        let txn = write_transaction(&conn)?;
        ensure_group_writable(&txn, group)?;
        let manual: bool = txn.query_row(
            "SELECT sort_mode='manual' FROM nodes WHERE id=?1",
            [&group.0],
            |r| r.get(0),
        )?;
        let mut order = ordered_ids(&txn, group)?;
        let chosen = ids.iter().collect::<HashSet<_>>();
        if !manual
            || chosen.len() != ids.len()
            || order.iter().filter(|s| chosen.contains(s)).count() != ids.len()
        {
            return Err(StoreError::IntegrityFailed(
                "invalid manual sheet order".into(),
            ));
        }
        for (slot, value) in order.iter_mut().filter(|s| chosen.contains(*s)).zip(ids) {
            *slot = value.clone();
        }
        set_order(&txn, &order)?;
        txn.commit()?;
        Ok(())
    }

    pub fn load_goals(&self) -> Result<HashMap<SheetId, (usize, GoalDirection)>, StoreError> {
        let conn = self.open_conn()?;
        let mut stmt = conn.prepare("SELECT sheet_id,words,direction FROM sheet_goals")?;
        let mut result = HashMap::new();
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let direction = match row.get::<_, String>(2)?.as_str() {
                "at_least" => GoalDirection::AtLeast,
                "about" => GoalDirection::About,
                "at_most" => GoalDirection::AtMost,
                _ => return Err(StoreError::IntegrityFailed("invalid goal direction".into())),
            };
            result.insert(SheetId(row.get(0)?), (row.get(1)?, direction));
        }
        Ok(result)
    }

    pub fn set_sheet_goal(
        &self,
        id: &SheetId,
        words: usize,
        direction: GoalDirection,
    ) -> Result<(), StoreError> {
        let conn = self.open_conn()?;
        let txn = write_transaction(&conn)?;
        ensure_sheet_writable(&txn, id)?;
        let mode = match direction {
            GoalDirection::AtLeast => "at_least",
            GoalDirection::About => "about",
            GoalDirection::AtMost => "at_most",
        };
        txn.execute(
            "INSERT OR REPLACE INTO sheet_goals (sheet_id,words,direction) VALUES (?1,?2,?3)",
            params![id.0, words, mode],
        )?;
        txn.commit()?;
        Ok(())
    }

    pub fn clear_sheet_goal(&self, id: &SheetId) -> Result<(), StoreError> {
        let conn = self.open_conn()?;
        let txn = write_transaction(&conn)?;
        ensure_sheet_writable(&txn, id)?;
        txn.execute("DELETE FROM sheet_goals WHERE sheet_id=?1", [&id.0])?;
        txn.commit()?;
        Ok(())
    }

    /// Inspect a candidate vault before the user chooses which one to open.
    /// This never creates the database or changes its schema or journal mode.
    pub fn inspect_sheet_count(&self) -> Result<usize, StoreError> {
        let conn =
            Connection::open_with_flags(&self.db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        Ok(conn.query_row("SELECT COUNT(*) FROM sheets", [], |r| r.get(0))?)
    }

    /// Return the total number of sheets in the library (including trashed ones).
    pub fn total_sheet_count_including_trash(&self) -> Result<usize, StoreError> {
        let conn = self.open_conn()?;
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM sheets", [], |r| r.get(0))?;
        Ok(count.max(0) as usize)
    }

    pub fn list_sheets_in_group(
        &self,
        group_id: &GroupId,
    ) -> Result<Vec<SheetSummary>, StoreError> {
        let mut rows = self.summaries(
            "s.deleted=0 AND s.group_id=?1 ORDER BY s.manual_order,s.created_at,s.rowid",
            [&group_id.0],
        )?;
        // Keep the indexed manual order for both partitions. Pinning must
        // never rewrite the positions used by undo, split or unpin.
        rows.sort_by_key(|row| !row.pinned);
        Ok(rows)
    }

    pub fn sheet_summary(&self, id: &SheetId) -> Result<SheetSummary, StoreError> {
        self.summaries("s.deleted=0 AND s.id=?1", [&id.0])?
            .pop()
            .ok_or_else(|| StoreError::NotFound(id.0.clone()))
    }

    pub fn list_all_sheet_summaries(&self) -> Result<Vec<SheetSummary>, StoreError> {
        self.summaries("s.deleted=0 ORDER BY s.updated_at DESC,s.rowid", [])
    }

    /// Keep the caller's opening order. A deleted target can't be revived
    /// by an old workspace snapshot, and titles reflect the current library.
    pub fn recent_sheets(&self, ids: &[SheetId]) -> Result<Vec<SheetSummary>, StoreError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let ids = &ids[..ids.len().min(100)];
        let params = serde_json::to_string(ids)?;
        self.summaries(
            "s.deleted=0 AND s.id IN (SELECT value FROM json_each(?1))
             ORDER BY (SELECT key FROM json_each(?1) WHERE value=s.id LIMIT 1)",
            [params],
        )
    }

    pub fn list_trashed_sheets(&self) -> Result<Vec<SheetSummary>, StoreError> {
        self.summaries("s.deleted=1 ORDER BY s.updated_at DESC,s.rowid", [])
    }

    fn summaries(
        &self,
        filter: &'static str,
        params: impl rusqlite::Params,
    ) -> Result<Vec<SheetSummary>, StoreError> {
        let conn = self.open_conn()?;
        // Read-only vaults and older backups cannot run the additive DDL.
        let pins = if conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='sheet_pins')",
            [],
            |r| r.get::<_, bool>(0),
        )? {
            "EXISTS(SELECT 1 FROM sheet_pins p WHERE p.sheet_id=s.id AND p.group_id=s.group_id)"
        } else {
            "0"
        };
        // Leave blank titles to the UI locale. Keep the stored index and any
        // literal note named "Untitled" intact, including on older libraries.
        let mut stmt = conn.prepare(&format!(
            "SELECT s.id,s.group_id,s.manual_order,s.material,s.favorite,s.head_rev,
                    s.created_at,s.updated_at,g.chain_id,
                    CASE WHEN i.title='Untitled' AND i.body_folded='' THEN '' ELSE i.title END,
                    i.preview,{pins}
             FROM sheets s
             LEFT JOIN glue_members g ON g.sheet_id=s.id
             LEFT JOIN sheet_index i ON i.sheet_id=s.id AND i.rev=s.head_rev
             WHERE {filter}"
        ))?;
        let summaries = stmt
            .query_map(params, |r| {
                Ok(SheetSummary {
                    id: SheetId(r.get(0)?),
                    group_id: GroupId(r.get(1)?),
                    manual_order: r.get(2)?,
                    material: r.get(3)?,
                    favorite: r.get(4)?,
                    head_rev: r.get(5)?,
                    created_at: r.get(6)?,
                    updated_at: r.get(7)?,
                    glued_chain_id: r.get(8)?,
                    title: r
                        .get::<_, Option<String>>(9)?
                        .unwrap_or_else(|| "[Unreadable sheet]".into()),
                    preview: r.get::<_, Option<String>>(10)?.unwrap_or_default(),
                    pinned: r.get(11)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        self.stats.summary_queries.fetch_add(1, Ordering::Relaxed);
        self.stats
            .summary_rows
            .fetch_add(summaries.len() as u64, Ordering::Relaxed);
        Ok(summaries)
    }

    /// Exactly the requested IDs, from a single read snapshot. Explicitly fail
    /// if any selected item cannot be read instead of exporting a partial list.
    pub fn load_for_export(&self, ids: &[SheetId]) -> Result<Vec<SheetSnapshot>, StoreError> {
        if ids.is_empty() {
            return Err(StoreError::NotFound("empty export selection".into()));
        }
        let conn = self.open_conn()?;
        let txn = conn.unchecked_transaction()?;
        self.stats.sheet_batches.fetch_add(1, Ordering::Relaxed);
        let snapshots: Vec<_> = ids
            .iter()
            .map(|id| load_sheet_from_conn(&txn, id))
            .collect::<Result<_, _>>()?;
        self.stats
            .sheet_reads
            .fetch_add(snapshots.len() as u64, Ordering::Relaxed);
        self.stats.sheet_bytes.fetch_add(
            snapshots.iter().map(|s| s.rope.len_bytes() as u64).sum(),
            Ordering::Relaxed,
        );
        Ok(snapshots)
    }

    pub fn quick_open(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<writer_core::QuickOpenCandidate>, StoreError> {
        Ok(self
            .quick_open_scoped(query, SearchScope::All, limit)?
            .into_iter()
            .map(|(candidate, _)| candidate)
            .collect())
    }

    /// Rank every candidate in SQLite, then read original-case excerpts only
    /// for the first page. Joining checkpoints after LIMIT avoids materializing
    /// every matching document or decoding its objects for a common term.
    pub fn quick_open_scoped(
        &self,
        query: &str,
        scope: SearchScope,
        limit: usize,
    ) -> Result<Vec<(writer_core::QuickOpenCandidate, String)>, StoreError> {
        let conn = self.open_conn()?;
        self.stats.quick_queries.fetch_add(1, Ordering::Relaxed);
        let needle = query.trim().to_lowercase();
        let (keywords, cond, extra) = match scope {
            SearchScope::Title => ("", "instr(i.title_folded,?1)>0", "NULL"),
            SearchScope::All => (
                "",
                "(instr(i.body_folded,?1)>0 OR instr(i.title_folded,?1)>0)",
                "NULL",
            ),
            SearchScope::Keywords => (
                "JOIN (SELECT sk.sheet_id, min(k.name) AS keyword FROM keywords k
                   JOIN sheet_keywords sk ON sk.keyword_id=k.id
                   WHERE instr(k.match_key,?1)>0 GROUP BY sk.sheet_id) hit ON hit.sheet_id=s.id",
                "1",
                "hit.keyword",
            ),
        };
        let mut stmt=conn.prepare(&format!(
            "WITH RECURSIVE path(id,label) AS (
                SELECT id, name FROM nodes WHERE parent_id IS NULL AND deleted=0
                UNION ALL
                SELECT n.id, path.label || ' / ' || n.name FROM nodes n JOIN path ON n.parent_id=path.id WHERE n.deleted=0
             ), ranked AS MATERIALIZED (
                SELECT i.sheet_id,s.group_id,s.checkpoint_rev,i.title,{extra} keyword,
                    CASE WHEN ?1='' THEN 10 WHEN i.title_folded=?1 THEN 1000
                         WHEN instr(i.title_folded,?1)=1 THEN 500
                         WHEN instr(i.title_folded,?1)>0 THEN 250 ELSE 100 END score
                FROM sheets s JOIN sheet_index i ON i.sheet_id=s.id AND i.rev=s.head_rev
                {keywords}
                WHERE s.deleted=0 AND {cond}
                ORDER BY score DESC,i.sheet_id LIMIT ?2)
             SELECT r.sheet_id,
                    CASE WHEN r.title='Untitled' AND c.source='' THEN '' ELSE r.title END,
                    path.label,r.score,r.keyword,
                    CASE WHEN r.score>=250 OR r.keyword IS NOT NULL THEN '' ELSE c.source END,
                    CASE WHEN r.score>=250 OR r.keyword IS NOT NULL THEN '' ELSE c.objects_json END
             FROM ranked r JOIN path ON path.id=r.group_id
             JOIN checkpoints c ON c.sheet_id=r.sheet_id AND c.rev=r.checkpoint_rev
             ORDER BY r.score DESC,r.sheet_id"))?;
        let mut rows = stmt.query(params![needle, limit.min(i64::MAX as usize) as i64])?;
        let mut found = Vec::new();
        while let Some(row) = rows.next()? {
            let candidate = writer_core::QuickOpenCandidate {
                sheet_id: SheetId(row.get(0)?),
                title: row.get(1)?,
                group_name: row.get(2)?,
                score: row.get(3)?,
            };
            let context = if let Some(keyword) = row.get::<_, Option<String>>(4)? {
                excerpt(&keyword, &needle)
            } else if candidate.score >= 250 {
                excerpt(&candidate.title, &needle)
            } else {
                let mut body: String = row.get(5)?;
                if !needle.is_empty() && !body.to_lowercase().contains(&needle) {
                    let objects: Vec<InlineObject> =
                        serde_json::from_str(&row.get::<_, String>(6)?)?;
                    append_object_text(&mut body, &objects);
                }
                excerpt(&body, &needle)
            };
            found.push((candidate, context));
        }
        self.stats
            .quick_rows
            .fetch_add(found.len() as u64, Ordering::Relaxed);
        Ok(found)
    }

    /// Literal Unicode substring search, including one-character CJK terms.
    pub fn search_sheets(
        &self,
        query: &str,
        scope: SearchScope,
    ) -> Result<HashMap<SheetId, String>, StoreError> {
        let conn = self.open_conn()?;
        self.stats.search_queries.fetch_add(1, Ordering::Relaxed);
        let q = query.trim().to_lowercase();
        let (source, condition) = match scope {
            SearchScope::All => ("i.body_folded", "instr(i.body_folded,?1)>0"),
            SearchScope::Title => ("i.title_folded", "instr(i.title_folded,?1)>0"),
            SearchScope::Keywords => ("k.match_key", "instr(k.match_key,?1)>0"),
        };
        let join = if scope == SearchScope::Keywords {
            "JOIN sheet_keywords sk ON sk.sheet_id=s.id JOIN keywords k ON k.id=sk.keyword_id"
        } else {
            "JOIN sheet_index i ON i.sheet_id=s.id AND i.rev=s.head_rev"
        };
        let mut stmt = conn.prepare(&format!(
            "SELECT s.id,substr({source},max(1,instr({source},?1)-24),max(80,length(?1)+48))
             FROM sheets s {join} WHERE s.deleted=0 AND {condition}"
        ))?;
        let rows = stmt
            .query_map([q], |r| {
                Ok((
                    SheetId(r.get(0)?),
                    r.get::<_, String>(1)?
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" "),
                ))
            })?
            .collect::<Result<HashMap<_, _>, _>>()?;
        self.stats
            .search_rows
            .fetch_add(rows.len() as u64, Ordering::Relaxed);
        Ok(rows)
    }

    /// Load all active sheets with their group display names (for S03 Quick Open and export).
    pub fn load_all_active_sheets(&self) -> Result<Vec<(SheetSnapshot, String)>, StoreError> {
        let conn = self.open_conn()?;
        let mut stmt = conn.prepare(
            "SELECT s.id, n.name
             FROM sheets s
             JOIN nodes n ON n.id = s.group_id
             WHERE s.deleted = 0 AND n.deleted = 0
             ORDER BY n.manual_order ASC, s.manual_order ASC",
        )?;
        let pairs = stmt
            .query_map([], |r| Ok((SheetId(r.get(0)?), r.get::<_, String>(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;

        self.stats.sheet_batches.fetch_add(1, Ordering::Relaxed);
        let mut out = Vec::with_capacity(pairs.len());
        for (sid, gname) in pairs {
            let snap = load_sheet_from_conn(&conn, &sid)?;
            self.stats.sheet_reads.fetch_add(1, Ordering::Relaxed);
            self.stats
                .sheet_bytes
                .fetch_add(snap.len_bytes() as u64, Ordering::Relaxed);
            out.push((snap, gname));
        }
        Ok(out)
    }

    /// Load all glued chains as ordered lists of `SheetId`.
    pub fn list_all_glued_chains(&self) -> Result<Vec<Vec<SheetId>>, StoreError> {
        let conn = self.open_conn()?;
        let mut stmt =
            conn.prepare("SELECT chain_id, sheet_id FROM glue_members ORDER BY chain_id, seq ASC")?;
        let mut map: HashMap<String, Vec<SheetId>> = HashMap::new();
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, SheetId(r.get(1)?))))?;
        for row in rows {
            let (cid, sid) = row?;
            map.entry(cid).or_default().push(sid);
        }
        Ok(map.into_values().collect())
    }

    pub fn trash_sheet(&self, id: &SheetId, now_secs: i64) -> Result<(), StoreError> {
        self.trash_sheets(std::slice::from_ref(id), now_secs)
    }

    pub fn trash_sheets(&self, ids: &[SheetId], now_secs: i64) -> Result<(), StoreError> {
        self.trash_selection(ids, None, now_secs)
    }

    pub fn trash_if_current(
        &self,
        ids: &[SheetId],
        revs: &[u64],
        now_secs: i64,
    ) -> Result<(), StoreError> {
        self.trash_selection(ids, Some(revs), now_secs)
    }

    fn trash_selection(
        &self,
        ids: &[SheetId],
        expected: Option<&[u64]>,
        now_secs: i64,
    ) -> Result<(), StoreError> {
        let conn = self.open_conn()?;
        let txn = write_transaction(&conn)?;
        if let Some(revs) = expected {
            check_revisions(&txn, ids, revs)?;
        }
        let batch = uuid::Uuid::new_v4().to_string();
        for id in ids {
            trash_one(&txn, id, &batch, now_secs)?;
        }
        txn.commit()?;
        Ok(())
    }

    pub fn restore_trashed_sheet(
        &self,
        id: &SheetId,
        now_secs: i64,
    ) -> Result<GroupId, StoreError> {
        let conn = self.open_conn()?;
        let txn = write_transaction(&conn)?;
        let (group, order) = txn
            .query_row(
                "SELECT coalesce(n.id,'inbox'),coalesce(t.original_order,s.manual_order)
             FROM sheets s LEFT JOIN trash t ON t.entity_id=s.id
             LEFT JOIN nodes n ON n.id=coalesce(t.original_parent_id,s.group_id) AND n.deleted=0
             WHERE s.id=?1 AND s.deleted=1",
                [&id.0],
                |r| Ok((GroupId(r.get(0)?), r.get::<_, i64>(1)?)),
            )
            .optional()?
            .ok_or_else(|| StoreError::NotFound(id.0.clone()))?;
        ensure_group_writable(&txn, &group)?;
        txn.execute(
            "UPDATE sheets SET deleted=0,group_id=?1,manual_order=?2,updated_at=?3 WHERE id=?4",
            params![group.0, order, now_secs, id.0],
        )?;
        let mut sheet = load_sheet_from_conn(&txn, id)?;
        crate::assets::verify_sheet_blobs(&txn, &sheet)?;
        if resolve_object_conflicts(&txn, &mut sheet)? {
            save_revision(&txn, &sheet, now_secs)?;
        } else {
            // A merged-away member may have no index rows left.
            crate::writer_queue::write_checkpoint(&txn, &sheet)?;
        }
        txn.execute("DELETE FROM trash WHERE entity_id=?1", [&id.0])?;
        txn.commit()?;
        Ok(group)
    }

    /// Set a group-local pin under the same writer lock as the membership
    /// check. Repeating a successful action is harmless, even at capacity.
    pub fn set_sheet_pinned(
        &self,
        group: &GroupId,
        sheet: &SheetId,
        pinned: bool,
    ) -> Result<(), StoreError> {
        let conn = self.open_conn()?;
        let txn = write_transaction(&conn)?;
        if ensure_sheet_writable(&txn, sheet)? != *group {
            return Err(writer_core::CoreError::GroupMismatch.into());
        }
        if !pinned {
            txn.execute("DELETE FROM sheet_pins WHERE sheet_id=?1", [&sheet.0])?;
        } else if !txn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sheet_pins WHERE sheet_id=?1)",
            [&sheet.0],
            |r| r.get::<_, bool>(0),
        )? {
            let inserted = txn.execute(
                "WITH slots(slot) AS (VALUES(1),(2),(3))
                 INSERT INTO sheet_pins(sheet_id,group_id,slot)
                 SELECT ?1,?2,slot FROM slots
                 WHERE slot NOT IN (SELECT slot FROM sheet_pins WHERE group_id=?2)
                 LIMIT 1",
                params![sheet.0, group.0],
            )?;
            if inserted == 0 {
                return Err(StoreError::SheetPinLimit);
            }
        }
        txn.commit()?;
        Ok(())
    }

    /// Toggle `favorite` or `material` flag on a sheet.
    pub fn set_sheet_flags(
        &self,
        sheet_id: &SheetId,
        favorite: Option<bool>,
        material: Option<bool>,
    ) -> Result<(), StoreError> {
        let conn = self.open_conn()?;
        let txn = write_transaction(&conn)?;
        ensure_sheet_writable(&txn, sheet_id)?;
        txn.execute("UPDATE sheets SET favorite=coalesce(?1,favorite),material=coalesce(?2,material) WHERE id=?3",params![favorite,material,sheet_id.0])?;
        txn.commit()?;
        Ok(())
    }

    pub fn read_version(&self, id: &SheetId, version: &str) -> Result<SheetSnapshot, StoreError> {
        let conn = self.open_conn()?;
        let txn = conn.unchecked_transaction()?;
        let mut snapshot = load_sheet_from_conn(&txn, id)?;
        let (source, json, rev): (String, String, u64) = txn.query_row(
            "SELECT source,objects_json,rev FROM versions WHERE sheet_id=?1 AND id=?2",
            params![id.0, version],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        snapshot.rev = writer_core::Revision(rev);
        snapshot.rope = ropey::Rope::from_str(&source);
        snapshot.objects = serde_json::from_str(&json)?;
        Ok(snapshot)
    }

    pub fn version_source(&self, id: &SheetId, version: &str) -> Result<String, StoreError> {
        let conn = self.open_conn()?;
        Ok(conn.query_row(
            "SELECT source FROM versions WHERE sheet_id=?1 AND id=?2",
            params![id.0, version],
            |r| r.get(0),
        )?)
    }

    /// List explicit versions saved for a sheet (B01).
    pub fn list_versions(
        &self,
        sheet_id: &SheetId,
    ) -> Result<Vec<(String, u64, String, i64)>, StoreError> {
        let conn = self.open_conn()?;
        let mut stmt = conn.prepare(
            "SELECT id, rev, label, created_at FROM versions WHERE sheet_id = ?1 ORDER BY created_at DESC,rowid DESC",
        )?;
        let rows = stmt
            .query_map([&sheet_id.0], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)? as u64,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// List all Projects (root project nodes).
    pub fn list_projects(&self) -> Result<Vec<GroupNode>, StoreError> {
        let conn = self.open_conn()?;
        let mut stmt = conn.prepare(
            "SELECT n.id, n.space_id, n.parent_id, n.name, n.manual_order, n.sort_mode,
                    (WITH RECURSIVE tree(id) AS (
                        SELECT n.id UNION SELECT cn.id FROM nodes cn JOIN tree ON cn.parent_id=tree.id WHERE cn.deleted=0
                     ) SELECT COUNT(*) FROM sheets s JOIN tree ON s.group_id=tree.id WHERE s.deleted=0)
             FROM nodes n
             WHERE n.deleted = 0 AND n.kind = 'project'
             ORDER BY n.manual_order ASC, n.name ASC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(GroupNode {
                    id: GroupId(r.get(0)?),
                    space_id: r.get(1)?,
                    parent_id: r.get::<_, Option<String>>(2)?.map(GroupId),
                    name: r.get(3)?,
                    manual_order: r.get(4)?,
                    sort_mode: r.get(5)?,
                    sheet_count: r.get::<_, i64>(6)? as usize,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn save_workspace_state(&self, state: &WorkspaceState) -> Result<(), StoreError> {
        persist_workspace(&*self.open_conn()?, state, None)
    }

    pub fn save_workspace_with_extras(
        &self,
        state: &WorkspaceState,
        extras: &WorkspaceExtras,
    ) -> Result<(), StoreError> {
        persist_workspace(&*self.open_conn()?, state, Some(extras.clone()))
    }

    pub fn load_workspace_state(&self) -> Result<WorkspaceState, StoreError> {
        Ok(self.load_workspace_with_extras()?.0)
    }

    pub fn load_workspace_with_extras(
        &self,
    ) -> Result<(WorkspaceState, Option<WorkspaceExtras>), StoreError> {
        let conn = self.open_conn()?;
        let payload: Option<String> = conn
            .query_row(
                "SELECT payload_json FROM workspace_state WHERE scope = 'main'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let Some(payload) = payload else {
            return Ok(Default::default());
        };
        let Ok(state) = serde_json::from_str::<WorkspaceState>(&payload) else {
            return Ok(Default::default());
        };
        #[derive(Deserialize)]
        struct OptionalLayout {
            navigation_v1: Option<WorkspaceExtras>,
        }
        let extras = serde_json::from_str::<OptionalLayout>(&payload)
            .ok()
            .and_then(|layout| layout.navigation_v1)
            .map(WorkspaceExtras::normalized);
        Ok((state, extras))
    }
}

pub(crate) fn persist_workspace(
    conn: &Connection,
    state: &WorkspaceState,
    extras: Option<WorkspaceExtras>,
) -> Result<(), StoreError> {
    // Keep the legacy fields at the JSON root. A single row ensures a
    // reader can never observe the new active sheet with the old anchor.
    let mut payload = serde_json::to_value(state)?;
    if let Some(extras) = extras {
        payload["navigation_v1"] = serde_json::to_value(extras.normalized())?;
    }
    let txn = write_transaction(conn)?;
    txn.execute(
        "INSERT OR REPLACE INTO workspace_state (scope, payload_json) VALUES ('main', ?1)",
        [payload.to_string()],
    )?;
    txn.commit()?;
    Ok(())
}

/// Derive a clean Ulysses-style title and body preview (L03):
/// - Empty sheet returns `("Untitled", "")` without mutating source.
/// - Strips leading Markdown heading hashes, inline comments (`++...++`), and code fences.
/// - Excludes the title line from the body preview so the title is NEVER duplicated in preview.
pub(crate) fn derive_clean_title_and_preview(snap: &SheetSnapshot) -> (String, String) {
    let src = snap.text_string();
    if src.trim().is_empty() {
        return ("Untitled".to_string(), String::new());
    }
    let parsed = parse_xl(snap);
    // Strip list syntax before trimming, so source offsets still align with
    // links and other objects. A list-like line inside fenced code is literal.
    let body = |block: &ParsedBlock| {
        let start = block.list.map_or(block.source_range.start, |r| r.body);
        &src[start..block.source_range.end]
    };
    let mut title_block_idx: Option<usize> = None;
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

fn excerpt(value: &str, needle: &str) -> String {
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

fn append_object_text(body: &mut String, objects: &[InlineObject]) {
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

pub(crate) fn index_sheet(conn: &Connection, sheet: &SheetSnapshot) -> Result<(), StoreError> {
    let (title, preview) = derive_clean_title_and_preview(sheet);
    let mut searchable = sheet.text_string();
    append_object_text(&mut searchable, &sheet.objects);
    let body = searchable.to_lowercase();
    conn.execute("INSERT OR REPLACE INTO sheet_index (sheet_id,rev,title,preview,title_folded,body_folded) VALUES (?1,?2,?3,?4,?5,?6)",
        params![sheet.id.0,sheet.rev.0 as i64,title,preview,title.to_lowercase(),body])?;
    Ok(())
}

/// Upgrade a pre-index vault and fill entries changed by older clients. A
/// corrupt unrelated checkpoint cannot prevent opening other, healthy sheets.
pub(crate) fn backfill(conn: &Connection) -> Result<(), StoreError> {
    let mut missing = conn.prepare(
        "SELECT s.id,s.group_id,s.head_rev,c.source,c.objects_json,c.checksum
         FROM sheets s LEFT JOIN sheet_index i ON s.id=i.sheet_id
         JOIN checkpoints c ON c.sheet_id=s.id AND c.rev=s.checkpoint_rev
         WHERE i.rev IS NULL OR i.rev<>s.head_rev",
    )?;
    let mut rows = missing.query([])?;
    while let Some(r) = rows.next()? {
        let source: String = r.get(3)?;
        let objects: String = r.get(4)?;
        if crate::writer_queue::sha256_str(&source, &objects) != r.get::<_, String>(5)? {
            continue;
        }
        let mut sheet = SheetSnapshot::new(SheetId(r.get(0)?), GroupId(r.get(1)?), &source);
        sheet.rev = writer_core::Revision(r.get(2)?);
        if let Ok(list) = serde_json::from_str(&objects) {
            sheet.objects = list;
        } else {
            continue;
        }
        index_sheet(conn, &sheet)?;
    }
    Ok(())
}
