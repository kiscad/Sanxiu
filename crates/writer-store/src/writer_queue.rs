use crate::assets::{AssetStore, PendingAsset};
use crate::library::{WorkspaceExtras, WorkspaceState, persist_workspace};
use crate::schema::{StoreError, init_schema_with_status};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use writer_core::{
    EditTransaction, GroupId, InlineObject, Revision, SheetId, SheetSnapshot, apply_transaction,
    merge_sheets, split_sheet,
};

/// Fault injection points for T05 durability tests (never fills real user disk).
#[derive(Debug, Clone, Default)]
pub struct FaultInjector {
    pub fail_before_commit: bool,
    pub fail_after_commit_before_ack: bool,
    pub simulate_disk_full: bool,
    pub force_read_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DurableReceipt {
    pub sheet_id: SheetId,
    pub rev: Revision,
    pub bound_assets: Arc<std::collections::BTreeSet<String>>,
}

fn receipt(
    conn: &Connection,
    sheet: &SheetId,
    rev: Revision,
) -> Result<DurableReceipt, StoreError> {
    Ok(DurableReceipt {
        sheet_id: sheet.clone(),
        rev,
        bound_assets: crate::assets::bound_assets(conn, sheet, rev.0)?,
    })
}

/// Resolves only after the SQLite transaction has committed or failed. This
/// receipt remains bound to the originating writer even during vault changes.
#[derive(Debug)]
#[must_use = "queue admission is not durable storage; consume the completion"]
pub struct PendingCommit {
    pub sheet_id: SheetId,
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

type WriteJob = Box<dyn FnOnce(&Connection, Result<(), StoreError>) + Send>;
enum StoreCommand {
    CommitTx {
        sheet_id: SheetId,
        tx: Box<EditTransaction>,
        now_secs: i64,
        reply: mpsc::Sender<Result<DurableReceipt, StoreError>>,
        track_failure: bool,
        pending: Vec<PendingAsset>,
    },
    LoadSheet {
        sheet_id: SheetId,
        reply: mpsc::Sender<Result<SheetSnapshot, StoreError>>,
    },
    Write(WriteJob),
    Flush(mpsc::Sender<Result<(), StoreError>>),
    ListGluedSheets {
        chain_id: String,
        reply: mpsc::Sender<Result<Vec<SheetId>, StoreError>>,
    },
    Shutdown,
}

fn ensure_flushed(failures: &HashMap<SheetId, (String, String)>) -> Result<(), StoreError> {
    if let Some((id, (tx, reason))) = failures.iter().next() {
        return Err(StoreError::IntegrityFailed(format!(
            "unsaved transaction {tx} in sheet {}: {reason}",
            id.0
        )));
    }
    Ok(())
}

/// Single-writer SQLite WAL store handle.
pub struct WriterStore {
    db_path: PathBuf,
    pub(crate) digest_cache: Mutex<Option<crate::drive::DigestCache>>,
    assets: AssetStore,
    tx: mpsc::Sender<StoreCommand>,
    faults: Arc<Mutex<FaultInjector>>,
    read_only: bool,
    new_library: bool,
    worker: Option<thread::JoinHandle<()>>,
    _vault_lease: Arc<crate::vault_lock::Lease>,
}

impl WriterStore {
    pub fn open(root_dir: impl AsRef<Path>) -> Result<Self, StoreError> {
        Self::open_inner(root_dir.as_ref(), false)
    }

    /// A top-level window or writing CLI must own its own exclusive lease.
    pub fn open_exclusive(root: impl AsRef<Path>) -> Result<Self, StoreError> {
        Self::open_inner(root.as_ref(), true)
    }

    fn open_inner(root: &Path, independent: bool) -> Result<Self, StoreError> {
        if !root.try_exists()? {
            // A stale launch path must not recreate a retired backup. An
            // empty bk-* directory would block future catalog cleanups.
            crate::backup::reject_snapshot_as_vault(root)?;
            crate::profile::create_private_dir(root)?;
        }
        let lease = crate::vault_lock::acquire(root, independent)?;
        let root = root.canonicalize()?;
        let db_path = root.join("library.sqlite");
        let conn = Connection::open(&db_path)?;
        let (read_only, new_library) = init_schema_with_status(&conn, Some(&db_path))?;
        let assets = AssetStore::for_vault(root.join("assets"), read_only)?;
        if !read_only && !new_library && crate::assets::repair_references(&conn, &assets).is_err() {
            // A damaged old vault must still open for reading and recovery.
            // GC, backup and sync all independently check the graph again.
            tracing::warn!("Asset references need manual recovery");
        }
        let faults = Arc::new(Mutex::new(FaultInjector::default()));
        let (tx, rx) = mpsc::channel::<StoreCommand>();
        let worker_faults = faults.clone();
        let worker = thread::spawn(move || {
            // A gap in an optimistic revision sequence cannot be filled by an
            // unrelated edit that happens to have the same revision number.
            let mut failures: HashMap<SheetId, (String, String)> = HashMap::new();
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
                        let result = if let Some((id, reason)) = failures.get(&sheet_id)
                            && id != &tx.id.0
                        {
                            Err(StoreError::IntegrityFailed(format!(
                                "waiting for transaction {id}: {reason}"
                            )))
                        } else {
                            let result = handle_commit_tx(
                                &conn,
                                &worker_faults,
                                &sheet_id,
                                &tx,
                                now_secs,
                                &pending,
                            );
                            match &result {
                                Ok(_) => {
                                    failures.remove(&sheet_id);
                                }
                                Err(e) if track_failure => {
                                    failures.insert(sheet_id, (tx.id.0.clone(), e.to_string()));
                                }
                                _ => (),
                            }
                            result
                        };
                        let _ = reply.send(result);
                    }
                    StoreCommand::Flush(reply) => {
                        let _ = reply.send(ensure_flushed(&failures));
                    }
                    StoreCommand::Write(job) => {
                        let ready = ensure_flushed(&failures)
                            .and_then(|_| check_write_faults(&worker_faults));
                        job(&conn, ready)
                    }
                    StoreCommand::LoadSheet { sheet_id, reply } => {
                        let _ = reply.send(load_sheet_from_conn(&conn, &sheet_id));
                    }
                    StoreCommand::ListGluedSheets { chain_id, reply } => {
                        let _ = reply.send(list_glued_sheets_conn(&conn, &chain_id));
                    }
                    StoreCommand::Shutdown => break,
                }
            }
        });

        Ok(Self {
            db_path,
            digest_cache: Mutex::new(None),
            assets,
            tx,
            faults,
            read_only,
            new_library,
            worker: Some(worker),
            _vault_lease: lease,
        })
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn assets(&self) -> &AssetStore {
        &self.assets
    }

