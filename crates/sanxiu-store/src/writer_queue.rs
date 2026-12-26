//! Single-writer Plan B file-library store handle (`WriterStore`).
//! All durable writes commit through `file_library::Writer` into lossless UTF-8 JSON
//! originals + sharded manifests, and incrementally update the disposable `cache/index.sqlite`.
use crate::assets::{AssetStore, PendingAsset};
use crate::file_library::{
    Action, Attachment, Receipt, Request, Writer,
    index::IndexUpdater,
    operations::Operation,
};
use crate::library::{WorkspaceExtras, WorkspaceState, persist_workspace};
use crate::schema::StoreError;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use sanxiu_core::{
    EditTransaction, FolderId, InlineObject, ObjectKind, Revision, NoteId, NoteSnapshot,
};

/// Fault injection points for durability tests (never fills real user disk).
#[derive(Debug, Clone, Default)]
pub struct FaultInjector {
    pub fail_before_commit: bool,
    pub fail_after_commit_before_ack: bool,
    pub simulate_disk_full: bool,
    pub force_read_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DurableReceipt {
    pub sheet_id: NoteId,
    pub rev: Revision,
    pub bound_assets: Arc<BTreeSet<String>>,
}

/// Resolves only after the Plan B commit has persisted or failed.
#[derive(Debug)]
#[must_use = "queue admission is not durable storage; consume the completion"]
pub struct PendingCommit {
    pub sheet_id: NoteId,
    pub tx_id: String,
    pub base_rev: Revision,
    rx: mpsc::Receiver<Result<DurableReceipt, StoreError>>,
}

impl PendingCommit {
    pub fn wait(self) -> Result<DurableReceipt, StoreError> {
        self.rx.recv().map_err(|_| writer_closed())?
    }

    pub fn try_result(&self) -> Option<Result<DurableReceipt, StoreError>> {
        match self.rx.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Err(writer_closed())),
        }
    }
}

fn writer_closed() -> StoreError {
    StoreError::IntegrityFailed("writer closed before acknowledging request".into())
}

enum StoreCommand {
    CommitTx {
        sheet_id: NoteId,
        tx: Box<EditTransaction>,
        now_secs: i64,
        reply: mpsc::Sender<Result<DurableReceipt, StoreError>>,
        track_failure: bool,
        pending: Vec<PendingAsset>,
    },
    Workspace {
        state: WorkspaceState,
        extras: WorkspaceExtras,
    },
    Flush(mpsc::Sender<Result<(), StoreError>>),
    Shutdown,
}

fn ensure_flushed(failures: &HashMap<NoteId, (String, String)>) -> Result<(), StoreError> {
    if let Some((id, (tx, reason))) = failures.iter().next() {
        return Err(StoreError::IntegrityFailed(format!(
            "unsaved transaction {tx} in sheet {}: {reason}",
            id.0
        )));
    }
    Ok(())
}

/// Single-writer Plan B file-library store handle.
pub struct WriterStore {
    root: PathBuf,
    db_path: PathBuf,
    writer: Writer,
    session: u64,
    index: Arc<Mutex<Option<IndexUpdater>>>,
    assets: AssetStore,
    tx: mpsc::Sender<StoreCommand>,
    faults: Arc<Mutex<FaultInjector>>,
    read_only: bool,
    new_library: bool,
    worker: Option<thread::JoinHandle<()>>,
}

impl WriterStore {
    pub fn open(root_dir: impl AsRef<Path>) -> Result<Self, StoreError> {
        Self::open_inner(root_dir.as_ref())
    }

    /// A top-level window or writing CLI must own its own exclusive lease.
    pub fn open_exclusive(root: impl AsRef<Path>) -> Result<Self, StoreError> {
        Self::open_inner(root.as_ref())
    }

