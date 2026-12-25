//! Portable Plan B vault bundles for multi-device SSH/local sync.
//! Serializes `file_library::sync::StagedVersion` (canonical `RemoteVersion` +
//! content-addressed note/history/asset blobs) with zlib compression and SHA-256 verification.
pub mod repository;

use crate::backup::BackupSource;
use crate::file_library::{
    Action, Attachment, Request, Snapshot, Writer,
    fast::FastView,
    operations::Operation,
    sync::{
        REMOTE_FORMAT_VERSION, RemoteVersion, StagedVersion, stage_from_snapshot,
    },
};
use crate::library::derive_clean_title_and_preview;
use crate::schema::StoreError;
use crate::space::{self, Area};
use crate::writer_queue::WriterStore;
use flate2::{Compression, bufread::ZlibDecoder, write::ZlibEncoder};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
use tempfile::NamedTempFile;
use writer_core::{GroupId, InlineObject, SheetId, SheetSnapshot};

const MAGIC: &[u8] = b"SANXIU-VAULT\x02";
pub const BUNDLE_VERSION: u32 = 2;
pub const MAX_BUNDLE_BYTES: u64 = 64 * 1024 * 1024 * 1024;

struct HashReader<R> {
    input: R,
    hash: Sha256,
}

impl<R: Read> Read for HashReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.input.read(buf)?;
        self.hash.update(&buf[..n]);
        Ok(n)
    }
}

fn read<const N: usize>(input: &mut impl Read) -> Result<[u8; N], StoreError> {
    let mut buf = [0u8; N];
    input.read_exact(&mut buf)?;
    Ok(buf)
}

fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BundleManifest {
    pub version: u32,
    pub digest: String,
    pub sha256: String,
    pub bytes: u64,
    pub sheets: u64,
    pub assets: u64,
    pub created_at_secs: i64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum NoteChoice {
    #[default]
    KeepBoth,
    Local,
    Remote,
}

#[derive(Clone, Default, Eq, PartialEq)]
pub struct NoteChoices {
    pub default: NoteChoice,
    pub overrides: BTreeMap<String, NoteChoice>,
}

impl NoteChoices {
    pub fn get(&self, id: &str) -> NoteChoice {
        self.overrides.get(id).copied().unwrap_or(self.default)
    }
}

impl std::fmt::Debug for NoteChoices {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NoteChoices")
            .field("default", &self.default)
            .field("overrides", &self.overrides.len())
            .finish()
    }
}

