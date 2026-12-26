//! Deterministic, commutative, idempotent P2P merge & atomic Plan B application.
//! Handles all 6 data domains, automatic conflict copies, edit-over-delete protection,
//! tombstone GC, and immediate Plan B GC so disk usage stays bounded (~1.0x).
use super::capture_sync::merge_capture_state;
use super::hlc::physical_now_ms;
use super::model::*;
use super::state::{
    SEED_DEMO_NOTE_ID, canonical_bytes, group_digest, has_blob, note_meta_digest, relation_digest,
    save_local_state, sha256_hex, sync_parent,
};
use sanxiu_store::file_library::{
    Attachment,
    fast::FastView,
    index::IndexUpdater,
};
use sanxiu_store::schema::StoreError;
use sanxiu_store::writer_queue::WriterStore;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::sync::Arc;
use sanxiu_core::{InlineObject, ObjectId, ObjectKind};

/// Compute the exact minimal list of blobs we need from `remote` before merging.
pub fn diff_missing_blobs(
    vault_root: &std::path::Path,
    local: &SyncManifest,
    remote: &SyncManifest,
) -> Vec<BlobRef> {
    let mut needed = BTreeSet::new();

    for (id, rn) in &remote.notes {
        // Skip notes already tombstoned with a strictly newer deletion HLC.
        if let Some(del_hlc) = local.tombstones.get(&format!("note:{id}"))
            && del_hlc >= &rn.content_hlc
        {
            continue;
        }
        let need_note = match local.notes.get(id) {
            None => true,
            Some(ln) => ln.content_sha256 != rn.content_sha256 && !ln.ancestry.contains(&short_hash(&rn.content_sha256)),
        };
        if need_note && !rn.blob_sha256.is_empty() {
            let bref = BlobRef {
                kind: BlobKind::Note,
                sha256: rn.blob_sha256.clone(),
                owner_id: id.clone(),
            };
            if !has_blob(vault_root, &bref) {
                needed.insert(bref);
            }
            for ah in &rn.asset_hashes {
                let abref = BlobRef {
                    kind: BlobKind::Asset,
                    sha256: ah.clone(),
                    owner_id: String::new(),
                };
                if !has_blob(vault_root, &abref) {
                    needed.insert(abref);
                }
            }
        }
    }

    for (vid, rh) in &remote.history {
        if !local.history.contains_key(vid) && !rh.blob_sha256.is_empty() {
            let bref = BlobRef {
                kind: BlobKind::History,
                sha256: rh.blob_sha256.clone(),
                owner_id: rh.sheet_id.clone(),
            };
            if !has_blob(vault_root, &bref) {
                needed.insert(bref);
            }
        }
    }

    for hash in remote.assets.keys() {
        let bref = BlobRef {
            kind: BlobKind::Asset,
            sha256: hash.clone(),
            owner_id: String::new(),
        };
        if !has_blob(vault_root, &bref) {
            needed.insert(bref);
        }
    }

    for hash in &remote.captures.blob_hashes {
        let bref = BlobRef {
            kind: BlobKind::CaptureBlob,
            sha256: hash.clone(),
            owner_id: String::new(),
        };
        if !has_blob(vault_root, &bref) {
            needed.insert(bref);
        }
    }

    needed.into_iter().collect()
}

/// Merge `remote` manifest + fetched `blobs` into the local vault atomically.
pub fn merge_and_apply(
    store: &WriterStore,
    local_state: &mut LocalSyncState,
    local_manifest: &SyncManifest,
    remote: &SyncManifest,
    blobs: &BTreeMap<String, Vec<u8>>,
) -> Result<ApplyResult, StoreError> {
    merge_and_apply_with_options(store, local_state, local_manifest, remote, blobs, false)
}

