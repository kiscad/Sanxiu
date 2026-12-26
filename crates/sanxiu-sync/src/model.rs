//! P2P sync data model covering all 6 Sanxiu data domains:
//! 1. Notes (originals + causal ancestry)
//! 2. Directory & relations (groups, tags, pins, goals, filters, glue chains, tombstones)
//! 3. Named history versions & content-addressed assets
//! 4. Web captures (`capture-v1` logical records + blobs)
//! 5. Preferences (`preferences.json` field-level LWW)
//! 6. Handoff / relay workspace state (`local/workspace.json`)
use super::hlc::Hlc;
use sanxiu_store::library::{WorkspaceExtras, WorkspaceState};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub const DEFAULT_PORT: u16 = 47321;
/// Prune tombstones older than 30 days once every configured peer has synced past them.
pub const TOMBSTONE_RETENTION_MS: u64 = 30 * 24 * 3600 * 1000;

/// Per-note causal version vector: `device_id -> monotonic edit counter`.
pub type VersionVector = BTreeMap<String, u64>;

/// Returns `true` when `a` dominates `b` (every entry in `b` is `<=` the entry in `a`).
pub fn vv_dominates(a: &VersionVector, b: &VersionVector) -> bool {
    b.iter()
        .all(|(dev, &vb)| a.get(dev).copied().unwrap_or(0) >= vb)
}

/// Returns `true` when `a` is strictly causally ahead of `b`.
pub fn vv_strictly_ahead(a: &VersionVector, b: &VersionVector) -> bool {
    vv_dominates(a, b) && !vv_dominates(b, a)
}

