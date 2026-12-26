//! B03 structure requests. Apply only to a private candidate inside the writer queue.
mod documents;
mod structure;
mod validation;

use super::{Attachment, Result, State, invalid, load, set_bindings};
use crate::schema::StoreError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;
use sanxiu_core::{FilterDefinition, GoalDirection, InlineObject, SortMode};

/// A per-note declaration of the bytes supplied by the current import.
/// Existing vault assets do not implicitly grant a note access.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewNote {
    pub id: String,
    pub group: String,
    pub source: String,
    pub objects: Vec<InlineObject>,
    pub assets: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Operation {
    Create {
        id: String,
        group: String,
        source: String,
        objects: Vec<InlineObject>,
    },
    CreateAtStart {
        id: String,
        group: String,
        source: String,
        objects: Vec<InlineObject>,
    },
    RestoreSnapshot {
        id: String,
        source: String,
        objects: Vec<InlineObject>,
    },
    Import {
        notes: Vec<NewNote>,
    },
    Copy {
        id: String,
        target: String,
    },
    ConflictCopy {
        id: String,
        target: String,
    },
    RestoreCopy {
        id: String,
        target: String,
    },
    RestoreVersionCopy {
        id: String,
        version: String,
        target: String,
    },
    Split {
        id: String,
        at: usize,
    },
    Merge {
        ids: Vec<String>,
        separator: String,
    },
    CreateGroup {
        id: String,
        parent: Option<String>,
        name: String,
    },
    CreateProject {
        id: String,
        name: String,
        study: bool,
    },
    RenameGroup {
        id: String,
        name: String,
    },
    MoveGroup {
        id: String,
        parent: Option<String>,
    },
    DeleteGroup {
        id: String,
    },
    Archive {
        id: String,
        archived: bool,
    },
    Sort {
        group: String,
        mode: SortMode,
    },
    Reorder {
        group: String,
        ids: Vec<String>,
    },
    Move {
        ids: Vec<String>,
        target: String,
    },
    Pin {
        id: String,
        pinned: bool,
    },
    Flags {
        id: String,
        favorite: Option<bool>,
        material: Option<bool>,
    },
    Tag {
        id: String,
        scope: String,
        name: String,
        color: String,
    },
    Untag {
        id: String,
        name: String,
    },
    Goal {
        id: String,
        words: Option<i64>,
        direction: GoalDirection,
    },
    SaveFilter {
        filter: FilterDefinition,
    },
    DeleteFilter {
        id: String,
    },
    Glue {
        ids: Vec<String>,
    },
    Unglue {
        id: String,
    },
    Trash {
        ids: Vec<String>,
    },
    Restore {
        id: String,
    },
    Attach {
        id: String,
    },
    Detach {
        id: String,
        hash: String,
    },
    RenameKeyword {
        old_name: String,
        new_name: String,
    },
    DuplicateProject {
        project_id: String,
        new_id: String,
        new_name: String,
    },
    UnglueChain {
        chain_id: String,
    },
}

impl Operation {
    /// Direct note targets even when only relationship rows change. The writer
    /// also compares metadata to include implicit targets such as descendants.
    pub fn affected(&self) -> Vec<String> {
        use Operation::*;
        match self {
            Create { id, .. }
            | CreateAtStart { id, .. }
            | RestoreSnapshot { id, .. }
            | Copy { id, .. }
            | ConflictCopy { id, .. }
            | RestoreCopy { id, .. }
            | RestoreVersionCopy { id, .. }
            | Split { id, .. }
            | Pin { id, .. }
            | Flags { id, .. }
            | Tag { id, .. }
            | Untag { id, .. }
            | Goal { id, .. }
            | Unglue { id }
            | Restore { id }
            | Attach { id }
            | Detach { id, .. } => vec![id.clone()],
            Import { notes } => notes.iter().map(|n| n.id.clone()).collect(),
            Glue { ids }
            | Move { ids, .. }
            | Merge { ids, .. }
            | Trash { ids }
            | Reorder { ids, .. } => ids.clone(),
            CreateGroup { .. }
            | CreateProject { .. }
            | RenameGroup { .. }
            | MoveGroup { .. }
            | DeleteGroup { .. }
            | Archive { .. }
            | Sort { .. }
            | SaveFilter { .. }
            | DeleteFilter { .. }
            | RenameKeyword { .. }
            | DuplicateProject { .. }
            | UnglueChain { .. } => vec![],
        }
    }
}

fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .ok_or_else(|| invalid("expected a string field in B metadata"))
}

fn number(value: &Value, key: &str) -> Result<i64> {
    value[key]
        .as_i64()
        .ok_or_else(|| invalid("expected an integer field in B metadata"))
}