/// Merge `remote` manifest + fetched `blobs` into the local vault atomically.
/// When `adopting_remote` is true, this vault was pristine (empty or only the
/// unmodified first-launch welcome note `demo-m03`) and is joining an existing
/// remote library; any untouched local `demo-m03` is cleanly replaced or dropped
/// without conflicting or creating tombstones.
pub(crate) fn merge_and_apply_with_options(
    store: &WriterStore,
    local_state: &mut LocalSyncState,
    local_manifest: &SyncManifest,
    remote: &SyncManifest,
    blobs: &BTreeMap<String, Vec<u8>>,
    adopting_remote: bool,
) -> Result<ApplyResult, StoreError> {
    let vault = store.vault_root();
    let dev_id = local_state.device_id.clone();
    local_state.clock.observe(&remote.clock, &dev_id);

    let mut result = ApplyResult {
        peer_device_id: remote.device_id.clone(),
        peer_device_name: remote.device_name.clone(),
        blobs_received: blobs.len(),
        ..Default::default()
    };

    if !adopting_remote && local_manifest.summary_digest == remote.summary_digest {
        record_peer_watermark(local_state, &remote.device_id);
        prune_old_tombstones(local_state);
        save_local_state(vault, local_state)?;
        result.already_up_to_date = true;
        return Ok(result);
    }

    let local_snap = store.writer().snapshot()?;

    // Merge tombstones first (take latest HLC per key).
    for (k, r_hlc) in &remote.tombstones {
        match local_state.tombstones.get(k) {
            Some(l_hlc) if l_hlc >= r_hlc => {}
            _ => {
                local_state.tombstones.insert(k.clone(), r_hlc.clone());
            }
        }
    }

    // Track whether Plan B main store needs an atomic commit.
    let mut need_plan_b_commit = false;

    // Pre-check groups changes.
    let mut merged_groups: BTreeMap<String, GroupSyncEntry> = local_manifest.groups.clone();
    for (gid, rg) in &remote.groups {
        let take = match merged_groups.get(gid) {
            None => true,
            Some(lg) if rg.updated_hlc > lg.updated_hlc && rg != lg => true,
            _ => false,
        };
        if take {
            let node_json = json!({
                "space_id": rg.space_id,
                "parent_id": rg.parent_id,
                "kind": rg.kind,
                "name": rg.name,
                "manual_order": rg.manual_order,
                "sort_mode": rg.sort_mode,
                "archived": i64::from(rg.archived),
                "deleted": i64::from(rg.deleted),
            });
            merged_groups.insert(gid.clone(), rg.clone());
            local_state.groups.insert(gid.clone(), rg.updated_hlc.clone());
            local_state
                .group_digests
                .insert(gid.clone(), group_digest(&node_json));
            result.groups_changed = true;
            need_plan_b_commit = true;
        }
    }

    // Pre-check note decisions (fast-forward, metadata merge, conflict copy, delete/edit).
    enum NoteAction {
        TakeRemote {
            entry: NoteSyncEntry,
            doc: Value,
            meta_from_local: bool,
            merge_local_sha: Option<String>,
        },
        UpdateMetaOnly(NoteSyncEntry),
        ConflictCopy {
            winner_is_remote: bool,
            local_entry: Box<NoteSyncEntry>,
            remote_entry: Box<NoteSyncEntry>,
            remote_doc: Value,
            copy_id: String,
        },
        PurgeLocal,
    }

    let mut note_actions: BTreeMap<String, NoteAction> = BTreeMap::new();
    let all_note_ids: BTreeSet<String> = local_manifest
        .notes
        .keys()
        .chain(remote.notes.keys())
        .cloned()
        .collect();

    for id in all_note_ids {
        let l = local_manifest.notes.get(&id);
        let r = remote.notes.get(&id);
        let tomb = local_state.tombstones.get(&format!("note:{id}")).cloned();

        // When a pristine vault adopts a remote library, any untouched local `demo-m03`
        // welcome note must either take remote's version cleanly or be dropped without
        // creating conflict copies or tombstones.
        if adopting_remote && id == SEED_DEMO_NOTE_ID && l.is_some() {
            match r {
                Some(rn) => {
                    if let Some(raw) = blobs.get(&rn.blob_sha256) {
                        let doc: Value = serde_json::from_slice(raw)?;
                        note_actions.insert(
                            id.clone(),
                            NoteAction::TakeRemote {
                                entry: rn.clone(),
                                doc,
                                meta_from_local: false,
                                merge_local_sha: None,
                            },
                        );
                        result.notes_changed.push(id);
                        need_plan_b_commit = true;
                    }
                }
                None => {
                    note_actions.insert(id.clone(), NoteAction::PurgeLocal);
                    result.notes_changed.push(id);
                    need_plan_b_commit = true;
                }
            }
            continue;
        }

        match (l, r) {
            (None, Some(rn)) => {
                // Edit-wins-over-delete: if remote content is newer than tombstone, keep it!
                if let Some(ref th) = tomb
                    && th >= &rn.content_hlc
                {
                    continue;
                }
                let Some(raw) = blobs.get(&rn.blob_sha256) else {
                    continue;
                };
                let doc: Value = serde_json::from_slice(raw)?;
                local_state.tombstones.remove(&format!("note:{id}"));
                note_actions.insert(
                    id.clone(),
                    NoteAction::TakeRemote {
                        entry: rn.clone(),
                        doc,
                        meta_from_local: false,
                        merge_local_sha: None,
                    },
                );
                result.notes_changed.push(id);
                need_plan_b_commit = true;
            }
            (Some(ln), None) => {
                // Remote purged this note? Only purge locally if tombstone is strictly newer than local edits!
                if let Some(ref th) = tomb
                    && th > &ln.content_hlc
                    && th > &ln.meta_hlc
                {
                    note_actions.insert(id.clone(), NoteAction::PurgeLocal);
                    result.notes_changed.push(id);
                    need_plan_b_commit = true;
                }
            }
            (Some(ln), Some(rn)) => {
                if ln.content_sha256 == rn.content_sha256 {
                    // Same content; check if remote metadata is newer.
                    if rn.meta_hlc > ln.meta_hlc
                        && (rn.group_id != ln.group_id
                            || rn.manual_order != ln.manual_order
                            || rn.favorite != ln.favorite
                            || rn.material != ln.material
                            || rn.deleted != ln.deleted)
                    {
                        note_actions.insert(id.clone(), NoteAction::UpdateMetaOnly(rn.clone()));
                        result.notes_changed.push(id);
                        need_plan_b_commit = true;
                    }
                    continue;
                }

                // Content differs: check ancestry for fast-forward vs true conflict!
                let remote_is_newer_descendant =
                    rn.ancestry.contains(&short_hash(&ln.content_sha256));
                let local_is_newer_descendant =
                    ln.ancestry.contains(&short_hash(&rn.content_sha256));

                if local_is_newer_descendant && !remote_is_newer_descendant {
                    // Local is strictly ahead; still check orthogonal metadata LWW.
                    if rn.meta_hlc > ln.meta_hlc
                        && (rn.group_id != ln.group_id
                            || rn.favorite != ln.favorite
                            || rn.material != ln.material)
                    {
                        note_actions.insert(id.clone(), NoteAction::UpdateMetaOnly(rn.clone()));
                        result.notes_changed.push(id);
                        need_plan_b_commit = true;
                    }
                } else if remote_is_newer_descendant && !local_is_newer_descendant {
                    // Fast-forward to remote content!
                    let Some(raw) = blobs.get(&rn.blob_sha256) else {
                        continue;
                    };
                    let doc: Value = serde_json::from_slice(raw)?;
                    note_actions.insert(
                        id.clone(),
                        NoteAction::TakeRemote {
                            entry: rn.clone(),
                            doc,
                            meta_from_local: ln.meta_hlc > rn.meta_hlc,
                            merge_local_sha: Some(ln.content_sha256.clone()),
                        },
                    );
                    result.notes_changed.push(id);
                    need_plan_b_commit = true;
                } else {
                    // Disjoint hashes/ancestries: fetch remote doc and first check whether
                    // both sides actually have identical semantic body (e.g., same welcome
                    // note created at different timestamps, or same conflict copy with
                    // different provenance device labels). Never fork a conflict copy when
                    // the content itself is identical!
                    let Some(raw) = blobs.get(&rn.blob_sha256) else {
                        continue;
                    };
                    let doc: Value = serde_json::from_slice(raw)?;
                    let winner_is_remote = (rn.content_hlc.clone(), rn.content_sha256.clone())
                        > (ln.content_hlc.clone(), ln.content_sha256.clone());

                    let semantically_same = local_snap
                        .state()
                        .docs
                        .get(&id)
                        .is_some_and(|local_doc| docs_semantically_equal(local_doc, &doc));

                    if semantically_same {
                        if winner_is_remote {
                            note_actions.insert(
                                id.clone(),
                                NoteAction::TakeRemote {
                                    entry: rn.clone(),
                                    doc,
                                    meta_from_local: ln.meta_hlc > rn.meta_hlc,
                                    merge_local_sha: Some(ln.content_sha256.clone()),
                                },
                            );
                            result.notes_changed.push(id);
                            need_plan_b_commit = true;
                        } else {
                            if let Some(causal) = local_state.notes.get_mut(&id) {
                                causal.push_ancestry(&rn.content_sha256);
                                let lsha = causal.content_sha256.clone();
                                causal.push_ancestry(&lsha);
                            }
                            if rn.meta_hlc > ln.meta_hlc
                                && (rn.group_id != ln.group_id
                                    || rn.manual_order != ln.manual_order
                                    || rn.favorite != ln.favorite
                                    || rn.material != ln.material
                                    || rn.deleted != ln.deleted)
                            {
                                note_actions.insert(id.clone(), NoteAction::UpdateMetaOnly(rn.clone()));
                                result.notes_changed.push(id);
                                need_plan_b_commit = true;
                            }
                        }
                        continue;
                    }

                    // True concurrent edit on the same note! Deterministic conflict copy so
                    // BOTH peers converge to the exact same state and NEVER lose a single character.
                    let loser_sha = if winner_is_remote {
                        &ln.content_sha256
                    } else {
                        &rn.content_sha256
                    };
                    // Deterministic conflict copy ID so both machines create the exact same ID!
                    let copy_id = format!("{id}-conflict-{}", short_hash(loser_sha));
                    if !local_manifest.notes.contains_key(&copy_id) {
                        result.conflicts_created.push((id.clone(), copy_id.clone()));
                    }
                    note_actions.insert(
                        id.clone(),
                        NoteAction::ConflictCopy {
                            winner_is_remote,
                            local_entry: Box::new(ln.clone()),
                            remote_entry: Box::new(rn.clone()),
                            remote_doc: doc,
                            copy_id,
                        },
                    );
                    result.notes_changed.push(id);
                    need_plan_b_commit = true;
                }
            }
            (None, None) => {}
        }
    }
    // Release the shared reader lease before `apply_p2p_state` runs so
    // immediate post-sync `gc::automatic` can acquire the exclusive lock.
    drop(local_snap);

    // Check new history versions.
    let mut new_history: Vec<(HistorySyncEntry, Value)> = Vec::new();
    for (vid, rh) in &remote.history {
        if !local_manifest.history.contains_key(vid)
            && let Some(raw) = blobs.get(&rh.blob_sha256)
            && let Ok(doc) = serde_json::from_slice::<Value>(raw)
        {
            new_history.push((rh.clone(), doc));
            need_plan_b_commit = true;
        }
    }

    // Check relations tables with newer remote HLC.
    let mut updated_relations: BTreeMap<String, Value> = BTreeMap::new();
    for table in [
        "keywords",
        "sheet_keywords",
        "sheet_goals",
        "sheet_pins",
        "glue_members",
        "filters",
    ] {
        let l_hlc = local_manifest.relations_hlc.get(table);
        let r_hlc = remote.relations_hlc.get(table);
        if let Some(rh) = r_hlc
            && l_hlc.is_none_or(|lh| rh > lh)
            && local_manifest.relations.get(table) != remote.relations.get(table)
            && let Some(val) = remote.relations.get(table)
        {
            updated_relations.insert(table.to_owned(), val.clone());
            local_state.relations.insert(table.to_owned(), rh.clone());
            local_state
                .relations_digests
                .insert(table.to_owned(), relation_digest(val));
            result.relations_changed = true;
            need_plan_b_commit = true;
        }
    }

    // 1. Apply all Plan B note/group/relation/history/asset changes in ONE atomic commit!
    if need_plan_b_commit {
        let mut new_attachments = Vec::new();
        for (hash, ameta) in &remote.assets {
            if !local_manifest.assets.contains_key(hash)
                && let Some(bytes) = blobs.get(hash)
            {
                if sha256_hex(bytes) != *hash {
                    return Err(StoreError::IntegrityFailed(
                        "incoming asset sha256 mismatch".into(),
                    ));
                }
                new_attachments.push(Attachment {
                    name: ameta.original_name.clone(),
                    mime: ameta.mime.clone(),
                    bytes: bytes.clone(),
                    attached: false,
                });
            }
        }

        let peer_name = remote.device_name.clone();
        let remote_assets = remote.assets.clone();
        let remote_asset_refs = remote.asset_refs.clone();
        let remote_trash = remote.trash.clone();
        let mut created_conflict_copies: Vec<(String, super::hlc::Hlc, super::hlc::Hlc, String)> =
            Vec::new();
        let mut synced_note_ids: Vec<String> = Vec::new();

        store.writer().apply_p2p_state(|state, versions| {
            // 1a. Update directory nodes, guaranteeing unique positive `order_key` values even
            // when two peers concurrently created new groups offline.
            let mut used_group_keys: BTreeSet<i64> = BTreeSet::new();
            let mut next_group_key = merged_groups
                .values()
                .map(|g| g.order_key)
                .max()
                .unwrap_or(0)
                .max(0)
                + 1;
            let mut nodes_vec: Vec<Value> = merged_groups
                .values()
                .map(|g| {
                    let order_key = if g.order_key > 0 && used_group_keys.insert(g.order_key) {
                        g.order_key
                    } else {
                        while !used_group_keys.insert(next_group_key) {
                            next_group_key += 1;
                        }
                        let k = next_group_key;
                        next_group_key += 1;
                        k
                    };
                    json!({
                        "id": g.id,
                        "space_id": g.space_id,
                        "parent_id": g.parent_id,
                        "kind": g.kind,
                        "name": g.name,
                        "manual_order": g.manual_order,
                        "sort_mode": g.sort_mode,
                        "archived": i64::from(g.archived),
                        "deleted": i64::from(g.deleted),
                        "order_key": order_key,
                    })
                })
                .collect();
            nodes_vec.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
            state.directory["nodes"] = Value::Array(nodes_vec);

            // Ensure new remote assets are registered in `media["assets"]`.
            let existing_assets: BTreeSet<String> = state.media["assets"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|a| a["sha256"].as_str().map(str::to_owned))
                .collect();
            if let Some(arr) = state.media["assets"].as_array_mut() {
                for (hash, ameta) in &remote_assets {
                    if !existing_assets.contains(hash) && blobs.contains_key(hash) {
                        arr.push(json!({
                            "sha256": ameta.sha256,
                            "mime": ameta.mime,
                            "byte_len": ameta.byte_len,
                            "original_name": ameta.original_name,
                            "created_at": ameta.created_at,
                        }));
                    }
                }
                arr.sort_by(|a, b| a["sha256"].as_str().cmp(&b["sha256"].as_str()));
            }

            // 1b. Apply note actions.
            let mut next_order_key = state
                .notes
                .values()
                .filter_map(|r| r["order_key"].as_i64())
                .max()
                .unwrap_or(0)
                + 1;

            for (id, action) in note_actions {
                match action {
                    NoteAction::PurgeLocal => {
                        state.notes.remove(&id);
                        state.docs.remove(&id);
                        if let Some(t) = state.directory["trash"].as_array_mut() {
                            t.retain(|r| r["entity_id"].as_str() != Some(id.as_str()));
                        }
                        let mut removed_versions: BTreeSet<String> = BTreeSet::new();
                        state.history.retain(|h| {
                            if h["sheet_id"].as_str() == Some(id.as_str()) {
                                if let Some(vid) = h["id"].as_str() {
                                    removed_versions.insert(vid.to_owned());
                                }
                                false
                            } else {
                                true
                            }
                        });
                        for vid in &removed_versions {
                            versions.remove(vid);
                        }
                        if let Some(refs) = state.media["asset_refs"].as_array_mut() {
                            refs.retain(|r| {
                                let is_sheet_ref = r["owner_kind"] == "sheet"
                                    && r["owner_id"].as_str() == Some(id.as_str());
                                let is_hist_ref = r["owner_kind"] == "history"
                                    && r["owner_id"]
                                        .as_str()
                                        .is_some_and(|oid| removed_versions.contains(oid));
                                !is_sheet_ref && !is_hist_ref
                            });
                        }
                        for rel_table in ["sheet_keywords", "sheet_goals", "sheet_pins", "glue_members"] {
                            if let Some(arr) = state.relations[rel_table].as_array_mut() {
                                arr.retain(|r| r["sheet_id"].as_str() != Some(id.as_str()));
                            }
                        }
                        normalize_glue_members(&mut state.relations["glue_members"]);
                        for row in state.notes.values_mut() {
                            if row
                                .get("derived_from")
                                .and_then(|d| d["id"].as_str())
                                == Some(id.as_str())
                                && let Some(obj) = row.as_object_mut()
                            {
                                obj.remove("derived_from");
                            }
                        }
                        local_state.notes.remove(&id);
                    }
                    NoteAction::UpdateMetaOnly(rn) => {
                        let m_digest = if let Some(row) = state.notes.get_mut(&id) {
                            let safe_group = if merged_groups.contains_key(&rn.group_id) {
                                rn.group_id.clone()
                            } else {
                                "inbox".into()
                            };
                            row["group_id"] = json!(safe_group);
                            row["manual_order"] = json!(rn.manual_order);
                            row["favorite"] = json!(i64::from(rn.favorite));
                            row["material"] = json!(i64::from(rn.material));
                            row["deleted"] = json!(i64::from(rn.deleted));
                            row["updated_at"] = json!(rn.updated_at);
                            Some(super::state::sha256_hex(
                                serde_json::to_vec(&json!({
                                    "group_id": row["group_id"],
                                    "manual_order": row["manual_order"],
                                    "favorite": row["favorite"],
                                    "material": row["material"],
                                    "deleted": row["deleted"],
                                }))
                                .unwrap_or_default(),
                            ))
                        } else {
                            None
                        };
                        if let Some(m_digest) = m_digest {
                            sync_trash_entry(state, &id, rn.deleted, &remote_trash);
                            if let Some(causal) = local_state.notes.get_mut(&id) {
                                causal.meta_hlc = rn.meta_hlc.clone();
                                causal.meta_digest = m_digest;
                            }
                        }
                    }
                    NoteAction::TakeRemote {
                        entry: rn,
                        mut doc,
                        meta_from_local,
                        merge_local_sha,
                    } => {
                        let existing_row = state.notes.get(&id).cloned();
                        let safe_group = if meta_from_local {
                            existing_row
                                .as_ref()
                                .and_then(|r| r["group_id"].as_str())
                                .unwrap_or("inbox")
                                .to_owned()
                        } else if merged_groups.contains_key(&rn.group_id) {
                            rn.group_id.clone()
                        } else {
                            "inbox".into()
                        };
                        let manual_order = if meta_from_local {
                            existing_row
                                .as_ref()
                                .and_then(|r| r["manual_order"].as_i64())
                                .unwrap_or(rn.manual_order)
                        } else {
                            rn.manual_order
                        };
                        let favorite = if meta_from_local {
                            existing_row
                                .as_ref()
                                .map(|r| r["favorite"] == 1)
                                .unwrap_or(rn.favorite)
                        } else {
                            rn.favorite
                        };
                        let material = if meta_from_local {
                            existing_row
                                .as_ref()
                                .map(|r| r["material"] == 1)
                                .unwrap_or(rn.material)
                        } else {
                            rn.material
                        };
                        let deleted = if meta_from_local {
                            existing_row
                                .as_ref()
                                .map(|r| r["deleted"] != 0)
                                .unwrap_or(rn.deleted)
                        } else {
                            rn.deleted
                        };
                        // Preserve remote's exact `head_rev` and `created_at` so `doc["content_sha256"]`
                        // matches the remote peer bit-for-bit and never triggers a phantom HLC tick!
                        let cur_rev = rn.head_rev;
                        doc["revision"] = json!(cur_rev);
                        doc["created_at"] = json!(rn.created_at);
                        prune_incompatible_derived_from(state, &id, rn.created_at, cur_rev);
                        let order_key = existing_row
                            .as_ref()
                            .and_then(|r| r["order_key"].as_i64())
                            .unwrap_or_else(|| {
                                let k = next_order_key;
                                next_order_key += 1;
                                k
                            });
                        let mut row = json!({
                            "id": id,
                            "group_id": safe_group,
                            "manual_order": manual_order,
                            "markup": rn.markup,
                            "material": i64::from(material),
                            "favorite": i64::from(favorite),
                            "created_at": rn.created_at,
                            "updated_at": rn.updated_at,
                            "head_rev": cur_rev,
                            "deleted": i64::from(deleted),
                            "order_key": order_key,
                            "file": null,
                        });
                        if let Some(ref df) = rn.derived_from {
                            row["derived_from"] = df.clone();
                        }
                        let m_digest = note_meta_digest(&row);
                        state.notes.insert(id.clone(), row);
                        state.docs.insert(id.clone(), Arc::new(doc));
                        sync_trash_entry(state, &id, deleted, &remote_trash);
                        merge_sheet_asset_refs(state, &id, &remote_asset_refs);

                        let meta_hlc = if meta_from_local {
                            local_manifest
                                .notes
                                .get(&id)
                                .map(|ln| ln.meta_hlc.clone())
                                .unwrap_or_else(|| rn.meta_hlc.clone())
                        } else {
                            rn.meta_hlc.clone()
                        };
                        let mut causal = NoteCausal {
                            content_sha256: rn.content_sha256.clone(),
                            content_hlc: rn.content_hlc.clone(),
                            meta_hlc,
                            ancestry: rn.ancestry.clone(),
                            meta_digest: m_digest,
                        };
                        if let Some(prev_sha) = merge_local_sha {
                            causal.push_ancestry(&prev_sha);
                        }
                        causal.push_ancestry(&rn.content_sha256);
                        local_state.notes.insert(id.clone(), causal);
                        synced_note_ids.push(id.clone());
                    }
                    NoteAction::ConflictCopy {
                        winner_is_remote,
                        local_entry: ln,
                        remote_entry: rn,
                        mut remote_doc,
                        copy_id,
                    } => {
                        let loser_entry = if winner_is_remote { &ln } else { &rn };
                        let copy_group = if merged_groups.contains_key(&loser_entry.group_id) {
                            loser_entry.group_id.clone()
                        } else {
                            "inbox".into()
                        };
                        let loser_doc_raw = if winner_is_remote {
                            state.docs.get(&id).map(|d| (**d).clone())
                        } else {
                            Some(remote_doc.clone())
                        };
                        let loser_source_device = if winner_is_remote {
                            local_state.device_name.clone()
                        } else {
                            peer_name.clone()
                        };

                        // If winner is remote, replace primary note with remote's exact
                        // revision & created_at so BOTH peers converge bit-for-bit on the
                        // exact same `content_sha256` without any phantom HLC bump.
                        if winner_is_remote {
                            let cur_rev = rn.head_rev;
                            remote_doc["revision"] = json!(cur_rev);
                            remote_doc["created_at"] = json!(rn.created_at);
                            prune_incompatible_derived_from(state, &id, rn.created_at, cur_rev);
                            let winner_group = if merged_groups.contains_key(&rn.group_id) {
                                rn.group_id.clone()
                            } else {
                                "inbox".into()
                            };
                            let take_remote_meta = rn.meta_hlc >= ln.meta_hlc;
                            if let Some(row) = state.notes.get_mut(&id) {
                                if take_remote_meta {
                                    row["group_id"] = json!(winner_group);
                                    row["manual_order"] = json!(rn.manual_order);
                                    row["favorite"] = json!(i64::from(rn.favorite));
                                    row["material"] = json!(i64::from(rn.material));
                                }
                                row["head_rev"] = json!(cur_rev);
                                row["created_at"] = json!(rn.created_at);
                                row["updated_at"] = json!(rn.updated_at);
                                row["deleted"] = json!(0);
                                row["file"] = Value::Null;
                            }
                            sync_trash_entry(state, &id, false, &remote_trash);
                            state.docs.insert(id.clone(), Arc::new(remote_doc));
                            merge_sheet_asset_refs(state, &id, &remote_asset_refs);
                            let m_digest = state
                                .notes
                                .get(&id)
                                .map(note_meta_digest)
                                .unwrap_or_default();
                            let mut causal = NoteCausal {
                                content_sha256: rn.content_sha256.clone(),
                                content_hlc: rn.content_hlc.clone(),
                                meta_hlc: if take_remote_meta {
                                    rn.meta_hlc.clone()
                                } else {
                                    ln.meta_hlc.clone()
                                },
                                ancestry: rn.ancestry.clone(),
                                meta_digest: m_digest,
                            };
                            causal.push_ancestry(&ln.content_sha256);
                            causal.push_ancestry(&rn.content_sha256);
                            local_state.notes.insert(id.clone(), causal);
                            synced_note_ids.push(id.clone());
                        } else if let Some(causal) = local_state.notes.get_mut(&id) {
                            // Local wins: include remote sha in ancestry so future syncs don't re-conflict!
                            causal.push_ancestry(&rn.content_sha256);
                            let lsha = causal.content_sha256.clone();
                            causal.push_ancestry(&lsha);
                        }

                        // Create 100% symmetric deterministic conflict copy using `loser_entry`
                        // (identical on both peers!) if not already present.
                        if !state.notes.contains_key(&copy_id)
                            && let Some(mut copy_doc) = loser_doc_raw
                        {
                            let mut objects: Vec<InlineObject> =
                                serde_json::from_value(copy_doc["objects"].clone())
                                    .unwrap_or_default();
                            remap_objects_deterministic(&copy_id, &mut objects);
                            let orig_src = copy_doc["source"]
                                .as_str()
                                .unwrap_or_default()
                                .to_owned();
                            let banner = format!(
                                "<!-- 冲突副本 · 来自 {} -->\n",
                                loser_source_device
                            );
                            let new_src = if orig_src.starts_with("<!-- 冲突副本") {
                                orig_src
                            } else {
                                // Shift object ranges by banner length so all inline objects stay valid!
                                shift_objects(&mut objects, banner.len());
                                format!("{banner}{orig_src}")
                            };
                            copy_doc["id"] = json!(copy_id);
                            copy_doc["revision"] = json!(0);
                            copy_doc["created_at"] = json!(loser_entry.created_at);
                            copy_doc["source"] = json!(new_src);
                            copy_doc["objects"] = serde_json::to_value(&objects)?;
                            copy_doc["links"] = json!(
                                sanxiu_store::note_links::collect(&new_src, &objects)
                                    .iter()
                                    .map(|l| l.uri())
                                    .collect::<Vec<_>>()
                            );
                            let k = next_order_key;
                            next_order_key += 1;
                            let copy_row = json!({
                                "id": copy_id,
                                "group_id": copy_group,
                                "manual_order": loser_entry.manual_order + 1,
                                "markup": "xl-v1",
                                "material": 0,
                                "favorite": 0,
                                "created_at": loser_entry.created_at,
                                "updated_at": loser_entry.updated_at,
                                "head_rev": 0,
                                "deleted": 0,
                                "order_key": k,
                                "file": null,
                            });
                            let copy_meta_digest = note_meta_digest(&copy_row);
                            state.notes.insert(copy_id.clone(), copy_row);
                            state.docs.insert(copy_id.clone(), Arc::new(copy_doc));
                            // Re-bind copy's assets cleanly.
                            let bound: BTreeSet<String> = serde_json::from_value(
                                state.docs[&copy_id]["bound"].clone(),
                            )
                            .unwrap_or_default();
                            let _ = sanxiu_store::file_library::set_bindings_pub(
                                state,
                                &copy_id,
                                &bound,
                                &BTreeSet::new(),
                            );
                            created_conflict_copies.push((
                                copy_id,
                                loser_entry.content_hlc.clone(),
                                loser_entry.meta_hlc.clone(),
                                copy_meta_digest,
                            ));
                        }
                    }
                }
            }

            // 1c. Merge history versions.
            let mut next_h_key = state
                .history
                .iter()
                .filter_map(|h| h["order_key"].as_i64())
                .max()
                .unwrap_or(0)
                + 1;
            for (h, doc) in new_history {
                if state.notes.contains_key(&h.sheet_id) && !versions.contains_key(&h.id) {
                    let k = next_h_key;
                    next_h_key += 1;
                    state.history.push(json!({
                        "id": h.id,
                        "sheet_id": h.sheet_id,
                        "label": h.label,
                        "rev": h.rev,
                        "created_at": h.created_at,
                        "order_key": k,
                        "file": null,
                    }));
                    versions.insert(h.id, Arc::new(doc));
                }
            }

            // 1d. Merge updated relations tables (filtering out references to missing sheets/groups).
            let live_sheets: BTreeSet<String> = state.notes.keys().cloned().collect();
            for (table, val) in updated_relations {
                if let Some(arr) = val.as_array() {
                    let filtered: Vec<Value> = arr
                        .iter()
                        .filter(|r| {
                            r.get("sheet_id")
                                .and_then(Value::as_str)
                                .is_none_or(|sid| live_sheets.contains(sid))
                        })
                        .cloned()
                        .collect();
                    state.relations[table] = Value::Array(filtered);
                }
            }
            normalize_glue_members(&mut state.relations["glue_members"]);

            // Sort tables canonically to pass operations::validate.
            sort_array(&mut state.directory["trash"], "entity_id");
            for (name, key) in [
                ("keywords", "id"),
                ("sheet_keywords", "sheet_id"),
                ("sheet_goals", "sheet_id"),
                ("sheet_pins", "sheet_id"),
                ("glue_members", "chain_id"),
                ("filters", "id"),
            ] {
                sort_array(&mut state.relations[name], key);
            }

            // Ensure every note's bindings are valid against current media assets.
            let all_ids: Vec<String> = state.notes.keys().cloned().collect();
            let valid_assets: BTreeSet<String> = state.media["assets"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|a| a["sha256"].as_str().map(str::to_owned))
                .collect();
            for nid in all_ids {
                if let Some(doc) = state.docs.get(&nid) {
                    let bound: BTreeSet<String> =
                        serde_json::from_value::<Vec<String>>(doc["bound"].clone())
                            .unwrap_or_default()
                            .into_iter()
                            .filter(|h| valid_assets.contains(h))
                            .collect();
                    let attachments: BTreeSet<String> = state.media["asset_refs"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|r| {
                            r["owner_kind"] == "sheet"
                                && r["owner_id"].as_str() == Some(nid.as_str())
                                && r["role"] == "attachment"
                        })
                        .filter_map(|r| r["sha256"].as_str())
                        .filter(|h| valid_assets.contains(*h) && bound.contains(*h))
                        .map(str::to_owned)
                        .collect();
                    let _ = sanxiu_store::file_library::set_bindings_pub(
                        state,
                        &nid,
                        &bound,
                        &attachments,
                    );
                }
            }

            Ok(new_attachments)
        })?;

        // Catch up local disposable `cache/index.sqlite` immediately!
        if let Ok(view) = FastView::open(vault)
            && let Ok(mut updater) = IndexUpdater::open_or_create(&view)
        {
            let _ = updater.catch_up(&view);
        }
        let post_snap = store.writer().snapshot()?;
        // Ensure newly created conflict copies get deterministic causal records matching
        // their committed disk checksums, so neither peer invents fresh conflicting HLCs
        // on the next `build_manifest`.
        for (copy_id, content_hlc, meta_hlc, meta_digest) in created_conflict_copies {
            if let Some(doc) = post_snap.state().docs.get(&copy_id)
                && let Some(actual_sha) = doc["content_sha256"].as_str()
            {
                let mut causal = NoteCausal {
                    content_sha256: actual_sha.to_owned(),
                    content_hlc,
                    meta_hlc,
                    ancestry: Vec::new(),
                    meta_digest,
                };
                causal.push_ancestry(actual_sha);
                local_state.notes.insert(copy_id, causal);
            }
        }
        // Keep synced primary notes' stored `content_sha256` aligned with disk so
        // `build_manifest` never mistakes a merged doc for a brand-new local edit.
        for nid in synced_note_ids {
            if let (Some(causal), Some(doc)) = (
                local_state.notes.get_mut(&nid),
                post_snap.state().docs.get(&nid),
            ) && let Some(actual_sha) = doc["content_sha256"].as_str()
                && causal.content_sha256 != actual_sha
            {
                causal.content_sha256 = actual_sha.to_owned();
                causal.push_ancestry(actual_sha);
            }
        }
        local_state.last_seen_seq = post_snap.seq();
    }

    // 2. Merge `capture-v1` logical records + blobs.
    if merge_capture_state(vault, &remote.captures, blobs)? {
        result.captures_changed = true;
    }

    // 3. Merge `preferences.json` field-level LWW.
    let mut prefs_changed = false;
    for (k, rp) in &remote.prefs {
        match local_state.prefs.get(k) {
            Some(lp) if lp.hlc >= rp.hlc => {}
            _ => {
                if local_state.prefs.get(k).is_none_or(|lp| lp.value != rp.value) {
                    prefs_changed = true;
                }
                local_state.prefs.insert(k.clone(), rp.clone());
            }
        }
    }
    if prefs_changed {
        let mut obj = Map::new();
        for (k, p) in &local_state.prefs {
            obj.insert(k.clone(), p.value.clone());
        }
        let bytes = serde_json::to_vec_pretty(&Value::Object(obj))?;
        let prefs_path = sanxiu_store::preferences::WriterPreferences::file_path(vault);
        let mut tmp = tempfile::Builder::new()
            .prefix(".preferences-")
            .tempfile_in(vault)?;
        tmp.write_all(&bytes)?;
        tmp.as_file().sync_all()?;
        tmp.persist(&prefs_path).map_err(|e| e.error)?;
        sync_parent(&prefs_path);
        local_state.last_prefs_sha = sha256_hex(&bytes);
        result.prefs_changed = true;
    }

    // 4. Check whether remote `relay` (active note / cursor / scroll / layout) is strictly newer!
    if let Some(ref r_relay) = remote.relay {
        let is_newer = match &local_state.relay {
            None => true,
            Some(l_relay) => r_relay.hlc > l_relay.hlc && r_relay.device_id != local_state.device_id,
        };
        if is_newer {
            local_state.relay = Some(r_relay.clone());
            result.relay_update = Some(r_relay.clone());
        }
    }

    // 5. Update peer watermark & prune expired tombstones (>30d and seen by all known peers).
    record_peer_watermark(local_state, &remote.device_id);
    prune_old_tombstones(local_state);
    save_local_state(vault, local_state)?;

    Ok(result)
}

