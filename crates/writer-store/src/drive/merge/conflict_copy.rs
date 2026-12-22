//! Keep an independently editable copy without changing any source bytes or
//! offsets. Every occurrence of an original object ID maps to the same new ID,
//! including nested documents, archived revisions and transaction operations.
use super::{Connection, StoreError, invalid};
use crate::writer_queue::{load_sheet_from_conn, sha256_str, write_checkpoint};
use rusqlite::params;
use sha2::{Digest, Sha256};
use writer_core::{EditTransaction, InlineObject, ObjectKind, ObjectOp, SheetId};

fn derived(namespace: &str, kind: &str, key: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(b"sanxiu/conflict-copy/v1\0");
    hash.update(namespace);
    hash.update(kind);
    hash.update([0]);
    hash.update(key);
    let bytes: [u8; 16] = hash.finalize()[..16].try_into().unwrap();
    uuid::Uuid::from_bytes(bytes).to_string()
}

fn rekey_kind(namespace: &str, kind: &mut ObjectKind) {
    if let ObjectKind::Footnote { body } | ObjectKind::Annotation { note: body } = kind {
        rekey(namespace, &mut body.objects);
    }
}

fn rekey(namespace: &str, objects: &mut [InlineObject]) {
    for obj in objects {
        obj.id.0 = derived(namespace, "object", &obj.id.0);
        rekey_kind(namespace, &mut obj.kind);
    }
}

fn remap_json(namespace: &str, json: &str) -> Result<String, StoreError> {
    let mut objects: Vec<InlineObject> = serde_json::from_str(json)?;
    rekey(namespace, &mut objects);
    Ok(serde_json::to_string(&objects)?)
}

fn remap_tx(namespace: &str, tx: &mut EditTransaction) {
    tx.id.0 = derived(namespace, "tx", &tx.id.0);
    for op in &mut tx.object_ops {
        match op {
            ObjectOp::Insert(obj) => rekey(namespace, std::slice::from_mut(obj)),
            ObjectOp::Remove(id) => id.0 = derived(namespace, "object", &id.0),
            ObjectOp::UpdateFootnoteBody { id, body } => {
                id.0 = derived(namespace, "object", &id.0);
                rekey(namespace, &mut body.objects);
            }
            ObjectOp::UpdateKind { id, kind } => {
                id.0 = derived(namespace, "object", &id.0);
                rekey_kind(namespace, kind);
            }
        }
    }
}

