//! Structural invariants shared by the opener and the publishing writer.
use super::*;

fn ensure(valid: bool, why: &str) -> Result<()> {
    if valid { Ok(()) } else { Err(invalid(why)) }
}

fn key<'a>(row: &'a Value, field: &str) -> Result<&'a str> {
    let id = text(row, field)?;
    ensure(!id.trim().is_empty(), "empty B identity")?;
    Ok(id)
}

fn flag(row: &Value, field: &str) -> Result<bool> {
    match number(row, field)? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(invalid("expected 0 or 1 in metadata")),
    }
}

fn index<'a>(items: &'a [Value], field: &str) -> Result<BTreeMap<&'a str, &'a Value>> {
    let mut result = BTreeMap::new();
    for row in items {
        ensure(
            result.insert(key(row, field)?, row).is_none(),
            "duplicate B identity",
        )?;
    }
    Ok(result)
}

fn check_order<'a>(items: impl IntoIterator<Item = &'a Value>) -> Result<()> {
    let mut keys = BTreeSet::new();
    for item in items {
        let key = number(item, "order_key")?;
        ensure(
            key > 0 && keys.insert(key),
            "invalid or duplicate order key",
        )?;
    }
    Ok(())
}

fn directory(state: &State) -> Result<BTreeMap<&str, &Value>> {
    let spaces = index(rows(&state.directory, "spaces")?, "id")?;
    ensure(
        spaces.contains_key("notes") && spaces.contains_key("projects"),
        "missing space",
    )?;
    for space in spaces.values() {
        text(space, "kind")?;
        text(space, "name")?;
        number(space, "sort_order")?;
    }
    let nodes = rows(&state.directory, "nodes")?;
    check_order(nodes)?;
    let groups = index(nodes, "id")?;
    let inbox = groups
        .get("inbox")
        .ok_or_else(|| invalid("missing inbox"))?;
    ensure(
        inbox["space_id"] == "notes"
            && inbox["deleted"] == 0
            && optional(inbox, "parent_id")?.is_none(),
        "invalid inbox",
    )?;
    let mut seen = BTreeSet::new();
    for (&id, g) in &groups {
        key(g, "kind")?;
        text(g, "name")?;
        number(g, "manual_order")?;
        flag(g, "archived")?;
        flag(g, "deleted")?;
        ensure(
            spaces.contains_key(text(g, "space_id")?),
            "unknown group space",
        )?;
        let mode = text(g, "sort_mode")?;
        ensure(
            SortMode::from_db_str(mode).as_db_str() == mode,
            "unknown group ordering",
        )?;
        let mut path = BTreeSet::new();
        let mut current = Some(id);
        while let Some(parent) = current {
            if seen.contains(parent) {
                break;
            }
            ensure(path.insert(parent), "group cycle")?;
            let row = groups
                .get(parent)
                .ok_or_else(|| invalid("missing parent"))?;
            current = optional(row, "parent_id")?;
        }
        seen.extend(path);
    }
    Ok(groups)
}

fn documents(state: &State, groups: &BTreeMap<&str, &Value>) -> Result<()> {
    ensure(
        state.docs.len() == state.notes.len(),
        "mismatched note and original counts",
    )?;
    check_order(state.notes.values())?;
    let trash = index(rows(&state.directory, "trash")?, "entity_id")?;
    let versions = index(&state.history, "id")?;
    for (id, item) in &trash {
        ensure(
            state.notes.contains_key(*id) && item["entity_kind"] == "sheet",
            "invalid trash owner",
        )?;
        optional(item, "original_parent_id")?;
        number(item, "original_order")?;
        number(item, "deleted_at")?;
        text(item, "batch_id")?;
    }
    for (id, note) in &state.notes {
        ensure(
            key(note, "id")? == id && groups.contains_key(text(note, "group_id")?),
            "invalid note owner",
        )?;
        ensure(
            flag(note, "deleted")? == trash.contains_key(id.as_str()),
            "inconsistent trash",
        )?;
        flag(note, "material")?;
        flag(note, "favorite")?;
        number(note, "manual_order")?;
        number(note, "created_at")?;
        number(note, "updated_at")?;
        let doc = state
            .docs
            .get(id)
            .ok_or_else(|| invalid("missing original"))?;
        ensure(
            number(note, "head_rev")? >= 0
                && note["markup"] == "xl-v1"
                && doc["format"] == 1
                && doc["kind"] == "sanxiu-note"
                && doc["markup"] == note["markup"]
                && doc["id"] == note["id"]
                && doc["created_at"] == note["created_at"]
                && doc["revision"] == note["head_rev"],
            "mismatched note and original",
        )?;
        if let Some(from) = note.get("derived_from") {
            let source = sheet(state, key(from, "id")?)?;
            ensure(
                from["id"] != note["id"]
                    && from["created_at"] == source["created_at"]
                    && number(from, "revision")? >= 0,
                "invalid source note identity",
            )?;
            if key(from, "kind")? == "restore_version_copy" {
                let version = versions
                    .get(key(from, "version")?)
                    .ok_or_else(|| invalid("missing source version"))?;
                ensure(
                    version["sheet_id"] == from["id"] && version["rev"] == from["revision"],
                    "wrong source version",
                )?;
            } else {
                ensure(
                    number(from, "revision")? <= number(source, "head_rev")?,
                    "future source note revision",
                )?;
            }
        }
    }
    check_order(&state.history)?;
    for item in versions.values() {
        sheet(state, text(item, "sheet_id")?)?;
        number(item, "created_at")?;
        text(item, "label")?;
        ensure(number(item, "rev")? >= 0, "negative history revision")?;
    }
    Ok(())
}

