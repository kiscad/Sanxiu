//! B04-B05 Optional Local-Folder Sync Exchange Packets & B06 Application Privacy Lock.
//! - Sync packets use per-device monotonic sequence numbers and parent content digests (never wall-clock winners).
//! - Privacy lock stores salted SHA-256 verifier and gates all reads/CLI/search when locked (T17, T21).

use crate::schema::StoreError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use writer_core::SheetId;

/// B04: Immutable change packet emitted by one device into a local sync exchange directory
/// (e.g. synced via Syncthing). Never relies on wall-clock timestamps to decide winners.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncPacket {
    pub packet_id: String,
    pub device_id: String,
    pub device_seq: u64,
    pub sheet_id: SheetId,
    pub parent_digest: Option<String>,
    pub content_digest: String,
    pub content: String,
    pub deleted: bool,
}

impl SyncPacket {
    pub fn new(
        device_id: impl Into<String>,
        device_seq: u64,
        sheet_id: SheetId,
        parent_digest: Option<String>,
        content: impl Into<String>,
        deleted: bool,
    ) -> Self {
        let device_id = device_id.into();
        let content = content.into();
        let content_digest = sha256_hex(content.as_bytes());
        let packet_id = format!("{device_id}-{device_seq}");
        Self {
            packet_id,
            device_id,
            device_seq,
            sheet_id,
            parent_digest,
            content_digest,
            content,
            deleted,
        }
    }
}

/// B05: Conflict record preserved whenever two devices diverge from the same base (no silent overwrite).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncConflict {
    pub sheet_id: SheetId,
    pub base_digest: Option<String>,
    pub local_content: String,
    pub remote_content: String,
    pub remote_packet_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncApplyOutcome {
    DuplicateIgnored,
    FastForwarded,
    ConflictPreserved(SyncConflict),
}

/// Pure causal sync state machine for a single device (T17).
#[derive(Debug, Default)]
pub struct SyncEngine {
    pub seen_packets: HashSet<String>,
    pub sheet_contents: BTreeMap<SheetId, (String, String)>, // sheet_id -> (digest, content)
    pub conflicts: Vec<SyncConflict>,
}

impl SyncEngine {
    pub fn new() -> Self {
        Self::default()
    }

    /// Seed initial agreed baseline for a sheet.
    pub fn seed_sheet(&mut self, sheet_id: SheetId, content: impl Into<String>) {
        let c = content.into();
        let d = sha256_hex(c.as_bytes());
        self.sheet_contents.insert(sheet_id, (d, c));
    }

    /// Apply an incoming `SyncPacket`:
    /// - Duplicate `packet_id` -> ignored idempotently.
    /// - `parent_digest == local_digest` (or sheet absent locally) -> fast-forward.
    /// - Divergent edit or delete/edit race -> preserve BOTH versions in `SyncConflict`.
    pub fn apply_packet(&mut self, pkt: &SyncPacket) -> SyncApplyOutcome {
        if !self.seen_packets.insert(pkt.packet_id.clone()) {
            return SyncApplyOutcome::DuplicateIgnored;
        }
        // Verify packet integrity
        if sha256_hex(pkt.content.as_bytes()) != pkt.content_digest {
            return SyncApplyOutcome::DuplicateIgnored;
        }

        match self.sheet_contents.get(&pkt.sheet_id).cloned() {
            None => {
                if !pkt.deleted {
                    self.sheet_contents.insert(
                        pkt.sheet_id.clone(),
                        (pkt.content_digest.clone(), pkt.content.clone()),
                    );
                }
                SyncApplyOutcome::FastForwarded
            }
            Some((local_digest, local_content)) => {
                if pkt.parent_digest.as_deref() == Some(local_digest.as_str())
                    || local_digest == pkt.content_digest
                {
                    if pkt.deleted {
                        self.sheet_contents.remove(&pkt.sheet_id);
                    } else {
                        self.sheet_contents.insert(
                            pkt.sheet_id.clone(),
                            (pkt.content_digest.clone(), pkt.content.clone()),
                        );
                    }
                    SyncApplyOutcome::FastForwarded
                } else {
                    let conflict = SyncConflict {
                        sheet_id: pkt.sheet_id.clone(),
                        base_digest: pkt.parent_digest.clone(),
                        local_content,
                        remote_content: if pkt.deleted {
                            "<DELETED ON REMOTE>".into()
                        } else {
                            pkt.content.clone()
                        },
                        remote_packet_id: pkt.packet_id.clone(),
                    };
                    self.conflicts.push(conflict.clone());
                    SyncApplyOutcome::ConflictPreserved(conflict)
                }
            }
        }
    }

    /// Write a packet atomically into a local sync exchange directory (temp -> rename).
    pub fn emit_packet_to_dir(
        dir: impl AsRef<Path>,
        pkt: &SyncPacket,
    ) -> Result<PathBuf, StoreError> {
        let root = dir.as_ref();
        fs::create_dir_all(root)?;
        let tmp = root.join(format!(".tmp-{}.json", pkt.packet_id));
        let target = root.join(format!("{}.json", pkt.packet_id));
        fs::write(&tmp, serde_json::to_vec_pretty(pkt)?)?;
        fs::rename(&tmp, &target)?;
        Ok(target)
    }
}

/// B06: Application Privacy Lock with salted SHA-256 verifier (T21).
/// When locked, all UI/search/CLI read paths must check `is_locked()` and refuse revealing content.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrivacyLock {
    salt: String,
    verifier_hex: String,
    locked: bool,
}

impl PrivacyLock {
    pub fn create(passphrase: &str) -> Self {
        let salt = uuid::Uuid::new_v4().to_string();
        let verifier_hex = hash_salted(&salt, passphrase);
        Self {
            salt,
            verifier_hex,
            locked: false,
        }
    }

    pub fn lock(&mut self) {
        self.locked = true;
    }

    pub fn is_locked(&self) -> bool {
        self.locked
    }

    pub fn unlock(&mut self, passphrase: &str) -> bool {
        if hash_salted(&self.salt, passphrase) == self.verifier_hex {
            self.locked = false;
            true
        } else {
            false
        }
    }
}

/// B07: Parse and validate local deep-links (`writer-local://sheet/<id>` or `writer-local://group/<id>`).
/// Strictly rejects arbitrary external URLs or write-triggering web links.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalDeepLink {
    Sheet(SheetId),
    Group(writer_core::GroupId),
}

pub fn parse_deep_link(uri: &str) -> Option<LocalDeepLink> {
    let rest = uri.strip_prefix("writer-local://")?;
    if let Some(sid) = rest.strip_prefix("sheet/")
        && !sid.is_empty()
        && !sid.contains('/')
        && !sid.contains('?')
    {
        return Some(LocalDeepLink::Sheet(SheetId(sid.to_string())));
    }
    if let Some(gid) = rest.strip_prefix("group/")
        && !gid.is_empty()
        && !gid.contains('/')
        && !gid.contains('?')
    {
        return Some(LocalDeepLink::Group(writer_core::GroupId(gid.to_string())));
    }
    None
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    format!("{:x}", h.finalize())
}

fn hash_salted(salt: &str, secret: &str) -> String {
    let mut h = Sha256::new();
    h.update(salt.as_bytes());
    h.update(b":");
    h.update(secret.as_bytes());
    format!("{:x}", h.finalize())
}
