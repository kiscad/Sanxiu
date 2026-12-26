//! Local causal state persistence (`local/p2p_sync.json`), live vault observation,
//! `SyncManifest` generation, and content-addressed blob lookup.
use super::capture_sync::{export_capture_state, read_capture_blob};
use super::hlc::Hlc;
use super::model::*;
use sanxiu_store::library::{LibraryRepository, derive_clean_title_and_preview};
use sanxiu_store::schema::StoreError;
use sanxiu_store::writer_queue::WriterStore;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use sanxiu_core::NoteId;

pub const SYNC_STATE_REL: &str = "local/p2p_sync.json";
pub const P2P_FORMAT_VERSION: u32 = 2;
const LEGACY_DEMO_NOTE_ID: &str = "demo-m03";
const LEGACY_DEMO_NOTE_SOURCE: &str = "# 合上书，我还记得什么？\n## 先试着讲一遍\n主动回忆(fn)时，我才发现，有些概念读着很熟，自己却讲不清楚。\n\n## 给自己出一道题\n> 如果要教朋友一个刚学会的概念，我会举什么例子？\n\n- 合上资料，用自己的话解释一次。\n- 对照原文，补上刚才漏掉的条件。\n- 明天换个例子，再试一次。";

fn state_has_only_default_inbox(st: &sanxiu_store::file_library::State) -> bool {
    let nodes = st.directory["nodes"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    nodes.iter().all(|n| {
        n["id"].as_str() == Some("inbox")
            && n["name"].as_str() == Some("Inbox")
            && n["deleted"] == 0
            && n["archived"] == 0
    })
}

fn state_has_empty_relations(st: &sanxiu_store::file_library::State) -> bool {
    [
        "keywords",
        "sheet_keywords",
        "sheet_goals",
        "sheet_pins",
        "glue_members",
        "filters",
    ]
    .iter()
    .all(|t| st.relations[*t].as_array().is_none_or(Vec::is_empty))
}

pub(crate) fn state_is_empty(st: &sanxiu_store::file_library::State) -> bool {
    st.notes.is_empty()
        && st.history.is_empty()
        && st.media["assets"].as_array().is_none_or(Vec::is_empty)
        && state_has_only_default_inbox(st)
        && state_has_empty_relations(st)
}

/// Returns `true` when the vault has no user data yet (completely empty).
pub fn vault_is_pristine_for_adoption(store: &WriterStore, manifest: &SyncManifest) -> bool {
    if !manifest.notes.is_empty()
        || !manifest.history.is_empty()
        || !manifest.captures.is_empty()
        || !manifest.assets.is_empty()
    {
        return false;
    }
    store
        .writer()
        .snapshot()
        .ok()
        .is_some_and(|snap| state_is_empty(snap.state()))
}

/// Safely purge any legacy chained `demo-m03-conflict-*` copies whose body
/// (after stripping the leading conflict provenance banner) matches the old
/// untouched welcome note text. Never touches any user-edited note.
pub fn purge_legacy_demo_conflicts(store: &WriterStore) -> Result<usize, StoreError> {
    if store.is_read_only() {
        return Ok(0);
    }
    store.flush()?;
    let snap = store.writer().snapshot()?;
    let st = snap.state();
    let prefix = format!("{LEGACY_DEMO_NOTE_ID}-conflict-");
    let mut zombie_ids: Vec<String> = Vec::new();
    for id in st.notes.keys() {
        if !id.starts_with(&prefix) {
            continue;
        }
        let Some(doc) = st.docs.get(id) else {
            continue;
        };
        let Some(mut src) = doc["source"].as_str() else {
            continue;
        };
        while src.starts_with("<!-- 冲突副本") {
            let Some((_, rest)) = src.split_once("-->\n") else {
                break;
            };
            src = rest;
        }
        if src == LEGACY_DEMO_NOTE_SOURCE {
            zombie_ids.push(id.clone());
        }
    }
    drop(snap);

    if zombie_ids.is_empty() {
        return Ok(0);
    }

    let count = zombie_ids.len();
    let zombie_set: BTreeSet<String> = zombie_ids.iter().cloned().collect();
    store.writer().apply_p2p_state(|state, versions| {
        for id in &zombie_ids {
            state.notes.remove(id);
            state.docs.remove(id);
        }
        if let Some(t) = state.directory["trash"].as_array_mut() {
            t.retain(|r| {
                r["entity_id"]
                    .as_str()
                    .is_none_or(|eid| !zombie_set.contains(eid))
            });
        }
        let mut removed_versions: BTreeSet<String> = BTreeSet::new();
        state.history.retain(|h| {
            if h["sheet_id"]
                .as_str()
                .is_some_and(|sid| zombie_set.contains(sid))
            {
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
                    && r["owner_id"]
                        .as_str()
                        .is_some_and(|oid| zombie_set.contains(oid));
                let is_hist_ref = r["owner_kind"] == "history"
                    && r["owner_id"]
                        .as_str()
                        .is_some_and(|oid| removed_versions.contains(oid));
                !is_sheet_ref && !is_hist_ref
            });
        }
        for rel_table in ["sheet_keywords", "sheet_goals", "sheet_pins", "glue_members"] {
            if let Some(arr) = state.relations[rel_table].as_array_mut() {
                arr.retain(|r| {
                    r["sheet_id"]
                        .as_str()
                        .is_none_or(|sid| !zombie_set.contains(sid))
                });
            }
        }
        Ok(Vec::new())
    })?;

    // Clean up local sync state & record tombstones so peers purge them too.
    let vault = store.vault_root();
    let mut local = load_local_state(vault)?;
    let dev_id = local.device_id.clone();
    for id in &zombie_ids {
        let t = local.clock.tick(&dev_id);
        local.tombstones.insert(format!("note:{id}"), t);
        local.notes.remove(id);
    }
    save_local_state(vault, &local)?;

    if let Ok(view) = sanxiu_store::file_library::fast::FastView::open(vault)
        && let Ok(mut updater) = sanxiu_store::file_library::index::IndexUpdater::open_or_create(&view)
    {
        let _ = updater.catch_up(&view);
    }
    let _ = store.compact_now();
    Ok(count)
}

/// Atomically update ONLY user-editable sync settings (`device_name`, `listen_port`,
/// `auto_sync`, `peers`) on disk without clobbering causal state
/// (`notes`, `groups`, `tombstones`, `clock`, `synced_library_id`, `peer_watermarks`).
pub fn save_user_config(
    vault_root: &Path,
    config: &LocalSyncState,
) -> Result<LocalSyncState, StoreError> {
    let mut disk = load_local_state(vault_root)?;
    disk.device_name = config.device_name.clone();
    disk.listen_port = config.listen_port;
    disk.auto_sync = config.auto_sync;
    let existing_by_addr: BTreeMap<String, PeerConfig> = disk
        .peers
        .iter()
        .map(|p| (super::transport::normalize_peer_addr(&p.address), p.clone()))
        .collect();
    disk.peers = config
        .peers
        .iter()
        .map(|p| {
            let mut merged = p.clone();
            let norm = super::transport::normalize_peer_addr(&p.address);
            if let Some(prev) = existing_by_addr.get(&norm) {
                if prev.last_sync_ms > merged.last_sync_ms {
                    merged.last_sync_ms = prev.last_sync_ms;
                }
                if merged.last_peer_device_id.is_none() {
                    merged.last_peer_device_id = prev.last_peer_device_id.clone();
                }
            }
            merged
        })
        .collect();
    save_local_state(vault_root, &disk)?;
    Ok(disk)
}

pub fn sha256_hex(bytes: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub fn sync_state_path(vault_root: &Path) -> PathBuf {
    vault_root.join(SYNC_STATE_REL)
}

/// Load `<vault>/local/p2p_sync.json`, creating a default config if missing.
pub fn load_local_state(vault_root: &Path) -> Result<LocalSyncState, StoreError> {
    let path = sync_state_path(vault_root);
    if !path.is_file() {
        return Ok(LocalSyncState::default());
    }
    let raw = fs::read(&path)?;
    Ok(serde_json::from_slice(&raw)?)
}

/// Atomically persist `<vault>/local/p2p_sync.json` (private 0o600 temp + sync + rename).
pub fn save_local_state(vault_root: &Path, state: &LocalSyncState) -> Result<(), StoreError> {
    let dir = vault_root.join("local");
    if !dir.is_dir() {
        sanxiu_store::profile::create_private_dir(&dir)?;
    }
    let bytes = serde_json::to_vec(state)?;
    let mut tmp = tempfile::Builder::new()
        .prefix(".p2p-")
        .tempfile_in(&dir)?;
    tmp.write_all(&bytes)?;
    tmp.as_file().sync_all()?;
    let target = dir.join("p2p_sync.json");
    tmp.persist(&target).map_err(|e| e.error)?;
    sync_parent(&target);
    Ok(())
}

pub(super) fn group_digest(node: &Value) -> String {
    let v = json!({
        "space_id": node["space_id"],
        "parent_id": node["parent_id"],
        "kind": node["kind"],
        "name": node["name"],
        "manual_order": node["manual_order"],
        "sort_mode": node["sort_mode"],
        "archived": node["archived"],
        "deleted": node["deleted"],
    });
    sha256_hex(serde_json::to_vec(&v).unwrap_or_default())
}

pub(super) fn relation_digest(val: &Value) -> String {
    canonical_bytes(val).map(sha256_hex).unwrap_or_default()
}

pub(super) fn note_meta_digest(row: &Value) -> String {
    let v = json!({
        "group_id": row["group_id"],
        "manual_order": row["manual_order"],
        "favorite": row["favorite"],
        "material": row["material"],
        "deleted": row["deleted"],
    });
    sha256_hex(serde_json::to_vec(&v).unwrap_or_default())
}

pub(super) fn canonical_bytes(val: &Value) -> Result<Vec<u8>, StoreError> {
    let mut v = val.clone();
    v.sort_all_objects();
    Ok(serde_json::to_vec(&v)?)
}

/// Scan the current vault (`WriterStore` + `preferences.json` + `local/workspace.json` +
/// `capture-v1`), advance local HLC timestamps for any newly modified local entities,
/// persist `local/p2p_sync.json`, and return a complete `SyncManifest`.
pub fn build_manifest(store: &WriterStore) -> Result<(LocalSyncState, SyncManifest), StoreError> {
    store.flush()?;
    let vault = store.vault_root();
    let mut local = load_local_state(vault)?;
    let snap = store.writer().snapshot()?;
    let st = snap.state();
    let seq = snap.seq();
    let dev_id = local.device_id.clone();

    let mut state_dirty = !sync_state_path(vault).is_file();

    // 1. Observe notes & detect local content/metadata/delete changes.
    let current_note_ids: BTreeSet<String> = st.notes.keys().cloned().collect();
    let mut notes_map = BTreeMap::new();

    // Detect purged notes -> record tombstone.
    let removed_notes: Vec<String> = local
        .notes
        .keys()
        .filter(|id| !current_note_ids.contains(*id))
        .cloned()
        .collect();
    for id in removed_notes {
        let t = local.clock.tick(&dev_id);
        local.tombstones.insert(format!("note:{id}"), t);
        local.notes.remove(&id);
        state_dirty = true;
    }

    // Build asset refs index per sheet.
    let mut sheet_assets: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for r in st.media["asset_refs"].as_array().into_iter().flatten() {
        if r["owner_kind"] == "sheet"
            && let (Some(oid), Some(h)) = (r["owner_id"].as_str(), r["sha256"].as_str())
        {
            sheet_assets
                .entry(oid.to_owned())
                .or_default()
                .push(h.to_owned());
        }
    }

    for (id, row) in &st.notes {
        let doc = st
            .docs
            .get(id)
            .ok_or_else(|| StoreError::IntegrityFailed(format!("missing doc for {id}")))?;
        let content_sha = doc["content_sha256"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let blob_sha = row["file"]["sha256"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let byte_len = row["file"]["byte_len"].as_u64().unwrap_or(0);
        let m_digest = note_meta_digest(row);

        let entry = if let Some(existing) = local.notes.get_mut(id) {
            if existing.vv.is_empty() {
                existing.bump_vv(&dev_id);
                state_dirty = true;
            }
            if existing.content_sha256 != content_sha {
                let t = local.clock.tick(&dev_id);
                existing.content_sha256 = content_sha.clone();
                existing.content_hlc = t.clone();
                existing.meta_hlc = t;
                existing.meta_digest = m_digest;
                existing.bump_vv(&dev_id);
                state_dirty = true;
            } else if existing.meta_digest != m_digest {
                let t = local.clock.tick(&dev_id);
                existing.meta_hlc = t;
                existing.meta_digest = m_digest;
                state_dirty = true;
            }
            existing.clone()
        } else {
            let t = local.clock.tick(&dev_id);
            let mut causal = NoteCausal {
                content_sha256: content_sha.clone(),
                content_hlc: t.clone(),
                meta_hlc: t,
                vv: VersionVector::new(),
                meta_digest: m_digest,
            };
            causal.bump_vv(&dev_id);
            local.notes.insert(id.clone(), causal.clone());
            // Clear any older tombstone if this note was freshly recreated locally.
            local.tombstones.remove(&format!("note:{id}"));
            state_dirty = true;
            causal
        };

        let mut a_hashes = sheet_assets.remove(id).unwrap_or_default();
        a_hashes.sort();
        a_hashes.dedup();

        notes_map.insert(
            id.clone(),
            NoteSyncEntry {
                id: id.clone(),
                group_id: row["group_id"].as_str().unwrap_or("inbox").to_owned(),
                manual_order: row["manual_order"].as_i64().unwrap_or(0),
                order_key: row["order_key"].as_i64().unwrap_or(1),
                markup: row["markup"].as_str().unwrap_or("xl-v1").to_owned(),
                favorite: row["favorite"] == 1,
                material: row["material"] == 1,
                deleted: row["deleted"] != 0,
                created_at: row["created_at"].as_i64().unwrap_or(0),
                updated_at: row["updated_at"].as_i64().unwrap_or(0),
                head_rev: row["head_rev"].as_u64().unwrap_or(0),
                derived_from: row.get("derived_from").cloned(),
                content_sha256: content_sha,
                blob_sha256: blob_sha,
                byte_len,
                content_hlc: entry.content_hlc,
                meta_hlc: entry.meta_hlc,
                vv: entry.vv,
                asset_hashes: a_hashes,
            },
        );
    }

    // 2. Observe groups (tick HLC only when a group's synced fields actually change).
    let mut groups_map = BTreeMap::new();
    let seq_changed = seq != local.last_seen_seq;
    let current_group_ids: BTreeSet<String> = st.directory["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n["id"].as_str().map(str::to_owned))
        .collect();
    let removed_groups: Vec<String> = local
        .groups
        .keys()
        .filter(|gid| *gid != "inbox" && !current_group_ids.contains(*gid))
        .cloned()
        .collect();
    for gid in removed_groups {
        let t = local.clock.tick(&dev_id);
        local.tombstones.insert(format!("group:{gid}"), t);
        local.groups.remove(&gid);
        local.group_digests.remove(&gid);
        state_dirty = true;
    }
    for node in st.directory["nodes"].as_array().into_iter().flatten() {
        let Some(gid) = node["id"].as_str() else { continue };
        let gd = group_digest(node);
        let hlc = match (local.groups.get(gid), local.group_digests.get(gid)) {
            (Some(h), Some(prev)) if prev == &gd => h.clone(),
            (None, _) if gid == "inbox" && node["deleted"] == 0 && node["archived"] == 0 => {
                // Untouched built-in Inbox on a fresh vault starts at Hlc::zero() so any real customization wins.
                let t = Hlc::zero();
                local.groups.insert(gid.to_owned(), t.clone());
                local.group_digests.insert(gid.to_owned(), gd);
                state_dirty = true;
                t
            }
            _ => {
                let t = local.clock.tick(&dev_id);
                local.groups.insert(gid.to_owned(), t.clone());
                local.group_digests.insert(gid.to_owned(), gd);
                state_dirty = true;
                t
            }
        };
        groups_map.insert(
            gid.to_owned(),
            GroupSyncEntry {
                id: gid.to_owned(),
                space_id: node["space_id"].as_str().unwrap_or("notes").to_owned(),
                parent_id: node["parent_id"].as_str().map(str::to_owned),
                kind: node["kind"].as_str().unwrap_or("group").to_owned(),
                name: node["name"].as_str().unwrap_or("Group").to_owned(),
                manual_order: node["manual_order"].as_i64().unwrap_or(0),
                sort_mode: node["sort_mode"].as_str().unwrap_or("manual").to_owned(),
                archived: node["archived"] != 0,
                deleted: node["deleted"] != 0,
                order_key: node["order_key"].as_i64().unwrap_or(1),
                updated_hlc: hlc,
            },
        );
    }

    // 3. Observe relations tables HLC (tick only when a table's canonical JSON actually changes;
    // untouched empty tables on a fresh vault stay at Hlc::zero() so real tags/pins/filters win).
    for table in [
        "keywords",
        "sheet_keywords",
        "sheet_goals",
        "sheet_pins",
        "glue_members",
        "filters",
    ] {
        let val = &st.relations[table];
        let rd = relation_digest(val);
        let is_empty = val.as_array().is_some_and(Vec::is_empty);
        let prev_digest = local.relations_digests.get(table);
        if prev_digest.is_none() && is_empty {
            local.relations.entry(table.to_owned()).or_insert_with(Hlc::zero);
            local.relations_digests.insert(table.to_owned(), rd);
            state_dirty = true;
        } else if !local.relations.contains_key(table) || prev_digest != Some(&rd) {
            let t = local.clock.tick(&dev_id);
            local.relations.insert(table.to_owned(), t);
            local.relations_digests.insert(table.to_owned(), rd);
            state_dirty = true;
        }
    }

    // 4. Observe history versions & assets.
    let mut history_map = BTreeMap::new();
    for h in &st.history {
        let Some(id) = h["id"].as_str() else { continue };
        history_map.insert(
            id.to_owned(),
            HistorySyncEntry {
                id: id.to_owned(),
                sheet_id: h["sheet_id"].as_str().unwrap_or_default().to_owned(),
                label: h["label"].as_str().unwrap_or_default().to_owned(),
                rev: h["rev"].as_u64().unwrap_or(0),
                created_at: h["created_at"].as_i64().unwrap_or(0),
                order_key: h["order_key"].as_i64().unwrap_or(1),
                blob_sha256: h["file"]["sha256"].as_str().unwrap_or_default().to_owned(),
                byte_len: h["file"]["byte_len"].as_u64().unwrap_or(0),
            },
        );
    }

    let mut assets_map = BTreeMap::new();
    for a in st.media["assets"].as_array().into_iter().flatten() {
        let Some(sha) = a["sha256"].as_str() else { continue };
        assets_map.insert(
            sha.to_owned(),
            AssetSyncEntry {
                sha256: sha.to_owned(),
                mime: a["mime"]
                    .as_str()
                    .unwrap_or("application/octet-stream")
                    .to_owned(),
                byte_len: a["byte_len"].as_u64().unwrap_or(0),
                original_name: a["original_name"].as_str().unwrap_or(sha).to_owned(),
                created_at: a["created_at"].as_i64().unwrap_or(0),
            },
        );
    }

    // 5. Observe preferences file (`preferences.json` or `preferences.dev.json`) field-level LWW.
    let prefs_path = sanxiu_store::preferences::WriterPreferences::file_path(vault);
    if prefs_path.is_file() {
        let raw = fs::read(&prefs_path)?;
        let sha = sha256_hex(&raw);
        if sha != local.last_prefs_sha {
            let defaults = serde_json::to_value(sanxiu_store::preferences::WriterPreferences::default())
                .ok()
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default();
            if let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(&raw) {
                for (k, v) in map {
                    let prev = local.prefs.get(&k);
                    if prev.is_none() && defaults.get(&k) == Some(&v) {
                        // Untouched default preference starts at Hlc::zero() so explicit edits on peers win.
                        local.prefs.insert(
                            k,
                            PrefFieldState {
                                hlc: Hlc::zero(),
                                value: v,
                            },
                        );
                    } else if prev.is_none_or(|p| p.value != v) {
                        let t = local.clock.tick(&dev_id);
                        local.prefs.insert(k, PrefFieldState { hlc: t, value: v });
                    }
                }
            }
            local.last_prefs_sha = sha;
            state_dirty = true;
        }
    }

    // 6. Observe `local/workspace.json` relay state.
    let ws_path = vault.join("local/workspace.json");
    if ws_path.is_file() && !state_is_empty(st) {
        let raw = fs::read(&ws_path)?;
        let sha = sha256_hex(&raw);
        if sha != local.last_workspace_sha {
            let repo = LibraryRepository::read_only(store.db_path());
            if let Ok((ws, extras)) = repo.load_workspace_with_extras() {
                let (active_content_id, active_title) = ws
                    .active_sheet_id
                    .as_ref()
                    .and_then(|sid| snap.load(&sid.0).ok())
                    .map(|sheet| {
                        let (title, _) = derive_clean_title_and_preview(&sheet);
                        (Some(sheet.content_id()), title)
                    })
                    .unwrap_or((None, String::new()));
                let same_as_current = local.relay.as_ref().is_some_and(|r| {
                    r.workspace == ws
                        && r.extras == extras
                        && r.active_content_id == active_content_id
                        && r.active_title == active_title
                });
                if !same_as_current {
                    let t = local.clock.tick(&dev_id);
                    local.relay = Some(RelayState {
                        hlc: t,
                        device_id: dev_id.clone(),
                        device_name: local.device_name.clone(),
                        workspace: ws,
                        extras,
                        active_content_id,
                        active_title,
                    });
                }
            }
            local.last_workspace_sha = sha;
            state_dirty = true;
        }
    }

    // 7. Export `capture-v1` logical state.
    let captures = export_capture_state(vault)?;
    let cap_digest = sha256_hex(serde_json::to_vec(&captures)?);
    if cap_digest != local.last_capture_digest {
        local.last_capture_digest = cap_digest;
        state_dirty = true;
    }

    if seq_changed {
        local.last_seen_seq = seq;
        state_dirty = true;
    }

    if state_dirty {
        save_local_state(vault, &local)?;
    }

    let spaces = st.directory["spaces"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let trash = st.directory["trash"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let asset_refs = st.media["asset_refs"]
        .as_array()
        .cloned()
        .unwrap_or_default();

    let mut manifest = SyncManifest {
        format: P2P_FORMAT_VERSION,
        library_id: local
            .synced_library_id
            .clone()
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| snap.library_id().to_owned()),
        device_id: local.device_id.clone(),
        device_name: local.device_name.clone(),
        clock: local.clock.clone(),
        spaces,
        groups: groups_map,
        trash,
        notes: notes_map,
        history: history_map,
        relations: st.relations.clone(),
        relations_hlc: local.relations.clone(),
        assets: assets_map,
        asset_refs,
        captures,
        prefs: local.prefs.clone(),
        relay: local.relay.clone(),
        tombstones: local.tombstones.clone(),
        summary_digest: String::new(),
    };
    manifest.summary_digest = compute_summary_digest(&manifest)?;
    Ok((local, manifest))
}

/// Device-independent digest of all synced data so `HELLO` can short-circuit in < 5ms
/// whenever two peers are already identical!
pub fn compute_summary_digest(m: &SyncManifest) -> Result<String, StoreError> {
    let mut prefs_vals = Map::new();
    for (k, p) in &m.prefs {
        prefs_vals.insert(k.clone(), p.value.clone());
    }
    let payload = json!({
        "groups": m.groups.iter().map(|(k, g)| (k, json!({
            "space_id": g.space_id, "parent_id": g.parent_id, "kind": g.kind,
            "name": g.name, "manual_order": g.manual_order, "sort_mode": g.sort_mode,
            "archived": g.archived, "deleted": g.deleted,
        }))).collect::<BTreeMap<_, _>>(),
        "notes": m.notes.iter().map(|(k, n)| (k, json!({
            "group_id": n.group_id, "manual_order": n.manual_order,
            "favorite": n.favorite, "material": n.material, "deleted": n.deleted,
            "content_sha256": n.content_sha256,
        }))).collect::<BTreeMap<_, _>>(),
        "history": m.history.keys().collect::<Vec<_>>(),
        "relations": m.relations,
        "assets": m.assets.keys().collect::<Vec<_>>(),
        "captures": json!({
            "sources": m.captures.sources.iter().map(|s| json!({
                "id": s["id"],
                "identity": s["identity"],
                "title": s["title"],
                "archived": s["archived"],
                "trashed": s["trashed"],
                "state": s["state"],
                "reading": s["reading"],
                "block": s["block"],
                "pos": s["pos"],
            })).collect::<Vec<_>>(),
            "revisions": m.captures.revisions,
            "events": m.captures.events,
            "retired": m.captures.retired,
            "event_history": m.captures.event_history,
            "images": m.captures.images,
            "projects": m.captures.projects,
            "related": m.captures.related,
            "anchors": m.captures.anchors,
            "blob_hashes": m.captures.blob_hashes,
        }),
        "prefs": Value::Object(prefs_vals),
        "relay": m.relay.as_ref().map(|r| json!({
            "hlc": r.hlc,
            "ws": r.workspace,
        })),
        "tombstones": m.tombstones.keys().collect::<Vec<_>>(),
    });
    Ok(sha256_hex(canonical_bytes(&payload)?))
}

/// Read any requested content-addressed blob directly from the live Plan B vault.
pub fn read_blob(vault_root: &Path, bref: &BlobRef) -> Result<Vec<u8>, StoreError> {
    if !sanxiu_store::assets::valid_hash(&bref.sha256) {
        return Err(StoreError::IntegrityFailed("invalid blob sha256".into()));
    }
    match bref.kind {
        BlobKind::Asset => {
            let path = vault_root
                .join("assets")
                .join(&bref.sha256[..2])
                .join(&bref.sha256);
            let data = fs::read(&path)?;
            if sha256_hex(&data) != bref.sha256 {
                return Err(StoreError::IntegrityFailed("asset blob checksum mismatch".into()));
            }
            Ok(data)
        }
        BlobKind::CaptureBlob => read_capture_blob(vault_root, &bref.sha256),
        BlobKind::Note | BlobKind::History => {
            let section = if bref.kind == BlobKind::Note {
                "notes"
            } else {
                "history"
            };
            let bucket = sha256_hex(&bref.owner_id)[..2].to_owned();
            let path = vault_root
                .join(section)
                .join(&bucket)
                .join(format!("{}.note.json", bref.sha256));
            let data = fs::read(&path)?;
            if sha256_hex(&data) != bref.sha256 {
                return Err(StoreError::IntegrityFailed("note blob checksum mismatch".into()));
            }
            Ok(data)
        }
    }
}

/// Check if a blob already exists locally with matching SHA-256 (avoids re-transferring!).
pub fn has_blob(vault_root: &Path, bref: &BlobRef) -> bool {
    if !sanxiu_store::assets::valid_hash(&bref.sha256) {
        return false;
    }
    match bref.kind {
        BlobKind::Asset => vault_root
            .join("assets")
            .join(&bref.sha256[..2])
            .join(&bref.sha256)
            .is_file(),
        BlobKind::CaptureBlob => vault_root
            .join("capture-v1/blobs")
            .join(&bref.sha256[..2])
            .join(&bref.sha256)
            .is_file(),
        BlobKind::Note => {
            let bucket = sha256_hex(&bref.owner_id)[..2].to_owned();
            vault_root
                .join("notes")
                .join(bucket)
                .join(format!("{}.note.json", bref.sha256))
                .is_file()
        }
        BlobKind::History => {
            let bucket = sha256_hex(&bref.owner_id)[..2].to_owned();
            vault_root
                .join("history")
                .join(bucket)
                .join(format!("{}.note.json", bref.sha256))
                .is_file()
        }
    }
}

/// Record a local workspace update into `local/p2p_sync.json` immediately (used when the user
/// switches notes or moves the caret so the latest handoff position is always fresh).
/// No-ops when the vault is a pristine first-launch seed or when the relay state is unchanged,
/// avoiding unnecessary HLC ticks and preserving `<5ms` up-to-date heartbeat short-circuits.
pub fn update_local_relay(
    store: &WriterStore,
    workspace: &sanxiu_store::library::WorkspaceState,
    extras: Option<&sanxiu_store::library::WorkspaceExtras>,
) -> Result<(), StoreError> {
    if let Ok(snap) = store.writer().snapshot()
        && state_is_empty(snap.state())
    {
        return Ok(());
    }
    let vault = store.vault_root();
    let mut local = load_local_state(vault)?;
    let dev_id = local.device_id.clone();
    let (active_content_id, active_title) = workspace
        .active_sheet_id
        .as_ref()
        .and_then(|sid| store.load_sheet(sid).ok())
        .map(|sheet| {
            let (title, _) = derive_clean_title_and_preview(&sheet);
            (Some(sheet.content_id()), title)
        })
        .unwrap_or((None, String::new()));
    let extras_owned = extras.cloned();
    if let Some(ref cur) = local.relay
        && cur.workspace == *workspace
        && cur.extras == extras_owned
        && cur.active_content_id == active_content_id
        && cur.active_title == active_title
    {
        return Ok(());
    }
    let t = local.clock.tick(&dev_id);
    local.relay = Some(RelayState {
        hlc: t,
        device_id: dev_id,
        device_name: local.device_name.clone(),
        workspace: workspace.clone(),
        extras: extras_owned,
        active_content_id,
        active_title,
    });
    if let Ok(raw) = fs::read(vault.join("local/workspace.json")) {
        local.last_workspace_sha = sha256_hex(&raw);
    }
    save_local_state(vault, &local)
}

/// Helper to read a `NoteId` title safely for status banners.
pub fn sheet_title(store: &WriterStore, id: &NoteId) -> String {
    store
        .load_sheet(id)
        .ok()
        .map(|s| derive_clean_title_and_preview(&s).0)
        .unwrap_or_else(|| id.0.clone())
}

/// Ensure a freshly initialized empty vault adopts the peer's `library_id` on first join.
pub fn is_empty_fresh_vault(store: &WriterStore) -> bool {
    store
        .writer()
        .snapshot()
        .ok()
        .is_some_and(|s| state_is_empty(s.state()))
}

/// Sync local directory fd for durability after atomic writes.
pub(super) fn sync_parent(path: &Path) {
    if let Some(p) = path.parent() {
        let _ = File::open(p).and_then(|f| f.sync_all());
    }
}
