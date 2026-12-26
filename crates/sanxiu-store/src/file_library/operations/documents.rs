use super::*;
use crate::writer_queue::remap_objects;
use std::sync::Arc;
use sanxiu_core::{
    ByteOffset, GroupId, Revision, SheetId, SheetSnapshot, merge_sheets, split_sheet,
};

fn position(state: &State, group: &str) -> Result<i64> {
    next(
        state
            .notes
            .values()
            .filter(|n| n["group_id"] == group && n["deleted"] == 0),
        "manual_order",
        0,
    )
}

fn origin(state: &State, id: &str, kind: &str) -> Result<Value> {
    let note = sheet(state, id)?;
    Ok(json!({"id":id,"created_at":note["created_at"],"revision":note["head_rev"],"kind":kind}))
}

fn insert(state: &mut State, note: &SheetSnapshot, now: i64, derived: Option<Value>) -> Result<()> {
    let order = position(state, &note.group_id.0)?;
    let key = next(state.notes.values(), "order_key", 1)?;
    insert_at(state, note, now, derived, order, key)
}

fn insert_at(
    state: &mut State,
    note: &SheetSnapshot,
    now: i64,
    derived: Option<Value>,
    order: i64,
    key: i64,
) -> Result<()> {
    let id = &note.id.0;
    let group = &note.group_id.0;
    writable_group(state, group)?;
    if id.trim().is_empty() || state.notes.contains_key(id) || state.docs.contains_key(id) {
        return Err(invalid("empty or duplicate note id"));
    }
    let mut row = json!({
        "id":id,"group_id":group,"manual_order":order,"markup":note.markup,
        "material":i64::from(note.material),"favorite":i64::from(note.favorite),"created_at":now,
        "updated_at":now,"head_rev":note.rev.0,"deleted":0,"order_key":key,"file":null
    });
    if let Some(derived) = derived {
        row["derived_from"] = derived;
    }
    state.notes.insert(id.clone(), row);
    state.docs.insert(
        id.clone(),
        Arc::new(json!({
            "format":1,"kind":"sanxiu-note","required":[],
            "markup":note.markup,"id":id,"created_at":now,"revision":note.rev.0,
            "source":note.text_string(),"objects":note.objects,"links":[],"bound":[],"unbound":[]
        })),
    );
    Ok(())
}

fn revise(state: &mut State, note: &SheetSnapshot, now: i64) -> Result<()> {
    let id = &note.id.0;
    let row = change(state, id)?;
    row["head_rev"] = json!(note.rev.0);
    row["updated_at"] = json!(now);
    let doc = Arc::make_mut(
        state
            .docs
            .get_mut(id)
            .ok_or_else(|| invalid("missing original document"))?,
    );
    doc["source"] = json!(note.text_string());
    doc["objects"] = serde_json::to_value(&note.objects)?;
    doc["revision"] = json!(note.rev.0);
    Ok(())
}

fn attachments(state: &State, id: &str) -> Result<BTreeSet<String>> {
    rows(&state.media, "asset_refs")?
        .iter()
        .filter(|r| {
            r["owner_kind"] == "sheet"
                && r["owner_id"] == id
                && !matches!(
                    r["role"].as_str(),
                    Some("image" | "file" | "dotlottie" | "history")
                )
        })
        .map(|r| text(r, "sha256").map(str::to_owned))
        .collect()
}

fn staged_map(staged: &[Attachment]) -> Result<BTreeMap<String, bool>> {
    let mut grants = BTreeMap::new();
    for item in staged {
        if grants.insert(item.hash(), item.attached).is_some() {
            return Err(invalid("duplicate staged resource"));
        }
    }
    Ok(grants)
}

fn grant(
    state: &mut State,
    id: &str,
    grants: &BTreeMap<String, bool>,
    mut allowed: BTreeSet<String>,
    mut attached: BTreeSet<String>,
) -> Result<()> {
    for (hash, independent) in grants {
        allowed.insert(hash.clone());
        if *independent {
            attached.insert(hash.clone());
        }
    }
    set_bindings(state, id, &allowed, &attached)?;
    let bound = rows(&state.docs[id], "bound")?;
    if grants
        .keys()
        .any(|hash| !bound.iter().any(|v| v == hash.as_str()))
    {
        return Err(invalid(
            "staged resource is neither attached nor referenced",
        ));
    }
    Ok(())
}

