//! The shared writer serializes publication. The root lease is exclusive to a
//! physical library; the separate manifest lock lets readers overlap commits.
use super::{
    Action, Attachment, Key, Receipt, Request, Result, State,
    disk::{self, Generation},
    invalid, load,
    model::{own, rows, string},
    operations,
};
use crate::{schema::StoreError, vault_lock::Lease};
use serde_json::json;
use std::{
    collections::{BTreeSet, HashMap},
    fs::File,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex, MutexGuard, Weak,
        atomic::{AtomicBool, Ordering},
    },
};
use sanxiu_core::NoteSnapshot;

static ACTIVE_WRITERS: LazyLock<Mutex<HashMap<PathBuf, Weak<Inner>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Clone)]
pub struct Snapshot {
    path: PathBuf,
    generation: Arc<Generation>,
    _guard: Arc<File>,
}
impl Snapshot {
    fn read(path: &Path, previous: bool) -> Result<Self> {
        let path = path.canonicalize()?;
        let guard = Arc::new(disk::guard(&path, false)?);
        let generation = Arc::new(disk::open(&path, previous)?);
        Ok(Self {
            path,
            generation,
            _guard: guard,
        })
    }
    pub fn open(path: &Path) -> Result<Self> {
        Self::read(path, false)
    }
    pub fn previous(path: &Path) -> Result<Self> {
        Self::read(path, true)
    }
    /// Copy the graph that was previewed, keeping its source untouched.
    pub fn fork(&self, destination: &Path) -> Result<()> {
        disk::fork(&self.path, &self.generation, destination)
    }
    pub fn seq(&self) -> u64 {
        self.generation.seq()
    }
    pub fn logical(&self) -> &str {
        self.generation.logical()
    }
    pub fn library_id(&self) -> &str {
        self.generation.format["library_id"].as_str().unwrap_or("")
    }
    pub fn instance(&self) -> &str {
        self.generation.instance()
    }
    pub fn sync_local_id(&self) -> &str {
        self.generation
            .local
            .get("sync_local_id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.generation.instance())
    }
    pub fn sync_origin(&self) -> &str {
        self.generation
            .local
            .get("sync_origin_id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.sync_local_id())
    }
    pub fn state(&self) -> &State {
        &self.generation.state
    }
    pub fn version_doc(&self, version_id: &str) -> Option<&serde_json::Value> {
        self.generation.versions.get(version_id).map(|v| v.as_ref())
    }
    pub fn load(&self, id: &str) -> Result<NoteSnapshot> {
        if self
            .state()
            .notes
            .get(id)
            .is_some_and(|r| r["deleted"] != 0)
        {
            return Err(StoreError::NotFound(id.into()));
        }
        load(self.state(), id)
    }
    pub fn asset(&self, hash: &str) -> Result<Vec<u8>> {
        let r = rows(&self.generation.local["resources"]["files"])?
            .iter()
            .find(|r| {
                r["sha256"] == hash && r["path"].as_str().is_some_and(|n| n.starts_with("assets/"))
            })
            .ok_or_else(|| StoreError::NotFound(hash.into()))?;
        disk::bytes(&self.path, &disk::resource_path(r)?, Some(r))
    }
    pub fn attachment(&self, owner: &str, hash: &str) -> Result<Attachment> {
        let state = self.state();
        let refs = own(state, owner)
            .filter(|r| r["sha256"] == hash)
            .collect::<Vec<_>>();
        if refs.is_empty()
            || !self.load(owner)?.bound_assets.contains(hash)
                && !refs.iter().any(|r| r["role"] == "history")
        {
            return Err(invalid("no resource grant"));
        }
        let attached = refs.iter().any(|r| {
            !matches!(
                r["role"].as_str(),
                Some("image" | "file" | "dotlottie" | "history")
            )
        });
        let row = rows(&state.media["assets"])?
            .iter()
            .find(|r| r["sha256"] == hash)
            .ok_or_else(|| invalid("missing asset"))?;
        Ok(Attachment {
            name: row["original_name"].as_str().unwrap_or(hash).into(),
            mime: string(&row["mime"])?.into(),
            bytes: self.asset(hash)?,
            attached,
        })
    }
    pub fn pending(&self) -> Vec<Receipt> {
        self.generation.ledger.pending()
    }
    pub fn active_sessions(&self) -> Vec<u64> {
        self.generation.ledger.active_sessions()
    }
}

pub(super) struct Head {
    pub now: Arc<Generation>,
    sessions: BTreeSet<u64>,
    publishes: u64,
    reclaim_bytes: u64,
}
struct Inner {
    path: PathBuf,
    lease: Lease,
    head: Mutex<Head>,
    frozen: AtomicBool,
    pause: AtomicBool,
}
impl Drop for Inner {
    fn drop(&mut self) {
        if let Ok(mut map) = ACTIVE_WRITERS.lock() {
            if map.get(&self.path).is_some_and(|w| w.strong_count() == 0) {
                map.remove(&self.path);
            }
        }
    }
}
#[derive(Clone)]
pub struct Writer(Arc<Inner>);

impl Writer {
    pub fn active_for(path: &Path) -> Option<Self> {
        let canon = path.canonicalize().ok()?;
        let map = ACTIVE_WRITERS.lock().ok()?;
        map.get(&canon).and_then(Weak::upgrade).map(Writer)
    }
    pub fn open_or_create(path: &Path) -> Result<(Self, bool)> {
        if path.join("FORMAT").is_file() {
            return Ok((Self::open(path)?, false));
        }
        if !path.try_exists()? {
            if let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
                && !parent.try_exists()?
            {
                crate::profile::create_private_dir(parent)?;
            }
            Self::create(path)?;
            return Ok((Self::open(path)?, true));
        }
        disk::create_in_existing(path)?;
        Ok((Self::open(path)?, true))
    }
    pub fn create(path: &Path) -> Result<Self> {
        disk::create(path)?;
        Self::open(path)
    }
    pub fn open(path: &Path) -> Result<Self> {
        let path = path.canonicalize()?;
        let meta = path.metadata()?;
        if !meta.is_dir()
            || meta.mode() & 0o077 != 0
            || meta.uid() != rustix::process::geteuid().as_raw()
        {
            return Err(invalid("expected a private library directory"));
        }
        crate::backup::reject_snapshot_as_vault(&path)?;
        let lease = Lease::lock(File::open(&path)?)?;
        disk::layout(&path)?;
        if path.join("local/FAILED").symlink_metadata().is_ok() {
            return Err(invalid(
                "previous media failure, preview and recover into a new library",
            ));
        }
        super::gc::resume(&path)?;
        let _guard = disk::guard(&path, false)?;
        let now = Arc::new(disk::open(&path, false)?);
        if now.seq() > 1 {
            let previous = disk::open(&path, true)?;
            if previous.seq().checked_add(1) != Some(now.seq())
                || previous.instance() != now.instance()
                || previous.pointer["root"] != now.pointer["previous"]["root"]
            {
                return Err(invalid("missing or inconsistent recovery point"));
            }
        }
        let inner = Arc::new(Inner {
            path: path.clone(),
            lease,
            head: Mutex::new(Head {
                now,
                sessions: BTreeSet::new(),
                publishes: 0,
                reclaim_bytes: 0,
            }),
            frozen: false.into(),
            pause: false.into(),
        });
        if let Ok(mut map) = ACTIVE_WRITERS.lock() {
            map.insert(path, Arc::downgrade(&inner));
        }
        Ok(Self(inner))
    }
    pub fn path(&self) -> &Path {
        &self.0.path
    }
    pub fn frozen(&self) -> bool {
        self.0.frozen.load(Ordering::Acquire)
    }
    pub fn pause_gc(&self, pause: bool) {
        self.0.pause.store(pause, Ordering::Release)
    }
    pub(super) fn freeze(&self) {
        self.0.frozen.store(true, Ordering::Release);
    }
    pub(super) fn media_failure(&self, error: &StoreError) {
        self.freeze();
        if matches!(error,StoreError::Io(e) if e.kind()!=std::io::ErrorKind::StorageFull)
            && matches!(self.0.lease.matches(self.path()), Ok(true))
        {
            let _ = disk::mark_failed(self.path());
        }
    }
    pub(super) fn head(&self) -> Result<MutexGuard<'_, Head>> {
        let head = self.0.head.lock().map_err(|_| StoreError::ReadOnly)?;
        if self.frozen() {
            return Err(StoreError::ReadOnly);
        }
        if !matches!(self.0.lease.matches(self.path()), Ok(true)) {
            self.freeze();
            return Err(invalid("writer lease no longer names this library"));
        }
        Ok(head)
    }
    pub fn snapshot(&self) -> Result<Snapshot> {
        let head = self.0.head.lock().map_err(|_| StoreError::ReadOnly)?;
        if !self.0.lease.matches(self.path())? {
            return Err(invalid("writer directory replaced"));
        }
        let guard = disk::guard(self.path(), false)?;
        Ok(Snapshot {
            path: self.path().to_owned(),
            generation: head.now.clone(),
            _guard: Arc::new(guard),
        })
    }
    pub fn next(&self, session: u64, lane: Option<&str>) -> Result<Key> {
        let head = self.head()?;
        if !head.sessions.contains(&session) {
            return Err(invalid("session not owned by this writer"));
        }
        head.now.ledger.next(session, lane)
    }
    fn publish(
        &self,
        head: &mut Head,
        mut g: Generation,
        changes: Option<&[&Attachment]>,
    ) -> Result<()> {
        let guard = disk::guard(self.path(), false)?;
        if let Err(e) = disk::write(self.path(), &head.now, &mut g, changes) {
            self.media_failure(&e);
            return Err(e);
        }
        if changes.is_some() {
            for (id, row) in &head.now.state.notes {
                if g.state
                    .notes
                    .get(id)
                    .is_none_or(|next| row["file"] != next["file"])
                {
                    head.reclaim_bytes = head
                        .reclaim_bytes
                        .saturating_add(row["file"]["byte_len"].as_u64().unwrap_or(0));
                }
            }
        }
        head.now = Arc::new(g);
        head.publishes += 1;
        drop(guard);
        // Keep disk usage minimal by running fast automatic GC frequently.
        if (head.publishes >= 8 || head.reclaim_bytes >= 512 << 10)
            && (changes.is_none() || head.publishes >= 16 || head.reclaim_bytes >= 1 << 20)
            && !self.0.pause.load(Ordering::Acquire)
        {
            match super::gc::automatic(self.path(), &head.now) {
                Ok(()) => {
                    head.reclaim_bytes = 0;
                    head.publishes = 0;
                }
                Err(StoreError::VaultBusy) => {}
                Err(e) => {
                    self.media_failure(&e);
                    return Err(e);
                }
            }
        }
        Ok(())
    }

    /// Reclaim all unreferenced manifests, receipts, superseded notes, and orphan assets immediately.
    pub fn compact_now(&self) -> Result<()> {
        if self.0.pause.load(Ordering::Acquire) {
            return Ok(());
        }
        let mut head = self.head()?;
        match super::gc::automatic(self.path(), &head.now) {
            Ok(()) => {
                head.reclaim_bytes = 0;
                head.publishes = 0;
                Ok(())
            }
            Err(StoreError::VaultBusy) => Ok(()),
            Err(e) => Err(e),
        }
    }
    pub fn begin(&self) -> Result<u64> {
        let mut head = self.head()?;
        let mut g = (*head.now).clone();
        let session = g.ledger.begin()?;
        self.publish(&mut head, g, None)?;
        head.sessions.insert(session);
        Ok(session)
    }
    pub fn ack(&self, key: &Key) -> Result<()> {
        self.ack_many(std::slice::from_ref(key))
    }
    pub fn ack_many(&self, keys: &[Key]) -> Result<()> {
        let mut head = self.head()?;
        if keys.is_empty() {
            return Ok(());
        }
        let mut g = (*head.now).clone();
        for key in keys {
            g.ledger.ack(key)?;
        }
        self.publish(&mut head, g, None)
    }
    pub fn close(&self, session: u64) -> Result<()> {
        let mut head = self.head()?;
        let mut g = (*head.now).clone();
        g.ledger.close(session)?;
        self.publish(&mut head, g, None)?;
        head.sessions.remove(&session);
        Ok(())
    }
    pub fn commit(&self, batch: &[Request]) -> Result<Vec<Receipt>> {
        let first = batch.first().ok_or_else(|| invalid("empty commit"))?;
        if batch.len() > 1
            && (first.key.lane.is_none()
                || batch.iter().any(|r| {
                    r.key.session != first.key.session
                        || r.key.lane != first.key.lane
                        || !matches!(r.action, Action::Edit { .. })
                }))
        {
            return Err(invalid("edits must share one note and one session"));
        }
        let mut head = self.head()?;
        let mut g = (*head.now).clone();
        let seq = g
            .seq()
            .checked_add(1)
            .ok_or_else(|| invalid("generation overflow"))?;
        let mut replies = Vec::with_capacity(batch.len());
        let mut replay = None;
        let mut cursor = None;
        let ordinary=batch.len()>1 && batch.iter().all(|r|r.assets.is_empty() &&
            matches!(&r.action,Action::Edit{tx,..} if tx.object_ops.is_empty() && !tx.label.starts_with("Undo: ") && !tx.label.starts_with("Redo: ")))
            && first.key.lane.as_ref().and_then(|id|g.state.docs.get(id)).is_some_and(|d|
                d["objects"].as_array().is_some_and(Vec::is_empty) && d["bound"].as_array().is_some_and(Vec::is_empty));
        for req in batch {
            let digest = req.fingerprint()?;
            let found = g.ledger.lookup(&req.key, &digest)?;
            if replay
                .replace(found.is_some())
                .is_some_and(|old| old != found.is_some())
            {
                return Err(invalid("mixed new and repeated requests"));
            }
            if let Some(receipt) = found {
                replies.push(receipt);
                continue;
            }
            if !head.sessions.contains(&req.key.session) {
                return Err(invalid("expired writer session"));
            }
            let state = Arc::make_mut(&mut g.state);
            let mut receipt = if ordinary {
                req.plain(state, seq, digest, &mut cursor)?
            } else {
                req.apply(state, seq, digest, &g.versions)?
            };
            if req.key.lane.is_none() {
                let chains = operations::changed_chains(&head.now.state, state)?;
                for (id, row) in &state.notes {
                    if head.now.state.notes.get(id) != Some(row) || chains.contains(id) {
                        receipt
                            .revisions
                            .insert(id.clone(), super::model::number(&row["head_rev"])?);
                    }
                }
            }
            g.ledger.record(receipt.clone())?;
            replies.push(receipt);
        }
        if replay == Some(true) {
            return Ok(replies);
        }
        if let Some(sheet) = cursor {
            let state = Arc::make_mut(&mut g.state);
            let id = &sheet.id.0;
            Arc::make_mut(state.docs.get_mut(id).unwrap())["source"] =
                serde_json::Value::String(sheet.text_string());
            super::set_bindings(state, id, &BTreeSet::new(), &BTreeSet::new())?;
        }
        operations::validate(&g.state)?;
        let assets = batch.iter().flat_map(|r| &r.assets).collect::<Vec<_>>();
        self.publish(&mut head, g, Some(&assets))?;
        Ok(replies)
    }

    /// Validate, apply, and publish a single structural operation in one generation
    /// (one `publish` / `fsync`) without opening/acking/closing a multi-step session.
    pub fn commit_one(
        &self,
        op: operations::Operation,
        now: i64,
        assets: Vec<Attachment>,
    ) -> Result<Receipt> {
        let mut head = self.head()?;
        let mut g = (*head.now).clone();
        let base = g.seq();
        let seq = base
            .checked_add(1)
            .ok_or_else(|| invalid("generation overflow"))?;
        let s = g.ledger.begin()?;
        let key = g.ledger.next(s, None)?;
        let req = Request {
            key: key.clone(),
            now,
            action: Action::Structure { base, op },
            assets,
        };
        let digest = req.fingerprint()?;
        let state = Arc::make_mut(&mut g.state);
        let mut receipt = req.apply(state, seq, digest, &g.versions)?;
        let chains = operations::changed_chains(&head.now.state, state)?;
        for (id, row) in &state.notes {
            if head.now.state.notes.get(id) != Some(row) || chains.contains(id) {
                receipt
                    .revisions
                    .insert(id.clone(), super::model::number(&row["head_rev"])?);
            }
        }
        operations::validate(&g.state)?;
        g.ledger.record(receipt.clone())?;
        g.ledger.ack(&key)?;
        g.ledger.close(s)?;
        let asset_refs = req.assets.iter().collect::<Vec<_>>();
        self.publish(&mut head, g, Some(&asset_refs))?;
        Ok(receipt)
    }

    fn record_internal_receipt(g: &mut Generation, seq: u64, tag: &str) -> Result<()> {
        let s = g.ledger.begin()?;
        let key = g.ledger.next(s, None)?;
        let digest = super::format::digest(format!("internal:{tag}:{seq}"));
        g.ledger.record(Receipt {
            key: key.clone(),
            digest,
            base: seq.saturating_sub(1),
            sequence: seq,
            revisions: std::collections::BTreeMap::new(),
            created: Vec::new(),
        })?;
        g.ledger.ack(&key)?;
        g.ledger.close(s)?;
        Ok(())
    }

    pub fn create_version(&self, sheet_id: &str, name: &str, now: i64) -> Result<String> {
        let mut head = self.head()?;
        let mut g = (*head.now).clone();
        let seq = g
            .seq()
            .checked_add(1)
            .ok_or_else(|| invalid("generation overflow"))?;
        let state = Arc::make_mut(&mut g.state);
        let row = state
            .notes
            .get(sheet_id)
            .ok_or_else(|| StoreError::NotFound(sheet_id.into()))?;
        if row["deleted"] != 0 {
            return Err(StoreError::NotFound(sheet_id.into()));
        }
        let doc = state
            .docs
            .get(sheet_id)
            .ok_or_else(|| invalid("missing original document"))?
            .clone();
        let version_id = uuid::Uuid::new_v4().to_string();
        let rev = super::model::number(&row["head_rev"])?;
        let order_key = state
            .history
            .iter()
            .filter_map(|h| h["order_key"].as_i64())
            .max()
            .unwrap_or(0)
            + 1;
        state.history.push(json!({
            "id": version_id,
            "sheet_id": sheet_id,
            "label": name,
            "rev": rev,
            "created_at": now,
            "order_key": order_key,
            "file": null,
        }));
        g.versions.insert(version_id.clone(), doc);
        operations::validate(&g.state)?;
        Self::record_internal_receipt(&mut g, seq, "create_version")?;
        self.publish(&mut head, g, Some(&[]))?;
        Ok(version_id)
    }

    pub fn restore_version(
        &self,
        sheet_id: &str,
        version_id: &str,
        expected_rev: Option<u64>,
        now: i64,
    ) -> Result<NoteSnapshot> {
        let mut head = self.head()?;
        let mut g = (*head.now).clone();
        let seq = g
            .seq()
            .checked_add(1)
            .ok_or_else(|| invalid("generation overflow"))?;
        let version_doc = g
            .versions
            .get(version_id)
            .ok_or_else(|| StoreError::NotFound(version_id.into()))?
            .clone();
        let state = Arc::make_mut(&mut g.state);
        let row = state
            .notes
            .get(sheet_id)
            .ok_or_else(|| StoreError::NotFound(sheet_id.into()))?;
        if row["deleted"] != 0 {
            return Err(StoreError::NotFound(sheet_id.into()));
        }
        let cur_rev = super::model::number(&row["head_rev"])?;
        if let Some(exp) = expected_rev
            && cur_rev != exp
        {
            return Err(StoreError::Core(sanxiu_core::CoreError::RevisionMismatch {
                expected: sanxiu_core::Revision(exp),
                actual: sanxiu_core::Revision(cur_rev),
            }));
        }
        if version_doc["id"].as_str() != Some(sheet_id) {
            return Err(StoreError::NotFound(version_id.into()));
        }
        let next_rev = cur_rev + 1;
        let bound = super::model::hashes(&version_doc["bound"])?;
        let mut new_doc = (*version_doc).clone();
        new_doc["revision"] = json!(next_rev);
        if let Some(row_mut) = state.notes.get_mut(sheet_id) {
            row_mut["head_rev"] = json!(next_rev);
            row_mut["updated_at"] = json!(now);
        }
        state.docs.insert(sheet_id.to_owned(), Arc::new(new_doc));
        // Re-grant historical asset bindings that belong to this version.
        super::set_bindings(state, sheet_id, &bound, &BTreeSet::new())?;
        operations::validate(&g.state)?;
        Self::record_internal_receipt(&mut g, seq, "restore_version")?;
        self.publish(&mut head, g, Some(&[]))?;
        load(&head.now.state, sheet_id)
    }

    pub fn purge_trashed(&self, ids: &[String]) -> Result<usize> {
        if ids.is_empty() {
            return Ok(0);
        }
        let mut head = self.head()?;
        let mut g = (*head.now).clone();
        let seq = g
            .seq()
            .checked_add(1)
            .ok_or_else(|| invalid("generation overflow"))?;
        let state = Arc::make_mut(&mut g.state);
        let mut purged_ids = BTreeSet::new();
        for id in ids {
            if let Some(row) = state.notes.get(id.as_str())
                && row["deleted"] != 0
            {
                state.notes.remove(id.as_str());
                state.docs.remove(id.as_str());
                purged_ids.insert(id.as_str());
            }
        }
        let purged = purged_ids.len();
        if purged == 0 {
            return Ok(0);
        }
        for row in state.notes.values_mut() {
            let matches_purged = row
                .get("derived_from")
                .and_then(|from| {
                    from.get("id")
                        .and_then(serde_json::Value::as_str)
                        .or_else(|| from.as_str())
                })
                .is_some_and(|src_id| purged_ids.contains(src_id));
            if matches_purged && let Some(obj) = row.as_object_mut() {
                obj.remove("derived_from");
            }
        }
        if let Some(trash) = state.directory["trash"].as_array_mut() {
            trash.retain(|t| {
                !t["entity_id"]
                    .as_str()
                    .is_some_and(|id| purged_ids.contains(id))
            });
        }
        state.history.retain(|h| {
            let keep = !h["sheet_id"]
                .as_str()
                .is_some_and(|id| purged_ids.contains(id));
            if !keep && let Some(vid) = h["id"].as_str() {
                g.versions.remove(vid);
            }
            keep
        });
        for key in [
            "sheet_keywords",
            "sheet_goals",
            "sheet_pins",
            "glue_members",
        ] {
            if let Some(arr) = state.relations[key].as_array_mut() {
                arr.retain(|r| {
                    !r["sheet_id"]
                        .as_str()
                        .is_some_and(|id| purged_ids.contains(id))
                });
            }
        }
        if let Some(refs) = state.media["asset_refs"].as_array_mut() {
            refs.retain(|r| {
                !(r["owner_kind"] == "sheet"
                    && r["owner_id"]
                        .as_str()
                        .is_some_and(|id| purged_ids.contains(id)))
            });
        }
        let referenced_hashes: BTreeSet<String> = state.media["asset_refs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|r| r["sha256"].as_str().map(str::to_owned))
            .collect();
        if let Some(assets) = state.media["assets"].as_array_mut() {
            assets.retain(|a| {
                a["sha256"]
                    .as_str()
                    .is_some_and(|h| referenced_hashes.contains(h))
            });
        }
        if let Some(files) = g.local["resources"]["files"].as_array_mut() {
            files.retain(|r| {
                let path = r["path"].as_str().unwrap_or("");
                if path.starts_with("assets/") {
                    r["sha256"]
                        .as_str()
                        .is_some_and(|h| referenced_hashes.contains(h))
                } else {
                    true
                }
            });
        }
        operations::validate(&g.state)?;
        Self::record_internal_receipt(&mut g, seq, "purge_trashed")?;
        self.publish(&mut head, g, Some(&[]))?;
        Ok(purged)
    }

    pub fn renew_identity(&self, renew_origin: bool) -> Result<()> {
        let mut head = self.head()?;
        let mut g = (*head.now).clone();
        let seq = g
            .seq()
            .checked_add(1)
            .ok_or_else(|| invalid("generation overflow"))?;
        let new_id = uuid::Uuid::new_v4().to_string();
        g.local["sync_local_id"] = json!(new_id);
        if renew_origin {
            g.local["sync_origin_id"] = json!(uuid::Uuid::new_v4().to_string());
        } else if g
            .local
            .get("sync_origin_id")
            .and_then(|v| v.as_str())
            .is_none_or(str::is_empty)
        {
            g.local["sync_origin_id"] = json!(head.now.instance());
        }
        Self::record_internal_receipt(&mut g, seq, "renew_identity")?;
        self.publish(&mut head, g, Some(&[]))
    }

    /// Atomically apply a P2P-merged Plan B state in a single generation commit,
    /// then reclaim superseded files immediately to keep disk usage bounded (~1.0x).
    pub fn apply_p2p_state<F>(&self, mutate: F) -> Result<()>
    where
        F: FnOnce(
            &mut State,
            &mut std::collections::BTreeMap<String, Arc<serde_json::Value>>,
        ) -> Result<Vec<Attachment>>,
    {
        let mut head = self.head()?;
        let mut g = (*head.now).clone();
        let seq = g
            .seq()
            .checked_add(1)
            .ok_or_else(|| invalid("generation overflow"))?;
        let state = Arc::make_mut(&mut g.state);
        let attachments = mutate(state, &mut g.versions)?;
        operations::validate(&g.state)?;
        Self::record_internal_receipt(&mut g, seq, "p2p_sync")?;
        let refs: Vec<&Attachment> = attachments.iter().collect();
        self.publish(&mut head, g, Some(&refs))?;
        for _ in 0..5 {
            match super::gc::automatic(self.path(), &head.now) {
                Err(StoreError::VaultBusy) => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                _ => break,
            }
        }
        Ok(())
    }
}
