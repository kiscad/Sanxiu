//! M04 library extensions: Projects (L04-L05), Archive read-only enforcement,
//! Keywords (L09), Persistent Filters (S04), Group Sorting (L02), and Template Copy semantics.

use crate::library::LibraryRepository;
use crate::schema::{StoreError, write_transaction};
use crate::writer_queue::{
    copy_sheet, detach_sheet, ensure_group_writable, ensure_sheet_writable, load_sheet_from_conn,
    ordered_ids,
};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{HashMap, HashSet};
use writer_core::{FilterDefinition, GroupId, SheetId, SheetSnapshot, SortMode};

/// Stable slots shared with legacy projects. For a study topic, main is Notes,
/// pending is Sources, and templates is Practice (without template semantics).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectLayout {
    pub project_id: GroupId,
    pub main_group_id: GroupId,
    pub pending_group_id: GroupId,
    pub templates_group_id: GroupId,
}

pub(crate) fn insert_project(
    conn: &Connection,
    project_id: GroupId,
    name: &str,
) -> Result<ProjectLayout, StoreError> {
    insert_layout(
        conn,
        project_id,
        name,
        [
            ("main", "group", "正文", 0),
            ("pending", "extras_pending", "Pending", 1),
            ("templates", "extras_templates", "Templates", 2),
        ],
    )
}

fn insert_layout(
    conn: &Connection,
    project_id: GroupId,
    name: &str,
    groups: [(&str, &str, &str, i64); 3],
) -> Result<ProjectLayout, StoreError> {
    conn.execute(
        "INSERT INTO nodes (id, space_id, parent_id, kind, name, manual_order, sort_mode, archived, deleted)
         VALUES (?1, 'projects', NULL, 'project', ?2, 0, 'manual', 0, 0)",
        params![project_id.0, name],
    )?;
    let ids = groups.map(|(suffix, ..)| GroupId(format!("{}-{suffix}", project_id.0)));
    for (id, (_, kind, label, position)) in ids.iter().zip(groups) {
        conn.execute(
            "INSERT INTO nodes (id, space_id, parent_id, kind, name, manual_order, sort_mode, archived, deleted)
             VALUES (?1, 'projects', ?2, ?3, ?4, ?5, 'manual', 0, 0)",
            params![id.0, project_id.0, kind, label, position],
        )?;
    }
    let [main_group_id, pending_group_id, templates_group_id] = ids;
    Ok(ProjectLayout {
        project_id,
        main_group_id,
        pending_group_id,
        templates_group_id,
    })
}

impl crate::writer_queue::WriterStore {
    /// A topic and its first empty note are created in one write transaction.
    pub fn create_study_project(
        &self,
        id: GroupId,
        name: &str,
        now_secs: i64,
    ) -> Result<ProjectLayout, StoreError> {
        let name = name.to_owned();
        self.write(move |conn| {
            let layout = insert_layout(
                conn,
                id,
                &name,
                [
                    ("notes", "study_notes", "笔记", 1),
                    ("sources", "study_sources", "资料", 0),
                    ("practice", "study_practice", "练习", 2),
                ],
            )?;
            crate::writer_queue::insert_sheet(
                conn,
                &SheetSnapshot::new(SheetId::generate(), layout.main_group_id.clone(), ""),
                now_secs,
            )?;
            Ok(layout)
        })
    }
}

impl LibraryRepository {
    /// L04: Create an isolated Project with a main writing group, Extras/Pending, and Extras/Templates.
    pub fn create_project(
        &self,
        project_id: GroupId,
        name: &str,
    ) -> Result<ProjectLayout, StoreError> {
        let conn = self.open_conn()?;
        let txn = crate::schema::write_transaction(&conn)?;
        let layout = insert_project(&txn, project_id, name)?;
        txn.commit()?;
        Ok(layout)
    }

