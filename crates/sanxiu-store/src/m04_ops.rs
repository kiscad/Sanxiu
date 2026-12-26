//! Projects, Archive read-only enforcement, Keywords, Persistent Filters,
//! Group Sorting, and Template Copy semantics — backed directly by Plan B (`file_library`).
use crate::file_library::{fast::FastView, operations::Operation};
use crate::library::LibraryRepository;
use crate::schema::StoreError;
use crate::writer_queue::now_unix_secs;
use std::collections::{HashMap, HashSet};
use sanxiu_core::{FilterDefinition, FolderId, NoteId, NoteSnapshot, SortMode};

/// Stable slots shared with legacy projects. For a study topic, main is Notes,
/// pending is Sources, and templates is Practice (without template semantics).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectLayout {
    pub project_id: FolderId,
    pub is_study: bool,
    pub main_group_id: FolderId,
    pub pending_group_id: FolderId,
    pub templates_group_id: FolderId,
}

impl crate::writer_queue::WriterStore {
    /// A topic and its first empty note are created in one Plan B commit.
    pub fn create_study_project(
        &self,
        id: FolderId,
        name: &str,
        now_secs: i64,
    ) -> Result<ProjectLayout, StoreError> {
        self.commit_operation(
            Operation::CreateProject {
                id: id.0.clone(),
                name: name.to_owned(),
                study: true,
            },
            now_secs,
            Vec::new(),
        )?;
        Ok(ProjectLayout {
            main_group_id: FolderId(format!("{}-notes", id.0)),
            pending_group_id: FolderId(format!("{}-sources", id.0)),
            templates_group_id: FolderId(format!("{}-practice", id.0)),
            project_id: id,
            is_study: true,
        })
    }
}

impl LibraryRepository {
    pub fn create_study_project(
        &self,
        id: FolderId,
        name: &str,
        now_secs: i64,
    ) -> Result<ProjectLayout, StoreError> {
        self.commit_op(
            Operation::CreateProject {
                id: id.0.clone(),
                name: name.to_owned(),
                study: true,
            },
            now_secs,
            Vec::new(),
        )?;
        Ok(ProjectLayout {
            main_group_id: FolderId(format!("{}-notes", id.0)),
            pending_group_id: FolderId(format!("{}-sources", id.0)),
            templates_group_id: FolderId(format!("{}-practice", id.0)),
            project_id: id,
            is_study: true,
        })
    }

    pub fn create_project(
        &self,
        project_id: FolderId,
        name: &str,
    ) -> Result<ProjectLayout, StoreError> {
        self.commit_op(
            Operation::CreateProject {
                id: project_id.0.clone(),
                name: name.to_owned(),
                study: false,
            },
            now_unix_secs(),
            Vec::new(),
        )?;
        Ok(ProjectLayout {
            main_group_id: FolderId(format!("{}-main", project_id.0)),
            pending_group_id: FolderId(format!("{}-pending", project_id.0)),
            templates_group_id: FolderId(format!("{}-templates", project_id.0)),
            project_id,
            is_study: false,
        })
    }

    pub fn project_layout(&self, id: &FolderId) -> Result<ProjectLayout, StoreError> {
        let view = self.view()?;
        let nodes = view.directory()["nodes"]
            .as_array()
            .ok_or_else(|| StoreError::NotFound(id.0.clone()))?;
        let root = nodes
            .iter()
            .find(|n| n["id"] == id.0.as_str() && n["deleted"] == 0)
            .ok_or_else(|| StoreError::NotFound(id.0.clone()))?;
        if root["kind"] != "project" {
            return Err(StoreError::NotFound(id.0.clone()));
        }
        let children: Vec<_> = nodes
            .iter()
            .filter(|n| n["parent_id"] == id.0.as_str() && n["deleted"] == 0)
            .collect();
        let is_study = children.iter().any(|c| c["kind"] == "study_sources");
        let find_kind = |kind: &str, fallback_suffix: &str| {
            children
                .iter()
                .find(|c| c["kind"] == kind)
                .and_then(|c| c["id"].as_str())
                .map(|s| FolderId(s.to_owned()))
                .unwrap_or_else(|| FolderId(format!("{}-{fallback_suffix}", id.0)))
        };
        if is_study {
            Ok(ProjectLayout {
                project_id: id.clone(),
                is_study: true,
                main_group_id: find_kind("study_notes", "notes"),
                pending_group_id: find_kind("study_sources", "sources"),
                templates_group_id: find_kind("study_practice", "practice"),
            })
        } else {
            Ok(ProjectLayout {
                project_id: id.clone(),
                is_study: false,
                main_group_id: find_kind("group", "main"),
                pending_group_id: find_kind("extras_pending", "pending"),
                templates_group_id: find_kind("extras_templates", "templates"),
            })
        }
    }

