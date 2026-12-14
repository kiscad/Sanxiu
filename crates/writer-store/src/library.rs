//! M03 library queries & mutations built directly on SQLite:
//! groups, sheet listing/summaries, glued chains, trash/restore, and workspace state persistence.

use crate::schema::StoreError;
use crate::writer_queue::load_sheet_from_conn;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use writer_core::{GroupId, SheetId, SheetSnapshot, parse_xl};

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

/// Read-only or short-transaction library helper backed by the same SQLite WAL database.
pub struct LibraryRepository {
    db_path: std::path::PathBuf,
}

impl LibraryRepository {
    pub fn new(db_path: impl AsRef<Path>) -> Self {
        Self {
            db_path: db_path.as_ref().to_path_buf(),
        }
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    fn open_conn(&self) -> Result<Connection, StoreError> {
        let conn = Connection::open(&self.db_path)?;
        crate::schema::configure_connection(&conn)?;
        Ok(conn)
    }

    /// List all non-deleted groups ordered by `manual_order`, including active sheet counts.
    pub fn list_groups(&self) -> Result<Vec<GroupNode>, StoreError> {
        let conn = self.open_conn()?;
        let mut stmt = conn.prepare(
            "SELECT n.id, n.space_id, n.parent_id, n.name, n.manual_order, n.sort_mode,
                    (SELECT COUNT(*) FROM sheets s WHERE s.group_id = n.id AND s.deleted = 0)
             FROM nodes n
             WHERE n.deleted = 0 AND n.kind = 'group'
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
        let next_order: i64 = conn.query_row(
            "SELECT COALESCE(MAX(manual_order), -1) + 1 FROM nodes",
            [],
            |r| r.get(0),
        )?;
        conn.execute(
            "INSERT INTO nodes (id, space_id, parent_id, kind, name, manual_order, sort_mode, archived, deleted)
             VALUES (?1, 'notes', ?2, 'group', ?3, ?4, 'manual', 0, 0)",
            params![id.0, parent_id.as_ref().map(|p| &p.0), name, next_order],
        )?;
        Ok(GroupNode {
            id,
            space_id: "notes".into(),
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
        conn.execute(
            "UPDATE nodes SET name = ?1 WHERE id = ?2",
            params![trimmed, group_id.0],
        )?;
        Ok(())
    }

    /// Soft-delete a group and all its descendant subgroups + sheets (moving sheets to Trash).
    /// Protects built-in `inbox`.
    pub fn delete_group(&self, group_id: &GroupId, now_secs: i64) -> Result<(), StoreError> {
        if group_id.0 == "inbox" {
            return Err(StoreError::ReadOnly);
        }
        let conn = self.open_conn()?;
        // BFS collect group + all descendant subgroups
        let mut to_delete = vec![group_id.0.clone()];
        let mut idx = 0usize;
        while idx < to_delete.len() {
            let cur = to_delete[idx].clone();
            idx += 1;
            let mut stmt =
                conn.prepare("SELECT id FROM nodes WHERE parent_id = ?1 AND deleted = 0")?;
            let children: Vec<String> = stmt
                .query_map([&cur], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?;
            to_delete.extend(children);
        }

        let batch_id = uuid::Uuid::new_v4().to_string();
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let res = (|| {
            for gid in &to_delete {
                let mut sstmt = conn.prepare(
                    "SELECT id, manual_order FROM sheets WHERE group_id = ?1 AND deleted = 0",
                )?;
                let sheets: Vec<(String, i64)> = sstmt
                    .query_map([gid], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<Result<Vec<_>, _>>()?;
                for (sid, order) in sheets {
                    conn.execute(
                        "UPDATE sheets SET deleted = 1, updated_at = ?1 WHERE id = ?2",
                        params![now_secs, sid],
                    )?;
                    conn.execute("DELETE FROM glue_members WHERE sheet_id = ?1", [&sid])?;
                    conn.execute(
                        "INSERT OR REPLACE INTO trash (entity_id, entity_kind, original_parent_id, original_order, batch_id, deleted_at)
                         VALUES (?1, 'sheet', ?2, ?3, ?4, ?5)",
                        params![sid, gid, order, batch_id, now_secs],
                    )?;
                }
                conn.execute("UPDATE nodes SET deleted = 1 WHERE id = ?1", [gid])?;
            }
            Ok::<(), StoreError>(())
        })();
        match res {
            Ok(()) => {
                conn.execute_batch("COMMIT")?;
                Ok(())
            }
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    /// Duplicate a sheet within the same group, preserving text and inline objects with fresh
    /// `SheetId` and freshly minted `ObjectId`s (B06: prevents `objects.id` UNIQUE collisions).
    pub fn duplicate_sheet(
        &self,
        sheet_id: &SheetId,
        now_secs: i64,
    ) -> Result<SheetId, StoreError> {
        let conn = self.open_conn()?;
        let orig = load_sheet_from_conn(&conn, sheet_id)?;
        let new_id = SheetId::generate();
        let source = orig.text_string();
        let mut remapped_objects = orig.objects.clone();
        for obj in &mut remapped_objects {
            obj.id = writer_core::ObjectId::generate();
        }
        let objects_json = serde_json::to_string(&remapped_objects)?;
        let mut h = sha2::Sha256::new();
        use sha2::Digest;
        h.update(source.as_bytes());
        h.update(b"\0");
        h.update(objects_json.as_bytes());
        let checksum = format!("{:x}", h.finalize());

        conn.execute_batch("BEGIN IMMEDIATE")?;
        let res = (|| {
            conn.execute(
                "INSERT INTO sheets (id, group_id, manual_order, markup, material, favorite, created_at, updated_at, head_rev, checkpoint_rev, deleted)
                 VALUES (?1, ?2, 0, ?3, ?4, ?5, ?6, ?6, 0, 0, 0)",
                params![
                    new_id.0,
                    orig.group_id.0,
                    orig.markup,
                    orig.material as i64,
                    orig.favorite as i64,
                    now_secs,
                ],
            )?;
            conn.execute(
                "INSERT INTO checkpoints (sheet_id, rev, source, objects_json, checksum)
                 VALUES (?1, 0, ?2, ?3, ?4)",
                params![new_id.0, source, objects_json, checksum],
            )?;
            for obj in &remapped_objects {
                let kind_str = match obj.kind {
                    writer_core::ObjectKind::Footnote { .. } => "footnote",
                    writer_core::ObjectKind::Annotation { .. } => "annotation",
                    writer_core::ObjectKind::Image { .. } => "image",
                    writer_core::ObjectKind::Video { .. } => "video",
                    writer_core::ObjectKind::Link { .. } => "link",
                    writer_core::ObjectKind::Equation { .. } => "equation",
                    writer_core::ObjectKind::Table { .. } => "table",
                };
                let payload = serde_json::to_string(&obj.kind)?;
                conn.execute(
                    "INSERT INTO objects (id, sheet_id, kind, start_byte, end_byte, payload_json)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        obj.id.0,
                        new_id.0,
                        kind_str,
                        obj.start.0 as i64,
                        obj.end.0 as i64,
                        payload
                    ],
                )?;
            }
            Ok::<(), StoreError>(())
        })();
        match res {
            Ok(()) => {
                conn.execute_batch("COMMIT")?;
                Ok(new_id)
            }
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    /// Return the total number of sheets in the library (including trashed ones)
    /// so startup can distinguish a brand-new empty library from one whose sheets were trashed (B01).
    pub fn total_sheet_count_including_trash(&self) -> Result<usize, StoreError> {
        let conn = self.open_conn()?;
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM sheets", [], |r| r.get(0))?;
        Ok(count.max(0) as usize)
    }

    /// List sheet summaries inside a specific group, ordered by `manual_order`.
    pub fn list_sheets_in_group(
        &self,
        group_id: &GroupId,
    ) -> Result<Vec<SheetSummary>, StoreError> {
        let conn = self.open_conn()?;
        let mut stmt = conn.prepare(
            "SELECT s.id, s.group_id, s.manual_order, s.material, s.favorite, s.head_rev,
                    s.created_at, s.updated_at, g.chain_id
             FROM sheets s
             LEFT JOIN glue_members g ON g.sheet_id = s.id
             WHERE s.group_id = ?1 AND s.deleted = 0
             ORDER BY s.manual_order ASC, s.created_at ASC",
        )?;
        let rows = stmt
            .query_map([&group_id.0], |r| {
                Ok((
                    SheetId(r.get(0)?),
                    GroupId(r.get(1)?),
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)? != 0,
                    r.get::<_, i64>(4)? != 0,
                    r.get::<_, i64>(5)? as u64,
                    r.get::<_, i64>(6)?,
                    r.get::<_, i64>(7)?,
                    r.get::<_, Option<String>>(8)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut summaries = Vec::with_capacity(rows.len());
        for (
            id,
            gid,
            order,
            material,
            favorite,
            head_rev,
            created_at,
            updated_at,
            glued_chain_id,
        ) in rows
        {
            let snap = load_sheet_from_conn(&conn, &id)?;
            let (title, preview) = derive_clean_title_and_preview(&snap);
            summaries.push(SheetSummary {
                id,
                group_id: gid,
                title,
                preview,
                manual_order: order,
                material,
                favorite,
                glued_chain_id,
                head_rev,
                created_at,
                updated_at,
            });
        }
        Ok(summaries)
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

        let mut out = Vec::with_capacity(pairs.len());
        for (sid, gname) in pairs {
            let snap = load_sheet_from_conn(&conn, &sid)?;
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

    /// Move a sheet to trash (soft-delete + record original parent/order for recovery).
    pub fn trash_sheet(&self, sheet_id: &SheetId, now_secs: i64) -> Result<(), StoreError> {
        let conn = self.open_conn()?;
        let info: Option<(String, i64)> = conn
            .query_row(
                "SELECT group_id, manual_order FROM sheets WHERE id = ?1 AND deleted = 0",
                [&sheet_id.0],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((orig_group, orig_order)) = info else {
            return Err(StoreError::NotFound(sheet_id.0.clone()));
        };
        let batch_id = uuid::Uuid::new_v4().to_string();
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let res = (|| {
            conn.execute(
                "UPDATE sheets SET deleted = 1, updated_at = ?1 WHERE id = ?2",
                params![now_secs, sheet_id.0],
            )?;
            conn.execute(
                "DELETE FROM glue_members WHERE sheet_id = ?1",
                [&sheet_id.0],
            )?;
            conn.execute(
                "INSERT OR REPLACE INTO trash (entity_id, entity_kind, original_parent_id, original_order, batch_id, deleted_at)
                 VALUES (?1, 'sheet', ?2, ?3, ?4, ?5)",
                params![sheet_id.0, orig_group, orig_order, batch_id, now_secs],
            )?;
            Ok::<(), StoreError>(())
        })();
        match res {
            Ok(()) => {
                conn.execute_batch("COMMIT")?;
                Ok(())
            }
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    /// Restore a trashed sheet to its original group (or `inbox` if original group was deleted).
    pub fn restore_trashed_sheet(
        &self,
        sheet_id: &SheetId,
        now_secs: i64,
    ) -> Result<GroupId, StoreError> {
        let conn = self.open_conn()?;
        let orig_group: Option<String> = conn
            .query_row(
                "SELECT original_parent_id FROM trash WHERE entity_id = ?1 AND entity_kind = 'sheet'",
                [&sheet_id.0],
                |r| r.get(0),
            )
            .optional()?
            .flatten();

        let target_group = match orig_group {
            Some(gid) => {
                let exists: bool = conn
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM nodes WHERE id = ?1 AND deleted = 0)",
                        [&gid],
                        |r| r.get(0),
                    )
                    .unwrap_or(false);
                if exists { gid } else { "inbox".to_string() }
            }
            None => "inbox".to_string(),
        };

        conn.execute_batch("BEGIN IMMEDIATE")?;
        let res = (|| {
            conn.execute(
                "UPDATE sheets SET deleted = 0, group_id = ?1, updated_at = ?2 WHERE id = ?3",
                params![target_group, now_secs, sheet_id.0],
            )?;
            conn.execute("DELETE FROM trash WHERE entity_id = ?1", [&sheet_id.0])?;
            Ok::<(), StoreError>(())
        })();
        match res {
            Ok(()) => {
                conn.execute_batch("COMMIT")?;
                Ok(GroupId(target_group))
            }
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    /// List all trashed sheets so the Trash view can show and restore them.
    pub fn list_trashed_sheets(&self) -> Result<Vec<SheetSummary>, StoreError> {
        let conn = self.open_conn()?;
        let mut stmt = conn.prepare(
            "SELECT s.id, s.group_id, s.manual_order, s.material, s.favorite, s.head_rev,
                    s.created_at, s.updated_at
             FROM sheets s
             WHERE s.deleted = 1
             ORDER BY s.updated_at DESC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    SheetId(r.get(0)?),
                    GroupId(r.get(1)?),
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)? != 0,
                    r.get::<_, i64>(4)? != 0,
                    r.get::<_, i64>(5)? as u64,
                    r.get::<_, i64>(6)?,
                    r.get::<_, i64>(7)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut out = Vec::with_capacity(rows.len());
        for (id, gid, order, material, favorite, head_rev, created_at, updated_at) in rows {
            let (src, _): (String, String) = conn
                .query_row(
                    "SELECT source, objects_json FROM checkpoints WHERE sheet_id = ?1 ORDER BY rev DESC LIMIT 1",
                    [&id.0],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap_or_else(|_| (String::new(), "[]".into()));
            let title = src
                .lines()
                .find(|l| !l.trim().is_empty())
                .map(|l| l.trim_start_matches('#').trim())
                .unwrap_or("Untitled")
                .to_string();
            let preview = src
                .lines()
                .filter(|l| !l.trim().is_empty())
                .take(2)
                .collect::<Vec<_>>()
                .join(" ");
            out.push(SheetSummary {
                id,
                group_id: gid,
                title,
                preview,
                manual_order: order,
                material,
                favorite,
                glued_chain_id: None,
                head_rev,
                created_at,
                updated_at,
            });
        }
        Ok(out)
    }

    /// List summaries across ALL active sheets (supports All, Favorites, Last 7 Days virtual views).
    pub fn list_all_sheet_summaries(&self) -> Result<Vec<SheetSummary>, StoreError> {
        let conn = self.open_conn()?;
        let mut stmt = conn.prepare(
            "SELECT s.id, s.group_id, s.manual_order, s.material, s.favorite, s.head_rev,
                    s.created_at, s.updated_at, g.chain_id
             FROM sheets s
             LEFT JOIN glue_members g ON g.sheet_id = s.id
             WHERE s.deleted = 0
             ORDER BY s.updated_at DESC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    SheetId(r.get(0)?),
                    GroupId(r.get(1)?),
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)? != 0,
                    r.get::<_, i64>(4)? != 0,
                    r.get::<_, i64>(5)? as u64,
                    r.get::<_, i64>(6)?,
                    r.get::<_, i64>(7)?,
                    r.get::<_, Option<String>>(8)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut summaries = Vec::with_capacity(rows.len());
        for (
            id,
            gid,
            order,
            material,
            favorite,
            head_rev,
            created_at,
            updated_at,
            glued_chain_id,
        ) in rows
        {
            let snap = load_sheet_from_conn(&conn, &id)?;
            let (title, preview) = derive_clean_title_and_preview(&snap);
            summaries.push(SheetSummary {
                id,
                group_id: gid,
                title,
                preview,
                manual_order: order,
                material,
                favorite,
                glued_chain_id,
                head_rev,
                created_at,
                updated_at,
            });
        }
        Ok(summaries)
    }

    /// Toggle `favorite` or `material` flag on a sheet.
    pub fn set_sheet_flags(
        &self,
        sheet_id: &SheetId,
        favorite: Option<bool>,
        material: Option<bool>,
    ) -> Result<(), StoreError> {
        let conn = self.open_conn()?;
        if let Some(fav) = favorite {
            conn.execute(
                "UPDATE sheets SET favorite = ?1 WHERE id = ?2",
                params![fav as i64, sheet_id.0],
            )?;
        }
        if let Some(mat) = material {
            conn.execute(
                "UPDATE sheets SET material = ?1 WHERE id = ?2",
                params![mat as i64, sheet_id.0],
            )?;
        }
        Ok(())
    }

    /// List explicit versions saved for a sheet (B01).
    pub fn list_versions(
        &self,
        sheet_id: &SheetId,
    ) -> Result<Vec<(String, u64, String, i64)>, StoreError> {
        let conn = self.open_conn()?;
        let mut stmt = conn.prepare(
            "SELECT id, rev, label, created_at FROM versions WHERE sheet_id = ?1 ORDER BY created_at DESC",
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
                    (SELECT COUNT(*) FROM sheets s
                     JOIN nodes cn ON cn.id = s.group_id
                     WHERE (cn.id = n.id OR cn.parent_id = n.id) AND s.deleted = 0)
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
        let conn = self.open_conn()?;
        let payload = serde_json::to_string(state)?;
        conn.execute(
            "INSERT OR REPLACE INTO workspace_state (scope, payload_json) VALUES ('main', ?1)",
            [payload],
        )?;
        Ok(())
    }

    pub fn load_workspace_state(&self) -> Result<WorkspaceState, StoreError> {
        let conn = self.open_conn()?;
        let payload: Option<String> = conn
            .query_row(
                "SELECT payload_json FROM workspace_state WHERE scope = 'main'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        match payload {
            Some(json) => Ok(serde_json::from_str(&json).unwrap_or_default()),
            None => Ok(WorkspaceState::default()),
        }
    }
}

/// Derive a clean Ulysses-style title and body preview (L03):
/// - Empty sheet returns `("Untitled", "")` without mutating source.
/// - Strips leading Markdown heading hashes, inline comments (`++...++`), and code fences.
/// - Excludes the title line from the body preview so the title is NEVER duplicated in preview.
fn derive_clean_title_and_preview(snap: &SheetSnapshot) -> (String, String) {
    let src = snap.text_string();
    if src.trim().is_empty() {
        return ("Untitled".to_string(), String::new());
    }
    let parsed = parse_xl(snap);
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
            let trimmed = src[blk.source_range.clone()].trim();
            if !trimmed.is_empty() {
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
            writer_core::BlockKind::LineComment
                | writer_core::BlockKind::Divider
                | writer_core::BlockKind::CodeBlock {
                    role: writer_core::CodeLineRole::FenceOpen
                        | writer_core::CodeLineRole::FenceClose,
                    ..
                }
        ) {
            continue;
        }
        let raw = src[blk.source_range.clone()].trim();
        if raw.is_empty() {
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