pub(super) fn create(
    state: &mut State,
    id: &str,
    group: &str,
    source: &str,
    objects: &[InlineObject],
    now: i64,
    staged: &[Attachment],
) -> Result<()> {
    let mut note = SheetSnapshot::new(SheetId(id.into()), GroupId(group.into()), source);
    note.objects = objects.to_vec();
    insert(state, &note, now, None)?;
    grant(
        state,
        id,
        &staged_map(staged)?,
        BTreeSet::new(),
        BTreeSet::new(),
    )
}

pub(super) fn create_at_start(
    state: &mut State,
    id: &str,
    group: &str,
    source: &str,
    objects: &[InlineObject],
    now: i64,
    staged: &[Attachment],
) -> Result<()> {
    let min_order = state
        .notes
        .values()
        .filter(|n| n["group_id"] == group && n["deleted"] == 0)
        .filter_map(|n| n["manual_order"].as_i64())
        .min()
        .unwrap_or(0);
    let order = min_order - 1;
    let key = next(state.notes.values(), "order_key", 1)?;
    let mut note = SheetSnapshot::new(SheetId(id.into()), GroupId(group.into()), source);
    note.objects = objects.to_vec();
    insert_at(state, &note, now, None, order, key)?;
    grant(
        state,
        id,
        &staged_map(staged)?,
        BTreeSet::new(),
        BTreeSet::new(),
    )
}

pub(super) fn restore_snapshot(
    state: &mut State,
    id: &str,
    source: &str,
    objects: &[InlineObject],
    now: i64,
) -> Result<()> {
    writable(state, id)?;
    let old = load(state, id)?;
    let allowed = (*old.bound_assets).clone();
    let attached = attachments(state, id)?;
    let mut note = SheetSnapshot::new(old.id, old.group_id, source);
    note.created_at = old.created_at;
    note.markup = old.markup;
    note.material = old.material;
    note.favorite = old.favorite;
    note.objects = objects.to_vec();
    note.rev = old.rev.next();
    revise(state, &note, now)?;
    set_bindings(state, id, &allowed, &attached)
}

pub(super) fn import(
    state: &mut State,
    notes: &[NewNote],
    now: i64,
    staged: &[Attachment],
) -> Result<Vec<String>> {
    if notes.is_empty() {
        return Err(invalid("empty import"));
    }
    let staged = staged_map(staged)?;
    let mut used = BTreeSet::new();
    let mut created = Vec::with_capacity(notes.len());
    // Compute append positions once per batch. Scanning the entire catalogue
    // for each new note turns a large plain-text import into quadratic work.
    let mut orders: BTreeMap<String, i64> = BTreeMap::new();
    let mut key = 0;
    for row in state.notes.values() {
        key = key.max(number(row, "order_key")?);
        if row["deleted"] == 0 {
            let order = orders.entry(text(row, "group_id")?.into()).or_insert(-1);
            *order = (*order).max(number(row, "manual_order")?);
        }
    }
    for item in notes {
        let mut grants = BTreeMap::new();
        for hash in &item.assets {
            let attached = staged
                .get(hash)
                .ok_or_else(|| invalid("import requires its own staged bytes"))?;
            if grants.insert(hash.clone(), *attached).is_some() {
                return Err(invalid("repeated import resource"));
            }
            used.insert(hash);
        }
        let mut note = SheetSnapshot::new(
            SheetId(item.id.clone()),
            GroupId(item.group.clone()),
            &item.source,
        );
        note.objects = item.objects.clone();
        remap_objects(&mut note.objects);
        let order = orders.entry(item.group.clone()).or_insert(-1);
        *order = order
            .checked_add(1)
            .ok_or_else(|| invalid("manual order overflow"))?;
        key = key
            .checked_add(1)
            .ok_or_else(|| invalid("note order overflow"))?;
        insert_at(state, &note, now, None, *order, key)?;
        grant(state, &item.id, &grants, BTreeSet::new(), BTreeSet::new())?;
        created.push(item.id.clone());
    }
    if used.len() != staged.len() {
        return Err(invalid("unused import bytes"));
    }
    Ok(created)
}

