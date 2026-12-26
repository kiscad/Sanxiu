use super::*;

fn edit_node<'a>(state: &'a mut State, id: &str) -> Result<&'a mut Value> {
    table(&mut state.directory, "nodes")?
        .iter_mut()
        .find(|n| n["id"] == id)
        .ok_or_else(|| StoreError::NotFound(id.into()))
}

fn insert_node(
    state: &mut State,
    id: &str,
    parent: Option<&str>,
    name: &str,
    kind: &str,
    space: &str,
    order: i64,
) -> Result<()> {
    let nodes = table(&mut state.directory, "nodes")?;
    if id.trim().is_empty() || name.trim().is_empty() || nodes.iter().any(|n| n["id"] == id) {
        return Err(invalid("invalid or duplicate group"));
    }
    let key = next(nodes.iter(), "order_key", 1)?;
    nodes.push(json!({
        "id":id,"space_id":space,"parent_id":parent,"kind":kind,"name":name.trim(),
        "manual_order":order,"sort_mode":"manual","archived":0,"deleted":0,"order_key":key
    }));
    Ok(())
}

pub(super) fn project(
    state: &mut State,
    id: &str,
    name: &str,
    study: bool,
    now: i64,
) -> Result<Vec<String>> {
    let groups = if study {
        [
            ("notes", "study_notes", "笔记", 1),
            ("sources", "study_sources", "资料", 0),
            ("practice", "study_practice", "练习", 2),
        ]
    } else {
        [
            ("main", "group", "正文", 0),
            ("pending", "extras_pending", "Pending", 1),
            ("templates", "extras_templates", "Templates", 2),
        ]
    };
    insert_node(state, id, None, name, "project", "projects", 0)?;
    let mut created = vec![id.to_owned()];
    for (suffix, kind, title, order) in groups {
        let child = format!("{id}-{suffix}");
        insert_node(state, &child, Some(id), title, kind, "projects", order)?;
        created.push(child);
    }
    if study {
        let first = writer_core::SheetId::generate().0;
        documents::create(state, &first, &created[1], "", &[], now, &[])?;
        created.push(first);
    }
    Ok(created)
}

fn parent_slot(state: &State, parent: Option<&str>) -> Result<(String, i64)> {
    let space = if let Some(id) = parent {
        writable_group(state, id)?;
        text(node(state, id)?, "space_id")?
    } else {
        "notes"
    };
    let order = next(
        rows(&state.directory, "nodes")?
            .iter()
            .filter(|n| n["space_id"] == space && n["parent_id"].as_str() == parent),
        "manual_order",
        0,
    )?;
    Ok((space.into(), order))
}

pub(super) fn create_group(
    state: &mut State,
    id: &str,
    parent: Option<&str>,
    name: &str,
) -> Result<()> {
    let (space, order) = parent_slot(state, parent)?;
    insert_node(state, id, parent, name, "group", &space, order)
}

pub(super) fn rename(state: &mut State, id: &str, name: &str) -> Result<()> {
    writable_group(state, id)?;
    if name.trim().is_empty() {
        return Err(invalid("empty group name"));
    }
    edit_node(state, id)?["name"] = json!(name.trim());
    Ok(())
}

pub(super) fn move_group(state: &mut State, id: &str, parent: Option<&str>) -> Result<()> {
    writable_group(state, id)?;
    let (space, order) = parent_slot(state, parent)?;
    let item = edit_node(state, id)?;
    if id == "inbox" || item["kind"] != "group" || item["space_id"] != space {
        return Err(invalid("cannot move a fixed group or switch spaces"));
    }
    item["parent_id"] = json!(parent);
    item["manual_order"] = json!(order);
    writable_group(state, id)
}

pub(super) fn archive(state: &mut State, id: &str, archived: bool) -> Result<()> {
    let item = node(state, id)?;
    if (id == "inbox" && archived) || item["deleted"] != 0 {
        return Err(StoreError::ReadOnly);
    }
    if let Some(parent) = optional(item, "parent_id")? {
        writable_group(state, parent)?;
    }
    edit_node(state, id)?["archived"] = json!(i64::from(archived));
    Ok(())
}

