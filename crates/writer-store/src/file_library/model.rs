//! The candidate exists only in memory until every member of the batch passes.
use super::{
    Key, Receipt, Result,
    format::digest,
    invalid,
    operations::{self, Operation},
};
use crate::{assets::file_bindings, schema::StoreError};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
use writer_core::{
    EditTransaction, GroupId, InlineObject, ObjectKind, Revision, SheetId, SheetSnapshot,
};

#[derive(Clone, Debug)]
pub struct State {
    pub directory: Value,
    pub relations: Value,
    pub media: Value,
    pub notes: BTreeMap<String, Value>,
    pub docs: BTreeMap<String, Arc<Value>>,
    pub history: Vec<Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Attachment {
    pub name: String,
    pub mime: String,
    pub bytes: Vec<u8>,
    pub attached: bool,
}
impl Attachment {
    pub fn hash(&self) -> String {
        digest(&self.bytes)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Action {
    Edit {
        created_at: i64,
        tx: EditTransaction,
    },
    Structure {
        base: u64,
        op: Operation,
    },
    Recover {
        base: u64,
        doc: Value,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Request {
    pub key: Key,
    pub now: i64,
    pub action: Action,
    pub assets: Vec<Attachment>,
}

pub(super) fn string(v: &Value) -> Result<&str> {
    v.as_str().ok_or_else(|| invalid("expected text field"))
}
pub(super) fn number(v: &Value) -> Result<u64> {
    v.as_u64()
        .ok_or_else(|| invalid("expected unsigned integer"))
}
pub(super) fn rows(v: &Value) -> Result<&Vec<Value>> {
    v.as_array().ok_or_else(|| invalid("expected rows"))
}
pub(super) fn hashes(v: &Value) -> Result<BTreeSet<String>> {
    let set: BTreeSet<String> = serde_json::from_value(v.clone())?;
    if set.len() != rows(v)?.len()
        || set
            .iter()
            .any(|s| !crate::assets::valid_hash(s) || s.to_ascii_lowercase() != *s)
    {
        return Err(invalid("invalid hash set"));
    }
    Ok(set)
}
pub(super) fn load(state: &State, id: &str) -> Result<SheetSnapshot> {
    let row = state
        .notes
        .get(id)
        .ok_or_else(|| StoreError::NotFound(id.into()))?;
    let doc = state
        .docs
        .get(id)
        .ok_or_else(|| invalid("missing original"))?;
    let mut sheet = SheetSnapshot::new(
        SheetId(id.into()),
        GroupId(string(&row["group_id"])?.into()),
        string(&doc["source"])?,
    );
    sheet.created_at = Some(
        doc["created_at"]
            .as_i64()
            .ok_or_else(|| invalid("missing creation date"))?,
    );
    sheet.markup = string(&doc["markup"])?.into();
    sheet.rev = Revision(number(&doc["revision"])?);
    sheet.material = row["material"] == 1;
    sheet.favorite = row["favorite"] == 1;
    sheet.objects = serde_json::from_value(doc["objects"].clone())?;
    sheet.bound_assets = Arc::new(hashes(&doc["bound"])?);
    Ok(sheet)
}
fn check_objects(source: &str, objects: &[InlineObject], depth: usize) -> Result<()> {
    if depth > 16 {
        return Err(invalid("nested object depth"));
    }
    let mut ids = BTreeSet::new();
    for object in objects {
        if object.id.0.is_empty()
            || source.get(object.byte_range()).is_none()
            || !ids.insert(&object.id.0)
        {
            return Err(invalid("invalid object identity or range"));
        }
        match &object.kind {
            ObjectKind::Annotation { note: sub } | ObjectKind::Footnote { body: sub } => {
                check_objects(&sub.source, &sub.objects, depth + 1)?
            }
            ObjectKind::Table { rows, .. }
                if rows.is_empty()
                    || rows[0].is_empty()
                    || rows.iter().any(|r| r.len() != rows[0].len()) =>
            {
                return Err(invalid("invalid table"));
            }
            _ => {}
        }
    }
    Ok(())
}
fn embedded_granted(objects: &[InlineObject], allowed: &BTreeSet<String>) -> bool {
    objects.iter().all(|o| match &o.kind {
        ObjectKind::Image {
            asset: Some(hash), ..
        } => allowed.contains(&hash.0),
        ObjectKind::Annotation { note: sub } | ObjectKind::Footnote { body: sub } => {
            embedded_granted(&sub.objects, allowed)
        }
        _ => true,
    })
}
fn links(source: &str, objects: &[InlineObject]) -> Value {
    json!(
        crate::note_links::collect(source, objects)
            .iter()
            .map(|l| l.uri())
            .collect::<Vec<_>>()
    )
}
pub(super) fn validate_doc(doc: &Value) -> Result<()> {
    if doc["format"] != 1
        || doc["kind"] != "sanxiu-note"
        || doc["required"] != json!([])
        || doc["markup"] != "xl-v1"
    {
        return Err(invalid("unsupported original format"));
    }
    let source = string(&doc["source"])?;
    let objects: Vec<InlineObject> = serde_json::from_value(doc["objects"].clone())?;
    check_objects(source, &objects, 0)?;
    if serde_json::to_value(&objects)? != doc["objects"] || doc["links"] != links(source, &objects)
    {
        return Err(invalid("object or note link mismatch"));
    }
    let bound = hashes(&doc["bound"])?;
    let unbound = hashes(&doc["unbound"])?;
    let used = file_bindings(source, &objects);
    if !bound.is_disjoint(&unbound)
        || unbound.iter().any(|h| !used.contains_key(h))
        || used
            .keys()
            .any(|h| !bound.contains(h) && !unbound.contains(h))
        || !embedded_granted(&objects, &bound)
    {
        return Err(invalid("incomplete document asset permissions"));
    }
    Ok(())
}
pub(super) fn own<'a>(state: &'a State, id: &'a str) -> impl Iterator<Item = &'a Value> {
    state.media["asset_refs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(move |r| r["owner_kind"] == "sheet" && r["owner_id"] == id)
}

pub(crate) fn set_bindings(
    state: &mut State,
    id: &str,
    authorized: &BTreeSet<String>,
    attachments: &BTreeSet<String>,
) -> Result<()> {
    let sheet = load(state, id)?;
    let source = sheet.text_string();
    check_objects(&source, &sheet.objects, 0)?;
    let refs = file_bindings(&source, &sheet.objects);
    if !embedded_granted(&sheet.objects, authorized) || !attachments.is_subset(authorized) {
        return Err(invalid("missing embedded resource grant"));
    }
    let unbound: BTreeSet<_> = refs
        .keys()
        .filter(|h| !authorized.contains(*h))
        .cloned()
        .collect();
    let mut bound = attachments.clone();
    bound.extend(refs.keys().filter(|h| authorized.contains(*h)).cloned());
    let doc = Arc::make_mut(state.docs.get_mut(id).unwrap());
    doc["links"] = links(&source, &sheet.objects);
    doc["bound"] = json!(bound);
    doc["unbound"] = json!(unbound);
    let previous = own(state, id)
        .map(|r| string(&r["sha256"]).map(str::to_owned))
        .collect::<Result<BTreeSet<_>>>()?;
    let rows = state.media["asset_refs"]
        .as_array_mut()
        .ok_or_else(|| invalid("missing asset references"))?;
    rows.retain(|r| r["owner_kind"] != "sheet" || r["owner_id"] != id);
    let mut grant = |hash: &str, role: &str| {
        rows.push(json!({"owner_kind":"sheet","owner_id":id,"role":role,"sha256":hash}))
    };
    for h in previous.difference(&bound) {
        grant(h, "history")
    }
    for h in attachments {
        grant(h, "attachment")
    }
    for (h, role) in refs {
        if bound.contains(&h) {
            grant(&h, role)
        }
    }
    rows.sort_by(|a, b| {
        ["owner_kind", "owner_id", "role", "sha256"]
            .iter()
            .map(|k| a[*k].as_str())
            .cmp(
                ["owner_kind", "owner_id", "role", "sha256"]
                    .iter()
                    .map(|k| b[*k].as_str()),
            )
    });
    Ok(())
}

impl Request {
    pub(super) fn fingerprint(&self) -> Result<String> {
        // base_content is intentionally absent from the historical transaction wire format.
        let preimage = match &self.action {
            Action::Edit { tx, .. } => Some(
                tx.base_content
                    .ok_or_else(|| invalid("missing live edit precondition"))?,
            ),
            _ => None,
        };
        let grants: Vec<_> = self
            .assets
            .iter()
            .map(|a| (&a.mime, &a.name, a.hash(), a.attached))
            .collect();
        Ok(digest(serde_json::to_vec(&(
            "b03-v1",
            &self.key,
            self.now,
            &self.action,
            preimage,
            grants,
        ))?))
    }

    /// Reuse one rope while replaying a batch with neither objects nor
    /// grants. Intermediate text is never serialized. Every preimage, UTF-8
    /// edit and revision is still validated by the core editing engine.
    pub(super) fn plain(
        &self,
        state: &mut State,
        sequence: u64,
        digest: String,
        cursor: &mut Option<SheetSnapshot>,
    ) -> Result<Receipt> {
        let (Action::Edit { created_at, tx }, Some(id)) = (&self.action, &self.key.lane) else {
            return Err(invalid("wrong edit lane"));
        };
        if cursor.is_none() {
            let before = load(state, id)?;
            operations::writable_group(state, &before.group_id.0)?;
            *cursor = Some(before);
        }
        let before = cursor.as_ref().unwrap();
        if before.created_at != Some(*created_at)
            || state.notes[id]["deleted"] != 0
            || before.rev.0 >= i64::MAX as u64
        {
            return Err(invalid("stale or deleted note"));
        }
        let (after, _) = writer_core::apply_transaction(before, tx)?;
        let rev = after.rev.0;
        *cursor = Some(after);
        Arc::make_mut(state.docs.get_mut(id).unwrap())["revision"] = json!(rev);
        let row = state.notes.get_mut(id).unwrap();
        row["head_rev"] = json!(rev);
        row["updated_at"] = json!(self.now);
        Ok(Receipt {
            key: self.key.clone(),
            digest,
            base: tx.base_rev.0,
            sequence,
            revisions: BTreeMap::from([(id.clone(), rev)]),
            created: vec![],
        })
    }

    pub(super) fn apply(
        &self,
        state: &mut State,
        sequence: u64,
        digest: String,
        versions: &BTreeMap<String, Arc<Value>>,
    ) -> Result<Receipt> {
        let mut grants = BTreeSet::new();
        let assets = state.media["assets"]
            .as_array_mut()
            .ok_or_else(|| invalid("missing asset inventory"))?;
        for a in &self.assets {
            let hash = a.hash();
            if !grants.insert(hash.clone()) || a.mime.is_empty() || a.name.contains('\0') {
                return Err(invalid("invalid staged resource"));
            }
            if !assets.iter().any(|row| row["sha256"] == hash) {
                assets.push(json!({"sha256":hash,"original_name":a.name,"mime":a.mime,"created_at":self.now,"byte_len":a.bytes.len()}));
            }
        }
        let (base, mut affected, created) = match (&self.action, &self.key.lane) {
            (Action::Edit { created_at, tx }, Some(id)) => {
                let before = load(state, id)?;
                if before.created_at != Some(*created_at)
                    || state.notes[id]["deleted"] != 0
                    || before.rev.0 >= i64::MAX as u64
                {
                    return Err(invalid("stale or deleted note"));
                }
                operations::writable_group(state, &before.group_id.0)?;
                let (after, _) = writer_core::apply_transaction(&before, tx)?;
                let mut allowed = before.bound_assets.as_ref().clone();
                allowed.extend(grants.iter().cloned());
                let mut attached = BTreeSet::new();
                for r in own(state, id) {
                    if r["role"] == "history"
                        && (tx.label.starts_with("Undo: ") || tx.label.starts_with("Redo: "))
                    {
                        allowed.insert(string(&r["sha256"])?.to_owned());
                    }
                    if !matches!(
                        r["role"].as_str(),
                        Some("image" | "file" | "dotlottie" | "history")
                    ) {
                        attached.insert(string(&r["sha256"])?.to_owned());
                    }
                }
                attached.extend(
                    self.assets
                        .iter()
                        .filter(|a| a.attached)
                        .map(Attachment::hash),
                );
                let doc = Arc::make_mut(state.docs.get_mut(id).unwrap());
                doc["source"] = json!(after.text_string());
                doc["objects"] = serde_json::to_value(after.objects)?;
                doc["revision"] = json!(after.rev.0);
                let row = state.notes.get_mut(id).unwrap();
                row["head_rev"] = json!(after.rev.0);
                row["updated_at"] = json!(self.now);
                set_bindings(state, id, &allowed, &attached)?;
                if !grants.is_subset(&hashes(&state.docs[id]["bound"])?) {
                    return Err(invalid("unused staged resource"));
                }
                (tx.base_rev.0, vec![id.clone()], vec![])
            }
            (Action::Structure { base, op }, None) if *base == sequence - 1 => {
                let created = operations::apply(op, state, self.now, &self.assets, versions)?;
                (*base, op.affected(), created)
            }
            (Action::Recover { base, doc }, None) if *base == sequence - 1 => {
                let id = string(&doc["id"])?.to_owned();
                let born = doc["created_at"]
                    .as_i64()
                    .ok_or_else(|| invalid("missing recovery identity"))?;
                let revision = number(&doc["revision"])?;
                if doc["markup"] != "xl-v1"
                    || revision >= i64::MAX as u64
                    || grants != hashes(&doc["bound"])?
                {
                    return Err(invalid("invalid recovery original"));
                }
                let op = Operation::Create {
                    id: id.clone(),
                    group: "inbox".into(),
                    source: string(&doc["source"])?.into(),
                    objects: serde_json::from_value(doc["objects"].clone())?,
                };
                operations::apply(&op, state, born, &self.assets, versions)?;
                let new = Arc::make_mut(state.docs.get_mut(&id).unwrap());
                if new["unbound"] != doc["unbound"] {
                    return Err(invalid("changed recovery permissions"));
                }
                new["revision"] = json!(revision);
                let row = state.notes.get_mut(&id).unwrap();
                row["head_rev"] = json!(revision);
                row["updated_at"] = json!(self.now);
                (*base, vec![], vec![id])
            }
            _ => return Err(invalid("wrong request sequence or stale structure")),
        };
        affected.extend(created.iter().cloned());
        let mut revisions = BTreeMap::new();
        for id in affected {
            if let Some(row) = state.notes.get(&id) {
                revisions.insert(id, number(&row["head_rev"])?);
            }
        }
        Ok(Receipt {
            key: self.key.clone(),
            digest,
            base,
            sequence,
            revisions,
            created,
        })
    }
}