fn deterministic_object_id(conflict_note_id: &str, old_id: &str) -> ObjectId {
    let hex = sha256_hex(format!("{conflict_note_id}:{old_id}"));
    ObjectId(format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32],
    ))
}

fn remap_objects_deterministic(conflict_note_id: &str, objects: &mut [InlineObject]) {
    for obj in objects {
        obj.id = deterministic_object_id(conflict_note_id, &obj.id.0);
        match &mut obj.kind {
            ObjectKind::Annotation { note } => {
                remap_objects_deterministic(conflict_note_id, &mut note.objects);
            }
            ObjectKind::Footnote { body } => {
                remap_objects_deterministic(conflict_note_id, &mut body.objects);
            }
            _ => {}
        }
    }
}

/// Ensure every glue chain has at least 2 members with contiguous `seq` `0..len`.
fn normalize_glue_members(val: &mut Value) {
    let Some(arr) = val.as_array_mut() else {
        return;
    };
    let mut by_chain: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for item in arr.drain(..) {
        if let Some(cid) = item["chain_id"].as_str() {
            by_chain.entry(cid.to_owned()).or_default().push(item);
        }
    }
    for (_, mut members) in by_chain {
        if members.len() < 2 {
            continue;
        }
        members.sort_by_key(|m| m["seq"].as_i64().unwrap_or(0));
        for (idx, m) in members.iter_mut().enumerate() {
            m["seq"] = json!(idx as i64);
        }
        arr.extend(members);
    }
}