pub(super) fn attach(state: &mut State, id: &str, staged: &[Attachment]) -> Result<()> {
    writable(state, id)?;
    if staged.is_empty() || staged.iter().any(|item| !item.attached) {
        return Err(invalid("expected standalone attachments"));
    }
    let note = load(state, id)?;
    grant(
        state,
        id,
        &staged_map(staged)?,
        (*note.bound_assets).clone(),
        attachments(state, id)?,
    )
}

pub(super) fn detach(state: &mut State, id: &str, hash: &str) -> Result<()> {
    writable(state, id)?;
    let mut attached = attachments(state, id)?;
    if !attached.remove(hash) {
        return Err(invalid("no standalone attachment"));
    }
    set_bindings(state, id, &load(state, id)?.bound_assets, &attached)
}

fn inherit(state: &mut State, from: &str, to: &str, with_goal: bool) -> Result<()> {
    let links = table(&mut state.relations, "sheet_keywords")?;
    let mut keys: BTreeSet<_> = links
        .iter()
        .filter(|r| r["sheet_id"] == to)
        .map(|r| text(r, "keyword_id").map(str::to_owned))
        .collect::<Result<_>>()?;
    let mut additions = vec![];
    for row in links.iter().filter(|r| r["sheet_id"] == from) {
        let key = text(row, "keyword_id")?;
        if keys.insert(key.to_owned()) {
            additions.push(json!({"sheet_id":to,"keyword_id":key}));
        }
    }
    links.extend(additions);
    if with_goal {
        let goals = table(&mut state.relations, "sheet_goals")?;
        if let Some(mut goal) = goals.iter().find(|r| r["sheet_id"] == from).cloned() {
            goal["sheet_id"] = json!(to);
            goals.push(goal);
        }
    }
    Ok(())
}

pub(super) fn copy(
    state: &mut State,
    id: &str,
    target: &str,
    now: i64,
    kind: &str,
) -> Result<String> {
    if kind != "restore_copy" {
        writable(state, id)?;
    }
    let mut note = load(state, id)?;
    let original = origin(state, id, kind)?;
    note.id = SheetId::generate();
    note.group_id = GroupId(target.into());
    note.rev = Revision(0);
    remap_objects(&mut note.objects);
    insert(state, &note, now, Some(original))?;
    let new_id = note.id.0;
    set_bindings(state, &new_id, &note.bound_assets, &attachments(state, id)?)?;
    inherit(state, id, &new_id, true)?;
    Ok(new_id)
}

pub(super) fn restore_version(
    state: &mut State,
    id: &str,
    version: &str,
    original: &Value,
    target: &str,
    now: i64,
) -> Result<String> {
    let owner = sheet(state, id)?;
    if original["id"] != id || original["created_at"] != owner["created_at"] {
        return Err(invalid("version does not belong to requested note"));
    }
    let source = json!({
        "id": id, "created_at": owner["created_at"], "revision": original["revision"],
        "version": version, "kind": "restore_version_copy"
    });
    let mut note = SheetSnapshot::new(
        SheetId::generate(),
        GroupId(target.into()),
        text(original, "source")?,
    );
    note.objects = serde_json::from_value(original["objects"].clone())?;
    remap_objects(&mut note.objects);
    insert(state, &note, now, Some(source))?;
    let new_id = note.id.0;
    // Never combine the historical document's permissions with its owner's
    // current attachments. These may have arrived long after this version.
    let grants = serde_json::from_value(original["bound"].clone())?;
    set_bindings(state, &new_id, &grants, &BTreeSet::new())?;
    inherit(state, id, &new_id, true)?;
    Ok(new_id)
}