pub(super) fn copy(
    db: &Connection,
    src: &str,
    old: &str,
    digest: &str,
) -> Result<SheetId, StoreError> {
    let new = derived(digest, "sheet", old);
    if db
        .prepare(&format!(
            "SELECT 1 FROM {src}.glue_members WHERE sheet_id=?1"
        ))?
        .exists([old])?
    {
        return Err(invalid("cannot duplicate one member of a glued chain"));
    }
    let count = db.execute(&format!(
        "INSERT INTO main.sheets(id,group_id,manual_order,markup,material,favorite,created_at,updated_at,
                                 head_rev,checkpoint_rev,deleted)
         SELECT ?2,group_id,manual_order,markup,material,favorite,created_at,updated_at,
                head_rev,checkpoint_rev,0 FROM {src}.sheets WHERE id=?1 AND deleted=0"
    ), params![old,new])?;
    if count != 1 {
        return Err(invalid("missing conflict branch"));
    }
    // The new sheet owns its history and attachments, never a pin slot.
    // Duplicating a pin would reorder originals or overflow a full group.
    for sql in [
        format!("INSERT INTO main.sheet_keywords(sheet_id,keyword_id)
                 SELECT ?2,keyword_id FROM {src}.sheet_keywords WHERE sheet_id=?1"),
        format!("INSERT INTO main.sheet_goals(sheet_id,words,direction)
                 SELECT ?2,words,direction FROM {src}.sheet_goals WHERE sheet_id=?1"),
        format!("INSERT INTO main.asset_refs(sha256,owner_kind,owner_id,role)
                 SELECT sha256,'sheet',?2,role FROM {src}.asset_refs WHERE owner_id=?1 AND owner_kind='sheet'"),
    ] {
        db.execute(&sql, params![old,new])?;
    }

    let mut checkpoints = db.prepare(&format!(
        "SELECT rev,source,objects_json FROM {src}.checkpoints WHERE sheet_id=?1 ORDER BY rev"
    ))?;
    let mut rows = checkpoints.query([old])?;
    let mut put = db.prepare(
        "INSERT INTO main.checkpoints(sheet_id,rev,source,objects_json,checksum) VALUES(?1,?2,?3,?4,?5)"
    )?;
    while let Some(row) = rows.next()? {
        let source: String = row.get(1)?;
        let json = remap_json(&new, &row.get::<_, String>(2)?)?;
        put.execute(params![
            new,
            row.get::<_, i64>(0)?,
            source,
            json,
            sha256_str(&source, &json)
        ])?;
    }

    db.execute(
        &format!(
            "INSERT INTO main.unbound_asset_uris(sheet_id,rev,sha256)
                  SELECT ?2,rev,sha256 FROM {src}.unbound_asset_uris WHERE sheet_id=?1"
        ),
        params![old, new],
    )?;
    let mut changes = db.prepare(&format!(
        "SELECT rev,base_rev,tx_id,tx_json,created_at FROM {src}.changes WHERE sheet_id=?1 ORDER BY rev"
    ))?;
    let mut rows = changes.query([old])?;
    let mut put = db.prepare(
        "INSERT INTO main.changes(sheet_id,rev,base_rev,tx_id,tx_json,created_at)
         VALUES(?1,?2,?3,?4,?5,?6)",
    )?;
    while let Some(row) = rows.next()? {
        let mut tx: EditTransaction = serde_json::from_str(&row.get::<_, String>(3)?)?;
        if tx.id.0 != row.get::<_, String>(2)? || tx.base_rev.0 != row.get::<_, u64>(1)? {
            return Err(invalid("inconsistent transaction history"));
        }
        remap_tx(&new, &mut tx);
        put.execute(params![
            new,
            row.get::<_, i64>(0)?,
            tx.base_rev.0,
            tx.id.0,
            serde_json::to_string(&tx)?,
            row.get::<_, i64>(4)?
        ])?;
    }

    let mut versions = db.prepare(&format!(
        "SELECT id,rev,label,source,objects_json,created_at FROM {src}.versions WHERE sheet_id=?1"
    ))?;
    let mut rows = versions.query([old])?;
    let mut put = db.prepare(
        "INSERT INTO main.versions(id,sheet_id,rev,label,source,objects_json,created_at)
         VALUES(?1,?2,?3,?4,?5,?6,?7)",
    )?;
    while let Some(row) = rows.next()? {
        let id = derived(&new, "version", &row.get::<_, String>(0)?);
        let json = remap_json(&new, &row.get::<_, String>(4)?)?;
        put.execute(params![
            id,
            new,
            row.get::<_, i64>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            json,
            row.get::<_, i64>(5)?
        ])?;
    }
    // Label the provenance in version history. Prefixing the source instead
    // would shift every object and make replay of prior transactions incorrect.
    db.execute(
        "INSERT INTO main.versions(id,sheet_id,rev,label,source,objects_json,created_at)
         SELECT ?2,s.id,c.rev,'同步冲突副本 · Sync conflict copy',c.source,c.objects_json,s.updated_at
         FROM main.sheets s JOIN main.checkpoints c ON c.sheet_id=s.id AND c.rev=s.head_rev WHERE s.id=?1
           AND NOT EXISTS (SELECT 1 FROM main.unbound_asset_uris u WHERE u.sheet_id=s.id AND u.rev=c.rev)",
        params![new,derived(&new,"origin",old)],
    )?;
    Ok(SheetId(new))
}

// Wait for asset metadata before asking the normal checkpoint writer to
// reconcile embedded references and rebuild the current object/index rows.
pub(super) fn materialize(db: &Connection, id: &SheetId) -> Result<(), StoreError> {
    let sheet = load_sheet_from_conn(db, id)?;
    write_checkpoint(db, &sheet)
}
