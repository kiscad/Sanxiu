//! M04 library extensions: Projects (L04-L05), Archive read-only enforcement,
//! Keywords (L09), Persistent Filters (S04), Group Sorting (L02), and Template Copy semantics.

use crate::library::LibraryRepository;
use crate::schema::StoreError;
use crate::writer_queue::load_sheet_from_conn;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{HashMap, HashSet};
use writer_core::{FilterDefinition, GroupId, SheetId, SheetSnapshot, SortMode};

/// Created project layout containing main group + Extras (Pending & Templates).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectLayout {
    pub project_id: GroupId,
    pub main_group_id: GroupId,
    pub pending_group_id: GroupId,
    pub templates_group_id: GroupId,
}

impl LibraryRepository {
    fn open_m04_conn(&self) -> Result<Connection, StoreError> {
        let conn = Connection::open(self.db_path())?;
        crate::schema::configure_connection(&conn)?;
        Ok(conn)
    }

    /// L04: Create an isolated Project with a main writing group, Extras/Pending, and Extras/Templates.
    pub fn create_project(
        &self,
        project_id: GroupId,
        name: &str,
    ) -> Result<ProjectLayout, StoreError> {
        let conn = self.open_m04_conn()?;
        let main_gid = GroupId(format!("{}-main", project_id.0));
        let pending_gid = GroupId(format!("{}-pending", project_id.0));
        let templates_gid = GroupId(format!("{}-templates", project_id.0));

        conn.execute_batch("BEGIN IMMEDIATE")?;
        let res = (|| {
            conn.execute(
                "INSERT INTO nodes (id, space_id, parent_id, kind, name, manual_order, sort_mode, archived, deleted)
                 VALUES (?1, 'projects', NULL, 'project', ?2, 0, 'manual', 0, 0)",
                params![project_id.0, name],
            )?;
            conn.execute(
                "INSERT INTO nodes (id, space_id, parent_id, kind, name, manual_order, sort_mode, archived, deleted)
                 VALUES (?1, 'projects', ?2, 'group', '正文', 0, 'manual', 0, 0)",
                params![main_gid.0, project_id.0],
            )?;
            conn.execute(
                "INSERT INTO nodes (id, space_id, parent_id, kind, name, manual_order, sort_mode, archived, deleted)
                 VALUES (?1, 'projects', ?2, 'extras_pending', 'Pending', 1, 'manual', 0, 0)",
                params![pending_gid.0, project_id.0],
            )?;
            conn.execute(
                "INSERT INTO nodes (id, space_id, parent_id, kind, name, manual_order, sort_mode, archived, deleted)
                 VALUES (?1, 'projects', ?2, 'extras_templates', 'Templates', 2, 'manual', 0, 0)",
                params![templates_gid.0, project_id.0],
            )?;
            Ok::<(), StoreError>(())
        })();
        match res {
            Ok(()) => {
                conn.execute_batch("COMMIT")?;
                Ok(ProjectLayout {
                    project_id,
                    main_group_id: main_gid,
                    pending_group_id: pending_gid,
                    templates_group_id: templates_gid,
                })
            }
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    /// L05: Archive or unarchive a project/group. Archived subtrees reject all write commands.
    pub fn set_node_archived(&self, node_id: &GroupId, archived: bool) -> Result<(), StoreError> {
        let conn = self.open_m04_conn()?;
        conn.execute(
            "UPDATE nodes SET archived = ?1 WHERE id = ?2",
            params![archived as i64, node_id.0],
        )?;
        Ok(())
    }

    /// L04: Dragging into or out of a `Templates` group ALWAYS copies (never moves original).
    pub fn transfer_sheet_between_groups(
        &self,
        sheet_id: &SheetId,
        target_group: &GroupId,
        now_secs: i64,
    ) -> Result<SheetId, StoreError> {
        let conn = self.open_m04_conn()?;
        let src_snap = load_sheet_from_conn(&conn, sheet_id)?;
        let src_kind: String = conn
            .query_row(
                "SELECT kind FROM nodes WHERE id = ?1",
                [&src_snap.group_id.0],
                |r| r.get(0),
            )
            .unwrap_or_else(|_| "group".into());
        let dst_kind: String = conn
            .query_row(
                "SELECT kind FROM nodes WHERE id = ?1",
                [&target_group.0],
                |r| r.get(0),
            )
            .unwrap_or_else(|_| "group".into());

        if src_kind == "extras_templates" || dst_kind == "extras_templates" {
            // Copy with a brand new SheetId; original stays untouched.
            let copy_id = SheetId::generate();
            let mut copied = src_snap;
            copied.id = copy_id.clone();
            copied.group_id = target_group.clone();
            copied.rev = writer_core::Revision(0);

            let objects_json = serde_json::to_string(&copied.objects)?;
            let src_text = copied.text_string();
            let checksum = sha256_pair(&src_text, &objects_json);

            conn.execute_batch("BEGIN IMMEDIATE")?;
            let res = (|| {
                conn.execute(
                    "INSERT INTO sheets (id, group_id, manual_order, markup, material, favorite, created_at, updated_at, head_rev, checkpoint_rev, deleted)
                     VALUES (?1, ?2, 0, ?3, ?4, ?5, ?6, ?6, 0, 0, 0)",
                    params![
                        copied.id.0,
                        copied.group_id.0,
                        copied.markup,
                        copied.material as i64,
                        copied.favorite as i64,
                        now_secs,
                    ],
                )?;
                conn.execute(
                    "INSERT INTO checkpoints (sheet_id, rev, source, objects_json, checksum)
                     VALUES (?1, 0, ?2, ?3, ?4)",
                    params![copied.id.0, src_text, objects_json, checksum],
                )?;
                Ok::<(), StoreError>(())
            })();
            match res {
                Ok(()) => {
                    conn.execute_batch("COMMIT")?;
                    Ok(copy_id)
                }
                Err(e) => {
                    let _ = conn.execute_batch("ROLLBACK");
                    Err(e)
                }
            }
        } else {
            // Normal internal move
            conn.execute(
                "UPDATE sheets SET group_id = ?1, updated_at = ?2 WHERE id = ?3",
                params![target_group.0, now_secs, sheet_id.0],
            )?;
            Ok(sheet_id.clone())
        }
    }

    /// L05: Duplicate an entire project (groups + sheets), generating fresh IDs for all copied entities.
    pub fn duplicate_project(
        &self,
        source_project_id: &GroupId,
        new_name: &str,
        now_secs: i64,
    ) -> Result<(GroupId, HashMap<SheetId, SheetId>), StoreError> {
        let conn = self.open_m04_conn()?;
        let new_project_id = GroupId(format!("proj-{}", uuid::Uuid::new_v4()));

        // Collect source subtree nodes
        let mut stmt = conn.prepare(
            "SELECT id, parent_id, kind, name, manual_order, sort_mode
             FROM nodes WHERE id = ?1 OR parent_id = ?1",
        )?;
        let nodes = stmt
            .query_map([&source_project_id.0], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut node_map: HashMap<String, String> = HashMap::new();
        node_map.insert(source_project_id.0.clone(), new_project_id.0.clone());
        for (old_id, _, _, _, _, _) in &nodes {
            node_map
                .entry(old_id.clone())
                .or_insert_with(|| format!("grp-{}", uuid::Uuid::new_v4()));
        }

        let mut sheet_id_map: HashMap<SheetId, SheetId> = HashMap::new();

        conn.execute_batch("BEGIN IMMEDIATE")?;
        let res = (|| {
            // Insert root project node first
            conn.execute(
                "INSERT INTO nodes (id, space_id, parent_id, kind, name, manual_order, sort_mode, archived, deleted)
                 VALUES (?1, 'projects', NULL, 'project', ?2, 0, 'manual', 0, 0)",
                params![new_project_id.0, new_name],
            )?;
            // Insert child groups
            for (old_id, parent_id, kind, name, order, sort_mode) in &nodes {
                if old_id == &source_project_id.0 {
                    continue;
                }
                let new_id = node_map.get(old_id).unwrap();
                let new_parent = parent_id.as_ref().and_then(|p| node_map.get(p));
                conn.execute(
                    "INSERT INTO nodes (id, space_id, parent_id, kind, name, manual_order, sort_mode, archived, deleted)
                     VALUES (?1, 'projects', ?2, ?3, ?4, ?5, ?6, 0, 0)",
                    params![new_id, new_parent, kind, name, order, sort_mode],
                )?;

                // Copy all active sheets in this group
                let mut sstmt =
                    conn.prepare("SELECT id FROM sheets WHERE group_id = ?1 AND deleted = 0")?;
                let sids: Vec<SheetId> = sstmt
                    .query_map([old_id], |r| Ok(SheetId(r.get(0)?)))?
                    .collect::<Result<Vec<_>, _>>()?;
                for old_sid in sids {
                    let snap = load_sheet_from_conn(&conn, &old_sid)?;
                    let new_sid = SheetId::generate();
                    let mut remapped_objects = snap.objects.clone();
                    for obj in &mut remapped_objects {
                        obj.id = writer_core::ObjectId::generate();
                    }
                    let objects_json = serde_json::to_string(&remapped_objects)?;
                    let src_text = snap.text_string();
                    let checksum = sha256_pair(&src_text, &objects_json);
                    conn.execute(
                        "INSERT INTO sheets (id, group_id, manual_order, markup, material, favorite, created_at, updated_at, head_rev, checkpoint_rev, deleted)
                         VALUES (?1, ?2, 0, ?3, ?4, ?5, ?6, ?6, 0, 0, 0)",
                        params![
                            new_sid.0,
                            new_id,
                            snap.markup,
                            snap.material as i64,
                            snap.favorite as i64,
                            now_secs,
                        ],
                    )?;
                    conn.execute(
                        "INSERT INTO checkpoints (sheet_id, rev, source, objects_json, checksum)
                         VALUES (?1, 0, ?2, ?3, ?4)",
                        params![new_sid.0, src_text, objects_json, checksum],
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
                                new_sid.0,
                                kind_str,
                                obj.start.0 as i64,
                                obj.end.0 as i64,
                                payload
                            ],
                        )?;
                    }
                    sheet_id_map.insert(old_sid, new_sid);
                }
            }
            Ok::<(), StoreError>(())
        })();

        match res {
            Ok(()) => {
                conn.execute_batch("COMMIT")?;
                Ok((new_project_id, sheet_id_map))
            }
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    /// L08: Move a group under a new parent, rejecting cycles (moving into own descendant).
    pub fn move_group(
        &self,
        group_id: &GroupId,
        new_parent: Option<&GroupId>,
    ) -> Result<(), StoreError> {
        let conn = self.open_m04_conn()?;
        if let Some(mut cursor) = new_parent.cloned() {
            loop {
                if cursor == *group_id {
                    return Err(StoreError::IntegrityFailed(
                        "cannot move group into its own descendant".into(),
                    ));
                }
                let next: Option<String> = conn
                    .query_row(
                        "SELECT parent_id FROM nodes WHERE id = ?1",
                        [&cursor.0],
                        |r| r.get(0),
                    )
                    .optional()?
                    .flatten();
                match next {
                    Some(pid) => cursor = GroupId(pid),
                    None => break,
                }
            }
        }
        conn.execute(
            "UPDATE nodes SET parent_id = ?1 WHERE id = ?2",
            params![new_parent.map(|p| &p.0), group_id.0],
        )?;
        Ok(())
    }

    /// L02: Update a group's sort mode (`Manual`, `Title`, `CreatedAt`, `UpdatedAt`).
    pub fn set_group_sort_mode(
        &self,
        group_id: &GroupId,
        mode: SortMode,
    ) -> Result<(), StoreError> {
        let conn = self.open_m04_conn()?;
        conn.execute(
            "UPDATE nodes SET sort_mode = ?1 WHERE id = ?2",
            params![mode.as_db_str(), group_id.0],
        )?;
        Ok(())
    }

    /// L09: Assign a keyword (scoped to space/project) to a sheet.
    pub fn add_keyword_to_sheet(
        &self,
        scope_id: &str,
        sheet_id: &SheetId,
        name: &str,
        color: &str,
    ) -> Result<String, StoreError> {
        let conn = self.open_m04_conn()?;
        let match_key = name.trim().to_lowercase();
        let existing_id: Option<String> = conn
            .query_row(
                "SELECT id FROM keywords WHERE scope_id = ?1 AND match_key = ?2",
                params![scope_id, match_key],
                |r| r.get(0),
            )
            .optional()?;

        let kw_id = match existing_id {
            Some(id) => id,
            None => {
                let id = format!("kw-{}", uuid::Uuid::new_v4());
                conn.execute(
                    "INSERT INTO keywords (id, scope_id, name, match_key, color, favorite)
                     VALUES (?1, ?2, ?3, ?4, ?5, 0)",
                    params![id, scope_id, name.trim(), match_key, color],
                )?;
                id
            }
        };

        conn.execute(
            "INSERT OR IGNORE INTO sheet_keywords (sheet_id, keyword_id) VALUES (?1, ?2)",
            params![sheet_id.0, kw_id],
        )?;
        Ok(kw_id)
    }

    pub fn keywords_for_sheet(&self, sheet_id: &SheetId) -> Result<Vec<String>, StoreError> {
        let conn = self.open_m04_conn()?;
        let mut stmt = conn.prepare(
            "SELECT k.name FROM keywords k
             JOIN sheet_keywords sk ON sk.keyword_id = k.id
             WHERE sk.sheet_id = ?1
             ORDER BY k.name ASC",
        )?;
        let rows = stmt
            .query_map([&sheet_id.0], |r| r.get(0))?
            .collect::<Result<Vec<String>, _>>()?;
        Ok(rows)
    }

    /// S04: Save or update a persistent filter definition.
    pub fn save_filter(&self, filter: &FilterDefinition) -> Result<(), StoreError> {
        let conn = self.open_m04_conn()?;
        let json = serde_json::to_string(filter)?;
        conn.execute(
            "INSERT OR REPLACE INTO filters (id, parent_group_id, name, definition_json)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                filter.id,
                filter.parent_group_id.as_ref().map(|g| &g.0),
                filter.name,
                json
            ],
        )?;
        Ok(())
    }

    /// S04: Delete a persistent filter without deleting any sheets.
    pub fn delete_filter(&self, filter_id: &str) -> Result<(), StoreError> {
        let conn = self.open_m04_conn()?;
        conn.execute("DELETE FROM filters WHERE id = ?1", [filter_id])?;
        Ok(())
    }

    /// S04: Evaluate a filter strictly within its `parent_group_id` and all descendant groups
    /// (or entire library if `parent_group_id` is `None`).
    pub fn evaluate_filter(
        &self,
        filter: &FilterDefinition,
        now_secs: i64,
    ) -> Result<Vec<SheetSnapshot>, StoreError> {
        let conn = self.open_m04_conn()?;
        let allowed_groups: Option<HashSet<String>> = match &filter.parent_group_id {
            Some(root_gid) => {
                let mut set = HashSet::new();
                let mut queue = vec![root_gid.0.clone()];
                while let Some(gid) = queue.pop() {
                    if set.insert(gid.clone()) {
                        let mut stmt = conn
                            .prepare("SELECT id FROM nodes WHERE parent_id = ?1 AND deleted = 0")?;
                        let children: Vec<String> = stmt
                            .query_map([&gid], |r| r.get(0))?
                            .collect::<Result<Vec<_>, _>>()?;
                        queue.extend(children);
                    }
                }
                Some(set)
            }
            None => None,
        };

        let mut stmt = conn.prepare(
            "SELECT id, group_id, created_at FROM sheets WHERE deleted = 0 ORDER BY manual_order ASC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    SheetId(r.get(0)?),
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut matched = Vec::new();
        for (sid, gid, created_at) in rows {
            if let Some(ref allowed) = allowed_groups
                && !allowed.contains(&gid)
            {
                continue;
            }
            let snap = load_sheet_from_conn(&conn, &sid)?;
            let kws = self.keywords_for_sheet(&sid)?;
            if filter.matches(&snap, &kws, created_at, now_secs) {
                matched.push(snap);
            }
        }
        Ok(matched)
    }
}

fn sha256_pair(source: &str, objects_json: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(source.as_bytes());
    h.update(b"\0");
    h.update(objects_json.as_bytes());
    format!("{:x}", h.finalize())
}