    fn open_inner(root: &Path) -> Result<Self, StoreError> {
        if !root.try_exists()? {
            crate::backup::reject_snapshot_as_vault(root)?;
        }
        if !root.join("FORMAT").is_file()
            && root.is_dir()
            && crate::vault_lock::contains_repository_files(root)
        {
            return Err(StoreError::IntegrityFailed(
                "this folder is a sync repository, not a writable library".into(),
            ));
        }
        let (writer, new_library) = Writer::open_or_create(root)?;
        let root = writer.path().to_owned();
        let db_path = root.join("FORMAT");
        let session = writer.begin()?;
        let assets = AssetStore::for_vault(root.join("assets"), false)?;
        let faults = Arc::new(Mutex::new(FaultInjector::default()));
        let index = Arc::new(Mutex::new(
            crate::file_library::fast::FastView::open(&root)
                .ok()
                .and_then(|v| IndexUpdater::open_or_create(&v).ok()),
        ));

        let (tx, rx) = mpsc::channel::<StoreCommand>();
        let worker_writer = writer.clone();
        let worker_faults = faults.clone();
        let worker_index = index.clone();
        let worker_root = root.clone();

        let worker = thread::spawn(move || {
            let mut failures: HashMap<NoteId, (String, String)> = HashMap::new();
            let mut receipts: HashMap<String, DurableReceipt> = HashMap::new();
            let mut receipt_order: VecDeque<String> = VecDeque::new();
            while let Ok(cmd) = rx.recv() {
                match cmd {
                    StoreCommand::CommitTx {
                        sheet_id,
                        tx,
                        now_secs,
                        reply,
                        track_failure,
                        pending,
                    } => {
                        let tx_id = tx.id.0.clone();
                        let res = execute_commit_tx(
                            &worker_writer,
                            session,
                            &sheet_id,
                            *tx,
                            now_secs,
                            &pending,
                            &worker_faults,
                            &mut failures,
                            &mut receipts,
                            &mut receipt_order,
                        );
                        if track_failure {
                            match &res {
                                Ok(_) => {
                                    failures.remove(&sheet_id);
                                }
                                Err(err) => {
                                    failures.insert(
                                        sheet_id.clone(),
                                        (tx_id, err.to_string()),
                                    );
                                }
                            }
                        }
                        if res.is_ok() {
                            catch_up_index(&worker_index, &worker_root);
                        }
                        let _ = reply.send(res);
                    }
                    StoreCommand::Workspace { state, extras } => {
                        let _ = persist_workspace(&worker_root, &state, Some(&extras));
                    }
                    StoreCommand::Flush(reply) => {
                        let _ = reply.send(ensure_flushed(&failures));
                    }
                    StoreCommand::Shutdown => break,
                }
            }
        });

        Ok(Self {
            root,
            db_path,
            writer,
            session,
            index,
            assets,
            tx,
            faults,
            read_only: false,
            new_library,
            worker: Some(worker),
        })
    }

    pub fn vault_root(&self) -> &Path {
        &self.root
    }

    /// Returns `vault_root/FORMAT` so callers doing `.parent()` get `vault_root`.
    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn writer(&self) -> &Writer {
        &self.writer
    }

    pub fn assets(&self) -> &AssetStore {
        &self.assets
    }

    pub fn is_new_library(&self) -> bool {
        self.new_library
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only
            || self.writer.frozen()
            || self.faults.lock().is_ok_and(|f| f.force_read_only)
    }

    pub fn set_faults(&self, f: FaultInjector) {
        if let Ok(mut guard) = self.faults.lock() {
            *guard = f;
        }
    }

    pub fn enqueue_workspace(
        &self,
        state: WorkspaceState,
        extras: WorkspaceExtras,
    ) -> Result<(), StoreError> {
        self.tx
            .send(StoreCommand::Workspace { state, extras })
            .map_err(|_| writer_closed())
    }