    pub fn project_layout(&self, id: &GroupId) -> Result<ProjectLayout, StoreError> {
        let conn = self.open_conn()?;
        let find = |kind: &str, legacy: &str| -> Result<GroupId, StoreError> {
            conn.query_row(
                "SELECT id FROM nodes WHERE parent_id=?1 AND kind IN (?2,?3) AND deleted=0
                 ORDER BY kind=?2 DESC,manual_order,rowid LIMIT 1",
                params![id.0, kind, legacy],
                |r| Ok(GroupId(r.get(0)?)),
            )
            .optional()?
            .ok_or_else(|| {
                StoreError::NotFound(format!("missing {kind} group in project {}", id.0))
            })
        };
        Ok(ProjectLayout {
            project_id: id.clone(),
            main_group_id: find("study_notes", "group")?,
            pending_group_id: find("study_sources", "extras_pending")?,
            templates_group_id: find("study_practice", "extras_templates")?,
        })
    }

    /// L05: Archive or unarchive a project/group. Archived subtrees reject all write commands.
    pub fn set_node_archived(&self, node_id: &GroupId, archived: bool) -> Result<(), StoreError> {
        let conn = self.open_conn()?;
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
        let mut ids = self.transfer_many(std::slice::from_ref(sheet_id), target_group, now_secs)?;
        Ok(ids.remove(0))
    }

