use crate::assets::AssetStore;
use crate::schema::{StoreError, init_schema};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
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
}

type SplitReply = Result<(SheetSnapshot, SheetSnapshot, Option<String>), StoreError>;

enum StoreCommand {
    CreateSheet {
        sheet: SheetSnapshot,
        now_secs: i64,
        reply: mpsc::Sender<Result<DurableReceipt, StoreError>>,
    },
    CommitTx {
        sheet_id: SheetId,
        tx: EditTransaction,
        now_secs: i64,
        reply: mpsc::Sender<Result<DurableReceipt, StoreError>>,
    },
    LoadSheet {
        sheet_id: SheetId,
        reply: mpsc::Sender<Result<SheetSnapshot, StoreError>>,
    },
    SplitSheet {
        sheet_id: SheetId,
        split_byte: usize,
        manual_order_group: bool,
        now_secs: i64,
        reply: mpsc::Sender<SplitReply>,
    },
    UnglueChain {
        chain_id: String,
        reply: mpsc::Sender<Result<(), StoreError>>,
    },
    MergeSheets {
        left_id: SheetId,
        right_id: SheetId,
        separator: String,
        now_secs: i64,
        reply: mpsc::Sender<Result<SheetSnapshot, StoreError>>,
    },
    RestoreSnapshot {
        sheet: SheetSnapshot,
        now_secs: i64,
        reply: mpsc::Sender<Result<DurableReceipt, StoreError>>,
    },
    ListGluedSheets {
        chain_id: String,
        reply: mpsc::Sender<Result<Vec<SheetId>, StoreError>>,
    },
    CreateVersion {
        sheet_id: SheetId,
        label: String,
        now_secs: i64,
        reply: mpsc::Sender<Result<String, StoreError>>,
    },
    RestoreVersion {
        sheet_id: SheetId,
        version_id: String,
        now_secs: i64,
        reply: mpsc::Sender<Result<SheetSnapshot, StoreError>>,
    },
    Shutdown,
}

/// Single-writer SQLite WAL store handle.
pub struct WriterStore {
    db_path: PathBuf,
    assets: AssetStore,
    tx: mpsc::Sender<StoreCommand>,
    faults: Arc<Mutex<FaultInjector>>,
    read_only: bool,
    worker: Option<thread::JoinHandle<()>>,
}