    pub fn flush(&self) -> Result<(), StoreError> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(StoreCommand::Flush(tx))
            .map_err(|_| writer_closed())?;
        rx.recv().map_err(|_| writer_closed())?
    }

    /// Reclaim all unreferenced files and compact the local SQLite index.
    pub fn compact_now(&self) -> Result<(), StoreError> {
        if self.is_read_only() {
            return Ok(());
        }
        let _ = self.flush();
        self.writer.compact_now()?;
        crate::file_library::index::compact_index(&self.root);
        Ok(())
    }

    pub(crate) fn commit_operation(
        &self,
        op: Operation,
        now_secs: i64,
        assets: Vec<Attachment>,
    ) -> Result<Receipt, StoreError> {
        self.check_writable()?;
        self.flush()?;
        let base = self.writer.snapshot()?.seq();
        let key = self.writer.next(self.session, None)?;
        let req = Request {
            key: key.clone(),
            now: now_secs,
            action: Action::Structure { base, op },
            assets,
        };
        let replies = self.writer.commit(&[req])?;
        let _ = self.writer.ack(&key);
        catch_up_index(&self.index, &self.root);
        replies
            .into_iter()
            .next()
            .ok_or_else(|| StoreError::IntegrityFailed("missing commit receipt".into()))
    }

    fn check_writable(&self) -> Result<(), StoreError> {
        if self.is_read_only() {
            return Err(StoreError::ReadOnly);
        }
        let faults = self.faults.lock().map_err(|_| StoreError::ReadOnly)?.clone();
        if faults.simulate_disk_full {
            return Err(std::io::Error::from(std::io::ErrorKind::StorageFull).into());
        }
        if faults.fail_before_commit {
            return Err(StoreError::InjectedFault("before_commit".into()));
        }
        Ok(())
    }

    pub fn gc_orphan_assets(&self) -> Result<usize, StoreError> {
        self.check_writable()?;
        self.flush()?;
        let preview = self.writer.preview()?;
        let count = preview.candidates.len() + preview.attachments.len();
        if count > 0 {
            self.writer.collect(&preview, true)?;
        }
        Ok(count)
    }

    pub fn import_asset_for_sheet(
        &self,
        sheet_id: &NoteId,
        source: impl AsRef<Path>,
        mime: &str,
        _role: &str,
        now_secs: i64,
    ) -> Result<sanxiu_core::AssetHash, StoreError> {
        self.check_writable()?;
        self.flush()?;
        let source = source.as_ref();
        let bytes = std::fs::read(source)?;
        let name = source
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "asset".into());
        let att = Attachment {
            name,
            mime: mime.to_owned(),
            bytes,
            attached: true,
        };
        let hash = att.hash();
        self.commit_operation(
            Operation::Attach {
                id: sheet_id.0.clone(),
            },
            now_secs,
            vec![att],
        )?;
        Ok(sanxiu_core::AssetHash(hash))
    }

    pub fn create_sheet(
        &self,
        sheet: NoteSnapshot,
        now_secs: i64,
    ) -> Result<DurableReceipt, StoreError> {
        let id = sheet.id.clone();
        self.commit_operation(
            Operation::Create {
                id: sheet.id.0.clone(),
                group: sheet.group_id.0.clone(),
                source: sheet.text_string(),
                objects: sheet.objects.clone(),
            },
            now_secs,
            Vec::new(),
        )?;
        let saved = self.load_sheet(&id)?;
        Ok(DurableReceipt {
            sheet_id: saved.id,
            rev: saved.rev,
            bound_assets: saved.bound_assets,
        })
    }

    pub fn create_sheet_at_start(
        &self,
        sheet: NoteSnapshot,
        now_secs: i64,
    ) -> Result<DurableReceipt, StoreError> {
        let id = sheet.id.clone();
        self.commit_operation(
            Operation::CreateAtStart {
                id: sheet.id.0.clone(),
                group: sheet.group_id.0.clone(),
                source: sheet.text_string(),
                objects: sheet.objects.clone(),
            },
            now_secs,
            Vec::new(),
        )?;
        let saved = self.load_sheet(&id)?;
        Ok(DurableReceipt {
            sheet_id: saved.id,
            rev: saved.rev,
            bound_assets: saved.bound_assets,
        })
    }

    pub fn create_seeded_project(
        &self,
        pid: FolderId,
        name: &str,
        seeds: &[(&str, &str)],
        now_secs: i64,
    ) -> Result<crate::m04_ops::ProjectLayout, StoreError> {
        self.commit_operation(
            Operation::CreateProject {
                id: pid.0.clone(),
                name: name.to_owned(),
                study: false,
            },
            now_secs,
            Vec::new(),
        )?;
        let main_group = FolderId(format!("{}-main", pid.0));
        let pending_group = FolderId(format!("{}-pending", pid.0));
        let templates_group = FolderId(format!("{}-templates", pid.0));
        for (target_suffix, body) in seeds {
            let target = match *target_suffix {
                "pending" => &pending_group,
                "templates" => &templates_group,
                _ => &main_group,
            };
            let snap = NoteSnapshot::new(NoteId::generate(), target.clone(), *body);
            self.create_sheet(snap, now_secs)?;
        }
        Ok(crate::m04_ops::ProjectLayout {
            project_id: pid,
            is_study: false,
            main_group_id: main_group,
            pending_group_id: pending_group,
            templates_group_id: templates_group,
        })
    }

    pub fn commit_transaction(
        &self,
        sheet_id: NoteId,
        tx: EditTransaction,
        now_secs: i64,
    ) -> Result<DurableReceipt, StoreError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.tx
            .send(StoreCommand::CommitTx {
                sheet_id,
                tx: Box::new(tx),
                now_secs,
                reply: reply_tx,
                track_failure: false,
                pending: Vec::new(),
            })
            .map_err(|_| writer_closed())?;
        reply_rx.recv().map_err(|_| writer_closed())?
    }

    pub fn commit_transaction_async(
        &self,
        sheet_id: NoteId,
        tx: EditTransaction,
        now_secs: i64,
    ) -> Result<PendingCommit, StoreError> {
        self.commit_transaction_with_assets_async(sheet_id, tx, now_secs, Vec::new())
    }

    pub fn commit_transaction_with_assets_async(
        &self,
        sheet_id: NoteId,
        tx: EditTransaction,
        now_secs: i64,
        pending: Vec<PendingAsset>,
    ) -> Result<PendingCommit, StoreError> {
        let tx_id = tx.id.0.clone();
        let base_rev = tx.base_rev;
        let (reply_tx, reply_rx) = mpsc::channel();
        self.tx
            .send(StoreCommand::CommitTx {
                sheet_id: sheet_id.clone(),
                tx: Box::new(tx),
                now_secs,
                reply: reply_tx,
                track_failure: true,
                pending,
            })
            .map_err(|_| writer_closed())?;
        Ok(PendingCommit {
            sheet_id,
            tx_id,
            base_rev,
            rx: reply_rx,
        })
    }

    pub fn load_sheet(&self, sheet_id: &NoteId) -> Result<NoteSnapshot, StoreError> {
        self.flush()?;
        self.writer.snapshot()?.load(&sheet_id.0)
    }

    pub fn split_note(
        &self,
        sheet_id: &NoteId,
        split_byte: usize,
        _manual_order_group: bool,
        now_secs: i64,
    ) -> Result<(NoteSnapshot, NoteSnapshot, Option<String>), StoreError> {
        let receipt = self.commit_operation(
            Operation::Split {
                id: sheet_id.0.clone(),
                at: split_byte,
            },
            now_secs,
            Vec::new(),
        )?;
        let right_id = receipt
            .created
            .first()
            .cloned()
            .ok_or_else(|| StoreError::IntegrityFailed("missing split right id".into()))?;
        let chain_id = receipt.created.get(1).cloned();
        let snap = self.writer.snapshot()?;
        let left = snap.load(&sheet_id.0)?;
        let right = snap.load(&right_id)?;
        let chain = chain_id.or_else(|| {
            snap.state().relations["glue_members"]
                .as_array()
                .and_then(|arr| {
                    arr.iter()
                        .find(|r| r["sheet_id"] == sheet_id.0.as_str())
                        .and_then(|r| r["chain_id"].as_str())
                        .map(str::to_owned)
                })
        });
        Ok((left, right, chain))
    }

    pub fn split_if_current(
        &self,
        id: &NoteId,
        rev: u64,
        split_byte: usize,
        manual: bool,
        now_secs: i64,
    ) -> Result<(NoteSnapshot, NoteSnapshot, Option<String>), StoreError> {
        let cur = self.load_sheet(id)?;
        if cur.rev.0 != rev {
            return Err(StoreError::Core(sanxiu_core::CoreError::RevisionMismatch {
                expected: Revision(rev),
                actual: cur.rev,
            }));
        }
        self.split_note(id, split_byte, manual, now_secs)
    }

    pub fn glue_sheets(&self, ids: &[NoteId]) -> Result<String, StoreError> {
        let receipt = self.commit_operation(
            Operation::Glue {
                ids: ids.iter().map(|i| i.0.clone()).collect(),
            },
            now_unix_secs(),
            Vec::new(),
        )?;
        if let Some(cid) = receipt.created.first() {
            return Ok(cid.clone());
        }
        let snap = self.writer.snapshot()?;
        let first = ids
            .first()
            .ok_or_else(|| StoreError::IntegrityFailed("empty glue selection".into()))?;
        snap.state().relations["glue_members"]
            .as_array()
            .and_then(|arr| {
                arr.iter()
                    .find(|r| r["sheet_id"] == first.0.as_str())
                    .and_then(|r| r["chain_id"].as_str())
                    .map(str::to_owned)
            })
            .ok_or_else(|| StoreError::IntegrityFailed("missing glue chain".into()))
    }

    pub fn extend_glue_chain(&self, chain_id: &str, ids: &[NoteId]) -> Result<(), StoreError> {
        let mut all = self.list_glued_sheets(chain_id)?;
        for id in ids {
            if !all.contains(id) {
                all.push(id.clone());
            }
        }
        let _ = self.glue_sheets(&all)?;
        Ok(())
    }

    pub fn unglue_chain(&self, chain_id: &str) -> Result<(), StoreError> {
        self.commit_operation(
            Operation::UnglueChain {
                chain_id: chain_id.to_owned(),
            },
            now_unix_secs(),
            Vec::new(),
        )?;
        Ok(())
    }

    pub fn unglue_sheet(&self, sheet_id: &NoteId) -> Result<(), StoreError> {
        self.commit_operation(
            Operation::Unglue {
                id: sheet_id.0.clone(),
            },
            now_unix_secs(),
            Vec::new(),
        )?;
        Ok(())
    }

    pub fn merge_notes(
        &self,
        left_id: &NoteId,
        right_id: &NoteId,
        separator: &str,
        now_secs: i64,
    ) -> Result<NoteSnapshot, StoreError> {
        self.merge_many(&[left_id.clone(), right_id.clone()], separator, now_secs)
    }

    pub fn merge_many(
        &self,
        ids: &[NoteId],
        separator: &str,
        now_secs: i64,
    ) -> Result<NoteSnapshot, StoreError> {
        let first = ids
            .first()
            .ok_or_else(|| StoreError::IntegrityFailed("empty merge selection".into()))?;
        self.commit_operation(
            Operation::Merge {
                ids: ids.iter().map(|i| i.0.clone()).collect(),
                separator: separator.to_owned(),
            },
            now_secs,
            Vec::new(),
        )?;
        self.load_sheet(first)
    }

    pub fn merge_many_if_current(
        &self,
        ids: &[NoteId],
        revs: &[u64],
        separator: &str,
        now_secs: i64,
    ) -> Result<NoteSnapshot, StoreError> {
        if ids.len() != revs.len() {
            return Err(StoreError::IntegrityFailed("revision list length mismatch".into()));
        }
        let snap = self.writer.snapshot()?;
        for (id, &exp) in ids.iter().zip(revs.iter()) {
            let cur = snap.load(&id.0)?;
            if cur.rev.0 != exp {
                return Err(StoreError::Core(sanxiu_core::CoreError::RevisionMismatch {
                    expected: Revision(exp),
                    actual: cur.rev,
                }));
            }
        }
        self.merge_many(ids, separator, now_secs)
    }

    pub fn restore_snapshot(
        &self,
        sheet: NoteSnapshot,
        now_secs: i64,
    ) -> Result<DurableReceipt, StoreError> {
        let id = sheet.id.clone();
        self.commit_operation(
            Operation::RestoreSnapshot {
                id: sheet.id.0.clone(),
                source: sheet.text_string(),
                objects: sheet.objects.clone(),
            },
            now_secs,
            Vec::new(),
        )?;
        let saved = self.load_sheet(&id)?;
        Ok(DurableReceipt {
            sheet_id: saved.id,
            rev: saved.rev,
            bound_assets: saved.bound_assets,
        })
    }

    pub fn list_glued_sheets(&self, chain_id: &str) -> Result<Vec<NoteId>, StoreError> {
        let snap = self.writer.snapshot()?;
        let mut rows: Vec<(i64, String)> = snap.state().relations["glue_members"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| r["chain_id"].as_str() == Some(chain_id))
            .filter_map(|r| {
                Some((
                    r["seq"].as_i64().unwrap_or(0),
                    r["sheet_id"].as_str()?.to_owned(),
                ))
            })
            .collect();
        rows.sort_by_key(|(seq, _)| *seq);
        Ok(rows.into_iter().map(|(_, id)| NoteId(id)).collect())
    }

    pub fn create_version(
        &self,
        sheet_id: &NoteId,
        label: &str,
        now_secs: i64,
    ) -> Result<String, StoreError> {
        self.check_writable()?;
        self.flush()?;
        let id = self.writer.create_version(&sheet_id.0, label, now_secs)?;
        catch_up_index(&self.index, &self.root);
        Ok(id)
    }

    pub fn purge_trashed_sheets(&self, cutoff_secs: i64) -> Result<usize, StoreError> {
        self.expire_trash(cutoff_secs)
    }

    pub fn expire_trash(&self, cutoff_secs: i64) -> Result<usize, StoreError> {
        self.check_writable()?;
        self.flush()?;
        let snap = self.writer.snapshot()?;
        let mut expired = Vec::new();
        if let Some(trash) = snap.state().directory["trash"].as_array() {
            for item in trash {
                if item["entity_kind"] == "sheet"
                    && item["deleted_at"].as_i64().unwrap_or(i64::MAX) <= cutoff_secs
                    && let Some(id) = item["entity_id"].as_str()
                {
                    expired.push(id.to_owned());
                }
            }
        }
        let purged = self.writer.purge_trashed(&expired)?;
        if purged > 0 {
            catch_up_index(&self.index, &self.root);
        }
        Ok(purged)
    }

    pub fn restore_if_current(
        &self,
        id: &NoteId,
        version: &str,
        expected: Revision,
        now_secs: i64,
    ) -> Result<NoteSnapshot, StoreError> {
        self.check_writable()?;
        self.flush()?;
        let snap = self
            .writer
            .restore_version(&id.0, version, Some(expected.0), now_secs)?;
        catch_up_index(&self.index, &self.root);
        Ok(snap)
    }

    pub fn restore_version(
        &self,
        sheet_id: &NoteId,
        version_id: &str,
        now_secs: i64,
    ) -> Result<NoteSnapshot, StoreError> {
        self.check_writable()?;
        self.flush()?;
        let snap = self
            .writer
            .restore_version(&sheet_id.0, version_id, None, now_secs)?;
        catch_up_index(&self.index, &self.root);
        Ok(snap)
    }
}