    /// Drag a selection atomically in its displayed order. A complete glued
    /// chain stays linked in the destination. Partial selections detach only
    /// the transferred members. Copying to/from Templates leaves the source
    /// chain and its metadata untouched.
    pub fn transfer_many(
        &self,
        sheet_ids: &[SheetId],
        target: &GroupId,
        now_secs: i64,
    ) -> Result<Vec<SheetId>, StoreError> {
        let selected: HashSet<_> = sheet_ids.iter().collect();
        if selected.len() != sheet_ids.len() || selected.is_empty() {
            return Err(StoreError::IntegrityFailed(
                "expected distinct sheet IDs".into(),
            ));
        }
        let conn = self.open_conn()?;
        let txn = write_transaction(&conn)?;
        ensure_group_writable(&txn, target)?;
        let mut chains = HashMap::new();
        let mut copied = HashMap::new();
        let mut result = Vec::with_capacity(sheet_ids.len());
        for id in sheet_ids {
            let src = ensure_sheet_writable(&txn, id)?;
            let templates:bool=txn.query_row(
                "SELECT EXISTS(SELECT 1 FROM nodes WHERE id IN (?1,?2) AND kind='extras_templates')",
                params![src.0,target.0],|r|r.get(0),
            )?;
            if &src == target && !templates {
                result.push(id.clone());
                continue;
            }
            if let Some(chain) = crate::writer_queue::chain_for(&txn, id)?
                && !chains.contains_key(&chain)
            {
                let members = crate::writer_queue::list_glued_sheets_conn(&txn, &chain)?;
                chains.insert(chain, (members, templates));
            }
            let dest = if templates {
                copy_sheet(&txn, id, target, now_secs)?
            } else {
                detach_sheet(&txn, id)?;
                txn.execute("UPDATE sheets SET group_id=?1, updated_at=?2,
                    manual_order=(SELECT coalesce(max(manual_order),-1)+1 FROM sheets WHERE group_id=?1)
                    WHERE id=?3",params![target.0,now_secs,id.0])?;
                id.clone()
            };
            copied.insert(id, dest.clone());
            result.push(dest);
        }
        for (cid, (members, templates)) in chains {
            let chain = members
                .iter()
                .filter_map(|id| copied.get(id).cloned())
                .collect::<Vec<_>>();
            if chain.len() == members.len() {
                let new_id = if templates {
                    format!("glue-{}", uuid::Uuid::new_v4())
                } else {
                    cid
                };
                crate::writer_queue::write_chain(&txn, &new_id, target, &chain)?;
            }
        }
        txn.commit()?;
        Ok(result)
    }

    /// L05: Duplicate an entire project (groups + sheets), generating fresh IDs for all copied entities.
    pub fn duplicate_project(
        &self,
        source_project_id: &GroupId,
        new_name: &str,
        now_secs: i64,
    ) -> Result<(GroupId, HashMap<SheetId, SheetId>), StoreError> {
        let conn = self.open_conn()?;
        let txn = write_transaction(&conn)?;
        let new_project_id = GroupId(format!("proj-{}", uuid::Uuid::new_v4()));
        let rows=txn.prepare(
            "WITH RECURSIVE tree(id,depth) AS (
                SELECT id,0 FROM nodes WHERE id=?1 AND kind='project' AND parent_id IS NULL AND deleted=0
                UNION ALL SELECT n.id,t.depth+1 FROM nodes n JOIN tree t ON n.parent_id=t.id WHERE n.deleted=0
            )
            SELECT n.id,n.parent_id,n.kind,n.name,n.manual_order,n.sort_mode FROM tree t JOIN nodes n ON n.id=t.id
            ORDER BY t.depth,n.manual_order,n.rowid"
        )?.query_map([&source_project_id.0],|r|Ok((
            GroupId(r.get(0)?),r.get::<_,Option<String>>(1)?.map(GroupId),r.get::<_,String>(2)?,
            r.get::<_,String>(3)?,r.get::<_,i64>(4)?,r.get::<_,String>(5)?
        )))?.collect::<Result<Vec<_>,_>>()?;
        if rows.is_empty() {
            return Err(StoreError::NotFound(source_project_id.0.clone()));
        }
        let mut groups = HashMap::new();
        let mut sheets = HashMap::new();
        // The CTE emits parents before their children. All IDs and pointers
        // come from this mapping, independent of names and depth.
        for (old, parent, kind, name, order, sort) in rows {
            let (id, parent, name) = if &old == source_project_id {
                (new_project_id.clone(), None, new_name.to_owned())
            } else {
                let parent = parent
                    .and_then(|p| groups.get(&p))
                    .ok_or_else(|| StoreError::IntegrityFailed("missing project parent".into()))?;
                (
                    GroupId(format!("grp-{}", uuid::Uuid::new_v4())),
                    Some(parent),
                    name,
                )
            };
            txn.execute(
                "INSERT INTO nodes(id,space_id,parent_id,kind,name,manual_order,sort_mode)
                VALUES (?1,'projects',?2,?3,?4,?5,?6)",
                params![
                    id.0,
                    parent.map(|g: &GroupId| &g.0),
                    kind,
                    name,
                    order,
                    sort
                ],
            )?;
            for sid in ordered_ids(&txn, &old)? {
                let copy = copy_sheet(&txn, &sid, &id, now_secs)?;
                sheets.insert(sid, copy);
            }
            let chains=txn.prepare("SELECT chain_id,sheet_id,seq FROM glue_members WHERE group_id=?1 ORDER BY chain_id,seq")?
                .query_map([&old.0],|r|Ok((r.get::<_,String>(0)?,SheetId(r.get(1)?),r.get::<_,i64>(2)?)))?.collect::<Result<Vec<_>,_>>()?;
            let mut chain_ids = HashMap::new();
            for (chain, parent, seq) in chains {
                let new_chain = chain_ids
                    .entry(chain)
                    .or_insert_with(|| format!("glue-{}", uuid::Uuid::new_v4()));
                let sid = sheets
                    .get(&parent)
                    .ok_or_else(|| StoreError::NotFound(parent.0.clone()))?;
                txn.execute(
                    "INSERT INTO glue_members(chain_id,group_id,sheet_id,seq) VALUES(?1,?2,?3,?4)",
                    params![new_chain.as_str(), id.0, sid.0, seq],
                )?;
            }
            groups.insert(old, id);
        }
        txn.commit()?;
        Ok((new_project_id, sheets))
    }