pub(super) fn delete_group(state: &mut State, id: &str, now: i64) -> Result<()> {
    writable_group(state, id)?;
    if id == "inbox" {
        return Err(StoreError::ReadOnly);
    }
    let mut subtree = BTreeSet::from([id.to_owned()]);
    let nodes = rows(&state.directory, "nodes")?;
    loop {
        let count = subtree.len();
        for child in nodes {
            if child["deleted"] == 0
                && optional(child, "parent_id")?.is_some_and(|p| subtree.contains(p))
            {
                if child["archived"] != 0 {
                    return Err(StoreError::ReadOnly);
                }
                subtree.insert(text(child, "id")?.to_owned());
            }
        }
        if count == subtree.len() {
            break;
        }
    }
    let ids: Vec<_> = state
        .notes
        .iter()
        .filter(|(_, n)| {
            n["deleted"] == 0 && n["group_id"].as_str().is_some_and(|g| subtree.contains(g))
        })
        .map(|(id, _)| id.clone())
        .collect();
    if !ids.is_empty() {
        trash(state, &ids, now)?;
    }
    for item in table(&mut state.directory, "nodes")? {
        if subtree.contains(text(item, "id")?) {
            item["deleted"] = json!(1);
        }
    }
    Ok(())
}

pub(super) fn sort(state: &mut State, group: &str, mode: SortMode) -> Result<()> {
    writable_group(state, group)?;
    edit_node(state, group)?["sort_mode"] = json!(mode.as_db_str());
    Ok(())
}

pub(super) fn order(state: &State, group: &str) -> Vec<String> {
    let mut items: Vec<_> = state
        .notes
        .iter()
        .filter(|(_, n)| n["group_id"] == group && n["deleted"] == 0)
        .collect();
    items.sort_by_key(|(_, n)| ["manual_order", "created_at", "order_key"].map(|k| n[k].as_i64()));
    items.into_iter().map(|(id, _)| id.clone()).collect()
}

pub(super) fn set_order(state: &mut State, ids: &[String]) -> Result<()> {
    for (i, id) in ids.iter().enumerate() {
        change(state, id)?["manual_order"] = json!(i);
    }
    Ok(())
}

pub(super) fn reorder(state: &mut State, group: &str, ids: &[String]) -> Result<()> {
    unique_ids(ids, 1)?;
    writable_group(state, group)?;
    if node(state, group)?["sort_mode"] != "manual" {
        return Err(invalid("manual order disabled"));
    }
    let mut all = order(state, group);
    let selected: BTreeSet<_> = ids.iter().collect();
    let positions: Vec<_> = all
        .iter()
        .enumerate()
        .filter(|(_, id)| selected.contains(id))
        .map(|(i, _)| i)
        .collect();
    if positions.len() != ids.len() {
        return Err(invalid("foreign note in manual order"));
    }
    for (i, id) in positions.into_iter().zip(ids) {
        all[i] = id.clone();
    }
    set_order(state, &all)
}

pub(super) fn pin(state: &mut State, id: &str, pinned: bool) -> Result<()> {
    let group = writable(state, id)?;
    let pins = table(&mut state.relations, "sheet_pins")?;
    if !pinned {
        pins.retain(|row| row["sheet_id"] != id);
    } else if !pins.iter().any(|r| r["sheet_id"] == id) {
        let slot = (1..=3)
            .find(|slot| {
                !pins
                    .iter()
                    .any(|r| r["group_id"] == group && r["slot"] == *slot)
            })
            .ok_or(StoreError::SheetPinLimit)?;
        pins.push(json!({"sheet_id":id,"group_id":group,"slot":slot}));
    }
    Ok(())
}

pub(super) fn flags(
    state: &mut State,
    id: &str,
    favorite: Option<bool>,
    material: Option<bool>,
) -> Result<()> {
    writable(state, id)?;
    let row = change(state, id)?;
    if let Some(value) = favorite {
        row["favorite"] = json!(i64::from(value));
    }
    if let Some(value) = material {
        row["material"] = json!(i64::from(value));
    }
    Ok(())
}