    /// Reclaim unreferenced blobs and their metadata after the application has
    /// finished opening a vault. This is deliberately explicit instead of
    /// running inside `open`, because restore staging may create the database
    /// before all asset blobs have been copied.
    pub fn gc_orphan_assets(&self) -> Result<usize, StoreError> {
        if self.is_read_only() {
            return Err(StoreError::ReadOnly);
        }
        self.flush()?;
        let conn = Connection::open(&self.db_path)?;
        self.assets.gc_orphans(&conn)
    }

    /// Import a local binary attachment into the vault and register it for a
    /// sheet in one durable operation. The returned hash is stable across
    /// repeated imports of identical bytes.
    pub fn import_asset_for_sheet(
        &self,
        sheet_id: &SheetId,
        source: impl AsRef<Path>,
        mime: &str,
        role: &str,
        now_secs: i64,
    ) -> Result<writer_core::AssetHash, StoreError> {
        let source = source.as_ref();
        let bytes = std::fs::read(source)?;
        let assets = self.assets.clone();
        let original_name = source
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("attachment")
            .to_owned();
        let mime = mime.to_owned();
        let role = role.to_owned();
        let owner = sheet_id.clone();
        self.write(move |conn| {
            crate::writer_queue::ensure_sheet_writable(conn, &owner)?;
            // Hold the DB writer lock from publication through registration.
            // GC on another handle cannot observe an unowned durable file.
            let hash = assets.write_blob(&bytes)?;
            AssetStore::register_asset_ref(
                conn,
                &hash,
                &mime,
                bytes.len(),
                &original_name,
                "sheet",
                &owner.0,
                &role,
                now_secs,
            )?;
            Ok(hash)
        })
    }

    /// True only for the handle that created the schema. An intentionally
    /// emptied vault must stay empty after restarting.
    pub fn is_new_library(&self) -> bool {
        self.new_library
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only || self.faults.lock().unwrap().force_read_only
    }

    pub fn set_faults(&self, f: FaultInjector) {
        *self.faults.lock().unwrap() = f;
    }

    /// Best-effort UI state shares the writer FIFO, but a failed layout save
    /// never invalidates a content receipt or prevents later edits. A fence
    /// or shutdown after this call will observe the write attempt.
    pub fn enqueue_workspace(
        &self,
        state: WorkspaceState,
        extras: WorkspaceExtras,
    ) -> Result<(), StoreError> {
        if self.is_read_only() {
            return Err(StoreError::ReadOnly);
        }
        let job = move |conn: &Connection, ready: Result<(), StoreError>| {
            if let Err(error) = ready.and_then(|()| persist_workspace(conn, &state, Some(extras))) {
                // No paths, note text, IDs or SQLite user-defined error strings.
                let kind = match error {
                    StoreError::Sqlite(_) => "sqlite",
                    StoreError::Serde(_) => "serialization",
                    StoreError::ReadOnly | StoreError::NewerSchemaReadOnly { .. } => "read-only",
                    StoreError::InjectedFault(_) => "fault",
                    _ => "unavailable",
                };
                tracing::warn!(kind, "Could not save workspace layout");
            }
        };
        self.tx
            .send(StoreCommand::Write(Box::new(job)))
            .map_err(|_| writer_closed())
    }

