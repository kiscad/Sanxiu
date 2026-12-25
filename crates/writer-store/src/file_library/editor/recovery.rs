//! Offline draft transfer. Never replay original operation IDs into another
//! library or treat the global existence of an asset as a per-note permission.
use super::{
    Action, Attachment, ChildDraft, EditTransaction, Editor, Key, ObjectId, ObjectKind, Request,
    Result, SheetSnapshot, Snapshot, Writer, invalid,
};
use crate::{
    assets,
    file_library::{
        Source,
        format::digest,
        model::{own, validate_doc},
        output_parent, stage,
    },
    markdown, space,
};
use rustix::fs::{CWD, RenameFlags, renameat_with};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Arc,
};
use uuid::Uuid;
use writer_core::apply_transaction;

const MAX_MANIFEST: u64 = 64 << 20;
const MAX_BLOB: u64 = 1 << 30;
const FORMAT: &str = "sanxiu-drafts-v1";

/// An owned snapshot can be published on another thread or volume while the
/// editor continues accepting input. Publishing never clears a draft.
pub struct Recovery {
    generation: Uuid,
    writer: Writer,
    drafts: Vec<Capture>,
}

struct Capture {
    confirmed: SheetSnapshot,
    sheet: SheetSnapshot,
    pending: Vec<Arc<Request>>,
    children: Vec<ChildDraft>,
}

impl Editor {
    pub fn recovery(&self) -> Result<Recovery> {
        self.active()?;
        if !self.composing.is_empty() {
            return Err(invalid("finish IME composition before capturing drafts"));
        }
        let drafts: Vec<_> = self
            .drafts
            .values()
            .filter(|d| !d.pending.is_empty() || !d.children.is_empty())
            .map(|d| Capture {
                confirmed: d.confirmed.clone(),
                sheet: d.sheet.clone(),
                pending: d.pending.iter().cloned().collect(),
                children: d.children.values().cloned().collect(),
            })
            .collect();
        if drafts.is_empty() {
            return Err(invalid("no unsaved drafts"));
        }
        Ok(Recovery {
            generation: self.generation,
            writer: self.writer.clone(),
            drafts,
        })
    }

    pub fn recovery_current(&self, recovery: &Recovery) -> bool {
        !self.closed && self.generation == recovery.generation
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    format: String,
    drafts: Vec<Record>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    doc: Value,
    bound: Vec<Blob>,
    pending: Vec<Original>,
    children: Vec<Child>,
}

// Journal transactions omit their edit precondition. Preserve it explicitly
// alongside the original key and fingerprint for later reconciliation.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Original {
    key: Key,
    now: i64,
    tx: EditTransaction,
    preimage: [u8; 32],
    fingerprint: String,
    assets: Vec<Blob>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Child {
    object: ObjectId,
    kind: ObjectKind,
    revision: u64,
    content: [u8; 32],
    assets: Vec<Blob>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Blob {
    hash: String,
    name: String,
    mime: String,
    attached: bool,
    size: u64,
}

fn write(root: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    space::require_output(root, bytes.len() as u64)?;
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(root.join(name))?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

fn read(root: &Path, name: &str, limit: u64) -> Result<Vec<u8>> {
    let file = markdown::open_source(root, Path::new(name))?;
    let metadata = file.metadata()?;
    if metadata.nlink() != 1 || metadata.len() > limit {
        return Err(invalid("unsafe or oversized recovery file"));
    }
    let mut bytes = vec![];
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != metadata.len() {
        return Err(invalid("recovery file changed during read"));
    }
    Ok(bytes)
}

fn destination(source: &Path, path: &Path) -> Result<(PathBuf, PathBuf)> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()?;
    let name = path
        .file_name()
        .ok_or_else(|| invalid("missing output directory name"))?;
    output_parent(&parent, source, Source::Vault)?;
    let target = parent.join(name);
    crate::backup::reject_snapshot_as_vault(&target)?;
    if target.try_exists()? {
        return Err(invalid(
            "recovery will not overwrite an existing destination",
        ));
    }
    Ok((parent, target))
}

impl Blob {
    fn load(&self, root: &Path) -> Result<Attachment> {
        if !assets::valid_hash(&self.hash) || self.size > MAX_BLOB {
            return Err(invalid("invalid draft blob descriptor"));
        }
        let bytes = read(root, &self.hash, self.size)?;
        if self.size != bytes.len() as u64 || digest(&bytes) != self.hash {
            return Err(invalid("draft blob checksum mismatch"));
        }
        Ok(Attachment {
            name: self.name.clone(),
            mime: self.mime.clone(),
            bytes,
            attached: self.attached,
        })
    }
}

struct Pack<'a> {
    root: &'a Path,
    written: BTreeSet<String>,
    writer: &'a Writer,
    source: Option<Snapshot>,
}

impl Pack<'_> {
    // A draft with only staged bytes can be rescued even if the old volume
    // disappeared. Access a pinned source only for known previous grants.
    fn source(&mut self) -> Result<&Snapshot> {
        if self.source.is_none() {
            self.source = Some(self.writer.snapshot()?);
        }
        Ok(self.source.as_ref().unwrap())
    }