fn optional<'a>(value: &'a Value, key: &str) -> Result<Option<&'a str>> {
    if value.get(key) == Some(&Value::Null) {
        Ok(None)
    } else {
        text(value, key).map(Some)
    }
}

fn rows<'a>(value: &'a Value, key: &str) -> Result<&'a [Value]> {
    value[key]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| invalid("missing B table"))
}

fn table<'a>(value: &'a mut Value, key: &str) -> Result<&'a mut Vec<Value>> {
    value[key]
        .as_array_mut()
        .ok_or_else(|| invalid("missing B table"))
}

fn unique_ids(ids: &[String], min: usize) -> Result<()> {
    if ids.len() < min || ids.iter().collect::<BTreeSet<_>>().len() != ids.len() {
        return Err(invalid("missing or duplicate selection"));
    }
    Ok(())
}

fn node<'a>(state: &'a State, id: &str) -> Result<&'a Value> {
    rows(&state.directory, "nodes")?
        .iter()
        .find(|n| n["id"] == id)
        .ok_or_else(|| StoreError::NotFound(id.into()))
}

fn sheet<'a>(state: &'a State, id: &str) -> Result<&'a Value> {
    state
        .notes
        .get(id)
        .ok_or_else(|| StoreError::NotFound(id.into()))
}

fn change<'a>(state: &'a mut State, id: &str) -> Result<&'a mut Value> {
    state
        .notes
        .get_mut(id)
        .ok_or_else(|| StoreError::NotFound(id.into()))
}

pub(super) fn writable_group(state: &State, id: &str) -> Result<()> {
    let mut cursor = Some(id);
    let mut seen = BTreeSet::new();
    while let Some(parent) = cursor {
        if !seen.insert(parent) {
            return Err(invalid("directory cycle"));
        }
        let row = node(state, parent)?;
        if row["deleted"] != 0 || row["archived"] != 0 {
            return Err(StoreError::ReadOnly);
        }
        cursor = optional(row, "parent_id")?;
    }
    Ok(())
}

fn writable(state: &State, id: &str) -> Result<String> {
    let row = sheet(state, id)?;
    if row["deleted"] != 0 {
        return Err(StoreError::ReadOnly);
    }
    let group = text(row, "group_id")?;
    writable_group(state, group)?;
    Ok(group.into())
}

fn selection(state: &State, ids: &[String]) -> Result<String> {
    unique_ids(ids, 2)?;
    let group = writable(state, &ids[0])?;
    for id in &ids[1..] {
        if writable(state, id)? != group {
            return Err(sanxiu_core::CoreError::FolderMismatch.into());
        }
    }
    Ok(group)
}

fn next<'a>(items: impl Iterator<Item = &'a Value>, key: &str, first: i64) -> Result<i64> {
    let mut result = first;
    for row in items {
        result = result.max(
            number(row, key)?
                .checked_add(1)
                .ok_or_else(|| invalid("order overflow"))?,
        );
    }
    Ok(result)
}

fn sort_tables(value: &mut Value, tables: &[(&str, &[&str])]) -> Result<()> {
    for (name, keys) in tables {
        table(value, name)?.sort_by(|a, b| {
            for k in *keys {
                let cmp = if *k == "seq" {
                    a[*k].as_i64().cmp(&b[*k].as_i64())
                } else {
                    a[*k].as_str().cmp(&b[*k].as_str())
                };
                if !cmp.is_eq() {
                    return cmp;
                }
            }
            std::cmp::Ordering::Equal
        });
    }
    Ok(())
}

