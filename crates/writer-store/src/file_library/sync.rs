//! B05: Independent multi-device sync protocol, local file repository,
//! device bindings, safe publish/receive, three-way merge, conflict resolution,
//! tombstone/baseline protection, and legacy rollback drills.
pub mod binding;
pub mod engine;
pub mod repo;

use super::{
    Result, Snapshot,
    format::{canonical, checksum, digest},
    invalid,
    model::{number, rows, string},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub const REMOTE_FORMAT_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteNoteRef {
    pub id: String,
    pub group_id: String,
    pub head_rev: u64,
    pub created_at: i64,
    pub updated_at: i64,
    pub manual_order: i64,
    pub order_key: i64,
    pub favorite: bool,
    pub material: bool,
    pub deleted: bool,
    pub blob_sha256: String,
    pub byte_len: u64,
    pub content_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteHistoryRef {
    pub id: String,
    pub sheet_id: String,
    pub name: String,
    pub rev: u64,
    pub created_at: i64,
    pub blob_sha256: String,
    pub byte_len: u64,
    pub content_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteAssetRef {
    pub sha256: String,
    pub byte_len: u64,
    pub original_name: String,
    pub mime: String,
    pub created_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tombstone {
    pub entity_id: String,
    pub entity_kind: String, // "sheet" | "group"
    pub deleted_at: i64,
    pub deleted_by_version: String,
}

/// B05.01: Independent canonical remote version manifest.
/// Contains ZERO local receipts, workspace state, editor drafts, credentials,
/// capture-v1 data, or disposable index tables.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteVersion {
    pub format: u32,
    pub kind: String,
    pub required: Vec<String>,
    pub library_id: String,
    pub version_id: String,
    pub parents: Vec<String>,
    pub logical_sha256: String,
    pub created_at: i64,
    pub origin_device: String,
    pub notes: BTreeMap<String, RemoteNoteRef>,
    pub tombstones: BTreeMap<String, Tombstone>,
    pub history: Vec<RemoteHistoryRef>,
    pub directory: Value,
    pub relations: Value,
    pub media: Value,
    pub assets: BTreeMap<String, RemoteAssetRef>,
}

/// Extracted payload ready to upload to a repository: the canonical version
/// manifest plus content-addressed blobs (`sha256 -> bytes`) for notes,
/// history versions, and assets.
#[derive(Clone, Debug)]
pub struct StagedVersion {
    pub version: RemoteVersion,
    pub blobs: BTreeMap<String, Vec<u8>>,
}

impl RemoteVersion {
    /// Compute the layout-, bucket-, path-, and index-independent canonical
    /// logical digest of this version's user data.
    pub fn compute_logical_sha256(&self) -> Result<String> {
        let mut payload = json!({
            "notes": self.notes.values().map(|n| json!({
                "id": n.id,
                "group_id": n.group_id,
                "head_rev": n.head_rev,
                "created_at": n.created_at,
                "updated_at": n.updated_at,
                "manual_order": n.manual_order,
                "order_key": n.order_key,
                "favorite": n.favorite,
                "material": n.material,
                "deleted": n.deleted,
                "content_sha256": n.content_sha256,
            })).collect::<Vec<_>>(),
            "tombstones": self.tombstones,
            "history": self.history.iter().map(|h| json!({
                "id": h.id,
                "sheet_id": h.sheet_id,
                "name": h.name,
                "rev": h.rev,
                "created_at": h.created_at,
                "content_sha256": h.content_sha256,
            })).collect::<Vec<_>>(),
            "directory": self.directory,
            "relations": self.relations,
            "media": self.media,
        });
        checksum(&mut payload)
    }

    /// Compute the deterministic content-addressed `version_id` from parents,
    /// library_id, logical_sha256, and normalized metadata.
    pub fn compute_version_id(&self) -> Result<String> {
        let mut v = json!({
            "format": self.format,
            "kind": self.kind,
            "library_id": self.library_id,
            "parents": self.parents,
            "logical_sha256": self.logical_sha256,
            "created_at": self.created_at,
            "origin_device": self.origin_device,
            "tombstones": self.tombstones,
        });
        checksum(&mut v)
    }

    pub fn validate(&self) -> Result<()> {
        if self.format != REMOTE_FORMAT_VERSION
            || self.kind != "sanxiu-remote-version"
            || !self.required.is_empty()
        {
            return Err(invalid("unsupported remote version format or required capability"));
        }
        if uuid::Uuid::parse_str(&self.library_id).map_or(true, |u| u.is_nil()) {
            return Err(invalid("invalid remote library_id"));
        }
        if self.compute_logical_sha256()? != self.logical_sha256 {
            return Err(invalid("remote version logical_sha256 mismatch"));
        }
        if self.compute_version_id()? != self.version_id {
            return Err(invalid("remote version_id mismatch"));
        }
        Ok(())
    }
}

/// Build a canonical `StagedVersion` directly from a pinned local `Snapshot`,
/// carrying ONLY syncable user content (never local receipts, workspace state,
/// drafts, credentials, capture-v1, or disposable index).
pub fn stage_from_snapshot(
    snap: &Snapshot,
    library_id: &str,
    parents: Vec<String>,
    prior_tombstones: &BTreeMap<String, Tombstone>,
    origin_device: &str,
    created_at: i64,
) -> Result<StagedVersion> {
    let state = snap.state();
    let mut blobs = BTreeMap::new();
    let mut notes = BTreeMap::new();

    for (id, row) in &state.notes {
        let doc = state
            .docs
            .get(id)
            .ok_or_else(|| invalid("missing note document in snapshot"))?;
        let mut doc_val = (**doc).clone();
        let content_sha = string(&doc_val["content_sha256"])?.to_owned();
        let bytes = canonical(&mut doc_val)?;
        let blob_sha = digest(&bytes);
        let byte_len = bytes.len() as u64;
        blobs.insert(blob_sha.clone(), bytes);
        notes.insert(
            id.clone(),
            RemoteNoteRef {
                id: id.clone(),
                group_id: string(&row["group_id"])?.to_owned(),
                head_rev: number(&row["head_rev"])?,
                created_at: row["created_at"].as_i64().unwrap_or(0),
                updated_at: row["updated_at"].as_i64().unwrap_or(0),
                manual_order: row["manual_order"].as_i64().unwrap_or(0),
                order_key: row["order_key"].as_i64().unwrap_or(0),
                favorite: row["favorite"] == 1,
                material: row["material"] == 1,
                deleted: row["deleted"] != 0,
                blob_sha256: blob_sha,
                byte_len,
                content_sha256: content_sha,
            },
        );
    }

    // Carry forward prior tombstones (so offline devices cannot resurrect
    // purged notes) and record any newly deleted/trashed notes.
    let mut tombstones = prior_tombstones.clone();
    for (id, n) in &notes {
        if n.deleted {
            tombstones.entry(id.clone()).or_insert_with(|| Tombstone {
                entity_id: id.clone(),
                entity_kind: "sheet".into(),
                deleted_at: n.updated_at.max(created_at),
                deleted_by_version: String::new(),
            });
        } else {
            // Explicitly restored note clears tombstone.
            tombstones.remove(id);
        }
    }

    let mut history = Vec::new();
    for hrow in &state.history {
        let hid = string(&hrow["id"])?.to_owned();
        let file_ref = &hrow["file"];
        let sha = string(&file_ref["sha256"])?.to_owned();
        let byte_len = number(&file_ref["byte_len"])?;
        history.push(RemoteHistoryRef {
            id: hid,
            sheet_id: string(&hrow["sheet_id"])?.to_owned(),
            name: hrow["name"].as_str().unwrap_or("").to_owned(),
            rev: number(&hrow["rev"])?,
            created_at: hrow["created_at"].as_i64().unwrap_or(0),
            blob_sha256: sha.clone(),
            byte_len,
            content_sha256: sha,
        });
    }

    let mut assets = BTreeMap::new();
    for arow in rows(&state.media["assets"])? {
        let sha = string(&arow["sha256"])?.to_owned();
        let byte_len = number(&arow["byte_len"])?;
        let data = snap.asset(&sha)?;
        if data.len() as u64 != byte_len || digest(&data) != sha {
            return Err(invalid("asset digest mismatch while staging remote version"));
        }
        blobs.insert(sha.clone(), data);
        assets.insert(
            sha.clone(),
            RemoteAssetRef {
                sha256: sha,
                byte_len,
                original_name: arow["original_name"].as_str().unwrap_or("").to_owned(),
                mime: string(&arow["mime"])?.to_owned(),
                created_at: arow["created_at"].as_i64().unwrap_or(0),
            },
        );
    }

    let mut version = RemoteVersion {
        format: REMOTE_FORMAT_VERSION,
        kind: "sanxiu-remote-version".into(),
        required: vec![],
        library_id: library_id.to_owned(),
        version_id: String::new(),
        parents,
        logical_sha256: String::new(),
        created_at,
        origin_device: origin_device.to_owned(),
        notes,
        tombstones,
        history,
        directory: state.directory.clone(),
        relations: state.relations.clone(),
        media: state.media.clone(),
        assets,
    };
    version.logical_sha256 = version.compute_logical_sha256()?;
    version.version_id = version.compute_version_id()?;
    Ok(StagedVersion { version, blobs })
}