    fn put(&mut self, asset: &Attachment) -> Result<Blob> {
        let hash = asset.hash();
        let size = asset.bytes.len() as u64;
        if size > MAX_BLOB {
            return Err(invalid("recovery attachment is too large"));
        }
        if self.written.insert(hash.clone()) {
            write(self.root, &hash, &asset.bytes)?;
            if digest(read(self.root, &hash, size)?) != hash {
                return Err(invalid("staged recovery resource failed verification"));
            }
        }
        Ok(Blob {
            hash,
            name: asset.name.clone(),
            mime: asset.mime.clone(),
            attached: asset.attached,
            size,
        })
    }

    fn record(&mut self, capture: &Capture) -> Result<Record> {
        let sheet = &capture.sheet;
        let id = &sheet.id.0;
        let mut permissions = BTreeMap::new();
        for hash in capture.confirmed.bound_assets.iter() {
            let asset = self.source()?.attachment(id, hash)?;
            permissions.insert(hash.clone(), self.put(&asset)?);
        }
        let mut pending = Vec::new();
        let mut before = capture.confirmed.clone();
        let mut history = BTreeMap::new();
        for request in &capture.pending {
            let Action::Edit { tx, .. } = &request.action else {
                return Err(invalid("unexpected structural draft"));
            };
            let (after, _) = apply_transaction(&before, tx)?;
            let staged = request
                .assets
                .iter()
                .map(|a| self.put(a))
                .collect::<Result<Vec<_>>>()?;
            for blob in &staged {
                let mut grant = blob.clone();
                grant.attached |= permissions.get(&blob.hash).is_some_and(|old| old.attached);
                permissions.insert(blob.hash.clone(), grant);
            }
            let used = assets::referenced_hashes(&after);
            if tx.label.starts_with("Undo: ") || tx.label.starts_with("Redo: ") {
                for hash in &used {
                    if !permissions.contains_key(hash) {
                        if let Some(blob) = history.remove(hash) {
                            permissions.insert(hash.clone(), blob);
                        } else if own(self.source()?.state(), id)
                            .any(|r| r["role"] == "history" && r["sha256"] == *hash)
                        {
                            let asset = self.source()?.attachment(id, hash)?;
                            permissions.insert(hash.clone(), self.put(&asset)?);
                        }
                    }
                }
            }
            permissions.retain(|hash, blob| {
                if blob.attached || used.binary_search(hash).is_ok() {
                    return true;
                }
                history.insert(hash.clone(), blob.clone());
                false
            });
            pending.push(Original {
                key: request.key.clone(),
                now: request.now,
                tx: tx.clone(),
                preimage: tx
                    .base_content
                    .ok_or_else(|| invalid("missing draft preimage"))?,
                fingerprint: request.fingerprint()?,
                assets: staged,
            });
            before = after;
        }
        if before.content_id() != sheet.content_id() || before.rev != sheet.rev {
            return Err(invalid("draft and pending edits disagree"));
        }
        let bound: Vec<_> = permissions.keys().collect();
        let unbound: Vec<_> = assets::referenced_hashes(sheet)
            .into_iter()
            .filter(|h| !permissions.contains_key(h))
            .collect();
        let source = sheet.text_string();
        let links: Vec<_> = crate::note_links::collect(&source, &sheet.objects)
            .iter()
            .map(|link| link.uri())
            .collect();
        let doc = json!({"format":1, "kind":"sanxiu-note", "required":[], "links":links,
            "id":id,"created_at":sheet.created_at,"revision":sheet.rev.0,
            "markup":sheet.markup,"source":source,"objects":sheet.objects,
            "bound":bound,"unbound":unbound});
        validate_doc(&doc)?;
        let mut children = vec![];
        for child in &capture.children {
            children.push(Child {
                object: child.object.clone(),
                kind: child.kind.clone(),
                revision: child.revision,
                content: child.content,
                assets: child
                    .assets
                    .iter()
                    .map(|a| self.put(a))
                    .collect::<Result<_>>()?,
            });
        }
        Ok(Record {
            doc,
            bound: permissions.into_values().collect(),
            pending,
            children,
        })
    }
}