/// Element-wise maximum of two version vectors.
pub fn vv_merge(a: &VersionVector, b: &VersionVector) -> VersionVector {
    let mut out = a.clone();
    for (dev, &vb) in b {
        let entry = out.entry(dev.clone()).or_insert(0);
        if vb > *entry {
            *entry = vb;
        }
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerConfig {
    /// Hostname or IP:port (e.g. "mac-mini:47321" or "100.64.0.5:47321").
    pub address: String,
    /// Human-friendly device label (e.g. "Mac mini", "Omarchy").
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub last_sync_ms: u64,
    #[serde(default)]
    pub last_peer_device_id: Option<String>,
}

fn default_true() -> bool {
    true
}

/// Device-local P2P sync configuration & causal metadata stored at `<vault>/local/p2p_sync.json`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalSyncState {
    pub device_id: String,
    pub device_name: String,
    pub listen_port: u16,
    pub auto_sync: bool,
    pub peers: Vec<PeerConfig>,
    pub clock: Hlc,
    /// Per-note causal metadata: note_id -> NoteCausal.
    pub notes: BTreeMap<String, NoteCausal>,
    /// Per-group causal HLC.
    pub groups: BTreeMap<String, Hlc>,
    /// Last observed canonical digest per group (only tick HLC when content actually changes).
    #[serde(default)]
    pub group_digests: BTreeMap<String, String>,
    /// Per-table relations HLC (keywords, sheet_keywords, sheet_goals, sheet_pins, glue_members, filters).
    pub relations: BTreeMap<String, Hlc>,
    /// Last observed canonical digest per relations table.
    #[serde(default)]
    pub relations_digests: BTreeMap<String, String>,
    /// Field-level HLC + last seen value for `preferences.json`.
    pub prefs: BTreeMap<String, PrefFieldState>,
    /// Last known relay / workspace state with its HLC.
    pub relay: Option<RelayState>,
    /// Tombstones: `"note:<id>"` | `"group:<id>"` -> deletion HLC.
    pub tombstones: BTreeMap<String, Hlc>,
    /// Last synced wall_ms per known peer device_id (for safe tombstone GC).
    pub peer_watermarks: BTreeMap<String, u64>,
    /// Last seen local `FORMAT` / `CURRENT` sequence so we know when local notes changed.
    pub last_seen_seq: u64,
    /// Last seen local `preferences.json` sha256.
    pub last_prefs_sha: String,
    /// Last seen local `workspace.json` sha256.
    pub last_workspace_sha: String,
    /// Last seen local `capture-v1` digest.
    pub last_capture_digest: String,
    /// Adopted `library_id` when a freshly initialized empty vault joins an existing peer's vault.
    #[serde(default)]
    pub synced_library_id: Option<String>,
}

impl Default for LocalSyncState {
    fn default() -> Self {
        let host = default_device_name();
        let dev_id = format!(
            "{}-{}",
            host.chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
                .take(12)
                .collect::<String>()
                .to_lowercase(),
            &uuid::Uuid::new_v4().to_string()[..6]
        );
        Self {
            device_id: dev_id,
            device_name: host,
            listen_port: DEFAULT_PORT,
            auto_sync: true,
            peers: Vec::new(),
            clock: Hlc::zero(),
            notes: BTreeMap::new(),
            groups: BTreeMap::new(),
            group_digests: BTreeMap::new(),
            relations: BTreeMap::new(),
            relations_digests: BTreeMap::new(),
            prefs: BTreeMap::new(),
            relay: None,
            tombstones: BTreeMap::new(),
            peer_watermarks: BTreeMap::new(),
            last_seen_seq: 0,
            last_prefs_sha: String::new(),
            last_workspace_sha: String::new(),
            last_capture_digest: String::new(),
            synced_library_id: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteCausal {
    pub content_sha256: String,
    pub content_hlc: Hlc,
    pub meta_hlc: Hlc,
    /// Per-device causal version vector for exact fast-forward vs concurrent detection.
    #[serde(default)]
    pub vv: VersionVector,
    /// Last observed metadata fingerprint to detect metadata-only edits.
    #[serde(default)]
    pub meta_digest: String,
}

impl NoteCausal {
    pub fn bump_vv(&mut self, device_id: &str) {
        let entry = self.vv.entry(device_id.to_owned()).or_insert(0);
        *entry = entry.saturating_add(1);
    }
}

pub fn short_hash(sha: &str) -> String {
    sha.chars().take(16).collect()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PrefFieldState {
    pub hlc: Hlc,
    pub value: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RelayState {
    pub hlc: Hlc,
    pub device_id: String,
    pub device_name: String,
    pub workspace: WorkspaceState,
    #[serde(default)]
    pub extras: Option<WorkspaceExtras>,
    /// Content ID of `workspace.active_sheet_id` when `caret_byte` was recorded.
    #[serde(default)]
    pub active_content_id: Option<[u8; 32]>,
    #[serde(default)]
    pub active_title: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum BlobKind {
    Note,
    History,
    Asset,
    CaptureBlob,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct BlobRef {
    pub kind: BlobKind,
    pub sha256: String,
    /// Optional note_id / sheet_id bucket hint for Note and History blobs.
    #[serde(default)]
    pub owner_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteSyncEntry {
    pub id: String,
    pub group_id: String,
    pub manual_order: i64,
    pub order_key: i64,
    pub markup: String,
    pub favorite: bool,
    pub material: bool,
    pub deleted: bool,
    pub created_at: i64,
    pub updated_at: i64,
    pub head_rev: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub derived_from: Option<Value>,
    pub content_sha256: String,
    pub blob_sha256: String,
    pub byte_len: u64,
    pub content_hlc: Hlc,
    pub meta_hlc: Hlc,
    #[serde(default)]
    pub vv: VersionVector,
    pub asset_hashes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistorySyncEntry {
    pub id: String,
    pub sheet_id: String,
    pub label: String,
    pub rev: u64,
    pub created_at: i64,
    pub order_key: i64,
    pub blob_sha256: String,
    pub byte_len: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupSyncEntry {
    pub id: String,
    pub space_id: String,
    pub parent_id: Option<String>,
    pub kind: String,
    pub name: String,
    pub manual_order: i64,
    pub sort_mode: String,
    pub archived: bool,
    pub deleted: bool,
    pub order_key: i64,
    pub updated_hlc: Hlc,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetSyncEntry {
    pub sha256: String,
    pub mime: String,
    pub byte_len: u64,
    pub original_name: String,
    pub created_at: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CaptureSyncState {
    pub sources: Vec<Value>,
    pub revisions: Vec<Value>,
    pub events: Vec<Value>,
    pub retired: Vec<String>,
    pub event_history: Vec<(String, String)>,
    pub images: Vec<(String, i64, String)>,
    pub projects: Vec<(String, String)>,
    pub related: Vec<(String, String)>,
    pub anchors: Vec<Value>,
    pub blob_hashes: Vec<String>,
}

impl CaptureSyncState {
    pub fn is_empty(&self) -> bool {
        self.sources.is_empty() && self.revisions.is_empty() && self.blob_hashes.is_empty()
    }
}

/// Complete, lightweight state manifest exchanged between two peers.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SyncManifest {
    pub format: u32,
    pub library_id: String,
    pub device_id: String,
    pub device_name: String,
    pub clock: Hlc,
    pub spaces: Vec<Value>,
    pub groups: BTreeMap<String, GroupSyncEntry>,
    pub trash: Vec<Value>,
    pub notes: BTreeMap<String, NoteSyncEntry>,
    pub history: BTreeMap<String, HistorySyncEntry>,
    pub relations: Value,
    pub relations_hlc: BTreeMap<String, Hlc>,
    pub assets: BTreeMap<String, AssetSyncEntry>,
    pub asset_refs: Vec<Value>,
    pub captures: CaptureSyncState,
    pub prefs: BTreeMap<String, PrefFieldState>,
    pub relay: Option<RelayState>,
    pub tombstones: BTreeMap<String, Hlc>,
    pub summary_digest: String,
}

/// Rich summary of what changed locally after merging a remote peer's state,
/// enabling surgical in-place UI hot reload and automatic handoff.
#[derive(Clone, Debug, Default)]
pub struct ApplyResult {
    pub peer_device_id: String,
    pub peer_device_name: String,
    pub notes_changed: Vec<String>,
    pub groups_changed: bool,
    pub relations_changed: bool,
    pub captures_changed: bool,
    pub prefs_changed: bool,
    pub conflicts_created: Vec<(String, String)>,
    /// Populated when the remote peer has a strictly newer active relay state.
    pub relay_update: Option<RelayState>,
    pub blobs_received: usize,
    pub blobs_sent: usize,
    pub already_up_to_date: bool,
}

impl ApplyResult {
    pub fn any_local_change(&self) -> bool {
        !self.notes_changed.is_empty()
            || self.groups_changed
            || self.relations_changed
            || self.captures_changed
            || self.prefs_changed
            || !self.conflicts_created.is_empty()
    }
}

/// Discovered Tailscale peer from `tailscale status --json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TailscalePeer {
    pub hostname: String,
    pub dns_name: String,
    pub ip: String,
    pub os: String,
    pub online: bool,
}

pub fn default_device_name() -> String {
    if let Ok(name) = std::env::var("SANXIU_DEVICE_NAME")
        && !name.trim().is_empty()
    {
        return name.trim().to_owned();
    }
    if let Ok(raw) = std::fs::read_to_string("/etc/hostname") {
        let s = raw.trim();
        if !s.is_empty() {
            return s.to_owned();
        }
    }
    if let Ok(out) = std::process::Command::new("hostname").output()
        && out.status.success()
    {
        let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if !s.is_empty() {
            return s;
        }
    }
    "Sanxiu-Device".into()
}