fn relations(state: &State, groups: &BTreeMap<&str, &Value>) -> Result<()> {
    let rel = &state.relations;
    let tags = index(rows(rel, "keywords")?, "id")?;
    let mut keys = BTreeSet::new();
    for row in tags.values() {
        text(row, "name")?;
        text(row, "color")?;
        flag(row, "favorite")?;
        ensure(
            keys.insert((text(row, "scope_id")?, text(row, "match_key")?)),
            "duplicate keyword",
        )?;
    }
    let mut links = BTreeSet::new();
    for link in rows(rel, "sheet_keywords")? {
        let id = text(link, "sheet_id")?;
        let tag = text(link, "keyword_id")?;
        ensure(
            state.notes.contains_key(id) && tags.contains_key(tag) && links.insert((id, tag)),
            "invalid note keyword",
        )?;
    }
    for (id, goal) in index(rows(rel, "sheet_goals")?, "sheet_id")? {
        sheet(state, id)?;
        ensure(
            number(goal, "words")? > 0
                && matches!(text(goal, "direction")?, "at_least" | "about" | "at_most"),
            "invalid writing goal",
        )?;
    }
    for (id, row) in index(rows(rel, "filters")?, "id")? {
        let def: FilterDefinition = serde_json::from_str(text(row, "definition_json")?)?;
        let parent = optional(row, "parent_group_id")?;
        ensure(
            def.schema_version == 1
                && def.id == id
                && def.name == text(row, "name")?
                && def.parent_group_id.as_ref().map(|v| v.0.as_str()) == parent
                && parent.is_none_or(|group| groups.contains_key(group)),
            "invalid filter definition",
        )?;
    }
    Ok(())
}

fn pins_and_chains(state: &State) -> Result<()> {
    let mut slots = BTreeSet::new();
    let mut chains = BTreeMap::new();
    for name in ["sheet_pins", "glue_members"] {
        for (id, row) in index(rows(&state.relations, name)?, "sheet_id")? {
            let note = sheet(state, id)?;
            let group = text(row, "group_id")?;
            ensure(
                note["deleted"] == 0 && note["group_id"] == group,
                "invalid pin or glue owner",
            )?;
            if name == "sheet_pins" {
                let slot = number(row, "slot")?;
                ensure(
                    (1..=3).contains(&slot) && slots.insert((group, slot)),
                    "invalid pin slot",
                )?;
            } else {
                let (owner, order) = chains
                    .entry(key(row, "chain_id")?)
                    .or_insert((group, BTreeSet::new()));
                ensure(
                    *owner == group && order.insert(number(row, "seq")?),
                    "invalid glue member",
                )?;
            }
        }
    }
    for (_, order) in chains.values() {
        ensure(
            order.len() >= 2 && order.iter().copied().eq(0..order.len() as i64),
            "invalid glue order",
        )?;
    }
    Ok(())
}

pub(super) fn validate(state: &State) -> Result<()> {
    let groups = directory(state)?;
    documents(state, &groups)?;
    relations(state, &groups)?;
    pins_and_chains(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file_library::Writer;

    #[test]
    fn reject_damaged_directory_relations_versions_and_note_identity() {
        let dir = tempfile::tempdir().unwrap();
        let writer = Writer::create(&dir.path().join("isolated")).unwrap();
        let mut good = writer.snapshot().unwrap().state().clone();
        structure::create_group(&mut good, "g", None, "同名").unwrap();
        structure::create_group(&mut good, "h", Some("g"), "同名").unwrap();
        for id in ["a", "b", "c", "d"] {
            documents::create(&mut good, id, "h", "同名", &[], 13, &[]).unwrap();
        }
        for id in ["a", "b", "c"] {
            structure::pin(&mut good, id, true).unwrap();
        }
        structure::glue(&mut good, &["a".into(), "b".into()]).unwrap();
        structure::tag(&mut good, "a", "notes", "A", "blue").unwrap();
        structure::save_filter(
            &mut good,
            &FilterDefinition::new(
                "f",
                "当前组",
                Some(sanxiu_core::FolderId("g".into())),
                sanxiu_core::FilterCombinator::All,
                vec![],
            ),
        )
        .unwrap();
        good.history
            .push(json!({"id":"v","sheet_id":"a","order_key":1,
            "rev":0,"created_at":13,"label":"初稿"}));
        validate(&good).unwrap();
        let reject = |damage: fn(&mut State)| {
            let mut bad = good.clone();
            damage(&mut bad);
            assert!(validate(&bad).is_err());
        };
        reject(|s| s.directory["nodes"][1]["parent_id"] = json!("h"));
        reject(|s| s.directory["nodes"][1]["parent_id"] = json!("missing"));
        reject(|s| s.directory["nodes"][1]["archived"] = json!(false));
        reject(|s| s.directory["nodes"][1]["order_key"] = json!(1));
        reject(|s| s.notes.get_mut("a").unwrap()["head_rev"] = json!(10));
        reject(|s| s.notes.get_mut("a").unwrap()["deleted"] = json!(1));
        reject(|s| s.notes.get_mut("a").unwrap()["created_at"] = json!(99));
        reject(|s| s.history[0]["sheet_id"] = json!("missing"));
        reject(|s| s.relations["filters"][0]["name"] = json!("不一致"));
        reject(|s| s.relations["sheet_keywords"][0]["keyword_id"] = json!("missing"));
        reject(|s| s.relations["glue_members"][1]["seq"] = json!(3));
        reject(|s| s.relations["glue_members"][1]["sheet_id"] = json!("a"));
        reject(|s| s.relations["sheet_pins"][1]["slot"] = json!(1));
        reject(|s| s.relations["sheet_pins"][1]["slot"] = json!(4));
        reject(|s| s.relations["sheet_pins"][1]["group_id"] = json!("g"));
    }
}