impl Recovery {
    pub fn publish(&self, path: &Path) -> Result<()> {
        let (parent, target) = destination(self.writer.path(), path)?;
        let temp = stage(&parent)?;
        let mut pack = Pack {
            root: temp.path(),
            written: BTreeSet::new(),
            writer: &self.writer,
            source: None,
        };
        let drafts = self
            .drafts
            .iter()
            .map(|d| pack.record(d))
            .collect::<Result<_>>()?;
        let bytes = serde_json::to_vec(&Manifest {
            format: FORMAT.into(),
            drafts,
        })?;
        if bytes.len() as u64 > MAX_MANIFEST {
            return Err(invalid("recovery manifest is too large"));
        }
        write(temp.path(), "PACK.json", &bytes)?;
        write(temp.path(), "SHA256", digest(&bytes).as_bytes())?;
        read_manifest(temp.path())?;
        space::publish_directory(temp, &target)
    }
}

fn read_manifest(root: &Path) -> Result<Manifest> {
    let bytes = read(root, "PACK.json", MAX_MANIFEST)?;
    if read(root, "SHA256", 64)? != digest(&bytes).as_bytes() {
        return Err(invalid("draft manifest checksum mismatch"));
    }
    let manifest: Manifest = serde_json::from_slice(&bytes)?;
    if manifest.format != FORMAT
        || manifest.drafts.is_empty()
        || serde_json::to_vec(&manifest)? != bytes
    {
        return Err(invalid("unknown or empty draft package"));
    }
    Ok(manifest)
}