    pub fn set_node_archived(&self, node_id: &FolderId, archived: bool) -> Result<(), StoreError> {
        self.commit_op(
            Operation::Archive {
                id: node_id.0.clone(),
                archived,
            },
            now_unix_secs(),
            Vec::new(),
        )?;
        Ok(())
    }

    pub fn transfer_sheet_between_groups(
        &self,
        sheet_id: &NoteId,
        target_group: &FolderId,
        now_secs: i64,
    ) -> Result<NoteId, StoreError> {
        let moved = self.transfer_many(std::slice::from_ref(sheet_id), target_group, now_secs)?;
        Ok(moved.into_iter().next().unwrap_or_else(|| sheet_id.clone()))
    }

    pub fn transfer_many(
        &self,
        sheet_ids: &[NoteId],
        target: &FolderId,
        now_secs: i64,
    ) -> Result<Vec<NoteId>, StoreError> {
        let receipt = self.commit_op(
            Operation::Move {
                ids: sheet_ids.iter().map(|i| i.0.clone()).collect(),
                target: target.0.clone(),
            },
            now_secs,
            Vec::new(),
        )?;
        if !receipt.created.is_empty() {
            Ok(receipt.created.into_iter().map(NoteId).collect())
        } else {
            Ok(sheet_ids.to_vec())
        }
    }

    pub fn duplicate_project(
        &self,
        source_project_id: &FolderId,
        new_name: &str,
        now_secs: i64,
    ) -> Result<(FolderId, HashMap<NoteId, NoteId>), StoreError> {
        let new_id = FolderId(format!("proj-{}", uuid::Uuid::new_v4()));
        self.commit_op(
            Operation::DuplicateProject {
                project_id: source_project_id.0.clone(),
                new_id: new_id.0.clone(),
                new_name: new_name.to_owned(),
            },
            now_secs,
            Vec::new(),
        )?;
        // Build mapping from derived_from metadata on newly created sheets.
        let view = self.view()?;
        let mut mapping = HashMap::new();
        for row in view.all_note_rows()? {
            if let Some(orig) = row["derived_from"]["id"].as_str()
                && let Some(gid) = row["group_id"].as_str()
                && gid.starts_with(&new_id.0)
                && let Some(sid) = row["id"].as_str()
            {
                mapping.insert(NoteId(orig.to_owned()), NoteId(sid.to_owned()));
            }
        }
        Ok((new_id, mapping))
    }

    pub fn move_group(
        &self,
        group_id: &FolderId,
        new_parent: Option<&FolderId>,
    ) -> Result<(), StoreError> {
        self.commit_op(
            Operation::MoveGroup {
                id: group_id.0.clone(),
                parent: new_parent.map(|g| g.0.clone()),
            },
            now_unix_secs(),
            Vec::new(),
        )?;
        Ok(())
    }

    pub fn set_group_sort_mode(&self, group_id: &FolderId, mode: SortMode) -> Result<(), StoreError> {
        self.commit_op(
            Operation::Sort {
                group: group_id.0.clone(),
                mode,
            },
            now_unix_secs(),
            Vec::new(),
        )?;
        Ok(())
    }