pub(super) fn split(state: &mut State, id: &str, at: usize, now: i64) -> Result<Vec<String>> {
    let group = writable(state, id)?;
    let original = origin(state, id, "split")?;
    let mut order = structure::order(state, &group);
    let note = load(state, id)?;
    let attached = attachments(state, id)?;
    let pair = split_sheet(
        &note,
        ByteOffset(at),
        node(state, &group)?["sort_mode"] == "manual",
    )?;
    let right = &pair.right.id.0;
    revise(state, &pair.left, now)?;
    insert(state, &pair.right, now, Some(original))?;
    // Snapshot permissions before either half is rebound. A reference may
    // survive solely in a child document on the right.
    for part in [id, right.as_str()] {
        set_bindings(state, part, &note.bound_assets, &attached)?;
    }
    inherit(state, id, right, false)?;
    let pos = order
        .iter()
        .position(|i| i == id)
        .ok_or_else(|| invalid("missing split note"))?;
    order.insert(pos + 1, right.clone());
    structure::set_order(state, &order)?;
    let mut created = vec![right.clone()];
    if let Some((key, mut chain)) = structure::chain(state, id)? {
        let pos = chain
            .iter()
            .position(|i| i == id)
            .ok_or_else(|| invalid("missing split member"))?;
        chain.insert(pos + 1, right.clone());
        structure::write_chain(state, &key, &group, &chain)?;
    } else if pair.auto_glued {
        created.extend(structure::glue(state, &[id.into(), right.clone()])?);
    }
    Ok(created)
}

pub(super) fn merge(state: &mut State, ids: &[String], separator: &str, now: i64) -> Result<()> {
    selection(state, ids)?;
    let first = &ids[0];
    let mut note = load(state, first)?;
    let mut allowed = (*note.bound_assets).clone();
    let mut attached = attachments(state, first)?;
    let rev = note.rev.next();
    for id in &ids[1..] {
        let mut other = load(state, id)?;
        allowed.extend(other.bound_assets.iter().cloned());
        attached.extend(attachments(state, id)?);
        // The originals remain recoverable in trash. Do not create a live
        // object identity collision when one of those originals is restored.
        remap_objects(&mut other.objects);
        note = merge_sheets(&note, &other, separator)?.merged;
        note.rev = rev;
        inherit(state, id, first, false)?;
    }
    revise(state, &note, now)?;
    set_bindings(state, first, &allowed, &attached)?;
    structure::detach(state, first)?;
    structure::trash(state, &ids[1..], now)
}

pub(super) fn transfer(
    state: &mut State,
    ids: &[String],
    target: &str,
    now: i64,
) -> Result<Vec<String>> {
    unique_ids(ids, 1)?;
    writable_group(state, target)?;
    let mut created = vec![];
    let mut mapping = BTreeMap::new();
    let mut chains = BTreeMap::new();
    for id in ids {
        let src = writable(state, id)?;
        let templates = node(state, &src)?["kind"] == "extras_templates"
            || node(state, target)?["kind"] == "extras_templates";
        if src == target && !templates {
            continue;
        }
        if let Some((key, members)) = structure::chain(state, id)? {
            chains.entry(key).or_insert((members, templates));
        }
        let dest = if templates {
            let new_id = copy(state, id, target, now, "copy")?;
            created.push(new_id.clone());
            new_id
        } else {
            structure::detach(state, id)?;
            structure::pin(state, id, false)?;
            let order = position(state, target)?;
            let row = change(state, id)?;
            row["group_id"] = json!(target);
            row["manual_order"] = json!(order);
            row["updated_at"] = json!(now);
            id.clone()
        };
        mapping.insert(id, dest);
    }
    for (key, (members, copied)) in chains {
        if let Some(new) = members
            .iter()
            .map(|m| mapping.get(m).cloned())
            .collect::<Option<Vec<_>>>()
        {
            let key = if copied {
                let key = format!("glue-{}", Uuid::new_v4());
                created.push(key.clone());
                key
            } else {
                key
            };
            structure::write_chain(state, &key, target, &new)?;
        }
    }
    Ok(created)
}