pub(super) fn tag(
    state: &mut State,
    id: &str,
    scope: &str,
    name: &str,
    color: &str,
) -> Result<Vec<String>> {
    writable(state, id)?;
    let name = name.trim();
    if scope.trim().is_empty() || name.is_empty() {
        return Err(invalid("missing keyword or scope"));
    }
    let key = name.to_lowercase();
    let keywords = table(&mut state.relations, "keywords")?;
    let mut created = vec![];
    let keyword = if let Some(row) = keywords
        .iter()
        .find(|r| r["scope_id"] == scope && r["match_key"] == key)
    {
        text(row, "id")?.to_owned()
    } else {
        let new_id = format!("kw-{}", Uuid::new_v4());
        keywords.push(json!({"id":new_id,"name":name,"match_key":key,"scope_id":scope,"color":color,"favorite":0}));
        created.push(new_id.clone());
        new_id
    };
    let links = table(&mut state.relations, "sheet_keywords")?;
    if !links
        .iter()
        .any(|r| r["sheet_id"] == id && r["keyword_id"] == keyword)
    {
        links.push(json!({"sheet_id":id,"keyword_id":keyword}));
    }
    Ok(created)
}

pub(super) fn untag(state: &mut State, id: &str, name: &str) -> Result<()> {
    writable(state, id)?;
    let key = name.trim().to_lowercase();
    let keys: BTreeSet<String> = rows(&state.relations, "keywords")?
        .iter()
        .filter(|r| r["match_key"] == key)
        .map(|r| text(r, "id").map(str::to_owned))
        .collect::<Result<_>>()?;
    table(&mut state.relations, "sheet_keywords")?.retain(|r| {
        r["sheet_id"] != id || !r["keyword_id"].as_str().is_some_and(|k| keys.contains(k))
    });
    Ok(())
}

pub(super) fn goal(
    state: &mut State,
    id: &str,
    words: Option<i64>,
    direction: GoalDirection,
) -> Result<()> {
    writable(state, id)?;
    let goals = table(&mut state.relations, "sheet_goals")?;
    goals.retain(|r| r["sheet_id"] != id);
    if let Some(words) = words {
        if words <= 0 {
            return Err(invalid("invalid writing goal"));
        }
        let direction = match direction {
            GoalDirection::AtLeast => "at_least",
            GoalDirection::AtMost => "at_most",
            GoalDirection::About => "about",
        };
        goals.push(json!({"sheet_id":id,"words":words,"direction":direction}));
    }
    Ok(())
}

pub(super) fn delete_filter(state: &mut State, id: &str) -> Result<()> {
    let row = rows(&state.relations, "filters")?
        .iter()
        .find(|r| r["id"] == id)
        .ok_or_else(|| StoreError::NotFound(id.into()))?;
    if let Some(group) = optional(row, "parent_group_id")? {
        writable_group(state, group)?;
    }
    table(&mut state.relations, "filters")?.retain(|r| r["id"] != id);
    Ok(())
}

pub(super) fn save_filter(state: &mut State, filter: &FilterDefinition) -> Result<Vec<String>> {
    if filter.schema_version != 1 || filter.id.trim().is_empty() || filter.name.trim().is_empty() {
        return Err(invalid("invalid filter definition"));
    }
    if let Some(parent) = &filter.parent_group_id {
        writable_group(state, &parent.0)?;
    }
    let mut created = vec![];
    if rows(&state.relations, "filters")?
        .iter()
        .any(|r| r["id"] == filter.id)
    {
        delete_filter(state, &filter.id)?;
    } else {
        created.push(filter.id.clone());
    }
    table(&mut state.relations, "filters")?.push(json!({
        "id":filter.id,"name":filter.name,"parent_group_id":filter.parent_group_id,
        "definition_json":serde_json::to_string(filter)?
    }));
    Ok(created)
}