#[derive(Clone, Default, Eq, PartialEq)]
pub struct ConflictDetails {
    pub group: String,
    pub markup: String,
    pub favorite: bool,
    pub material: bool,
    pub pinned: bool,
    pub goal: Option<(i64, String)>,
    pub version_count: usize,
    pub tags: Vec<String>,
    pub attachments: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergePolicy {
    Auto,
    KeepBoth,
    PreferLocal,
    PreferRemote,
    ByNote(NoteChoices),
}

impl MergePolicy {
    fn choice(&self, id: &str) -> NoteChoice {
        match self {
            Self::Auto | Self::PreferLocal => NoteChoice::Local,
            Self::PreferRemote => NoteChoice::Remote,
            Self::KeepBoth => NoteChoice::KeepBoth,
            Self::ByNote(choices) => choices.get(id),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct MergeConflict {
    pub sheet_id: String,
    pub local_title: Option<String>,
    pub remote_title: Option<String>,
    pub local_preview: Option<String>,
    pub remote_preview: Option<String>,
    pub local_details: ConflictDetails,
    pub remote_details: ConflictDetails,
}

impl std::fmt::Debug for MergeConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MergeConflict").finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeReport {
    pub merged: Option<BundleManifest>,
    pub conflicts: Vec<MergeConflict>,
    pub structural_conflict: bool,
    pub local_changes: usize,
    pub remote_changes: usize,
}

#[derive(Serialize, Deserialize)]
struct WireBundle {
    version: RemoteVersion,
    blobs: BTreeMap<String, Vec<u8>>,
    created_at_secs: i64,
}

fn invalid(msg: &str) -> StoreError {
    StoreError::IntegrityFailed(msg.into())
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn write_bundle_file(
    staged: &StagedVersion,
    output: &Path,
    created_at_secs: i64,
) -> Result<BundleManifest, StoreError> {
    let dir = parent(output);
    fs::create_dir_all(dir)?;
    let wire = WireBundle {
        version: staged.version.clone(),
        blobs: staged.blobs.clone(),
        created_at_secs,
    };
    let json_bytes = serde_json::to_vec(&wire)?;
    let expanded = json_bytes.len() as u64;
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&json_bytes)?;
    let compressed = encoder.finish()?;
    let packed = compressed.len() as u64;

    let mut payload = Vec::with_capacity(37 + compressed.len());
    payload.extend_from_slice(MAGIC);
    payload.extend_from_slice(&created_at_secs.to_le_bytes());
    payload.extend_from_slice(&packed.to_le_bytes());
    payload.extend_from_slice(&expanded.to_le_bytes());
    payload.extend_from_slice(&compressed);

    let sha256 = sha256_hex(&payload);
    let bytes = payload.len() as u64;

    let mut tmp = NamedTempFile::new_in(dir)?;
    tmp.write_all(&payload)?;
    tmp.as_file().sync_all()?;
    tmp.persist(output).map_err(|e| e.error)?;

    let sheets = staged
        .version
        .notes
        .values()
        .filter(|n| !n.deleted)
        .count() as u64;
    let assets = staged.version.assets.len() as u64;

    Ok(BundleManifest {
        version: BUNDLE_VERSION,
        digest: staged.version.logical_sha256.clone(),
        sha256,
        bytes,
        sheets,
        assets,
        created_at_secs,
    })
}

fn read_bundle_file(
    path: &Path,
    max_bytes: u64,
) -> Result<(StagedVersion, BundleManifest), StoreError> {
    let meta = fs::metadata(path)?;
    if !meta.is_file() || meta.len() > max_bytes || meta.len() < 37 {
        return Err(invalid("invalid bundle file size"));
    }
    let raw = fs::read(path)?;
    if !raw.starts_with(MAGIC) {
        return Err(invalid("unrecognized bundle magic"));
    }
    let created_at_secs = i64::from_le_bytes(raw[13..21].try_into().unwrap());
    let packed = u64::from_le_bytes(raw[21..29].try_into().unwrap()) as usize;
    let expanded = u64::from_le_bytes(raw[29..37].try_into().unwrap()) as usize;
    if 37 + packed != raw.len() {
        return Err(invalid("bundle length mismatch"));
    }
    let sha256 = sha256_hex(&raw);
    let bytes = raw.len() as u64;
    let mut decoder = ZlibDecoder::new(BufReader::new(&raw[37..]));
    let mut json_bytes = Vec::with_capacity(expanded.min(16 << 20));
    decoder.read_to_end(&mut json_bytes)?;
    if json_bytes.len() != expanded {
        return Err(invalid("bundle expanded length mismatch"));
    }
    let wire: WireBundle = serde_json::from_slice(&json_bytes)?;
    if wire.version.format != REMOTE_FORMAT_VERSION {
        return Err(invalid("unsupported remote version format"));
    }
    let computed = wire.version.compute_logical_sha256()?;
    if computed != wire.version.logical_sha256 {
        return Err(invalid("bundle logical digest mismatch"));
    }
    for (hash, data) in &wire.blobs {
        if sha256_hex(data) != *hash {
            return Err(invalid("bundle blob digest mismatch"));
        }
    }
    for note in wire.version.notes.values() {
        if !wire.blobs.contains_key(&note.blob_sha256) {
            return Err(invalid("missing note blob in bundle"));
        }
    }
    for asset in wire.version.assets.values() {
        if !wire.blobs.contains_key(&asset.sha256) {
            return Err(invalid("missing asset blob in bundle"));
        }
    }
    let sheets = wire
        .version
        .notes
        .values()
        .filter(|n| !n.deleted)
        .count() as u64;
    let assets = wire.version.assets.len() as u64;
    let manifest = BundleManifest {
        version: BUNDLE_VERSION,
        digest: wire.version.logical_sha256.clone(),
        sha256,
        bytes,
        sheets,
        assets,
        created_at_secs,
    };
    Ok((
        StagedVersion {
            version: wire.version,
            blobs: wire.blobs,
        },
        manifest,
    ))
}

fn note_title_and_source(staged: &StagedVersion, id: &str) -> Option<(String, String)> {
    let nref = staged.version.notes.get(id)?;
    if nref.deleted {
        return None;
    }
    let raw = staged.blobs.get(&nref.blob_sha256)?;
    let doc: serde_json::Value = serde_json::from_slice(raw).ok()?;
    let source = doc["source"].as_str()?.to_owned();
    let objects: Vec<InlineObject> = serde_json::from_value(doc["objects"].clone()).ok()?;
    let mut snap = SheetSnapshot::new(
        SheetId(id.to_owned()),
        GroupId(nref.group_id.clone()),
        &source,
    );
    snap.objects = objects;
    let (title, _) = derive_clean_title_and_preview(&snap);
    Some((title, source))
}

fn preview_diff(source: &str, difference: usize) -> String {
    use writer_core::{clamp_to_grapheme_boundary, next_grapheme_boundary, prev_grapheme_boundary};
    let mut start = clamp_to_grapheme_boundary(source, difference);
    for _ in 0..10 {
        if start == 0 {
            break;
        }
        start = prev_grapheme_boundary(source, start);
    }
    let mut end = start;
    for _ in 0..40 {
        if end == source.len() {
            break;
        }
        end = next_grapheme_boundary(source, end);
    }
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    let mut chars = source[start..end].chars();
    for ch in chars.by_ref().take(128) {
        out.push(match ch {
            '\n' => '↵',
            c if c.is_control() => ' ',
            c => c,
        });
    }
    if chars.next().is_some() || end < source.len() {
        out.push('…');
    }
    out
}

fn apply_staged_to_writer(writer: &Writer, staged: &StagedVersion, now: i64) -> Result<(), StoreError> {
    let snap = writer.snapshot()?;
    let session = writer.begin()?;
    let res = (|| -> Result<(), StoreError> {
        // 1. Ensure all active groups from remote exist.
        if let Some(nodes) = staged.version.directory["nodes"].as_array() {
            let existing_groups: BTreeSet<String> = snap
                .state()
                .directory["nodes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|n| n["id"].as_str().map(str::to_owned))
                .collect();
            for n in nodes {
                if n["deleted"] != 0 {
                    continue;
                }
                let Some(gid) = n["id"].as_str() else {
                    continue;
                };
                if !existing_groups.contains(gid) {
                    let base = writer.snapshot()?.seq();
                    let key = writer.next(session, None)?;
                    let req = Request {
                        key: key.clone(),
                        now,
                        action: Action::Structure {
                            base,
                            op: Operation::CreateGroup {
                                id: gid.to_owned(),
                                parent: n["parent_id"].as_str().map(str::to_owned),
                                name: n["name"].as_str().unwrap_or("Group").to_owned(),
                            },
                        },
                        assets: Vec::new(),
                    };
                    writer.commit(&[req])?;
                    let _ = writer.ack(&key);
                }
            }
        }

        // 2. Apply note additions/updates/deletions.
        let current_snap = writer.snapshot()?;
        for (id, nref) in &staged.version.notes {
            let raw = staged
                .blobs
                .get(&nref.blob_sha256)
                .ok_or_else(|| invalid("missing note blob"))?;
            let doc: serde_json::Value = serde_json::from_slice(raw)?;
            let source = doc["source"].as_str().unwrap_or_default().to_owned();
            let objects: Vec<InlineObject> =
                serde_json::from_value(doc["objects"].clone()).unwrap_or_default();
            let bound: Vec<String> =
                serde_json::from_value(doc["bound"].clone()).unwrap_or_default();

            let mut attachments = Vec::new();
            for hash in &bound {
                if let Some(bytes) = staged.blobs.get(hash) {
                    let aref = staged.version.assets.get(hash);
                    attachments.push(Attachment {
                        name: aref
                            .map(|a| a.original_name.clone())
                            .unwrap_or_else(|| hash.clone()),
                        mime: aref
                            .map(|a| a.mime.clone())
                            .unwrap_or_else(|| "application/octet-stream".into()),
                        bytes: bytes.clone(),
                        attached: false,
                    });
                }
            }

            if nref.deleted {
                if current_snap
                    .state()
                    .notes
                    .get(id)
                    .is_some_and(|r| r["deleted"] == 0)
                {
                    let base = writer.snapshot()?.seq();
                    let key = writer.next(session, None)?;
                    let req = Request {
                        key: key.clone(),
                        now,
                        action: Action::Structure {
                            base,
                            op: Operation::Trash {
                                ids: vec![id.clone()],
                            },
                        },
                        assets: Vec::new(),
                    };
                    writer.commit(&[req])?;
                    let _ = writer.ack(&key);
                }
                continue;
            }

            if let Some(existing) = current_snap.state().notes.get(id) {
                if existing["deleted"] != 0 {
                    let base = writer.snapshot()?.seq();
                    let key = writer.next(session, None)?;
                    let req = Request {
                        key: key.clone(),
                        now,
                        action: Action::Structure {
                            base,
                            op: Operation::Restore { id: id.clone() },
                        },
                        assets: Vec::new(),
                    };
                    writer.commit(&[req])?;
                    let _ = writer.ack(&key);
                }
                let base = writer.snapshot()?.seq();
                let key = writer.next(session, None)?;
                let req = Request {
                    key: key.clone(),
                    now,
                    action: Action::Structure {
                        base,
                        op: Operation::RestoreSnapshot {
                            id: id.clone(),
                            source,
                            objects,
                        },
                    },
                    assets: Vec::new(),
                };
                writer.commit(&[req])?;
                let _ = writer.ack(&key);
            } else {
                let base = writer.snapshot()?.seq();
                let key = writer.next(session, None)?;
                let req = Request {
                    key: key.clone(),
                    now,
                    action: Action::Structure {
                        base,
                        op: Operation::Create {
                            id: id.clone(),
                            group: nref.group_id.clone(),
                            source,
                            objects,
                        },
                    },
                    assets: attachments,
                };
                writer.commit(&[req])?;
                let _ = writer.ack(&key);
            }
        }
        Ok(())
    })();
    let _ = writer.close(session);
    res
}

pub struct VaultBundle;

impl VaultBundle {
    pub fn local_id(vault: &Path) -> Result<String, StoreError> {
        if let Some(w) = Writer::active_for(vault) {
            return Ok(w.snapshot()?.sync_local_id().to_owned());
        }
        if let Ok(snap) = Snapshot::open(vault) {
            return Ok(snap.sync_local_id().to_owned());
        }
        Ok(FastView::open(vault)?.instance_id().to_owned())
    }

    pub fn sync_origin_id(vault: &Path) -> Result<String, StoreError> {
        if let Some(w) = Writer::active_for(vault) {
            return Ok(w.snapshot()?.sync_origin().to_owned());
        }
        if let Ok(snap) = Snapshot::open(vault) {
            return Ok(snap.sync_origin().to_owned());
        }
        Ok(FastView::open(vault)?.instance_id().to_owned())
    }

    pub fn renew_sync_identity(store: &WriterStore) -> Result<(), StoreError> {
        store.flush()?;
        store.writer().renew_identity(false)
    }

    pub fn renew_join_identity(store: &WriterStore) -> Result<(), StoreError> {
        store.flush()?;
        store.writer().renew_identity(true)
    }

    pub fn create(
        store: &WriterStore,
        output: impl AsRef<Path>,
        created_at_secs: i64,
    ) -> Result<BundleManifest, StoreError> {
        store.flush()?;
        let snap = store.writer().snapshot()?;
        let view = FastView::open(store.vault_root())?;
        let device_id = snap.sync_local_id().to_owned();
        let staged = stage_from_snapshot(
            &snap,
            view.library_id(),
            Vec::new(),
            &BTreeMap::new(),
            &device_id,
            created_at_secs,
        )?;
        write_bundle_file(&staged, output.as_ref(), created_at_secs)
    }

    pub fn logical_digest(store: &WriterStore) -> Result<String, StoreError> {
        store.flush()?;
        Ok(Self::local_summary(store)?.0)
    }

    pub fn local_summary(store: &WriterStore) -> Result<(String, u64), StoreError> {
        store.flush()?;
        let snap = store.writer().snapshot()?;
        let view = FastView::open(store.vault_root())?;
        let device_id = snap.sync_local_id().to_owned();
        let staged = stage_from_snapshot(
            &snap,
            view.library_id(),
            Vec::new(),
            &BTreeMap::new(),
            &device_id,
            0,
        )?;
        let active = staged
            .version
            .notes
            .values()
            .filter(|n| !n.deleted)
            .count() as u64;
        Ok((staged.version.logical_sha256, active))
    }

    pub fn verify(path: impl AsRef<Path>, max_bytes: u64) -> Result<BundleManifest, StoreError> {
        Ok(read_bundle_file(path.as_ref(), max_bytes)?.1)
    }

    pub fn title_sample(
        path: impl AsRef<Path>,
        max_bytes: u64,
    ) -> Result<Vec<String>, StoreError> {
        let (staged, _) = read_bundle_file(path.as_ref(), max_bytes)?;
        let mut items: Vec<(i64, String, String)> = staged
            .version
            .notes
            .values()
            .filter(|n| !n.deleted)
            .filter_map(|n| {
                let (title, _) = note_title_and_source(&staged, &n.id)?;
                Some((n.updated_at, n.id.clone(), title.chars().take(80).collect()))
            })
            .collect();
        items.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        Ok(items.into_iter().take(5).map(|(_, _, t)| t).collect())
    }

    pub fn local_titles(store: &WriterStore) -> Result<Vec<String>, StoreError> {
        store.flush()?;
        let view = FastView::open(store.vault_root())?;
        let mut items: Vec<(i64, String, String)> = Vec::new();
        for row in view.all_note_rows()? {
            if row["deleted"] != 0 {
                continue;
            }
            let doc = view.load_note_doc(&row)?;
            let snap = FastView::snapshot_from_doc(&row, &doc)?;
            let (title, _) = derive_clean_title_and_preview(&snap);
            items.push((
                row["updated_at"].as_i64().unwrap_or(0),
                snap.id.0,
                title.chars().take(80).collect(),
            ));
        }
        items.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        Ok(items.into_iter().take(5).map(|(_, _, t)| t).collect())
    }

    pub fn restore(
        path: impl AsRef<Path>,
        target: impl AsRef<Path>,
        max_bytes: u64,
    ) -> Result<WriterStore, StoreError> {
        let target = target.as_ref();
        if target.try_exists()?
            && (!target.symlink_metadata()?.is_dir() || fs::read_dir(target)?.next().is_some())
        {
            return Err(invalid("restore requires a clean destination"));
        }
        let (staged, _) = read_bundle_file(path.as_ref(), max_bytes)?;
        let store = WriterStore::open(target)?;
        apply_staged_to_writer(store.writer(), &staged, crate::writer_queue::now_unix_secs())?;
        Ok(store)
    }

    pub fn apply(
        store: &WriterStore,
        path: impl AsRef<Path>,
        expected_local_digest: &str,
        max_bytes: u64,
    ) -> Result<BundleManifest, StoreError> {
        Self::apply_with_source(
            store,
            path,
            expected_local_digest,
            max_bytes,
            BackupSource::Sync,
        )
    }

    pub fn apply_with_source(
        store: &WriterStore,
        path: impl AsRef<Path>,
        expected_local_digest: &str,
        max_bytes: u64,
        _source: BackupSource,
    ) -> Result<BundleManifest, StoreError> {
        if store.is_read_only() {
            return Err(StoreError::ReadOnly);
        }
        store.flush()?;
        if Self::logical_digest(store)? != expected_local_digest {
            return Err(invalid("local vault changed during synchronization"));
        }
        let (staged, manifest) = read_bundle_file(path.as_ref(), max_bytes)?;
        apply_staged_to_writer(store.writer(), &staged, crate::writer_queue::now_unix_secs())?;
        Ok(manifest)
    }

    pub fn merge(
        base: &Path,
        local: &Path,
        remote: &Path,
        output: &Path,
        now_secs: i64,
        policy: MergePolicy,
    ) -> Result<MergeReport, StoreError> {
        if output.try_exists()? {
            return Err(io::Error::from(io::ErrorKind::AlreadyExists).into());
        }
        let (base_s, base_m) = read_bundle_file(base, MAX_BUNDLE_BYTES)?;
        let (local_s, local_m) = read_bundle_file(local, MAX_BUNDLE_BYTES)?;
        let (remote_s, remote_m) = read_bundle_file(remote, MAX_BUNDLE_BYTES)?;

        // Fast-forward or identical branches.
        if local_m.digest == base_m.digest {
            let merged = write_bundle_file(&remote_s, output, now_secs)?;
            return Ok(MergeReport {
                merged: Some(merged),
                conflicts: Vec::new(),
                structural_conflict: false,
                local_changes: 0,
                remote_changes: usize::from(remote_m.digest != base_m.digest),
            });
        }
        if remote_m.digest == base_m.digest || local_m.digest == remote_m.digest {
            let merged = write_bundle_file(&local_s, output, now_secs)?;
            return Ok(MergeReport {
                merged: Some(merged),
                conflicts: Vec::new(),
                structural_conflict: false,
                local_changes: 1,
                remote_changes: 0,
            });
        }

        // Three-way merge per note.
        let mut all_ids: BTreeSet<String> = BTreeSet::new();
        all_ids.extend(base_s.version.notes.keys().cloned());
        all_ids.extend(local_s.version.notes.keys().cloned());
        all_ids.extend(remote_s.version.notes.keys().cloned());

        let mut merged_version = local_s.version.clone();
        let mut merged_blobs = local_s.blobs.clone();
        merged_blobs.extend(remote_s.blobs.clone());
        let mut conflicts = Vec::new();
        let mut local_changes = 0usize;
        let mut remote_changes = 0usize;

        for id in all_ids {
            let b = base_s.version.notes.get(&id);
            let l = local_s.version.notes.get(&id);
            let r = remote_s.version.notes.get(&id);
            let l_changed = l.map(|x| (&x.content_sha256, x.deleted, &x.group_id))
                != b.map(|x| (&x.content_sha256, x.deleted, &x.group_id));
            let r_changed = r.map(|x| (&x.content_sha256, x.deleted, &x.group_id))
                != b.map(|x| (&x.content_sha256, x.deleted, &x.group_id));
            if l_changed {
                local_changes += 1;
            }
            if r_changed {
                remote_changes += 1;
            }
            match (l_changed, r_changed) {
                (false, true) => {
                    if let Some(rn) = r {
                        merged_version.notes.insert(id.clone(), rn.clone());
                    } else {
                        merged_version.notes.remove(&id);
                    }
                }
                (true, true)
                    if l.map(|x| (&x.content_sha256, x.deleted))
                        != r.map(|x| (&x.content_sha256, x.deleted)) =>
                {
                    let l_info = note_title_and_source(&local_s, &id);
                    let r_info = note_title_and_source(&remote_s, &id);
                    let left_src = l_info.as_ref().map(|(_, s)| s.as_str()).unwrap_or("");
                    let right_src = r_info.as_ref().map(|(_, s)| s.as_str()).unwrap_or("");
                    let at = left_src
                        .bytes()
                        .zip(right_src.bytes())
                        .position(|(a, b)| a != b)
                        .unwrap_or_else(|| left_src.len().min(right_src.len()));
                    conflicts.push(MergeConflict {
                        sheet_id: id.clone(),
                        local_title: l_info.as_ref().map(|(t, _)| t.clone()),
                        remote_title: r_info.as_ref().map(|(t, _)| t.clone()),
                        local_preview: l_info.as_ref().map(|(_, s)| preview_diff(s, at)),
                        remote_preview: r_info.as_ref().map(|(_, s)| preview_diff(s, at)),
                        local_details: ConflictDetails::default(),
                        remote_details: ConflictDetails::default(),
                    });

                    match policy.choice(&id) {
                        NoteChoice::Local => {}
                        NoteChoice::Remote => {
                            if let Some(rn) = r {
                                merged_version.notes.insert(id.clone(), rn.clone());
                            } else {
                                merged_version.notes.remove(&id);
                            }
                        }
                        NoteChoice::KeepBoth => {
                            if let Some(rn) = r
                                && !rn.deleted
                            {
                                let copy_id = format!("{id}-conflict-{}", &rn.content_sha256[..8]);
                                let mut copy_ref = rn.clone();
                                copy_ref.id = copy_id.clone();
                                if let Some(raw) = remote_s.blobs.get(&rn.blob_sha256)
                                    && let Ok(mut doc) = serde_json::from_slice::<serde_json::Value>(raw)
                                {
                                    doc["id"] = serde_json::json!(copy_id);
                                    if let Ok(bytes) = serde_json::to_vec(&doc) {
                                        let h = sha256_hex(&bytes);
                                        copy_ref.blob_sha256 = h.clone();
                                        copy_ref.byte_len = bytes.len() as u64;
                                        merged_blobs.insert(h, bytes);
                                    }
                                }
                                merged_version.notes.insert(copy_id, copy_ref);
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        if matches!(policy, MergePolicy::Auto) && !conflicts.is_empty() {
            return Ok(MergeReport {
                merged: None,
                conflicts,
                structural_conflict: false,
                local_changes,
                remote_changes,
            });
        }

        // Merge assets metadata from remote as well.
        for (h, aref) in &remote_s.version.assets {
            merged_version.assets.entry(h.clone()).or_insert_with(|| aref.clone());
        }
        merged_version.logical_sha256 = merged_version.compute_logical_sha256()?;
        let staged = StagedVersion {
            version: merged_version,
            blobs: merged_blobs,
        };
        let manifest = write_bundle_file(&staged, output, now_secs)?;
        Ok(MergeReport {
            merged: Some(manifest),
            conflicts,
            structural_conflict: false,
            local_changes,
            remote_changes,
        })
    }
}