    /// L08: Move a group under a new parent, rejecting cycles (moving into own descendant).
    pub fn move_group(
        &self,
        group_id: &GroupId,
        new_parent: Option<&GroupId>,
    ) -> Result<(), StoreError> {
        let conn = self.open_conn()?;
        let txn = write_transaction(&conn)?;
        ensure_group_writable(&txn, group_id)?;
        if let Some(mut cursor) = new_parent.cloned() {
            ensure_group_writable(&txn, &cursor)?;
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
        txn.commit()?;
        Ok(())
    }

    /// L02: Update a group's sort mode (`Manual`, `Title`, `CreatedAt`, `UpdatedAt`).
    pub fn set_group_sort_mode(
        &self,
        group_id: &GroupId,
        mode: SortMode,
    ) -> Result<(), StoreError> {
        let conn = self.open_conn()?;
        let txn = write_transaction(&conn)?;
        txn.execute(
            "UPDATE nodes SET sort_mode = ?1 WHERE id = ?2",
            params![mode.as_db_str(), group_id.0],
        )?;
        txn.commit()?;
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
        let conn = self.open_conn()?;
        let txn = write_transaction(&conn)?;
        ensure_sheet_writable(&txn, sheet_id)?;
        let match_key = name.trim().to_lowercase();
        if match_key.is_empty() {
            return Err(StoreError::IntegrityFailed("empty keyword".into()));
        }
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
        txn.commit()?;
        Ok(kw_id)
    }

    /// Change a keyword on one sheet. Shared keyword definitions are never
    /// renamed, and the original color is retained for a new destination.
    pub fn rename_sheet_keyword(
        &self,
        scope_id: &str,
        id: &SheetId,
        from: &str,
        to: &str,
    ) -> Result<(), StoreError> {
        let conn = self.open_conn()?;
        let txn = write_transaction(&conn)?;
        ensure_sheet_writable(&txn, id)?;
        let from = from.trim().to_lowercase();
        let to = to.trim();
        let key = to.to_lowercase();
        if key.is_empty() {
            return Err(StoreError::IntegrityFailed("empty keyword".into()));
        }
        let (old, color): (String, String) = txn
            .query_row(
                "SELECT k.id,k.color FROM keywords k JOIN sheet_keywords sk ON k.id=sk.keyword_id
              WHERE k.scope_id=?1 AND sk.sheet_id=?2 AND k.match_key=?3",
                params![scope_id, id.0, from],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .ok_or_else(|| StoreError::NotFound(from.clone()))?;
        if key == from {
            return Ok(());
        }
        txn.execute("INSERT OR IGNORE INTO keywords (id,scope_id,name,match_key,color) VALUES (?1,?2,?3,?4,?5)",
            params![format!("kw-{}",uuid::Uuid::new_v4()),scope_id,to,key,color])?;
        txn.execute("INSERT INTO sheet_keywords (sheet_id,keyword_id) SELECT ?1,id FROM keywords WHERE scope_id=?2 AND match_key=?3",
            params![id.0,scope_id,key])?;
        txn.execute(
            "DELETE FROM sheet_keywords WHERE sheet_id=?1 AND keyword_id=?2",
            params![id.0, old],
        )?;
        txn.commit()?;
        Ok(())
    }

    pub fn remove_keyword_from_sheet(&self, id: &SheetId, name: &str) -> Result<(), StoreError> {
        let conn = self.open_conn()?;
        let txn = write_transaction(&conn)?;
        ensure_sheet_writable(&txn, id)?;
        txn.execute("DELETE FROM sheet_keywords WHERE sheet_id=?1 AND keyword_id IN (SELECT id FROM keywords WHERE match_key=?2)",params![id.0,name.trim().to_lowercase()])?;
        txn.commit()?;
        Ok(())
    }

    pub fn keywords_for_sheet(&self, sheet_id: &SheetId) -> Result<Vec<String>, StoreError> {
        let conn = self.open_conn()?;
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
        let conn = self.open_conn()?;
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
        let conn = self.open_conn()?;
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
        let conn = self.open_conn()?;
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