impl WriterStore {
    pub fn open(root_dir: impl AsRef<Path>) -> Result<Self, StoreError> {
        let root = root_dir.as_ref();
        std::fs::create_dir_all(root)?;
        let db_path = root.join("library.sqlite");
        let assets = AssetStore::new(root.join("assets"))?;

        let conn = Connection::open(&db_path)?;
        let read_only = init_schema(&conn)?;
        drop(conn);

        let faults = Arc::new(Mutex::new(FaultInjector::default()));
        let (tx, rx) = mpsc::channel::<StoreCommand>();
        let worker_db_path = db_path.clone();
        let worker_faults = faults.clone();

        let worker = thread::spawn(move || {
            let conn = Connection::open(&worker_db_path).expect("open sqlite in writer thread");
            let _ = init_schema(&conn);
            while let Ok(cmd) = rx.recv() {
                match cmd {
                    StoreCommand::CreateSheet {
                        sheet,
                        now_secs,
                        reply,
                    } => {
                        let res = handle_create_sheet(&conn, &worker_faults, &sheet, now_secs);
                        let _ = reply.send(res);
                    }
                    StoreCommand::CommitTx {
                        sheet_id,
                        tx,
                        now_secs,
                        reply,
                    } => {
                        let res = handle_commit_tx(&conn, &worker_faults, &sheet_id, &tx, now_secs);
                        let _ = reply.send(res);
                    }
                    StoreCommand::LoadSheet { sheet_id, reply } => {
                        let _ = reply.send(load_sheet_from_conn(&conn, &sheet_id));
                    }
                    StoreCommand::SplitSheet {
                        sheet_id,
                        split_byte,
                        manual_order_group,
                        now_secs,
                        reply,
                    } => {
                        let res = handle_split_sheet(
                            &conn,
                            &worker_faults,
                            &sheet_id,
                            split_byte,
                            manual_order_group,
                            now_secs,
                        );
                        let _ = reply.send(res);
                    }
                    StoreCommand::UnglueChain { chain_id, reply } => {
                        let res = conn
                            .execute("DELETE FROM glue_members WHERE chain_id = ?1", [&chain_id])
                            .map(|_| ())
                            .map_err(StoreError::from);
                        let _ = reply.send(res);
                    }
                    StoreCommand::MergeSheets {
                        left_id,
                        right_id,
                        separator,
                        now_secs,
                        reply,
                    } => {
                        let res = handle_merge_sheets(
                            &conn,
                            &worker_faults,
                            &left_id,
                            &right_id,
                            &separator,
                            now_secs,
                        );
                        let _ = reply.send(res);
                    }
                    StoreCommand::RestoreSnapshot {
                        sheet,
                        now_secs,
                        reply,
                    } => {
                        let res = handle_restore_snapshot(&conn, &worker_faults, &sheet, now_secs);
                        let _ = reply.send(res);
                    }
                    StoreCommand::ListGluedSheets { chain_id, reply } => {
                        let res = list_glued_sheets_conn(&conn, &chain_id);
                        let _ = reply.send(res);
                    }
                    StoreCommand::CreateVersion {
                        sheet_id,
                        label,
                        now_secs,
                        reply,
                    } => {
                        let res = handle_create_version(&conn, &sheet_id, &label, now_secs);
                        let _ = reply.send(res);
                    }
                    StoreCommand::RestoreVersion {
                        sheet_id,
                        version_id,
                        now_secs,
                        reply,
                    } => {
                        let res = handle_restore_version(&conn, &sheet_id, &version_id, now_secs);
                        let _ = reply.send(res);
                    }
                    StoreCommand::Shutdown => break,
                }
            }
        });

        Ok(Self {
            db_path,
            assets,
            tx,
            faults,
            read_only,
            worker: Some(worker),
        })
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn assets(&self) -> &AssetStore {
        &self.assets
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only || self.faults.lock().unwrap().force_read_only
    }

    pub fn set_faults(&self, f: FaultInjector) {
        *self.faults.lock().unwrap() = f;
    }

    pub fn create_sheet(
        &self,
        sheet: SheetSnapshot,
        now_secs: i64,
    ) -> Result<DurableReceipt, StoreError> {
        if self.is_read_only() {
            return Err(StoreError::ReadOnly);
        }
        let (reply_tx, reply_rx) = mpsc::channel();
        self.tx
            .send(StoreCommand::CreateSheet {
                sheet,
                now_secs,
                reply: reply_tx,
            })
            .map_err(|_| StoreError::IntegrityFailed("writer thread closed".into()))?;
        reply_rx
            .recv()
            .map_err(|_| StoreError::IntegrityFailed("writer thread dropped reply".into()))?
    }

    pub fn commit_transaction(
        &self,
        sheet_id: SheetId,
        tx: EditTransaction,
        now_secs: i64,
    ) -> Result<DurableReceipt, StoreError> {
        if self.is_read_only() {
            return Err(StoreError::ReadOnly);
        }
        let (reply_tx, reply_rx) = mpsc::channel();
        self.tx
            .send(StoreCommand::CommitTx {
                sheet_id,
                tx,
                now_secs,
                reply: reply_tx,
            })
            .map_err(|_| StoreError::IntegrityFailed("writer thread closed".into()))?;
        reply_rx
            .recv()
            .map_err(|_| StoreError::IntegrityFailed("writer thread dropped reply".into()))?
    }

    /// Enqueue a transaction onto the single-writer SQLite WAL thread WITHOUT blocking the UI
    /// thread. Ordering is preserved strictly by the FIFO channel; subsequent synchronous calls
    /// (e.g. `load_sheet`, `flush`) automatically wait behind all enqueued commits.
    pub fn commit_transaction_async(
        &self,
        sheet_id: SheetId,
        tx: EditTransaction,
        now_secs: i64,
    ) -> Result<(), StoreError> {
        if self.is_read_only() {
            return Err(StoreError::ReadOnly);
        }
        let (reply_tx, _reply_rx) = mpsc::channel();
        self.tx
            .send(StoreCommand::CommitTx {
                sheet_id,
                tx,
                now_secs,
                reply: reply_tx,
            })
            .map_err(|_| StoreError::IntegrityFailed("writer thread closed".into()))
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
        if self.is_read_only() {
            return Err(StoreError::ReadOnly);
        }
        let (reply_tx, reply_rx) = mpsc::channel();
        self.tx
            .send(StoreCommand::SplitSheet {
                sheet_id: sheet_id.clone(),
                split_byte,
                manual_order_group,
                now_secs,
                reply: reply_tx,
            })
            .map_err(|_| StoreError::IntegrityFailed("writer thread closed".into()))?;
        reply_rx
            .recv()
            .map_err(|_| StoreError::IntegrityFailed("writer thread dropped reply".into()))?
    }

    pub fn unglue_chain(&self, chain_id: &str) -> Result<(), StoreError> {
        if self.is_read_only() {
            return Err(StoreError::ReadOnly);
        }
        let (reply_tx, reply_rx) = mpsc::channel();
        self.tx
            .send(StoreCommand::UnglueChain {
                chain_id: chain_id.to_string(),
                reply: reply_tx,
            })
            .map_err(|_| StoreError::IntegrityFailed("writer thread closed".into()))?;
        reply_rx
            .recv()
            .map_err(|_| StoreError::IntegrityFailed("writer thread dropped reply".into()))?
    }

    pub fn merge_sheets(
        &self,
        left_id: &SheetId,
        right_id: &SheetId,
        separator: &str,
        now_secs: i64,
    ) -> Result<SheetSnapshot, StoreError> {
        if self.is_read_only() {
            return Err(StoreError::ReadOnly);
        }
        let (reply_tx, reply_rx) = mpsc::channel();
        self.tx
            .send(StoreCommand::MergeSheets {
                left_id: left_id.clone(),
                right_id: right_id.clone(),
                separator: separator.to_string(),
                now_secs,
                reply: reply_tx,
            })
            .map_err(|_| StoreError::IntegrityFailed("writer thread closed".into()))?;
        reply_rx
            .recv()
            .map_err(|_| StoreError::IntegrityFailed("writer thread dropped reply".into()))?
    }

    pub fn restore_snapshot(
        &self,
        sheet: SheetSnapshot,
        now_secs: i64,
    ) -> Result<DurableReceipt, StoreError> {
        if self.is_read_only() {
            return Err(StoreError::ReadOnly);
        }
        let (reply_tx, reply_rx) = mpsc::channel();
        self.tx
            .send(StoreCommand::RestoreSnapshot {
                sheet,
                now_secs,
                reply: reply_tx,
            })
            .map_err(|_| StoreError::IntegrityFailed("writer thread closed".into()))?;
        reply_rx
            .recv()
            .map_err(|_| StoreError::IntegrityFailed("writer thread dropped reply".into()))?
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
        if self.is_read_only() {
            return Err(StoreError::ReadOnly);
        }
        let (reply_tx, reply_rx) = mpsc::channel();
        self.tx
            .send(StoreCommand::CreateVersion {
                sheet_id: sheet_id.clone(),
                label: label.to_string(),
                now_secs,
                reply: reply_tx,
            })
            .map_err(|_| StoreError::IntegrityFailed("writer thread closed".into()))?;
        reply_rx
            .recv()
            .map_err(|_| StoreError::IntegrityFailed("writer thread dropped reply".into()))?
    }

    pub fn restore_version(
        &self,
        sheet_id: &SheetId,
        version_id: &str,
        now_secs: i64,
    ) -> Result<SheetSnapshot, StoreError> {
        if self.is_read_only() {
            return Err(StoreError::ReadOnly);
        }
        let (reply_tx, reply_rx) = mpsc::channel();
        self.tx
            .send(StoreCommand::RestoreVersion {
                sheet_id: sheet_id.clone(),
                version_id: version_id.to_string(),
                now_secs,
                reply: reply_tx,
            })
            .map_err(|_| StoreError::IntegrityFailed("writer thread closed".into()))?;
        reply_rx
            .recv()
            .map_err(|_| StoreError::IntegrityFailed("writer thread dropped reply".into()))?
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

fn sha256_str(source: &str, objects_json: &str) -> String {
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

fn write_checkpoint(conn: &Connection, sheet: &SheetSnapshot) -> Result<(), StoreError> {
    let source = sheet.text_string();
    let objects_json = serde_json::to_string(&sheet.objects)?;
    let checksum = sha256_str(&source, &objects_json);
    conn.execute(
        "INSERT OR REPLACE INTO checkpoints (sheet_id, rev, source, objects_json, checksum)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            sheet.id.0,
            sheet.rev.0 as i64,
            source,
            objects_json,
            checksum
        ],
    )?;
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

fn handle_create_sheet(
    conn: &Connection,
    faults: &Arc<Mutex<FaultInjector>>,
    sheet: &SheetSnapshot,
    now_secs: i64,
) -> Result<DurableReceipt, StoreError> {
    check_write_faults(faults)?;
    conn.execute_batch("BEGIN IMMEDIATE")?;
    let res = (|| {
        // Ensure parent group exists
        conn.execute(
            "INSERT OR IGNORE INTO nodes (id, space_id, parent_id, kind, name, manual_order, sort_mode)
             VALUES (?1, 'notes', NULL, 'group', ?1, 0, 'manual')",
            [&sheet.group_id.0],
        )?;
        conn.execute(
            "INSERT INTO sheets (id, group_id, manual_order, markup, material, favorite, created_at, updated_at, head_rev, checkpoint_rev, deleted)
             VALUES (?1, ?2, 0, ?3, ?4, ?5, ?6, ?6, ?7, ?7, 0)",
            params![
                sheet.id.0,
                sheet.group_id.0,
                sheet.markup,
                sheet.material as i64,
                sheet.favorite as i64,
                now_secs,
                sheet.rev.0 as i64,
            ],
        )?;
        write_checkpoint(conn, sheet)?;
        if faults.lock().unwrap().fail_before_commit {
            return Err(StoreError::InjectedFault("before_commit".into()));
        }
        Ok(())
    })();

    match res {
        Ok(()) => {
            conn.execute_batch("COMMIT")?;
            if faults.lock().unwrap().fail_after_commit_before_ack {
                return Err(StoreError::InjectedFault("after_commit_before_ack".into()));
            }
            Ok(DurableReceipt {
                sheet_id: sheet.id.clone(),
                rev: sheet.rev,
            })
        }
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

fn is_sheet_in_archived_node(conn: &Connection, sheet_id: &SheetId) -> Result<bool, StoreError> {
    let mut cur: Option<String> = conn
        .query_row(
            "SELECT group_id FROM sheets WHERE id = ?1",
            [&sheet_id.0],
            |r| r.get(0),
        )
        .optional()?;
    while let Some(nid) = cur {
        let row: Option<(i64, Option<String>)> = conn
            .query_row(
                "SELECT archived, parent_id FROM nodes WHERE id = ?1",
                [&nid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match row {
            Some((1, _)) => return Ok(true),
            Some((_, parent)) => cur = parent,
            None => break,
        }
    }
    Ok(false)
}

fn handle_commit_tx(
    conn: &Connection,
    faults: &Arc<Mutex<FaultInjector>>,
    sheet_id: &SheetId,
    tx: &EditTransaction,
    now_secs: i64,
) -> Result<DurableReceipt, StoreError> {
    check_write_faults(faults)?;
    if is_sheet_in_archived_node(conn, sheet_id)? {
        return Err(StoreError::ReadOnly);
    }

    // Idempotent deduplication by tx_id (T05 replay requirement).
    let existing_rev: Option<i64> = conn
        .query_row(
            "SELECT rev FROM changes WHERE tx_id = ?1",
            [&tx.id.0],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(rev) = existing_rev {
        return Ok(DurableReceipt {
            sheet_id: sheet_id.clone(),
            rev: Revision(rev as u64),
        });
    }

    let current = load_sheet_from_conn(conn, sheet_id)?;
    let (next, _) = apply_transaction(&current, tx)?;
    let tx_json = serde_json::to_string(tx)?;

    conn.execute_batch("BEGIN IMMEDIATE")?;
    let res = (|| {
        conn.execute(
            "INSERT INTO changes (sheet_id, rev, base_rev, tx_id, tx_json, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                sheet_id.0,
                next.rev.0 as i64,
                tx.base_rev.0 as i64,
                tx.id.0,
                tx_json,
                now_secs
            ],
        )?;
        write_checkpoint(conn, &next)?;
        conn.execute(
            "UPDATE sheets SET head_rev = ?1, checkpoint_rev = ?1, updated_at = ?2 WHERE id = ?3",
            params![next.rev.0 as i64, now_secs, sheet_id.0],
        )?;
        if faults.lock().unwrap().fail_before_commit {
            return Err(StoreError::InjectedFault("before_commit".into()));
        }
        Ok(())
    })();

    match res {
        Ok(()) => {
            conn.execute_batch("COMMIT")?;
            if faults.lock().unwrap().fail_after_commit_before_ack {
                return Err(StoreError::InjectedFault("after_commit_before_ack".into()));
            }
            Ok(DurableReceipt {
                sheet_id: sheet_id.clone(),
                rev: next.rev,
            })
        }
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

pub fn load_sheet_from_conn(
    conn: &Connection,
    sheet_id: &SheetId,
) -> Result<SheetSnapshot, StoreError> {
    let row = conn
        .query_row(
            "SELECT group_id, markup, material, favorite, head_rev, checkpoint_rev
             FROM sheets WHERE id = ?1 AND deleted = 0",
            [&sheet_id.0],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)? != 0,
                    r.get::<_, i64>(3)? != 0,
                    r.get::<_, i64>(4)? as u64,
                    r.get::<_, i64>(5)? as u64,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| StoreError::NotFound(sheet_id.0.clone()))?;

    let (group_id, markup, material, favorite, _head_rev, checkpoint_rev) = row;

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
        group_id: GroupId(group_id),
        rev: Revision(checkpoint_rev),
        markup,
        material,
        favorite,
        rope: ropey::Rope::from_str(&source),
        objects,
    };

    // Replay any changes strictly after checkpoint_rev in order.
    let mut stmt = conn
        .prepare("SELECT tx_json FROM changes WHERE sheet_id = ?1 AND rev > ?2 ORDER BY rev ASC")?;
    let txs = stmt
        .query_map(params![sheet_id.0, checkpoint_rev as i64], |r| {
            r.get::<_, String>(0)
        })?
        .collect::<Result<Vec<_>, _>>()?;

    for tx_json in txs {
        let tx: EditTransaction = serde_json::from_str(&tx_json)?;
        let (next, _) = apply_transaction(&snapshot, &tx)?;
        snapshot = next;
    }

    Ok(snapshot)
}

fn handle_split_sheet(
    conn: &Connection,
    faults: &Arc<Mutex<FaultInjector>>,
    sheet_id: &SheetId,
    split_byte: usize,
    manual_order_group: bool,
    now_secs: i64,
) -> Result<(SheetSnapshot, SheetSnapshot, Option<String>), StoreError> {
    check_write_faults(faults)?;
    if is_sheet_in_archived_node(conn, sheet_id)? {
        return Err(StoreError::ReadOnly);
    }
    let current = load_sheet_from_conn(conn, sheet_id)?;
    let split = split_sheet(
        &current,
        writer_core::ByteOffset(split_byte),
        manual_order_group,
    )?;

    conn.execute_batch("BEGIN IMMEDIATE")?;
    let res = (|| {
        write_checkpoint(conn, &split.left)?;
        conn.execute(
            "UPDATE sheets SET head_rev = ?1, checkpoint_rev = ?1, updated_at = ?2 WHERE id = ?3",
            params![split.left.rev.0 as i64, now_secs, split.left.id.0],
        )?;
        conn.execute(
            "INSERT INTO sheets (id, group_id, manual_order, markup, material, favorite, created_at, updated_at, head_rev, checkpoint_rev, deleted)
             VALUES (?1, ?2, 1, ?3, ?4, ?5, ?6, ?6, ?7, ?7, 0)",
            params![
                split.right.id.0,
                split.right.group_id.0,
                split.right.markup,
                split.right.material as i64,
                split.right.favorite as i64,
                now_secs,
                split.right.rev.0 as i64,
            ],
        )?;
        write_checkpoint(conn, &split.right)?;

        let chain_id = if split.auto_glued {
            let cid = format!("glue-{}", uuid::Uuid::new_v4());
            conn.execute(
                "INSERT INTO glue_members (chain_id, group_id, sheet_id, seq) VALUES (?1, ?2, ?3, 0)",
                params![cid, split.left.group_id.0, split.left.id.0],
            )?;
            conn.execute(
                "INSERT INTO glue_members (chain_id, group_id, sheet_id, seq) VALUES (?1, ?2, ?3, 1)",
                params![cid, split.right.group_id.0, split.right.id.0],
            )?;
            Some(cid)
        } else {
            None
        };

        if faults.lock().unwrap().fail_before_commit {
            return Err(StoreError::InjectedFault("before_commit".into()));
        }
        Ok(chain_id)
    })();

    match res {
        Ok(chain_id) => {
            conn.execute_batch("COMMIT")?;
            Ok((split.left, split.right, chain_id))
        }
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

fn handle_merge_sheets(
    conn: &Connection,
    faults: &Arc<Mutex<FaultInjector>>,
    left_id: &SheetId,
    right_id: &SheetId,
    separator: &str,
    now_secs: i64,
) -> Result<SheetSnapshot, StoreError> {
    check_write_faults(faults)?;
    let left = load_sheet_from_conn(conn, left_id)?;
    let right = load_sheet_from_conn(conn, right_id)?;
    let plan = merge_sheets(&left, &right, separator)?;

    conn.execute_batch("BEGIN IMMEDIATE")?;
    let res = (|| {
        conn.execute("DELETE FROM objects WHERE sheet_id = ?1", [&right_id.0])?;
        write_checkpoint(conn, &plan.merged)?;
        conn.execute(
            "UPDATE sheets SET head_rev = ?1, checkpoint_rev = ?1, updated_at = ?2 WHERE id = ?3",
            params![plan.merged.rev.0 as i64, now_secs, plan.merged.id.0],
        )?;
        conn.execute(
            "DELETE FROM glue_members WHERE sheet_id = ?1 OR sheet_id = ?2",
            params![left_id.0, right_id.0],
        )?;
        conn.execute(
            "UPDATE sheets SET deleted = 1, updated_at = ?1 WHERE id = ?2",
            params![now_secs, right_id.0],
        )?;
        Ok(())
    })();

    match res {
        Ok(()) => {
            conn.execute_batch("COMMIT")?;
            Ok(plan.merged)
        }
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

fn handle_restore_snapshot(
    conn: &Connection,
    faults: &Arc<Mutex<FaultInjector>>,
    sheet: &SheetSnapshot,
    now_secs: i64,
) -> Result<DurableReceipt, StoreError> {
    check_write_faults(faults)?;
    conn.execute_batch("BEGIN IMMEDIATE")?;
    let res = (|| {
        conn.execute(
            "INSERT INTO sheets (id, group_id, manual_order, markup, material, favorite, created_at, updated_at, head_rev, checkpoint_rev, deleted)
             VALUES (?1, ?2, 0, ?3, ?4, ?5, ?6, ?6, ?7, ?7, 0)
             ON CONFLICT(id) DO UPDATE SET
               head_rev = excluded.head_rev,
               checkpoint_rev = excluded.checkpoint_rev,
               updated_at = excluded.updated_at,
               deleted = 0",
            params![
                sheet.id.0,
                sheet.group_id.0,
                sheet.markup,
                sheet.material as i64,
                sheet.favorite as i64,
                now_secs,
                sheet.rev.0 as i64,
            ],
        )?;
        write_checkpoint(conn, sheet)?;
        Ok(())
    })();
    match res {
        Ok(()) => {
            conn.execute_batch("COMMIT")?;
            Ok(DurableReceipt {
                sheet_id: sheet.id.clone(),
                rev: sheet.rev,
            })
        }
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

fn list_glued_sheets_conn(conn: &Connection, chain_id: &str) -> Result<Vec<SheetId>, StoreError> {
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
    let restored = SheetSnapshot {
        id: current.id.clone(),
        group_id: current.group_id.clone(),
        rev: current.rev.next(),
        markup: current.markup.clone(),
        material: current.material,
        favorite: current.favorite,
        rope: ropey::Rope::from_str(&source),
        objects,
    };

    conn.execute_batch("BEGIN IMMEDIATE")?;
    let res = (|| {
        write_checkpoint(conn, &restored)?;
        conn.execute(
            "UPDATE sheets SET head_rev = ?1, checkpoint_rev = ?1, updated_at = ?2 WHERE id = ?3",
            params![restored.rev.0 as i64, now_secs, sheet_id.0],
        )?;
        Ok(())
    })();
    match res {
        Ok(()) => {
            conn.execute_batch("COMMIT")?;
            Ok(restored)
        }
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}