    /// Fence previous asynchronous submissions, including unresolved failures.
    /// Call on the background executor before opening an independent reader.
    pub fn flush(&self) -> Result<(), StoreError> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(StoreCommand::Flush(reply))
            .map_err(|_| writer_closed())?;
        rx.recv().map_err(|_| writer_closed())?
    }

    /// All structural reads and writes share one immediate transaction.
    pub(crate) fn write<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, StoreError> {
        if self.is_read_only() {
            return Err(StoreError::ReadOnly);
        }
        let (reply, rx) = mpsc::channel();
        let faults = self.faults.clone();
        let job = move |conn: &Connection, ready: Result<(), StoreError>| {
            let result = ready.and_then(|()| {
                let txn = crate::schema::write_transaction(conn)?;
                let value = f(&txn)?;
                if faults.lock().unwrap().fail_before_commit {
                    return Err(StoreError::InjectedFault("before_commit".into()));
                }
                txn.commit()?;
                if faults.lock().unwrap().fail_after_commit_before_ack {
                    return Err(StoreError::InjectedFault("after_commit_before_ack".into()));
                }
                Ok(value)
            });
            let _ = reply.send(result);
        };
        self.tx
            .send(StoreCommand::Write(Box::new(job)))
            .map_err(|_| writer_closed())?;
        rx.recv().map_err(|_| writer_closed())?
    }

    /// Append in source order for imports and library construction.
    pub fn create_sheet(
        &self,
        sheet: SheetSnapshot,
        now_secs: i64,
    ) -> Result<DurableReceipt, StoreError> {
        self.write(move |conn| insert_sheet(conn, &sheet, now_secs))
    }

    /// A user-created sheet goes first in the group's manual order, even
    /// when the current view is temporarily sorted by title or date.
    pub fn create_sheet_at_start(
        &self,
        sheet: SheetSnapshot,
        now_secs: i64,
    ) -> Result<DurableReceipt, StoreError> {
        self.write(move |conn| insert_sheet_at(conn, &sheet, now_secs, SheetPosition::First))
    }

    pub fn create_seeded_project(
        &self,
        pid: GroupId,
        name: &str,
        seeds: &[(&str, &str)],
        now_secs: i64,
    ) -> Result<crate::m04_ops::ProjectLayout, StoreError> {
        let name = name.to_owned();
        let seeds: Vec<_> = seeds
            .iter()
            .map(|(slot, body)| (slot.to_string(), body.to_string()))
            .collect();
        self.write(move |conn| {
            let layout = crate::m04_ops::insert_project(conn, pid, &name)?;
            for (slot, text) in seeds {
                let group = match slot.as_str() {
                    "main" => &layout.main_group_id,
                    "pending" => &layout.pending_group_id,
                    "templates" => &layout.templates_group_id,
                    _ => return Err(StoreError::IntegrityFailed("unknown project slot".into())),
                };
                insert_sheet(
                    conn,
                    &SheetSnapshot::new(SheetId::generate(), group.clone(), &text),
                    now_secs,
                )?;
            }
            Ok(layout)
        })
    }

    pub fn commit_transaction(
        &self,
        sheet_id: SheetId,
        tx: EditTransaction,
        now_secs: i64,
    ) -> Result<DurableReceipt, StoreError> {
        self.submit(sheet_id, tx, now_secs, false, Vec::new())?
            .wait()
    }

    pub fn commit_transaction_async(
        &self,
        sheet_id: SheetId,
        tx: EditTransaction,
        now_secs: i64,
    ) -> Result<PendingCommit, StoreError> {
        self.submit(sheet_id, tx, now_secs, true, Vec::new())
    }

    pub fn commit_transaction_with_assets_async(
        &self,
        sheet_id: SheetId,
        tx: EditTransaction,
        now_secs: i64,
        pending: Vec<PendingAsset>,
    ) -> Result<PendingCommit, StoreError> {
        for item in &pending {
            item.check_vault(self.assets())?;
        }
        self.submit(sheet_id, tx, now_secs, true, pending)
    }

    fn submit(
        &self,
        sheet_id: SheetId,
        tx: EditTransaction,
        now_secs: i64,
        track_failure: bool,
        pending: Vec<PendingAsset>,
    ) -> Result<PendingCommit, StoreError> {
        if self.is_read_only() {
            return Err(StoreError::ReadOnly);
        }
        let (reply, rx) = mpsc::channel();
        let receipt = PendingCommit {
            sheet_id: sheet_id.clone(),
            tx_id: tx.id.0.clone(),
            base_rev: tx.base_rev,
            rx,
        };
        self.tx
            .send(StoreCommand::CommitTx {
                sheet_id,
                tx: Box::new(tx),
                now_secs,
                reply,
                track_failure,
                pending,
            })
            .map_err(|_| writer_closed())?;
        Ok(receipt)
    }

    pub fn load_sheet(&self, sheet_id: &SheetId) -> Result<SheetSnapshot, StoreError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.tx
            .send(StoreCommand::LoadSheet {
                sheet_id: sheet_id.clone(),
                reply: reply_tx,
            })
            .map_err(|_| StoreError::IntegrityFailed("writer thread closed".into()))?;
        reply_rx
            .recv()
            .map_err(|_| StoreError::IntegrityFailed("writer thread dropped reply".into()))?
    }

    pub fn split_sheet(
        &self,
        sheet_id: &SheetId,
        split_byte: usize,
        manual_order_group: bool,
        now_secs: i64,
    ) -> Result<(SheetSnapshot, SheetSnapshot, Option<String>), StoreError> {
        let id = sheet_id.clone();
        self.write(move |conn| {
            handle_split_sheet(conn, &id, split_byte, manual_order_group, now_secs)
        })
    }

    /// Apply a cursor position only to the revision it came from.
    pub fn split_if_current(
        &self,
        id: &SheetId,
        rev: u64,
        split_byte: usize,
        manual: bool,
        now_secs: i64,
    ) -> Result<(SheetSnapshot, SheetSnapshot, Option<String>), StoreError> {
        let id = id.clone();
        self.write(move |conn| {
            check_revisions(conn, std::slice::from_ref(&id), &[rev])?;
            handle_split_sheet(conn, &id, split_byte, manual, now_secs)
        })
    }

    pub fn glue_sheets(&self, ids: &[SheetId]) -> Result<String, StoreError> {
        let ids = ids.to_vec();
        self.write(move |conn| glue_sheets(conn, &ids))
    }

    /// Append selected sheets once, preserving the existing chain and member
    /// order. Selecting members already in this chain is harmless.
    pub fn extend_glue_chain(&self, chain_id: &str, ids: &[SheetId]) -> Result<(), StoreError> {
        let cid = chain_id.to_owned();
        let ids = ids.to_vec();
        self.write(move |conn| {
            let mut chain = list_glued_sheets_conn(conn, &cid)?;
            if chain.is_empty() {
                return Err(StoreError::NotFound(cid));
            }
            for id in ids {
                if !chain.contains(&id) {
                    chain.push(id);
                }
            }
            glue_sheets(conn, &chain)?;
            Ok(())
        })
    }

    pub fn unglue_chain(&self, chain_id: &str) -> Result<(), StoreError> {
        let cid = chain_id.to_owned();
        self.write(move |conn| {
            for id in list_glued_sheets_conn(conn, &cid)? {
                ensure_sheet_writable(conn, &id)?;
            }
            conn.execute("DELETE FROM glue_members WHERE chain_id = ?1", [cid])?;
            Ok(())
        })
    }

    pub fn unglue_sheet(&self, sheet_id: &SheetId) -> Result<(), StoreError> {
        let id = sheet_id.clone();
        self.write(move |conn| {
            ensure_sheet_writable(conn, &id)?;
            detach_sheet(conn, &id)
        })
    }

    pub fn merge_sheets(
        &self,
        left_id: &SheetId,
        right_id: &SheetId,
        separator: &str,
        now_secs: i64,
    ) -> Result<SheetSnapshot, StoreError> {
        self.merge_many(&[left_id.clone(), right_id.clone()], separator, now_secs)
    }

    pub fn merge_many(
        &self,
        ids: &[SheetId],
        separator: &str,
        now_secs: i64,
    ) -> Result<SheetSnapshot, StoreError> {
        let ids = ids.to_vec();
        let separator = separator.to_owned();
        self.write(move |conn| handle_merge_many(conn, &ids, &separator, now_secs))
    }

    /// Check the complete set before creating the first undo version.
    pub fn merge_many_if_current(
        &self,
        ids: &[SheetId],
        revs: &[u64],
        separator: &str,
        now_secs: i64,
    ) -> Result<SheetSnapshot, StoreError> {
        let ids = ids.to_vec();
        let revs = revs.to_vec();
        let separator = separator.to_owned();
        self.write(move |conn| {
            check_revisions(conn, &ids, &revs)?;
            handle_merge_many(conn, &ids, &separator, now_secs)
        })
    }

    pub fn restore_snapshot(
        &self,
        sheet: SheetSnapshot,
        now_secs: i64,
    ) -> Result<DurableReceipt, StoreError> {
        self.write(move |conn| handle_restore_snapshot(conn, sheet, now_secs))
    }

    pub fn list_glued_sheets(&self, chain_id: &str) -> Result<Vec<SheetId>, StoreError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.tx
            .send(StoreCommand::ListGluedSheets {
                chain_id: chain_id.to_string(),
                reply: reply_tx,
            })
            .map_err(|_| StoreError::IntegrityFailed("writer thread closed".into()))?;
        reply_rx
            .recv()
            .map_err(|_| StoreError::IntegrityFailed("writer thread dropped reply".into()))?
    }

    pub fn create_version(
        &self,
        sheet_id: &SheetId,
        label: &str,
        now_secs: i64,
    ) -> Result<String, StoreError> {
        let (id, label) = (sheet_id.clone(), label.to_owned());
        self.write(move |conn| {
            ensure_sheet_writable(conn, &id)?;
            handle_create_version(conn, &id, &label, now_secs)
        })
    }

    /// Permanently remove trashed sheets older than `cutoff_secs` and their
    /// sheet-scoped asset references. The caller can run this periodically
    /// after the UI's trash retention window has elapsed.
    pub fn purge_trashed_sheets(&self, cutoff_secs: i64) -> Result<usize, StoreError> {
        let removed = self.expire_trash(cutoff_secs)?;
        if removed > 0 {
            self.gc_orphan_assets()?;
        }
        Ok(removed)
    }

    /// Expiry can make files eligible for a later explicit cleanup. Never
    /// silently sweep unrelated blobs while opening a vault.
    pub fn expire_trash(&self, cutoff_secs: i64) -> Result<usize, StoreError> {
        let assets = self.assets.clone();
        self.write(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT t.entity_id FROM trash t JOIN sheets s ON t.entity_id=s.id
                 WHERE t.entity_kind='sheet' AND t.deleted_at <= ?1 AND s.deleted=1",
            )?;
            let ids = stmt
                .query_map([cutoff_secs], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            if !ids.is_empty() {
                crate::assets::validate_references(conn)?;
                assets.verify_files(conn)?;
            }
            for id in &ids {
                conn.execute(
                    "DELETE FROM asset_refs WHERE owner_kind='sheet' AND owner_id=?1",
                    [id],
                )?;
                conn.execute("DELETE FROM trash WHERE entity_id=?1", [id])?;
                conn.execute("DELETE FROM sheets WHERE id=?1", [id])?;
            }
            Ok(ids.len())
        })
    }

    pub fn restore_if_current(
        &self,
        id: &SheetId,
        version: &str,
        expected: Revision,
        now_secs: i64,
    ) -> Result<SheetSnapshot, StoreError> {
        let (id, version) = (id.clone(), version.to_owned());
        self.write(move |conn| {
            ensure_sheet_writable(conn, &id)?;
            let current = load_sheet_from_conn(conn, &id)?;
            if current.rev != expected {
                return Err(StoreError::IntegrityFailed(
                    "sheet changed since preview".into(),
                ));
            }
            handle_restore_version(conn, &id, &version, now_secs)
        })
    }

    pub fn restore_version(
        &self,
        sheet_id: &SheetId,
        version_id: &str,
        now_secs: i64,
    ) -> Result<SheetSnapshot, StoreError> {
        let (id, version) = (sheet_id.clone(), version_id.to_owned());
        self.write(move |conn| {
            ensure_sheet_writable(conn, &id)?;
            handle_restore_version(conn, &id, &version, now_secs)
        })
    }
}