pub(super) fn chain(state: &State, id: &str) -> Result<Option<(String, Vec<String>)>> {
    let members = rows(&state.relations, "glue_members")?;
    let Some(row) = members.iter().find(|r| r["sheet_id"] == id) else {
        return Ok(None);
    };
    let key = text(row, "chain_id")?;
    let mut group: Vec<_> = members.iter().filter(|r| r["chain_id"] == key).collect();
    group.sort_by_key(|r| r["seq"].as_i64());
    Ok(Some((
        key.into(),
        group
            .into_iter()
            .map(|r| text(r, "sheet_id").map(str::to_owned))
            .collect::<Result<_>>()?,
    )))
}

pub(super) fn write_chain(state: &mut State, key: &str, group: &str, ids: &[String]) -> Result<()> {
    let members = table(&mut state.relations, "glue_members")?;
    members.retain(|m| m["chain_id"] != key);
    if ids.len() >= 2 {
        for (i, id) in ids.iter().enumerate() {
            members.push(json!({"chain_id":key,"group_id":group,"sheet_id":id,"seq":i}));
        }
    }
    Ok(())
}

pub(super) fn detach(state: &mut State, id: &str) -> Result<()> {
    if let Some((key, mut ids)) = chain(state, id)? {
        ids.retain(|member| member != id);
        let group = text(sheet(state, id)?, "group_id")?.to_owned();
        write_chain(state, &key, &group, &ids)?;
    }
    Ok(())
}

pub(super) fn unglue_chain(state: &mut State, chain_id: &str) -> Result<()> {
    table(&mut state.relations, "glue_members")?.retain(|m| m["chain_id"] != chain_id);
    Ok(())
}

pub(super) fn rename_keyword(state: &mut State, old_name: &str, new_name: &str) -> Result<()> {
    let old_trimmed = old_name.trim();
    let new_trimmed = new_name.trim();
    if new_trimmed.is_empty() {
        return Err(invalid("empty keyword name"));
    }
    let old_key = old_trimmed.to_lowercase();
    let new_key = new_trimmed.to_lowercase();
    let kws = table(&mut state.relations, "keywords")?;
    let target_indices: Vec<usize> = kws
        .iter()
        .enumerate()
        .filter(|(_, kw)| {
            kw["name"].as_str() == Some(old_name)
                || kw["match_key"].as_str() == Some(old_key.as_str())
        })
        .map(|(i, _)| i)
        .collect();
    if target_indices.is_empty() {
        return Ok(());
    }
    for &idx in &target_indices {
        let scope = text(&kws[idx], "scope_id")?;
        let id = text(&kws[idx], "id")?;
        if kws.iter().any(|other| {
            other["id"].as_str() != Some(id)
                && other["scope_id"].as_str() == Some(scope)
                && other["match_key"].as_str() == Some(new_key.as_str())
        }) {
            return Err(invalid("duplicate keyword"));
        }
    }
    for idx in target_indices {
        kws[idx]["name"] = json!(new_trimmed);
        kws[idx]["match_key"] = json!(new_key);
    }
    Ok(())
}

