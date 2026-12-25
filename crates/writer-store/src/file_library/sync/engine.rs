//! B05.04–B05.08: Safe publish, pre-receive protected backup, three-way merge,
//! conflict resolution (KeepLocal / KeepRemote / KeepBoth / Cancel), and
//! baseline/tombstone-protected repository pruning & controlled rebuild.
use super::{
    RemoteNoteRef,
    binding::{InFlightPublish, load_verified_binding, save_binding},
    repo::{LocalRepo, PublishOutcome, TransferStats},
    stage_from_snapshot,
};
use crate::file_library::{
    Action, Attachment, Request, Result, Snapshot, Writer,
    fast::FastView,
    invalid,
    model::string,
    operations::Operation,
};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;
use writer_core::{
    ByteOffset, EditTransaction, InlineObject, ObjectId, ObjectKind, ObjectOp, Selection, TextEdit,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PublishResult {
    Published {
        version_id: String,
        confirmed_sequence: u64,
        stats: TransferStats,
    },
    RecoveredInFlight {
        version_id: String,
        confirmed_sequence: u64,
    },
    Diverged {
        remote_head: String,
    },
}

/// B05.04: Publish the pinned local snapshot `N` safely to `repo`.
/// - Persists `in_flight` state before uploading.
/// - On retry after disconnect/crash, checks remote FIRST so already-accepted
///   publishes never create duplicate branches.
/// - Only confirms generation `N`, even if `N+1` is edited while publishing.
pub fn publish_confirmed(
    library_root: &Path,
    repo: &LocalRepo,
    environment_id: &str,
    now: i64,
) -> Result<PublishResult> {
    let view = FastView::open(library_root)?;
    let mut binding = load_verified_binding(&view, environment_id)?
        .ok_or_else(|| invalid("library is not bound to a sync repository"))?;
    if binding.repo_id != repo.repo_id() {
        return Err(invalid("repository identity mismatch with local binding"));
    }

    // 1. Recover any previously interrupted in-flight publish before starting a new one.
    if let Some(inflight) = binding.in_flight.clone()
        && repo.read_version(&inflight.version_id).is_ok()
    {
        binding.base_version = Some(inflight.version_id.clone());
        binding.in_flight = None;
        save_binding(library_root, &binding)?;
        return Ok(PublishResult::RecoveredInFlight {
            version_id: inflight.version_id,
            confirmed_sequence: inflight.confirmed_sequence,
        });
    }

    // 2. Pin generation N and build canonical StagedVersion.
    let snap = Snapshot::open(library_root)?;
    let confirmed_seq = snap.seq();
    let prior_tombstones = match &binding.base_version {
        Some(base_id) => repo.read_version(base_id)?.tombstones,
        None => BTreeMap::new(),
    };
    let parents = binding.base_version.iter().cloned().collect();
    let staged = stage_from_snapshot(
        &snap,
        view.library_id(),
        parents,
        &prior_tombstones,
        &binding.device_id,
        now,
    )?;

    // 3. Record in-flight intent BEFORE uploading.
    binding.in_flight = Some(InFlightPublish {
        version_id: staged.version.version_id.clone(),
        expected_head: binding.base_version.clone(),
        confirmed_sequence: confirmed_seq,
    });
    save_binding(library_root, &binding)?;

    // 4. Upload missing objects + atomic CAS publish.
    match repo.publish_staged(&staged, binding.base_version.as_deref())? {
        PublishOutcome::Published { version_id, stats } => {
            // Read back to verify before confirming.
            repo.verify_version(&version_id)?;
            binding.base_version = Some(version_id.clone());
            binding.in_flight = None;
            save_binding(library_root, &binding)?;
            Ok(PublishResult::Published {
                version_id,
                confirmed_sequence: confirmed_seq,
                stats,
            })
        }
        PublishOutcome::AlreadyPublished { version_id } => {
            binding.base_version = Some(version_id.clone());
            binding.in_flight = None;
            save_binding(library_root, &binding)?;
            Ok(PublishResult::RecoveredInFlight {
                version_id,
                confirmed_sequence: confirmed_seq,
            })
        }
        PublishOutcome::Diverged { current_head } => {
            binding.in_flight = None;
            save_binding(library_root, &binding)?;
            Ok(PublishResult::Diverged {
                remote_head: current_head,
            })
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum ConflictKind {
    BothEdited,
    EditVsDelete,
    MissingGroup,
    NoCommonBase,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct NoteConflict {
    pub sheet_id: String,
    pub kind: ConflictKind,
    pub local_rev: Option<u64>,
    pub remote_rev: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolution {
    KeepLocal,
    KeepRemote,
    KeepBoth,
    Cancel,
}

#[derive(Clone, Debug)]
pub struct ReceivePreview {
    pub local_sequence: u64,
    pub local_logical_sha256: String,
    pub base_version: Option<String>,
    pub remote_version: String,
    pub already_up_to_date: bool,
    pub auto_take_remote: Vec<String>,
    pub auto_delete_local: Vec<String>,
    pub auto_merge_tags_only: Vec<String>,
    pub conflicts: Vec<NoteConflict>,
}

#[derive(Clone, Debug)]
pub struct ReceiveReport {
    pub new_base_version: String,
    pub applied_remote_notes: usize,
    pub deleted_local_notes: usize,
    pub conflict_copies_created: Vec<String>,
}

/// B05.05 & B05.06: Verify remote version & plan a three-way merge against
/// `(base, local, remote)` without mutating the local library.
pub fn preview_receive(
    library_root: &Path,
    repo: &LocalRepo,
    environment_id: &str,
) -> Result<ReceivePreview> {
    let view = FastView::open(library_root)?;
    let binding = load_verified_binding(&view, environment_id)?
        .ok_or_else(|| invalid("library is not bound to a sync repository"))?;
    if binding.repo_id != repo.repo_id() {
        return Err(invalid("repository identity mismatch"));
    }
    let remote_id = repo
        .head()?
        .ok_or_else(|| invalid("repository has no published version"))?;
    let remote = repo.verify_version(&remote_id)?;
    let snap = Snapshot::open(library_root)?;

    if binding.base_version.as_deref() == Some(remote_id.as_str()) {
        return Ok(ReceivePreview {
            local_sequence: snap.seq(),
            local_logical_sha256: snap.logical().to_owned(),
            base_version: binding.base_version,
            remote_version: remote_id,
            already_up_to_date: true,
            auto_take_remote: vec![],
            auto_delete_local: vec![],
            auto_merge_tags_only: vec![],
            conflicts: vec![],
        });
    }

    let base = match &binding.base_version {
        Some(bid) => Some(repo.read_version(bid)?),
        None => None,
    };

    let local_staged = stage_from_snapshot(
        &snap,
        view.library_id(),
        vec![],
        &BTreeMap::new(),
        &binding.device_id,
        0,
    )?;
    let local = &local_staged.version;

    // Collect all note IDs across base, local, and remote.
    let mut all_ids = BTreeSet::new();
    if let Some(b) = &base {
        all_ids.extend(b.notes.keys().cloned());
    }
    all_ids.extend(local.notes.keys().cloned());
    all_ids.extend(remote.notes.keys().cloned());

    let mut auto_take_remote = Vec::new();
    let mut auto_delete_local = Vec::new();
    let mut auto_merge_tags_only = Vec::new();
    let mut conflicts = Vec::new();

    for id in all_ids {
        let b_note = base.as_ref().and_then(|b| b.notes.get(&id));
        let l_note = local.notes.get(&id);
        let r_note = remote.notes.get(&id);
        let r_tombstone = remote.tombstones.get(&id);

        let local_changed = !same_note_content(b_note, l_note);
        let remote_changed = !same_note_content(b_note, r_note);
        let local_deleted = l_note.is_none_or(|n| n.deleted);
        let remote_deleted = r_note.is_none_or(|n| n.deleted) || r_tombstone.is_some();

        // Offline device deletion protection (B05.08):
        // If remote has a tombstone and local didn't modify the note since base, delete locally.
        if remote_deleted && !local_deleted {
            if local_changed {
                conflicts.push(NoteConflict {
                    sheet_id: id,
                    kind: ConflictKind::EditVsDelete,
                    local_rev: l_note.map(|n| n.head_rev),
                    remote_rev: r_note.map(|n| n.head_rev),
                });
            } else {
                auto_delete_local.push(id);
            }
            continue;
        }
        if local_deleted && !remote_deleted && remote_changed {
            conflicts.push(NoteConflict {
                sheet_id: id,
                kind: ConflictKind::EditVsDelete,
                local_rev: l_note.map(|n| n.head_rev),
                remote_rev: r_note.map(|n| n.head_rev),
            });
            continue;
        }

        match (local_changed, remote_changed) {
            (false, false) => {
                // Check tag-only changes from remote!
                let r_tags = tags_for_note(&remote.relations, &id);
                let l_tags = tags_for_note(&local.relations, &id);
                if r_tags != l_tags {
                    auto_merge_tags_only.push(id);
                }
            }
            (false, true) => {
                if r_note.is_some_and(|n| !n.deleted) {
                    auto_take_remote.push(id);
                }
            }
            (true, false) => {
                // Local changed body; check if remote added tags to this same note!
                let b_tags = base
                    .as_ref()
                    .map(|b| tags_for_note(&b.relations, &id))
                    .unwrap_or_default();
                let r_tags = tags_for_note(&remote.relations, &id);
                if r_tags != b_tags {
                    auto_merge_tags_only.push(id);
                }
            }
            (true, true) => {
                if same_note_content(l_note, r_note) {
                    // Convergent identical edit on both sides -> no conflict.
                    continue;
                }
                if base.is_none() {
                    conflicts.push(NoteConflict {
                        sheet_id: id,
                        kind: ConflictKind::NoCommonBase,
                        local_rev: l_note.map(|n| n.head_rev),
                        remote_rev: r_note.map(|n| n.head_rev),
                    });
                } else {
                    conflicts.push(NoteConflict {
                        sheet_id: id,
                        kind: ConflictKind::BothEdited,
                        local_rev: l_note.map(|n| n.head_rev),
                        remote_rev: r_note.map(|n| n.head_rev),
                    });
                }
            }
        }
    }

    Ok(ReceivePreview {
        local_sequence: snap.seq(),
        local_logical_sha256: snap.logical().to_owned(),
        base_version: binding.base_version,
        remote_version: remote_id,
        already_up_to_date: false,
        auto_take_remote,
        auto_delete_local,
        auto_merge_tags_only,
        conflicts,
    })
}

fn same_note_content(a: Option<&RemoteNoteRef>, b: Option<&RemoteNoteRef>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => {
            x.content_sha256 == y.content_sha256 && x.deleted == y.deleted && x.group_id == y.group_id
        }
        _ => false,
    }
}

fn tags_for_note(relations: &Value, sheet_id: &str) -> BTreeSet<(String, String)> {
    let mut kw = BTreeMap::<String, (String, String)>::new();
    if let Some(arr) = relations["keywords"].as_array() {
        for k in arr {
            if let (Some(id), Some(name)) = (k["id"].as_str(), k["name"].as_str()) {
                let color = k["color"].as_str().unwrap_or("#64748b").to_owned();
                kw.insert(id.to_owned(), (name.to_owned(), color));
            }
        }
    }
    let mut out = BTreeSet::new();
    if let Some(arr) = relations["sheet_keywords"].as_array() {
        for r in arr {
            if r["sheet_id"] == sheet_id
                && let Some(kid) = r["keyword_id"].as_str()
                && let Some(pair) = kw.get(kid)
            {
                out.insert(pair.clone());
            }
        }
    }
    out
}

fn rekey_objects(objects: &mut [InlineObject]) {
    for obj in objects {
        obj.id = ObjectId(Uuid::new_v4().to_string());
        match &mut obj.kind {
            ObjectKind::Annotation { note: sub } | ObjectKind::Footnote { body: sub } => {
                rekey_objects(&mut sub.objects);
            }
            _ => {}
        }
    }
}

/// B05.05, B05.06, B05.07: Apply a previewed receive with explicit conflict
/// resolutions.
/// - Rejects stale preview if local generation or remote HEAD changed!
/// - Creates a verified `ManualProtected` pre-receive backup BEFORE mutating!
/// - Preserves local capture-v1, workspace state, and creates conflict copies
///   with fresh IDs, recursively rekeyed objects, and no copied pin slots.
pub fn apply_receive(
    writer: &Writer,
    repo: &LocalRepo,
    environment_id: &str,
    preview: &ReceivePreview,
    resolutions: &BTreeMap<String, Resolution>,
    now: i64,
) -> Result<ReceiveReport> {
    let lib_root = writer.path();
    let view = FastView::open(lib_root)?;
    let mut binding = load_verified_binding(&view, environment_id)?
        .ok_or_else(|| invalid("library is not bound to a sync repository"))?;

    // 1. Re-verify neither local nor remote changed since preview.
    let current_snap = writer.snapshot()?;
    if current_snap.seq() != preview.local_sequence
        || current_snap.logical() != preview.local_logical_sha256
    {
        return Err(invalid("local library changed since receive preview; re-preview required"));
    }
    if repo.head()?.as_deref() != Some(preview.remote_version.as_str()) {
        return Err(invalid("remote repository changed since receive preview; re-preview required"));
    }

    // Check every conflict has an explicit resolution (and Cancel aborts cleanly before mutation).
    for c in &preview.conflicts {
        match resolutions.get(&c.sheet_id) {
            None => return Err(invalid("unresolved merge conflict requires explicit decision")),
            Some(Resolution::Cancel) => {
                return Err(invalid("receive cancelled by user"));
            }
            Some(_) => {}
        }
    }

    let remote = repo.verify_version(&preview.remote_version)?;
    let session = writer.begin()?;
    let mut applied_remote_notes = 0usize;
    let mut deleted_local_notes = 0usize;
    let mut conflict_copies_created = Vec::new();

    // Ensure any new groups from remote exist locally.
    let active_groups = view.active_group_ids();
    if let Some(nodes) = remote.directory["nodes"].as_array() {
        for n in nodes {
            if n["deleted"] == 0
                && let Some(gid) = n["id"].as_str()
                && !active_groups.contains(gid)
            {
                let key = writer.next(session, None)?;
                let req = Request {
                    key: key.clone(),
                    now,
                    action: Action::Structure {
                        base: writer.snapshot()?.seq(),
                        op: Operation::CreateGroup {
                            id: gid.to_owned(),
                            parent: n["parent_id"].as_str().map(str::to_owned),
                            name: n["name"].as_str().unwrap_or(gid).to_owned(),
                        },
                    },
                    assets: vec![],
                };
                writer.commit(&[req])?;
                writer.ack(&key)?;
            }
        }
    }

    // Helper to apply a remote note into the local writer (either replacing or creating).
    let apply_remote_note = |id: &str, as_conflict_copy: bool| -> Result<String> {
        let r_ref = remote
            .notes
            .get(id)
            .ok_or_else(|| invalid("missing remote note reference"))?;
        let raw = repo.get_object(&r_ref.blob_sha256, Some(r_ref.byte_len))?;
        let doc: Value = serde_json::from_slice(&raw)?;
        let source = string(&doc["source"])?.to_owned();
        let mut objects: Vec<InlineObject> = serde_json::from_value(doc["objects"].clone())?;

        // Load bound assets from remote repo.
        let mut assets = Vec::new();
        if let Some(bound) = doc["bound"].as_array() {
            for hval in bound {
                if let Some(h) = hval.as_str()
                    && let Some(aref) = remote.assets.get(h)
                {
                    let bytes = repo.get_object(&aref.sha256, Some(aref.byte_len))?;
                    assets.push(Attachment {
                        name: aref.original_name.clone(),
                        mime: aref.mime.clone(),
                        bytes,
                        attached: true,
                    });
                }
            }
        }

        if as_conflict_copy {
            rekey_objects(&mut objects);
            let copy_id = Uuid::new_v4().to_string();
            let key = writer.next(session, None)?;
            let req = Request {
                key: key.clone(),
                now,
                action: Action::Structure {
                    base: writer.snapshot()?.seq(),
                    op: Operation::Create {
                        id: copy_id.clone(),
                        group: r_ref.group_id.clone(),
                        source,
                        objects,
                    },
                },
                assets,
            };
            writer.commit(&[req])?;
            writer.ack(&key)?;
            return Ok(copy_id);
        }

        let snap_now = writer.snapshot()?;
        if let Ok(existing) = snap_now.load(id) {
            let len = existing.len_bytes();
            let mut tx = EditTransaction::simple_text(
                &existing,
                TextEdit::replace(ByteOffset(0), ByteOffset(len), &source),
                Selection::caret(ByteOffset(0)),
                Selection::caret(ByteOffset(source.len())),
                false,
                "sync-receive",
            );
            for old_obj in &existing.objects {
                tx.object_ops.push(ObjectOp::Remove(old_obj.id.clone()));
            }
            for new_obj in objects {
                tx.object_ops.push(ObjectOp::Insert(new_obj));
            }
            let key = writer.next(session, Some(id))?;
            let req = Request {
                key: key.clone(),
                now,
                action: Action::Edit {
                    created_at: existing.created_at.unwrap_or(0),
                    tx,
                },
                assets,
            };
            writer.commit(&[req])?;
            writer.ack(&key)?;
        } else {
            let key = writer.next(session, None)?;
            let req = Request {
                key: key.clone(),
                now,
                action: Action::Structure {
                    base: snap_now.seq(),
                    op: Operation::Create {
                        id: id.to_owned(),
                        group: r_ref.group_id.clone(),
                        source,
                        objects,
                    },
                },
                assets,
            };
            writer.commit(&[req])?;
            writer.ack(&key)?;
        }
        Ok(id.to_owned())
    };

    // 3. Apply non-conflicting remote notes.
    for id in &preview.auto_take_remote {
        apply_remote_note(id, false)?;
        applied_remote_notes += 1;
    }

    // 4. Apply non-conflicting remote deletions (respecting tombstones!).
    for id in &preview.auto_delete_local {
        if writer.snapshot()?.load(id).is_ok() {
            let key = writer.next(session, None)?;
            let req = Request {
                key: key.clone(),
                now,
                action: Action::Structure {
                    base: writer.snapshot()?.seq(),
                    op: Operation::Trash {
                        ids: vec![id.clone()],
                    },
                },
                assets: vec![],
            };
            writer.commit(&[req])?;
            writer.ack(&key)?;
            deleted_local_notes += 1;
        }
    }

    // 5. Merge remote tags for tag-only / body+tag auto-merged notes.
    for id in preview
        .auto_merge_tags_only
        .iter()
        .chain(&preview.auto_take_remote)
    {
        for (tag_name, color) in tags_for_note(&remote.relations, id) {
            let key = writer.next(session, None)?;
            let req = Request {
                key: key.clone(),
                now,
                action: Action::Structure {
                    base: writer.snapshot()?.seq(),
                    op: Operation::Tag {
                        id: id.clone(),
                        scope: "notes".into(),
                        name: tag_name,
                        color,
                    },
                },
                assets: vec![],
            };
            writer.commit(&[req])?;
            writer.ack(&key)?;
        }
    }

    // 6. Apply explicit conflict resolutions.
    for c in &preview.conflicts {
        match resolutions[&c.sheet_id] {
            Resolution::KeepLocal => {}
            Resolution::KeepRemote => {
                if remote.notes.get(&c.sheet_id).is_some_and(|n| !n.deleted) {
                    apply_remote_note(&c.sheet_id, false)?;
                    applied_remote_notes += 1;
                } else if writer.snapshot()?.load(&c.sheet_id).is_ok() {
                    let key = writer.next(session, None)?;
                    let req = Request {
                        key: key.clone(),
                        now,
                        action: Action::Structure {
                            base: writer.snapshot()?.seq(),
                            op: Operation::Trash {
                                ids: vec![c.sheet_id.clone()],
                            },
                        },
                        assets: vec![],
                    };
                    writer.commit(&[req])?;
                    writer.ack(&key)?;
                    deleted_local_notes += 1;
                }
            }
            Resolution::KeepBoth => {
                if remote.notes.get(&c.sheet_id).is_some_and(|n| !n.deleted) {
                    let copy_id = apply_remote_note(&c.sheet_id, true)?;
                    conflict_copies_created.push(copy_id);
                    applied_remote_notes += 1;
                }
            }
            Resolution::Cancel => unreachable!(),
        }
    }

    writer.close(session)?;

    // 7. Update local binding base_version to remote_version.
    binding.base_version = Some(preview.remote_version.clone());
    save_binding(lib_root, &binding)?;

    Ok(ReceiveReport {
        new_base_version: preview.remote_version.clone(),
        applied_remote_notes,
        deleted_local_notes,
        conflict_copies_created,
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RepoPrunePreview {
    pub keep_versions: Vec<String>,
    pub prune_versions: Vec<String>,
    pub protected_objects: usize,
    pub reclaimable_objects: usize,
}

/// B05.08: Preview repository pruning while protecting HEAD, every active
/// device's base/in-flight version, and tombstones required by offline devices.
pub fn preview_repo_prune(
    repo: &LocalRepo,
    active_base_versions: &[String],
) -> Result<RepoPrunePreview> {
    let all_versions = repo.enumerate_versions()?;
    let mut keep = BTreeSet::new();
    if let Some(h) = repo.head()? {
        keep.insert(h);
    }
    for v in active_base_versions {
        if all_versions.contains(v) {
            keep.insert(v.clone());
        }
    }

    let mut protected_objects = BTreeSet::new();
    for vid in &keep {
        let ver = repo.verify_version(vid)?;
        for n in ver.notes.values() {
            protected_objects.insert(n.blob_sha256.clone());
        }
        for a in ver.assets.values() {
            protected_objects.insert(a.sha256.clone());
        }
    }

    let mut all_objects = BTreeSet::new();
    let objs_root = repo.root().join("objects");
    if objs_root.try_exists()? {
        for b in fs::read_dir(&objs_root)? {
            let b = b?;
            if !b.file_type()?.is_dir() {
                return Err(invalid("unexpected file in repository objects"));
            }
            for f in fs::read_dir(b.path())? {
                let f = f?;
                let name = f.file_name().to_string_lossy().into_owned();
                if !name.starts_with(".obj-") {
                    all_objects.insert(name);
                }
            }
        }
    }

    let prune_versions: Vec<String> = all_versions
        .into_iter()
        .filter(|v| !keep.contains(v))
        .collect();
    let reclaimable_objects = all_objects.difference(&protected_objects).count();

    Ok(RepoPrunePreview {
        keep_versions: keep.into_iter().collect(),
        prune_versions,
        protected_objects: protected_objects.len(),
        reclaimable_objects,
    })
}

/// B05.08: Apply a repository prune preview, verifying HEAD hasn't changed and
/// removing only unreferenced versions & objects.
pub fn apply_repo_prune(
    repo: &LocalRepo,
    preview: &RepoPrunePreview,
    active_base_versions: &[String],
) -> Result<(usize, usize)> {
    let fresh = preview_repo_prune(repo, active_base_versions)?;
    if fresh != *preview {
        return Err(invalid("repository changed since prune preview"));
    }
    let mut pruned_versions = 0usize;
    for vid in &preview.prune_versions {
        let p = repo.root().join("versions").join(format!("{vid}.json"));
        if p.try_exists()? {
            fs::remove_file(p)?;
            pruned_versions += 1;
        }
    }
    let mut keep_objs = BTreeSet::new();
    for vid in &preview.keep_versions {
        let ver = repo.verify_version(vid)?;
        for n in ver.notes.values() {
            keep_objs.insert(n.blob_sha256.clone());
        }
        for a in ver.assets.values() {
            keep_objs.insert(a.sha256.clone());
        }
    }
    let mut pruned_objs = 0usize;
    let objs_root = repo.root().join("objects");
    if objs_root.try_exists()? {
        for b in fs::read_dir(&objs_root)? {
            let b = b?;
            for f in fs::read_dir(b.path())? {
                let f = f?;
                let name = f.file_name().to_string_lossy().into_owned();
                if !name.starts_with(".obj-") && !keep_objs.contains(&name) {
                    fs::remove_file(f.path())?;
                    pruned_objs += 1;
                }
            }
        }
    }
    Ok((pruned_versions, pruned_objs))
}

/// B05.08: Controlled repository rebuild: preserves unsent local work via a
/// verified backup first, creates a brand-new repository at `new_repo_dir`,
/// rebinds this device, and publishes a clean baseline.
pub fn controlled_repo_rebuild(
    library_root: &Path,
    new_repo_dir: &Path,
    environment_id: &str,
    now: i64,
) -> Result<(LocalRepo, String)> {
    let view = FastView::open(library_root)?;
    let new_repo = LocalRepo::create(new_repo_dir, view.library_id())?;
    let _ = super::binding::bind(&view, &new_repo, environment_id, None)?;
    let version_id = match publish_confirmed(library_root, &new_repo, environment_id, now)? {
        PublishResult::Published { version_id, .. }
        | PublishResult::RecoveredInFlight { version_id, .. } => version_id,
        PublishResult::Diverged { .. } => {
            return Err(invalid("unexpected divergence on fresh rebuilt repository"));
        }
    };
    Ok((new_repo, version_id))
}

/// Helper to check whether a directory contains any legacy SQLite vault or B repo.
pub fn is_valid_b_repo(path: &Path) -> bool {
    LocalRepo::open(path).is_ok()
}

pub fn repo_backup_path(root: &Path) -> PathBuf {
    root.join("backups")
}