impl Drop for WriterStore {
    fn drop(&mut self) {
        let _ = self.tx.send(StoreCommand::Shutdown);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

pub(crate) fn sha256_str(source: &str, objects_json: &str) -> String {
    let mut h = Sha256::new();
    h.update(source.as_bytes());
    h.update(b"\0");
    h.update(objects_json.as_bytes());
    format!("{:x}", h.finalize())
}

fn check_write_faults(faults: &Arc<Mutex<FaultInjector>>) -> Result<(), StoreError> {
    let f = faults.lock().unwrap();
    if f.force_read_only {
        return Err(StoreError::ReadOnly);
    }
    if f.simulate_disk_full {
        return Err(StoreError::InjectedFault("simulated_disk_full".into()));
    }
    Ok(())
}

pub(crate) fn write_checkpoint(conn: &Connection, sheet: &SheetSnapshot) -> Result<(), StoreError> {
    let source = sheet.text_string();
    let objects_json = serde_json::to_string(&sheet.objects)?;
    let checksum = sha256_str(&source, &objects_json);
    conn.execute(
        "INSERT INTO checkpoints (sheet_id, rev, source, objects_json, checksum)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(sheet_id,rev) DO UPDATE SET source=excluded.source,
             objects_json=excluded.objects_json, checksum=excluded.checksum",
        params![
            sheet.id.0,
            sheet.rev.0 as i64,
            source,
            objects_json,
            checksum
        ],
    )?;
    crate::assets::record_current(
        conn,
        &sheet.id.0,
        &source,
        &sheet.objects,
        Some(sheet.rev.0),
    )?;
    crate::documents::persist(
        conn,
        &sheet.id,
        sheet.rev.0,
        &source,
        &sheet.objects,
        &checksum,
    )?;
    crate::library::index_sheet(conn, sheet)?;
    conn.execute("DELETE FROM objects WHERE sheet_id = ?1", [&sheet.id.0])?;
    for obj in &sheet.objects {
        let payload = serde_json::to_string(&obj.kind)?;
        let kind_name = match obj.kind {
            writer_core::ObjectKind::Footnote { .. } => "footnote",
            writer_core::ObjectKind::Annotation { .. } => "annotation",
            writer_core::ObjectKind::Image { .. } => "image",
            writer_core::ObjectKind::Video { .. } => "video",
            writer_core::ObjectKind::Link { .. } => "link",
            writer_core::ObjectKind::Equation { .. } => "equation",
            writer_core::ObjectKind::Table { .. } => "table",
        };
        conn.execute(
            "INSERT INTO objects (id, sheet_id, start_byte, end_byte, kind, payload_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                obj.id.0,
                sheet.id.0,
                obj.start.0 as i64,
                obj.end.0 as i64,
                kind_name,
                payload
            ],
        )?;
    }
    Ok(())
}

pub(crate) fn insert_sheet(
    conn: &Connection,
    sheet: &SheetSnapshot,
    now_secs: i64,
) -> Result<DurableReceipt, StoreError> {
    insert_sheet_at(conn, sheet, now_secs, SheetPosition::Last)
}

enum SheetPosition {
    First,
    Last,
}

fn insert_sheet_at(
    conn: &Connection,
    sheet: &SheetSnapshot,
    now_secs: i64,
    position: SheetPosition,
) -> Result<DurableReceipt, StoreError> {
    conn.execute(
        "INSERT OR IGNORE INTO nodes (id, space_id, parent_id, kind, name, manual_order, sort_mode)
         VALUES (?1, 'notes', NULL, 'group', ?1, 0, 'manual')",
        [&sheet.group_id.0],
    )?;
    ensure_group_writable(conn, &sheet.group_id)?;
    // The group/order index finds either end without rewriting older rows.
    // Include trashed sheets so a subsequent put-back keeps its original slot.
    let (edge, step) = match position {
        SheetPosition::First => ("SELECT MIN(manual_order) FROM sheets WHERE group_id=?1", -1),
        SheetPosition::Last => ("SELECT MAX(manual_order) FROM sheets WHERE group_id=?1", 1),
    };
    let order = match conn.query_row(edge, [&sheet.group_id.0], |r| r.get::<_, Option<i64>>(0))? {
        None => 0,
        Some(previous) => previous.checked_add(step).ok_or_else(|| {
            StoreError::IntegrityFailed("sheet order exceeds integer range".into())
        })?,
    };
    conn.execute(
        "INSERT INTO sheets (id,group_id,manual_order,markup,material,favorite,created_at,updated_at,head_rev,checkpoint_rev,deleted)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?7,?8,?8,0)",
        params![sheet.id.0,sheet.group_id.0,order,sheet.markup,sheet.material,sheet.favorite,now_secs,sheet.rev.0 as i64],
    )?;
    write_checkpoint(conn, sheet)?;
    receipt(conn, &sheet.id, sheet.rev)
}

pub(crate) fn ensure_group_writable(conn: &Connection, group: &GroupId) -> Result<(), StoreError> {
    let mut current = Some(group.0.clone());
    let mut visited = HashSet::new();
    while let Some(id) = current {
        if !visited.insert(id.clone()) {
            return Err(StoreError::IntegrityFailed("group cycle".into()));
        }
        let row: Option<(bool, bool, Option<String>)> = conn
            .query_row(
                "SELECT archived,deleted,parent_id FROM nodes WHERE id=?1",
                [&id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        match row {
            None | Some((_, true, _)) => return Err(StoreError::NotFound(id)),
            Some((true, _, _)) => return Err(StoreError::ReadOnly),
            Some((_, _, parent)) => current = parent,
        }
    }
    Ok(())
}

pub(crate) fn ensure_sheet_writable(
    conn: &Connection,
    id: &SheetId,
) -> Result<GroupId, StoreError> {
    let group = conn
        .query_row(
            "SELECT group_id FROM sheets WHERE id=?1 AND deleted=0",
            [&id.0],
            |r| Ok(GroupId(r.get(0)?)),
        )
        .optional()?
        .ok_or_else(|| StoreError::NotFound(id.0.clone()))?;
    ensure_group_writable(conn, &group)?;
    Ok(group)
}

/// Called inside the same immediate transaction as the structural write.
/// Never truncate an incomplete expected-revision vector via zip.
pub(crate) fn check_revisions(
    conn: &Connection,
    ids: &[SheetId],
    revs: &[u64],
) -> Result<(), StoreError> {
    if ids.is_empty()
        || ids.len() != revs.len()
        || ids.iter().collect::<HashSet<_>>().len() != ids.len()
    {
        return Err(StoreError::IntegrityFailed(
            "expected one revision per distinct sheet".into(),
        ));
    }
    let mut heads = conn.prepare("SELECT head_rev FROM sheets WHERE id=?1 AND deleted=0")?;
    for (id, &expected) in ids.iter().zip(revs) {
        let actual: u64 = heads
            .query_row([&id.0], |r| r.get(0))
            .optional()?
            .ok_or_else(|| StoreError::NotFound(id.0.clone()))?;
        if actual != expected {
            return Err(writer_core::CoreError::RevisionMismatch {
                expected: Revision(expected),
                actual: Revision(actual),
            }
            .into());
        }
    }
    Ok(())
}

fn handle_commit_tx(
    conn: &Connection,
    faults: &Arc<Mutex<FaultInjector>>,
    sheet_id: &SheetId,
    tx: &EditTransaction,
    now_secs: i64,
    pending: &[PendingAsset],
) -> Result<DurableReceipt, StoreError> {
    check_write_faults(faults)?;
    let txn = crate::schema::write_transaction(conn)?;
    ensure_sheet_writable(&txn, sheet_id)?;
    // An unbound historical transaction is valid only for read-side replay.
    // Never infer the user's editing base from a freshly loaded database row.
    let Some(journal_base) = tx.base_content else {
        return Err(writer_core::CoreError::ReplacedContent.into());
    };
    // Store the verified preimage separately from the live intent. Legacy
    // readers ignore the extra key, and decoding an EditTransaction never
    // grants permission to resubmit a historical edit.
    #[derive(serde::Serialize)]
    struct JournalEntry<'a> {
        #[serde(flatten)]
        tx: &'a EditTransaction,
        journal_base: [u8; 32],
    }
    let tx_json = serde_json::to_string(&JournalEntry { tx, journal_base })?;
    if let Some((id, rev, payload)) = txn
        .query_row(
            "SELECT sheet_id,rev,tx_json FROM changes WHERE tx_id=?1",
            [&tx.id.0],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?
    {
        // A lost acknowledgement may be retried across an upgrade. Only
        // accept the exact old encoding, never strip a conflicting preimage.
        if id != sheet_id.0 || (payload != tx_json && payload != serde_json::to_string(tx)?) {
            return Err(StoreError::IntegrityFailed(
                "conflicting transaction id".into(),
            ));
        }
        return receipt(&txn, sheet_id, Revision(rev as u64));
    }
    let current = load_sheet_from_conn(&txn, sheet_id)?;
    let (next, _) = apply_transaction(&current, tx)?;
    crate::assets::bind_pending(&txn, &next, pending, now_secs)?;
    txn.execute(
        "INSERT INTO changes (sheet_id,rev,base_rev,tx_id,tx_json,created_at)
        VALUES (?1,?2,?3,?4,?5,?6)",
        params![
            sheet_id.0,
            next.rev.0 as i64,
            tx.base_rev.0 as i64,
            tx.id.0,
            tx_json,
            now_secs
        ],
    )?;
    save_revision(&txn, &next, now_secs)?;
    let saved = receipt(&txn, sheet_id, next.rev)?;
    if faults.lock().unwrap().fail_before_commit {
        return Err(StoreError::InjectedFault("before_commit".into()));
    }
    txn.commit()?;
    if faults.lock().unwrap().fail_after_commit_before_ack {
        return Err(StoreError::InjectedFault("after_commit_before_ack".into()));
    }
    Ok(saved)
}

/// Automatic full copies only. The transaction journal supplies durable
/// receipts and merge ancestry. Named versions have an independent lifetime.
pub(crate) const CHECKPOINT_WINDOW: i64 = 2;

pub(crate) fn save_revision(
    conn: &Connection,
    sheet: &SheetSnapshot,
    now_secs: i64,
) -> Result<(), StoreError> {
    write_checkpoint(conn, sheet)?;
    conn.execute(
        "UPDATE sheets SET head_rev=?1,checkpoint_rev=?1,updated_at=?2 WHERE id=?3",
        params![sheet.rev.0 as i64, now_secs, sheet.id.0],
    )?;
    // Bind any removed attachments to history before dropping the old text.
    // They may still be used by live undo, a named version or a conflict copy.
    // Never alter the logical digest on open, import or a failed commit.
    conn.execute(
        "DELETE FROM checkpoints WHERE sheet_id=?1 AND rev<=?2",
        params![sheet.id.0, sheet.rev.0 as i64 - CHECKPOINT_WINDOW],
    )?;
    Ok(())
}

pub fn load_sheet_from_conn(
    conn: &Connection,
    sheet_id: &SheetId,
) -> Result<SheetSnapshot, StoreError> {
    read_snapshot(conn, sheet_id, false)
}

// Recovery reads the same revision-checked bytes from older snapshots even
// if the note had already been moved to Trash when the backup was made.
pub(crate) fn load_snapshot_including_trash(
    conn: &Connection,
    sheet_id: &SheetId,
) -> Result<SheetSnapshot, StoreError> {
    read_snapshot(conn, sheet_id, true)
}

fn read_snapshot(
    conn: &Connection,
    sheet_id: &SheetId,
    include_trash: bool,
) -> Result<SheetSnapshot, StoreError> {
    // A second handle can advance the head and retire the checkpoint
    // between the metadata and content reads. Pin one consistent view.
    if conn.is_autocommit() {
        let view = conn.unchecked_transaction()?;
        let snapshot = read_snapshot(&view, sheet_id, include_trash)?;
        view.commit()?;
        return Ok(snapshot);
    }
    let row = conn
        .query_row(
            "SELECT group_id, markup, material, favorite, head_rev, checkpoint_rev, created_at
             FROM sheets WHERE id = ?1 AND (deleted = 0 OR ?2)",
            params![sheet_id.0, include_trash],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)? != 0,
                    r.get::<_, i64>(3)? != 0,
                    r.get::<_, i64>(4)? as u64,
                    r.get::<_, i64>(5)? as u64,
                    r.get::<_, i64>(6)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| StoreError::NotFound(sheet_id.0.clone()))?;

    let (group_id, markup, material, favorite, head_rev, checkpoint_rev, created_at) = row;

    let (source, objects_json, stored_checksum): (String, String, String) = conn.query_row(
        "SELECT source, objects_json, checksum FROM checkpoints WHERE sheet_id = ?1 AND rev = ?2",
        params![sheet_id.0, checkpoint_rev as i64],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;

    if sha256_str(&source, &objects_json) != stored_checksum {
        return Err(StoreError::IntegrityFailed(format!(
            "checkpoint checksum mismatch for sheet {}",
            sheet_id.0
        )));
    }

    let objects: Vec<InlineObject> = serde_json::from_str(&objects_json)?;
    let mut snapshot = SheetSnapshot {
        id: sheet_id.clone(),
        created_at: Some(created_at),
        bound_assets: if source.contains("asset://") || objects_json.contains("asset://") {
            crate::assets::bound_assets(conn, sheet_id, checkpoint_rev)?
        } else {
            Default::default()
        },
        group_id: GroupId(group_id),
        rev: Revision(checkpoint_rev),
        markup,
        material,
        favorite,
        rope: ropey::Rope::from_str(&source),
        objects,
    };

    if head_rev == checkpoint_rev {
        return Ok(snapshot);
    }
    // A later commit from a second connection belongs to another snapshot.
    let mut stmt = conn
        .prepare("SELECT tx_json FROM changes WHERE sheet_id = ?1 AND rev > ?2 AND rev <= ?3 ORDER BY rev ASC")?;
    let txs = stmt
        .query_map(
            params![sheet_id.0, checkpoint_rev as i64, head_rev as i64],
            |r| r.get::<_, String>(0),
        )?
        .collect::<Result<Vec<_>, _>>()?;

    for tx_json in txs {
        let tx: EditTransaction = serde_json::from_str(&tx_json)?;
        let (next, _) = apply_transaction(&snapshot, &tx)?;
        snapshot = next;
    }

    if snapshot.rev.0 != head_rev {
        return Err(StoreError::IntegrityFailed(format!(
            "missing revisions for {}",
            sheet_id.0
        )));
    }
    Ok(snapshot)
}

pub(crate) fn remap_objects(objects: &mut [InlineObject]) {
    for obj in objects {
        obj.id = writer_core::ObjectId::generate();
        match &mut obj.kind {
            writer_core::ObjectKind::Footnote { body }
            | writer_core::ObjectKind::Annotation { note: body } => {
                remap_objects(&mut body.objects)
            }
            _ => (),
        }
    }
}

pub(crate) fn resolve_object_conflicts(
    conn: &Connection,
    sheet: &mut SheetSnapshot,
) -> Result<bool, StoreError> {
    let mut changed = false;
    for obj in &mut sheet.objects {
        if conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM objects WHERE id=?1 AND sheet_id<>?2)",
            params![obj.id.0, sheet.id.0],
            |r| r.get::<_, bool>(0),
        )? {
            remap_objects(std::slice::from_mut(obj));
            changed = true;
        }
    }
    Ok(changed)
}

fn copy_references(
    conn: &Connection,
    old: &SheetId,
    new: &SheetId,
    splitting: bool,
) -> Result<(), StoreError> {
    // Both halves of a split derive embedded references from their own
    // bodies. Whole-sheet operations also retain pending imports. A new note
    // never inherits another sheet's retained history.
    conn.execute(
        "INSERT OR IGNORE INTO asset_refs (sha256,owner_kind,owner_id,role)
         SELECT sha256,'sheet',?2,role FROM asset_refs WHERE owner_kind='sheet'
           AND owner_id=?1 AND role<>'history' AND (NOT ?3 OR role NOT IN ('image','dotlottie','file'))",
        params![old.0, new.0, splitting],
    )?;
    conn.execute("INSERT OR IGNORE INTO sheet_keywords (sheet_id,keyword_id) SELECT ?2,keyword_id FROM sheet_keywords WHERE sheet_id=?1",params![old.0,new.0])?;
    Ok(())
}

pub(crate) fn copy_sheet(
    conn: &Connection,
    old: &SheetId,
    target: &GroupId,
    now_secs: i64,
) -> Result<SheetId, StoreError> {
    let mut sheet = load_sheet_from_conn(conn, old)?;
    crate::assets::verify_sheet_blobs(conn, &sheet)?;
    sheet.id = SheetId::generate();
    sheet.created_at = Some(now_secs);
    sheet.group_id = target.clone();
    sheet.rev = Revision(0);
    remap_objects(&mut sheet.objects);
    insert_sheet(conn, &sheet, now_secs)?;
    crate::assets::mark_unbound(conn, &sheet, &crate::assets::current_unbound(conn, old)?)?;
    copy_references(conn, old, &sheet.id, false)?;
    conn.execute("INSERT INTO sheet_goals (sheet_id,words,direction) SELECT ?2,words,direction FROM sheet_goals WHERE sheet_id=?1", params![old.0,sheet.id.0])?;
    Ok(sheet.id)
}

pub(crate) fn ordered_ids(conn: &Connection, group: &GroupId) -> Result<Vec<SheetId>, StoreError> {
    let mut stmt=conn.prepare("SELECT id FROM sheets WHERE group_id=?1 AND deleted=0 ORDER BY manual_order,created_at,rowid")?;
    Ok(stmt
        .query_map([&group.0], |r| Ok(SheetId(r.get(0)?)))?
        .collect::<Result<Vec<_>, _>>()?)
}

pub(crate) fn set_order(conn: &Connection, ids: &[SheetId]) -> Result<(), StoreError> {
    let mut stmt =
        conn.prepare("UPDATE sheets SET manual_order=?1 WHERE id=?2 AND manual_order<>?1")?;
    for (index, id) in ids.iter().enumerate() {
        stmt.execute(params![index as i64, id.0])?;
    }
    Ok(())
}

pub(crate) fn chain_for(conn: &Connection, id: &SheetId) -> Result<Option<String>, StoreError> {
    Ok(conn
        .query_row(
            "SELECT chain_id FROM glue_members WHERE sheet_id=?1",
            [&id.0],
            |r| r.get(0),
        )
        .optional()?)
}

pub(crate) fn write_chain(
    conn: &Connection,
    cid: &str,
    group: &GroupId,
    ids: &[SheetId],
) -> Result<(), StoreError> {
    conn.execute("DELETE FROM glue_members WHERE chain_id=?1", [cid])?;
    if ids.len() > 1 {
        let mut stmt = conn.prepare(
            "INSERT INTO glue_members(chain_id,group_id,sheet_id,seq) VALUES (?1,?2,?3,?4)",
        )?;
        for (i, id) in ids.iter().enumerate() {
            stmt.execute(params![cid, group.0, id.0, i as i64])?;
        }
    }
    Ok(())
}

pub(crate) fn detach_sheet(conn: &Connection, id: &SheetId) -> Result<(), StoreError> {
    if let Some(cid) = chain_for(conn, id)? {
        let group = ensure_sheet_writable(conn, id)?;
        let mut members = list_glued_sheets_conn(conn, &cid)?;
        members.retain(|s| s != id);
        write_chain(conn, &cid, &group, &members)?;
    }
    Ok(())
}

fn selection_group(conn: &Connection, ids: &[SheetId]) -> Result<GroupId, StoreError> {
    if ids.len() < 2 || ids.iter().collect::<HashSet<_>>().len() != ids.len() {
        return Err(StoreError::IntegrityFailed(
            "select at least two distinct sheets".into(),
        ));
    }
    let group = ensure_sheet_writable(conn, &ids[0])?;
    for id in &ids[1..] {
        if ensure_sheet_writable(conn, id)? != group {
            return Err(writer_core::CoreError::GroupMismatch.into());
        }
    }
    Ok(group)
}

fn glue_sheets(conn: &Connection, ids: &[SheetId]) -> Result<String, StoreError> {
    let group = selection_group(conn, ids)?;
    let mode: String =
        conn.query_row("SELECT sort_mode FROM nodes WHERE id=?1", [&group.0], |r| {
            r.get(0)
        })?;
    if mode != "manual" {
        return Err(StoreError::IntegrityFailed(
            "switch to manual order before gluing".into(),
        ));
    }
    let mut touched = HashSet::new();
    let mut cid = None;
    for id in ids {
        if let Some(chain) = chain_for(conn, id)?
            && touched.insert(chain.clone())
        {
            if list_glued_sheets_conn(conn, &chain)?
                .iter()
                .any(|s| !ids.contains(s))
            {
                return Err(StoreError::IntegrityFailed(
                    "select the whole glued chain first".into(),
                ));
            }
            conn.execute("DELETE FROM glue_members WHERE chain_id=?1", [&chain])?;
            cid.get_or_insert(chain);
        }
    }
    let cid = cid.unwrap_or_else(|| format!("glue-{}", uuid::Uuid::new_v4()));
    let chosen: HashSet<_> = ids.iter().collect();
    let mut order = ordered_ids(conn, &group)?;
    let at = order
        .iter()
        .position(|id| chosen.contains(id))
        .ok_or_else(|| StoreError::NotFound(ids[0].0.clone()))?;
    order.retain(|s| !chosen.contains(s));
    order.splice(at..at, ids.iter().cloned());
    set_order(conn, &order)?;
    write_chain(conn, &cid, &group, ids)?;
    Ok(cid)
}

fn handle_split_sheet(
    conn: &Connection,
    id: &SheetId,
    split_byte: usize,
    manual_order_group: bool,
    now_secs: i64,
) -> Result<(SheetSnapshot, SheetSnapshot, Option<String>), StoreError> {
    let group = ensure_sheet_writable(conn, id)?;
    let current = load_sheet_from_conn(conn, id)?;
    crate::assets::verify_sheet_blobs(conn, &current)?;
    let mode: String =
        conn.query_row("SELECT sort_mode FROM nodes WHERE id=?1", [&group.0], |r| {
            r.get(0)
        })?;
    let mut split = split_sheet(
        &current,
        writer_core::ByteOffset(split_byte),
        manual_order_group && mode == "manual",
    )?;
    let mut order = ordered_ids(conn, &group)?;
    let mut literals = crate::assets::current_unbound(conn, id)?;
    if !literals.is_empty() {
        let right = crate::assets::referenced_hashes(&split.right);
        literals.retain(|hash| right.binary_search(hash).is_ok());
    }
    save_revision(conn, &split.left, now_secs)?;
    insert_sheet(conn, &split.right, now_secs)?;
    crate::assets::mark_unbound(conn, &split.right, &literals)?;
    split.right.created_at = Some(now_secs);
    copy_references(conn, id, &split.right.id, true)?;
    split.left.bound_assets = crate::assets::bound_assets(conn, id, split.left.rev.0)?;
    split.right.bound_assets =
        crate::assets::bound_assets(conn, &split.right.id, split.right.rev.0)?;
    let insert_after = |ids: &mut Vec<SheetId>| -> Result<(), StoreError> {
        let at = ids
            .iter()
            .position(|s| s == id)
            .ok_or_else(|| StoreError::NotFound(id.0.clone()))?;
        ids.insert(at + 1, split.right.id.clone());
        Ok(())
    };
    insert_after(&mut order)?;
    set_order(conn, &order)?;
    let chain_id = if split.auto_glued {
        let (cid, mut ids) = if let Some(cid) = chain_for(conn, id)? {
            let ids = list_glued_sheets_conn(conn, &cid)?;
            (cid, ids)
        } else {
            (format!("glue-{}", uuid::Uuid::new_v4()), vec![id.clone()])
        };
        insert_after(&mut ids)?;
        write_chain(conn, &cid, &group, &ids)?;
        Some(cid)
    } else {
        None
    };
    Ok((split.left, split.right, chain_id))
}

fn handle_merge_many(
    conn: &Connection,
    ids: &[SheetId],
    separator: &str,
    now_secs: i64,
) -> Result<SheetSnapshot, StoreError> {
    selection_group(conn, ids)?;
    let mut merged = load_sheet_from_conn(conn, &ids[0])?;
    let next = merged.rev.next();
    let mut literals = crate::assets::current_unbound(conn, &ids[0])?;
    for id in &ids[1..] {
        let rhs = load_sheet_from_conn(conn, id)?;
        literals.extend(crate::assets::current_unbound(conn, id)?);
        merged = merge_sheets(&merged, &rhs, separator)?.merged;
    }
    // A multi-sheet operation produces one new, observable revision.
    merged.rev = next;
    let batch = uuid::Uuid::new_v4().to_string();
    detach_sheet(conn, &ids[0])?;
    for id in &ids[1..] {
        copy_references(conn, id, &ids[0], false)?;
        conn.execute("DELETE FROM objects WHERE sheet_id=?1", [&id.0])?;
        trash_one(conn, id, &batch, now_secs)?;
    }
    if !literals.is_empty() {
        // A real attachment in either half takes precedence in the new
        // single note. Do not accidentally adopt a third note's attachment.
        let refs = crate::assets::referenced_hashes(&merged);
        let mut bound = conn.prepare_cached(
            "SELECT 1 FROM asset_refs WHERE owner_kind='sheet' AND owner_id=?1 AND sha256=?2 AND role<>'history'"
        )?;
        let mut unbound = Vec::new();
        for hash in literals {
            if refs.binary_search(&hash).is_ok() && !bound.exists(params![merged.id.0, hash])? {
                unbound.push(hash);
            }
        }
        literals = unbound;
    }
    crate::assets::verify_merged_blobs(conn, &merged, &literals)?;
    save_revision(conn, &merged, now_secs)?;
    crate::assets::mark_unbound(conn, &merged, &literals)?;
    merged.bound_assets = crate::assets::bound_assets(conn, &merged.id, merged.rev.0)?;
    Ok(merged)
}

pub(crate) fn trash_one(
    conn: &Connection,
    id: &SheetId,
    batch: &str,
    now_secs: i64,
) -> Result<(), StoreError> {
    ensure_sheet_writable(conn, id)?;
    detach_sheet(conn, id)?;
    conn.execute("INSERT OR REPLACE INTO trash(entity_id,entity_kind,original_parent_id,original_order,batch_id,deleted_at)
        SELECT id,'sheet',group_id,manual_order,?2,?3 FROM sheets WHERE id=?1",params![id.0,batch,now_secs])?;
    conn.execute(
        "UPDATE sheets SET deleted=1,updated_at=?2 WHERE id=?1",
        params![id.0, now_secs],
    )?;
    Ok(())
}

fn handle_restore_snapshot(
    conn: &Connection,
    mut sheet: SheetSnapshot,
    now_secs: i64,
) -> Result<DurableReceipt, StoreError> {
    crate::assets::verify_sheet_blobs(conn, &sheet)?;
    resolve_object_conflicts(conn, &mut sheet)?;
    if !conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sheets WHERE id=?1)",
        [&sheet.id.0],
        |r| r.get::<_, bool>(0),
    )? {
        return insert_sheet(conn, &sheet, now_secs);
    }
    ensure_sheet_writable(conn, &sheet.id)?;
    let current = load_sheet_from_conn(conn, &sheet.id)?;
    handle_create_version(conn, &sheet.id, "Before restore", now_secs)?;
    sheet.rev = current.rev.next();
    save_revision(conn, &sheet, now_secs)?;
    receipt(conn, &sheet.id, sheet.rev)
}