pub(super) fn duplicate_project(
    state: &mut State,
    project_id: &str,
    new_id: &str,
    new_name: &str,
    now: i64,
) -> Result<Vec<String>> {
    let root = node(state, project_id)?.clone();
    if root["kind"] != "project" || root["deleted"] != 0 {
        return Err(StoreError::NotFound(project_id.into()));
    }
    insert_node(state, new_id, None, new_name, "project", "projects", 0)?;
    let mut created = vec![new_id.to_owned()];
    // Collect all non-deleted descendant nodes in BFS order.
    let mut id_map = BTreeMap::from([(project_id.to_owned(), new_id.to_owned())]);
    let snapshot_nodes = rows(&state.directory, "nodes")?.to_vec();
    let mut queue = std::collections::VecDeque::from([project_id.to_owned()]);
    while let Some(old_parent) = queue.pop_front() {
        let new_parent = id_map[&old_parent].clone();
        for child in snapshot_nodes.iter().filter(|n| {
            n["deleted"] == 0 && n["parent_id"].as_str() == Some(old_parent.as_str())
        }) {
            let old_cid = text(child, "id")?.to_owned();
            let suffix = old_cid
                .strip_prefix(project_id)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("-{}", Uuid::new_v4()));
            let new_cid = format!("{new_id}{suffix}");
            insert_node(
                state,
                &new_cid,
                Some(&new_parent),
                text(child, "name")?,
                text(child, "kind")?,
                "projects",
                number(child, "manual_order")?,
            )?;
            id_map.insert(old_cid.clone(), new_cid.clone());
            created.push(new_cid);
            queue.push_back(old_cid);
        }
    }
    // Copy all active sheets in mapped groups.
    let old_sheets: Vec<(String, String)> = state
        .notes
        .iter()
        .filter(|(_, r)| r["deleted"] == 0)
        .filter_map(|(sid, r)| {
            let gid = r["group_id"].as_str()?;
            let new_gid = id_map.get(gid)?;
            Some((sid.clone(), new_gid.clone()))
        })
        .collect();
    for (sid, new_gid) in old_sheets {
        let copied = documents::copy(state, &sid, &new_gid, now, "copy")?;
        created.push(copied);
    }
    Ok(created)
}

pub(super) fn glue(state: &mut State, ids: &[String]) -> Result<Vec<String>> {
    let group = selection(state, ids)?;
    if node(state, &group)?["sort_mode"] != "manual" {
        return Err(invalid("manual order disabled"));
    }
    let mut key = None;
    let selected: BTreeSet<_> = ids.iter().collect();
    for id in ids {
        if let Some((old, members)) = chain(state, id)? {
            if !members.iter().all(|m| selected.contains(m)) {
                return Err(invalid("partial chain in glue"));
            }
            write_chain(state, &old, &group, &[])?;
            key.get_or_insert(old);
        }
    }
    let mut all = order(state, &group);
    let pos = all
        .iter()
        .position(|id| selected.contains(id))
        .ok_or_else(|| invalid("missing glue member"))?;
    all.retain(|id| !selected.contains(id));
    all.splice(pos..pos, ids.iter().cloned());
    set_order(state, &all)?;
    let mut created = vec![];
    let key = key.unwrap_or_else(|| {
        let new_id = format!("glue-{}", Uuid::new_v4());
        created.push(new_id.clone());
        new_id
    });
    write_chain(state, &key, &group, ids)?;
    Ok(created)
}

pub(super) fn trash(state: &mut State, ids: &[String], now: i64) -> Result<()> {
    unique_ids(ids, 1)?;
    let batch = Uuid::new_v4().to_string();
    for id in ids {
        let group = writable(state, id)?;
        detach(state, id)?;
        pin(state, id, false)?;
        let row = change(state, id)?;
        row["deleted"] = json!(1);
        row["updated_at"] = json!(now);
        let order = number(row, "manual_order")?;
        table(&mut state.directory, "trash")?.push(json!({
            "entity_id":id,"entity_kind":"sheet","original_parent_id":group,
            "original_order":order,"batch_id":batch,"deleted_at":now
        }));
    }
    Ok(())
}

pub(super) fn restore(state: &mut State, id: &str, now: i64) -> Result<()> {
    let record = rows(&state.directory, "trash")?
        .iter()
        .find(|r| r["entity_id"] == id)
        .ok_or_else(|| StoreError::NotFound(id.into()))?;
    let original =
        optional(record, "original_parent_id")?.unwrap_or(text(sheet(state, id)?, "group_id")?);
    let group = if node(state, original).is_ok_and(|n| n["deleted"] == 0) {
        original
    } else {
        "inbox"
    };
    writable_group(state, group)?;
    let order = number(record, "original_order")?;
    let group = group.to_owned();
    let row = change(state, id)?;
    row["deleted"] = json!(0);
    row["group_id"] = json!(group);
    row["manual_order"] = json!(order);
    row["updated_at"] = json!(now);
    table(&mut state.directory, "trash")?.retain(|r| r["entity_id"] != id);
    Ok(())
}