impl Record {
    fn recover(
        self,
        root: &Path,
        writer: &Writer,
        session: u64,
    ) -> Result<(String, BTreeMap<ObjectId, ChildDraft>)> {
        validate_doc(&self.doc)?;
        let id = self.doc["id"]
            .as_str()
            .ok_or_else(|| invalid("missing draft id"))?
            .to_string();
        let created_at = self.doc["created_at"]
            .as_i64()
            .ok_or_else(|| invalid("missing creation time"))?;
        let revision = self.doc["revision"]
            .as_u64()
            .ok_or_else(|| invalid("missing draft revision"))?;
        if self.pending.is_empty() && self.children.is_empty() {
            return Err(invalid("expected an unsaved edit or child draft"));
        }
        let mut now = created_at;
        let mut previous: Option<Key> = None;
        for (remaining, intent) in (1..=self.pending.len()).rev().zip(self.pending) {
            let mut tx = intent.tx;
            tx.base_content = Some(intent.preimage);
            if intent.key.lane.as_ref() != Some(&id)
                || previous.as_ref().is_some_and(|k| {
                    k.instance != intent.key.instance
                        || k.session != intent.key.session
                        || k.number.checked_add(1) != Some(intent.key.number)
                })
                || tx.base_rev.0.checked_add(remaining as u64) != Some(revision)
            {
                return Err(invalid("draft request order mismatch"));
            }
            now = intent.now;
            previous = Some(intent.key.clone());
            let original = Request {
                key: intent.key,
                now,
                action: Action::Edit { created_at, tx },
                assets: intent
                    .assets
                    .iter()
                    .map(|b| b.load(root))
                    .collect::<Result<_>>()?,
            };
            if original.fingerprint()? != intent.fingerprint {
                return Err(invalid("draft request checksum mismatch"));
            }
        }
        let mut children = BTreeMap::new();
        for child in self.children {
            if !matches!(
                child.kind,
                ObjectKind::Footnote { .. }
                    | ObjectKind::Annotation { .. }
                    | ObjectKind::Table { .. }
            ) || child.revision > revision
                || children.contains_key(&child.object)
            {
                return Err(invalid("invalid child draft"));
            }
            children.insert(
                child.object.clone(),
                ChildDraft {
                    object: child.object,
                    kind: child.kind,
                    revision: child.revision,
                    content: child.content,
                    assets: child
                        .assets
                        .iter()
                        .map(|b| b.load(root))
                        .collect::<Result<_>>()?,
                },
            );
        }
        let request = Request {
            key: writer.next(session, None)?,
            now,
            action: Action::Recover {
                base: writer.snapshot()?.seq(),
                doc: self.doc,
            },
            assets: self
                .bound
                .iter()
                .map(|b| b.load(root))
                .collect::<Result<_>>()?,
        };
        writer.commit(std::slice::from_ref(&request))?;
        writer.ack(&request.key)?;
        let recovered = writer.snapshot()?.load(&id)?;
        for child in children.values() {
            if child.revision == revision
                && (child.content != recovered.content_id()
                    || !recovered.object_by_id(&child.object).is_some_and(|object| {
                        std::mem::discriminant(&object.kind) == std::mem::discriminant(&child.kind)
                    }))
            {
                return Err(invalid("child draft parent mismatch"));
            }
        }
        Ok((id, children))
    }
}

/// Publish a fresh, independently writable inbox only after every draft and
/// attachment has verified. The rescue bundle and original library are read-only.
pub fn restore(bundle: &Path, destination_path: &Path) -> Result<Editor> {
    if !bundle.symlink_metadata()?.is_dir() {
        return Err(invalid("expected a draft package directory"));
    }
    let manifest = read_manifest(bundle)?;
    let (parent, target) = destination(&bundle.canonicalize()?, destination_path)?;
    let staging = stage(&parent)?;
    let private = staging.path().join("library");
    let writer = Writer::create(&private)?;
    let session = writer.begin()?;
    let mut restored = BTreeMap::new();
    for record in manifest.drafts {
        let (id, children) = record.recover(bundle, &writer, session)?;
        restored.insert(id, children);
    }
    writer.close(session)?;
    drop(writer);
    File::open(&private)?.sync_all()?;
    renameat_with(CWD, &private, CWD, &target, RenameFlags::NOREPLACE).map_err(io::Error::from)?;
    File::open(&parent)?.sync_all()?;
    let mut editor = Editor::new(Writer::open(&target)?)?;
    for (id, children) in restored {
        let pane = editor.attach(&id)?;
        editor.drafts.get_mut(&id).unwrap().children = children;
        editor.detach(&pane)?;
    }
    Ok(editor)
}