fn shift_objects(objects: &mut [InlineObject], delta: usize) {
    for obj in objects {
        obj.start.0 += delta;
        obj.end.0 += delta;
    }
}

fn strip_object_ids(objects: &mut [InlineObject]) {
    for obj in objects {
        obj.id = ObjectId(String::new());
        match &mut obj.kind {
            ObjectKind::Annotation { note } => strip_object_ids(&mut note.objects),
            ObjectKind::Footnote { body } => strip_object_ids(&mut body.objects),
            _ => {}
        }
    }
}

/// Compare two note documents for semantic content equality (ignoring `created_at`,
/// `revision`, `id`, inline object UUIDs, and a leading `<!-- 冲突副本 · 来自 ... -->\n`
/// provenance banner). Prevents identical welcome notes or identical conflict copies
/// arriving via different peers from ever spawning redundant conflict copies.
fn docs_semantically_equal(a: &Value, b: &Value) -> bool {
    let normalize = |doc: &Value| -> Option<Vec<u8>> {
        let mut src = doc["source"].as_str()?.to_owned();
        let mut objects: Vec<InlineObject> =
            serde_json::from_value(doc["objects"].clone()).unwrap_or_default();
        if src.starts_with("<!-- 冲突副本")
            && let Some(idx) = src.find("-->\n")
        {
            let strip_len = idx + "-->\n".len();
            if objects
                .iter()
                .all(|o| o.start.0 >= strip_len && o.end.0 >= strip_len)
            {
                src = src[strip_len..].to_owned();
                for obj in &mut objects {
                    obj.start.0 -= strip_len;
                    obj.end.0 -= strip_len;
                }
            }
        }
        strip_object_ids(&mut objects);
        let payload = json!({
            "markup": doc["markup"],
            "source": src,
            "objects": serde_json::to_value(&objects).ok()?,
            "bound": doc["bound"],
        });
        canonical_bytes(&payload).ok()
    };
    match (normalize(a), normalize(b)) {
        (Some(na), Some(nb)) => na == nb,
        _ => false,
    }
}