pub(crate) fn list_glued_sheets_conn(
    conn: &Connection,
    chain_id: &str,
) -> Result<Vec<SheetId>, StoreError> {
    let mut stmt =
        conn.prepare("SELECT sheet_id FROM glue_members WHERE chain_id = ?1 ORDER BY seq ASC")?;
    let ids = stmt
        .query_map([chain_id], |r| Ok(SheetId(r.get(0)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(ids)
}

fn handle_create_version(
    conn: &Connection,
    sheet_id: &SheetId,
    label: &str,
    now_secs: i64,
) -> Result<String, StoreError> {
    let snap = load_sheet_from_conn(conn, sheet_id)?;
    // Do not freeze an unresolved pasted URI in a permanent version that
    // would fail both integrity checks and a subsequent restore.
    crate::assets::verify_version_blobs(conn, &snap)?;
    crate::assets::record_current(
        conn,
        &sheet_id.0,
        &snap.text_string(),
        &snap.objects,
        Some(snap.rev.0),
    )?;
    let version_id = format!("ver-{}", uuid::Uuid::new_v4());
    let objects_json = serde_json::to_string(&snap.objects)?;
    conn.execute(
        "INSERT INTO versions (id, sheet_id, rev, label, source, objects_json, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            version_id,
            sheet_id.0,
            snap.rev.0 as i64,
            label,
            snap.text_string(),
            objects_json,
            now_secs
        ],
    )?;
    Ok(version_id)
}

fn handle_restore_version(
    conn: &Connection,
    sheet_id: &SheetId,
    version_id: &str,
    now_secs: i64,
) -> Result<SheetSnapshot, StoreError> {
    let current = load_sheet_from_conn(conn, sheet_id)?;
    let (source, objects_json): (String, String) = conn
        .query_row(
            "SELECT source, objects_json FROM versions WHERE id = ?1 AND sheet_id = ?2",
            params![version_id, sheet_id.0],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| StoreError::NotFound(version_id.to_string()))?;

    let objects: Vec<InlineObject> = serde_json::from_str(&objects_json)?;
    // Restoring a version creates a NEW monotonic revision (never rolls back revision).
    let mut restored = SheetSnapshot {
        id: current.id.clone(),
        created_at: current.created_at,
        bound_assets: Default::default(),
        group_id: current.group_id.clone(),
        rev: current.rev.next(),
        markup: current.markup.clone(),
        material: current.material,
        favorite: current.favorite,
        rope: ropey::Rope::from_str(&source),
        objects,
    };

    crate::assets::verify_version_blobs(conn, &restored)?;
    resolve_object_conflicts(conn, &mut restored)?;
    handle_create_version(conn, sheet_id, "Before restore", now_secs)?;
    save_revision(conn, &restored, now_secs)?;
    restored.bound_assets = crate::assets::bound_assets(conn, &restored.id, restored.rev.0)?;
    Ok(restored)
}