pub(super) fn apply(
    op: &Operation,
    state: &mut State,
    now: i64,
    staged: &[Attachment],
    versions: &BTreeMap<String, std::sync::Arc<Value>>,
) -> Result<Vec<String>> {
    use Operation::*;
    if !staged.is_empty()
        && !matches!(
            op,
            Create { .. } | CreateAtStart { .. } | Import { .. } | Attach { .. }
        )
    {
        return Err(invalid("unexpected staged assets in structure request"));
    }
    let mut created = vec![];
    match op {
        Create {
            id,
            group,
            source,
            objects,
        } => {
            documents::create(state, id, group, source, objects, now, staged)?;
            created.push(id.clone());
        }
        CreateAtStart {
            id,
            group,
            source,
            objects,
        } => {
            documents::create_at_start(state, id, group, source, objects, now, staged)?;
            created.push(id.clone());
        }
        RestoreSnapshot {
            id,
            source,
            objects,
        } => {
            documents::restore_snapshot(state, id, source, objects, now)?;
        }
        Import { notes } => created = documents::import(state, notes, now, staged)?,
        Copy { id, target } => created.push(documents::copy(state, id, target, now, "copy")?),
        ConflictCopy { id, target } => {
            created.push(documents::copy(state, id, target, now, "conflict_copy")?)
        }
        RestoreCopy { id, target } => {
            created.push(documents::copy(state, id, target, now, "restore_copy")?)
        }
        RestoreVersionCopy {
            id,
            version,
            target,
        } => {
            let original = versions
                .get(version)
                .ok_or_else(|| StoreError::NotFound(version.clone()))?;
            created.push(documents::restore_version(
                state, id, version, original, target, now,
            )?);
        }
        Split { id, at } => created = documents::split(state, id, *at, now)?,
        Merge { ids, separator } => documents::merge(state, ids, separator, now)?,
        CreateGroup { id, parent, name } => {
            structure::create_group(state, id, parent.as_deref(), name)?;
            created.push(id.clone());
        }
        CreateProject { id, name, study } => {
            created = structure::project(state, id, name, *study, now)?
        }
        RenameGroup { id, name } => structure::rename(state, id, name)?,
        MoveGroup { id, parent } => structure::move_group(state, id, parent.as_deref())?,
        DeleteGroup { id } => structure::delete_group(state, id, now)?,
        Archive { id, archived } => structure::archive(state, id, *archived)?,
        Sort { group, mode } => structure::sort(state, group, *mode)?,
        Reorder { group, ids } => structure::reorder(state, group, ids)?,
        Move { ids, target } => created = documents::transfer(state, ids, target, now)?,
        Pin { id, pinned } => structure::pin(state, id, *pinned)?,
        Flags {
            id,
            favorite,
            material,
        } => structure::flags(state, id, *favorite, *material)?,
        Tag {
            id,
            scope,
            name,
            color,
        } => created = structure::tag(state, id, scope, name, color)?,
        Untag { id, name } => structure::untag(state, id, name)?,
        Goal {
            id,
            words,
            direction,
        } => structure::goal(state, id, *words, *direction)?,
        SaveFilter { filter } => created = structure::save_filter(state, filter)?,
        DeleteFilter { id } => structure::delete_filter(state, id)?,
        Glue { ids } => created = structure::glue(state, ids)?,
        Unglue { id } => {
            writable(state, id)?;
            structure::detach(state, id)?;
        }
        Trash { ids } => structure::trash(state, ids, now)?,
        Restore { id } => structure::restore(state, id, now)?,
        Attach { id } => documents::attach(state, id, staged)?,
        Detach { id, hash } => documents::detach(state, id, hash)?,
        RenameKeyword { old_name, new_name } => {
            structure::rename_keyword(state, old_name, new_name)?
        }
        DuplicateProject {
            project_id,
            new_id,
            new_name,
        } => {
            created = structure::duplicate_project(state, project_id, new_id, new_name, now)?;
        }
        UnglueChain { chain_id } => {
            structure::unglue_chain(state, chain_id)?;
        }
    }
    // Match the old exporter's key order. Display order lives in the rows.
    sort_tables(
        &mut state.directory,
        &[("nodes", &["id"]), ("trash", &["entity_id"])],
    )?;
    sort_tables(
        &mut state.relations,
        &[
            ("keywords", &["id"]),
            ("sheet_keywords", &["sheet_id", "keyword_id"]),
            ("sheet_goals", &["sheet_id"]),
            ("sheet_pins", &["sheet_id"]),
            ("glue_members", &["chain_id", "seq"]),
            ("filters", &["id"]),
        ],
    )?;
    Ok(created)
}

pub(super) fn validate(state: &State) -> Result<()> {
    validation::validate(state)
}

/// A chain is one relationship. Its unchanged prefix is also involved when
/// the tail is split off or moved, even if those notes' sequence numbers stay put.
pub(super) fn changed_chains(before: &State, after: &State) -> Result<BTreeSet<String>> {
    fn chains(state: &State) -> Result<BTreeMap<&str, Vec<&Value>>> {
        let mut chains = BTreeMap::new();
        for row in rows(&state.relations, "glue_members")? {
            chains
                .entry(text(row, "chain_id")?)
                .or_insert_with(Vec::new)
                .push(row);
        }
        Ok(chains)
    }
    let old = chains(before)?;
    let new = chains(after)?;
    let mut involved = BTreeSet::new();
    for (prior, next) in [(&old, &new), (&new, &old)] {
        for (key, chain) in prior {
            if next.get(key) != Some(chain) {
                for member in chain {
                    involved.insert(text(member, "sheet_id")?.to_owned());
                }
            }
        }
    }
    Ok(involved)
}