/// Clear any stale `derived_from` pointer on other notes that would violate
/// `operations::validate` after `id`'s `created_at` or `head_rev` is replaced by sync.
fn prune_incompatible_derived_from(
    state: &mut sanxiu_store::file_library::State,
    id: &str,
    new_created_at: i64,
    new_head_rev: u64,
) {
    for row in state.notes.values_mut() {
        let incompatible = row.get("derived_from").is_some_and(|df| {
            df["id"].as_str() == Some(id)
                && (df["created_at"].as_i64() != Some(new_created_at)
                    || (df["kind"].as_str() != Some("restore_version_copy")
                        && df["revision"].as_u64().is_some_and(|r| r > new_head_rev)))
        });
        if incompatible && let Some(obj) = row.as_object_mut() {
            obj.remove("derived_from");
        }
    }
}

fn sync_trash_entry(
    state: &mut sanxiu_store::file_library::State,
    id: &str,
    deleted: bool,
    remote_trash: &[Value],
) {
    let Some(arr) = state.directory["trash"].as_array_mut() else {
        return;
    };
    arr.retain(|r| r["entity_id"].as_str() != Some(id));
    if deleted {
        if let Some(entry) = remote_trash.iter().find(|r| r["entity_id"].as_str() == Some(id)) {
            arr.push(entry.clone());
        } else {
            let now_s = sanxiu_store::writer_queue::now_unix_secs();
            arr.push(json!({
                "entity_id": id,
                "entity_kind": "sheet",
                "original_parent_id": "inbox",
                "original_order": 0,
                "batch_id": format!("p2p-{now_s}"),
                "deleted_at": now_s,
            }));
        }
    }
}