    pub fn add_keyword_to_sheet(
        &self,
        scope_id: &str,
        sheet_id: &NoteId,
        name: &str,
        color: &str,
    ) -> Result<String, StoreError> {
        let receipt = self.commit_op(
            Operation::Tag {
                id: sheet_id.0.clone(),
                scope: scope_id.to_owned(),
                name: name.to_owned(),
                color: color.to_owned(),
            },
            now_unix_secs(),
            Vec::new(),
        )?;
        Ok(receipt
            .created
            .into_iter()
            .next()
            .unwrap_or_else(|| name.trim().to_owned()))
    }

    pub fn rename_sheet_keyword(
        &self,
        _scope_id: &str,
        _id: &NoteId,
        from: &str,
        to: &str,
    ) -> Result<(), StoreError> {
        self.commit_op(
            Operation::RenameKeyword {
                old_name: from.to_owned(),
                new_name: to.to_owned(),
            },
            now_unix_secs(),
            Vec::new(),
        )?;
        Ok(())
    }

    pub fn remove_keyword_from_sheet(&self, id: &NoteId, name: &str) -> Result<(), StoreError> {
        self.commit_op(
            Operation::Untag {
                id: id.0.clone(),
                name: name.to_owned(),
            },
            now_unix_secs(),
            Vec::new(),
        )?;
        Ok(())
    }

    pub fn keywords_for_sheet(&self, sheet_id: &NoteId) -> Result<Vec<String>, StoreError> {
        let view = self.view()?;
        let mut tags = view.note_tags_map().remove(&sheet_id.0).unwrap_or_default();
        tags.sort();
        Ok(tags)
    }

    pub fn save_filter(&self, filter: &FilterDefinition) -> Result<(), StoreError> {
        self.commit_op(
            Operation::SaveFilter {
                filter: filter.clone(),
            },
            now_unix_secs(),
            Vec::new(),
        )?;
        Ok(())
    }

    pub fn delete_filter(&self, filter_id: &str) -> Result<(), StoreError> {
        self.commit_op(
            Operation::DeleteFilter {
                id: filter_id.to_owned(),
            },
            now_unix_secs(),
            Vec::new(),
        )?;
        Ok(())
    }

    pub fn evaluate_filter(
        &self,
        filter: &FilterDefinition,
        now_secs: i64,
    ) -> Result<Vec<NoteSnapshot>, StoreError> {
        let view = self.view()?;
        let allowed_groups: Option<HashSet<String>> = match &filter.parent_group_id {
            Some(root_gid) => {
                let mut set = HashSet::new();
                let mut queue = vec![root_gid.0.clone()];
                let nodes = view.directory()["nodes"].as_array();
                while let Some(gid) = queue.pop() {
                    if set.insert(gid.clone())
                        && let Some(nodes) = nodes
                    {
                        for n in nodes {
                            if n["deleted"] == 0 && n["parent_id"].as_str() == Some(gid.as_str())
                                && let Some(cid) = n["id"].as_str()
                            {
                                queue.push(cid.to_owned());
                            }
                        }
                    }
                }
                Some(set)
            }
            None => None,
        };

        let mut tags_map = view.note_tags_map();
        let mut rows = view.all_note_rows()?;
        rows.sort_by_key(|r| r["manual_order"].as_i64().unwrap_or(0));

        let mut matched = Vec::new();
        for row in rows {
            if row["deleted"] != 0 {
                continue;
            }
            let Some(gid) = row["group_id"].as_str() else {
                continue;
            };
            if let Some(ref allowed) = allowed_groups
                && !allowed.contains(gid)
            {
                continue;
            }
            let doc = view.load_note_doc(&row)?;
            let snap = FastView::snapshot_from_doc(&row, &doc)?;
            let created_at = row["created_at"].as_i64().unwrap_or(0);
            let kws = tags_map.remove(&snap.id.0).unwrap_or_default();
            if filter.matches(&snap, &kws, created_at, now_secs) {
                matched.push(snap);
            }
        }
        Ok(matched)
    }
}