impl Drop for WriterStore {
    fn drop(&mut self) {
        let _ = self.tx.send(StoreCommand::Shutdown);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
        let _ = self.writer.close(self.session);
    }
}

const MAX_CACHED_RECEIPTS: usize = 2048;

#[allow(clippy::too_many_arguments)]
fn execute_commit_tx(
    writer: &Writer,
    session: u64,
    sheet_id: &NoteId,
    mut tx: EditTransaction,
    now_secs: i64,
    pending: &[PendingAsset],
    faults: &Arc<Mutex<FaultInjector>>,
    failures: &HashMap<NoteId, (String, String)>,
    receipts: &mut HashMap<String, DurableReceipt>,
    receipt_order: &mut VecDeque<String>,
) -> Result<DurableReceipt, StoreError> {
    let f = faults.lock().map_err(|_| StoreError::ReadOnly)?.clone();
    if f.force_read_only || writer.frozen() {
        return Err(StoreError::ReadOnly);
    }
    if f.simulate_disk_full {
        return Err(std::io::Error::from(std::io::ErrorKind::StorageFull).into());
    }
    if let Some((failed_tx, reason)) = failures.get(sheet_id)
        && failed_tx != &tx.id.0
    {
        return Err(StoreError::IntegrityFailed(format!(
            "previous transaction {failed_tx} failed: {reason}"
        )));
    }
    if let Some(existing) = receipts.get(&tx.id.0) {
        return Ok(existing.clone());
    }
    if f.fail_before_commit {
        return Err(StoreError::InjectedFault("before_commit".into()));
    }

    let snap = writer.snapshot()?;
    let current = snap.load(&sheet_id.0)?;
    if current.rev != tx.base_rev {
        return Err(StoreError::Core(sanxiu_core::CoreError::RevisionMismatch {
            expected: tx.base_rev,
            actual: current.rev,
        }));
    }
    if tx.base_content.is_none() {
        tx.base_content = Some(current.content_id());
    }
    let created_at = current.created_at.unwrap_or(now_secs);
    let mut attachments = Vec::with_capacity(pending.len());
    for item in pending {
        attachments.push(item.to_attachment()?);
    }
    let key = writer.next(session, Some(&sheet_id.0))?;
    let req = Request {
        key: key.clone(),
        now: now_secs,
        action: Action::Edit { created_at, tx: tx.clone() },
        assets: attachments,
    };
    writer.commit(&[req])?;
    let _ = writer.ack(&key);
    let saved = writer.snapshot()?.load(&sheet_id.0)?;
    let receipt = DurableReceipt {
        sheet_id: saved.id,
        rev: saved.rev,
        bound_assets: saved.bound_assets,
    };
    if receipts.insert(tx.id.0.clone(), receipt.clone()).is_none() {
        receipt_order.push_back(tx.id.0);
        while receipts.len() > MAX_CACHED_RECEIPTS {
            if let Some(oldest) = receipt_order.pop_front() {
                receipts.remove(&oldest);
            } else {
                break;
            }
        }
    }
    if f.fail_after_commit_before_ack {
        return Err(StoreError::InjectedFault("after_commit_before_ack".into()));
    }
    Ok(receipt)
}

fn catch_up_index(index: &Arc<Mutex<Option<IndexUpdater>>>, root: &Path) {
    let Ok(view) = crate::file_library::fast::FastView::open(root) else {
        return;
    };
    if let Ok(mut guard) = index.lock() {
        if guard.is_none() {
            *guard = IndexUpdater::open_or_create(&view).ok();
        }
        if let Some(updater) = guard.as_mut() {
            let _ = updater.catch_up(&view);
        }
    }
}

pub fn now_unix_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub(crate) fn remap_objects(objects: &mut [InlineObject]) {
    for obj in objects {
        obj.id = sanxiu_core::ObjectId::generate();
        match &mut obj.kind {
            ObjectKind::Annotation { note } => remap_objects(&mut note.objects),
            ObjectKind::Footnote { body } => remap_objects(&mut body.objects),
            _ => {}
        }
    }
}