fn merge_sheet_asset_refs(
    state: &mut sanxiu_store::file_library::State,
    sheet_id: &str,
    remote_refs: &[Value],
) {
    let Some(arr) = state.media["asset_refs"].as_array_mut() else {
        return;
    };
    let existing: BTreeSet<(String, String)> = arr
        .iter()
        .filter(|r| r["owner_kind"] == "sheet" && r["owner_id"].as_str() == Some(sheet_id))
        .filter_map(|r| {
            Some((
                r["role"].as_str()?.to_owned(),
                r["sha256"].as_str()?.to_owned(),
            ))
        })
        .collect();
    for r in remote_refs {
        if r["owner_kind"] == "sheet"
            && r["owner_id"].as_str() == Some(sheet_id)
            && let (Some(role), Some(sha)) = (r["role"].as_str(), r["sha256"].as_str())
            && !existing.contains(&(role.to_owned(), sha.to_owned()))
        {
            arr.push(r.clone());
        }
    }
}

fn sort_array(val: &mut Value, key: &str) {
    if let Some(arr) = val.as_array_mut() {
        arr.sort_by(|a, b| a[key].as_str().cmp(&b[key].as_str()));
    }
}

fn record_peer_watermark(local: &mut LocalSyncState, peer_device_id: &str) {
    let now_ms = physical_now_ms();
    local
        .peer_watermarks
        .insert(peer_device_id.to_owned(), now_ms);
    for peer in &mut local.peers {
        if peer.last_peer_device_id.as_deref() == Some(peer_device_id) {
            peer.last_sync_ms = now_ms;
        }
    }
}

/// Automatically prune tombstones older than 30 days once all known peers have synced past them.
fn prune_old_tombstones(local: &mut LocalSyncState) {
    if local.tombstones.is_empty() || local.peer_watermarks.is_empty() {
        return;
    }
    let now_ms = physical_now_ms();
    let cutoff = now_ms.saturating_sub(TOMBSTONE_RETENTION_MS);
    let min_peer = local
        .peer_watermarks
        .values()
        .copied()
        .min()
        .unwrap_or(0);
    let safe_cutoff = cutoff.min(min_peer);
    local.tombstones.retain(|_, hlc| hlc.wall_ms > safe_cutoff);
}
