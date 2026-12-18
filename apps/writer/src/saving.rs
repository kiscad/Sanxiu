//! Submission and durability are different events. Retain the original transaction,
//! including its idempotency key, until the writer acknowledges it.
use super::*;
use std::collections::{BTreeMap, VecDeque};
use writer_store::writer_queue::PendingCommit;

struct Write {
    tx: EditTransaction,
    pane: EditorPaneSide,
    receipt: Option<PendingCommit>,
}

#[derive(Default)]
pub(super) struct Saves {
    by_sheet: BTreeMap<SheetId, VecDeque<Write>>,
    pub(super) drafts: BTreeMap<SheetId, SheetSnapshot>,
    pub(super) committed: u64,
    pub(super) last_rev: Option<u64>,
    pub(super) polling: bool,
}

impl Saves {
    pub(super) fn pending(&self) -> bool {
        !self.by_sheet.is_empty()
    }

    fn submit(
        &mut self,
        pane: EditorPaneSide,
        store: &WriterStore,
        sid: SheetId,
        tx: EditTransaction,
    ) -> Result<(), String> {
        let queue = self.by_sheet.entry(sid.clone()).or_default();
        let blocked = queue.front().is_some_and(|w| w.receipt.is_none());
        queue.push_back(Write {
            tx,
            pane,
            receipt: None,
        });
        if !blocked {
            let write = queue.back_mut().unwrap();
            write.receipt = Some(
                store
                    .commit_transaction_async(sid, write.tx.clone(), now_secs())
                    .map_err(|e| e.to_string())?,
            );
        }
        Ok(())
    }

    /// Consume replies in submission order. If one fails, never accept an
    /// apparently matching later revision as a replacement for that write.
    fn poll(
        &mut self,
        generation: u64,
        trace: &mut diagnostics::Trace,
    ) -> (Vec<SheetId>, Option<String>) {
        let mut changed = Vec::new();
        let mut failure = None;
        for (sid, queue) in &mut self.by_sheet {
            while let Some(write) = queue.front_mut() {
                let Some(result) = write.receipt.as_ref().and_then(PendingCommit::try_result)
                else {
                    break;
                };
                match result {
                    Ok(receipt)
                        if receipt.sheet_id == *sid && receipt.rev == write.tx.base_rev.next() =>
                    {
                        trace.push(
                            generation,
                            write.pane,
                            diagnostics::Action::Committed,
                            sid,
                            receipt.rev.0,
                            Some(&write.tx.id.0),
                        );
                        self.committed += 1;
                        self.last_rev = Some(receipt.rev.0);
                        queue.pop_front();
                    }
                    result => {
                        trace.push(
                            generation,
                            write.pane,
                            diagnostics::Action::Failed,
                            sid,
                            write.tx.base_rev.0,
                            Some(&write.tx.id.0),
                        );
                        failure = Some(
                            result
                                .err()
                                .map(|e| e.to_string())
                                .unwrap_or_else(|| "Unexpected revision in storage reply".into()),
                        );
                        // The worker will reject all dependent writes for this sheet.
                        for entry in queue.iter_mut() {
                            entry.receipt = None;
                        }
                        break;
                    }
                }
            }
            if queue.is_empty() {
                changed.push(sid.clone());
            }
        }
        for id in &changed {
            self.by_sheet.remove(id);
            self.drafts.remove(id);
        }
        (changed, failure)
    }

    fn retry(&mut self, store: &WriterStore) -> Result<(), String> {
        for (sid, queue) in &mut self.by_sheet {
            for w in queue.iter_mut().filter(|w| w.receipt.is_none()) {
                w.receipt = Some(
                    store
                        .commit_transaction_async(sid.clone(), w.tx.clone(), now_secs())
                        .map_err(|e| e.to_string())?,
                );
            }
        }
        Ok(())
    }
}

impl WriterWorkspace {
    pub(super) fn observe_edits(&mut self, entity: Entity<EditorSession>, cx: &mut Context<Self>) {
        let primary = entity == self.editor_session;
        if !primary && self.secondary_session.as_ref() != Some(&entity) {
            return;
        }
        let batch = entity.update(cx, |s, _| s.take_pending_transactions());
        if batch.is_empty() {
            return;
        }
        self.sync.edited();
        let peer = if primary {
            self.secondary_session.clone()
        } else {
            Some(self.editor_session.clone())
        };
        let editor = entity.read(cx);
        let snap = editor.snapshot.clone();
        let caret = editor.selection.head.0;
        if let Some(peer) = peer
            && peer.read(cx).snapshot.id == snap.id
            && peer.read(cx).snapshot.rev < snap.rev
        {
            let history = editor.history.clone();
            let edits = batch
                .iter()
                .filter(|(id, _)| *id == snap.id)
                .map(|(_, t)| t.clone())
                .collect::<Vec<_>>();
            peer.update(cx, |p, cx| {
                p.apply_peer_sync_batch(snap.clone(), history, &edits);
                cx.notify();
            });
        }
        // A structure command may run after the receipt but before the
        // deferred summary refresh. Compare it against this exact revision.
        if let Some(row) = self.sheets.iter_mut().find(|row| row.id == snap.id) {
            row.head_rev = snap.rev.0;
        }
        self.saves.drafts.insert(snap.id.clone(), snap);
        for (id, tx) in batch {
            let pane = if primary {
                EditorPaneSide::Primary
            } else {
                EditorPaneSide::Secondary
            };
            self.trace.push(
                self.generation,
                pane,
                diagnostics::Action::Queued,
                &id,
                tx.base_rev.0,
                Some(&tx.id.0),
            );
            if let Err(err) = self.saves.submit(pane, &self.store, id, tx) {
                self.block_save(err);
            }
        }
        self.schedule_debounced_sidebar_sync(caret, cx);
        self.watch_receipts(cx);
        cx.notify();
    }

    pub(super) fn drain_edits(&mut self, cx: &mut Context<Self>) {
        self.observe_edits(self.editor_session.clone(), cx);
        if let Some(peer) = self.secondary_session.clone() {
            self.observe_edits(peer, cx);
        }
    }

    fn block_save(&mut self, err: String) {
        if self.save_error.is_none() {
            self.save_error = Some(format!(
                "{} · {err}",
                self.ui.text("Unsaved changes", "更改未保存")
            ));
        }
    }

    fn collect_receipts(&mut self, cx: &mut Context<Self>) {
        let (changed, err) = self.saves.poll(self.generation, &mut self.trace);
        if let Some(e) = err {
            self.block_save(e);
        }
        if !changed.is_empty() {
            self.invalidate_quick_open();
            self.changed_sheets.extend(changed);
            self.schedule_debounced_sidebar_sync(self.editor_session.read(cx).selection.head.0, cx);
        }
    }

    fn watch_receipts(&mut self, cx: &mut Context<Self>) {
        if self.saves.polling || !self.saves.pending() {
            return;
        }
        self.saves.polling = true;
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(12))
                    .await;
                if !this
                    .update(cx, |ws, cx| {
                        if ws.generation != generation {
                            return false;
                        }
                        ws.collect_receipts(cx);
                        ws.saves.polling = ws
                            .saves
                            .by_sheet
                            .values()
                            .any(|q| q.iter().any(|w| w.receipt.is_some()));
                        if !ws.saves.polling {
                            cx.notify();
                        }
                        ws.saves.polling
                    })
                    .unwrap_or(false)
                {
                    break;
                }
            }
        })
        .detach();
    }
    pub(super) fn retry_saves(&mut self, cx: &mut Context<Self>) {
        self.drain_edits(cx);
        self.collect_receipts(cx);
        self.trace_command(diagnostics::Action::Retry, cx);
        self.save_error = None;
        if let Err(e) = self.saves.retry(&self.store) {
            self.block_save(e);
        }
        self.watch_receipts(cx);
        cx.notify();
    }

    pub(super) fn save_recovery_copy(&mut self, cx: &mut Context<Self>) {
        self.drain_edits(cx);
        let drafts = self.saves.drafts.values().cloned().collect::<Vec<_>>();
        if drafts.is_empty() {
            return;
        }
        let root = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(format!("{}-Recovery-{}", brand::NAME, uuid::Uuid::new_v4()));
        let assets = self.store.assets().clone();
        let generation = self.generation;
        let job = cx.background_spawn(async move {
            use std::os::unix::fs::DirBuilderExt;
            let mut blobs = HashMap::new();
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&root)
                .map_err(|e| e.to_string())?;
            let mut objects = drafts.iter().flat_map(|s| &s.objects).collect::<Vec<_>>();
            while let Some(obj) = objects.pop() {
                match &obj.kind {
                    ObjectKind::Image {
                        asset: Some(hash), ..
                    } if hash.0.len() == 64 && hash.0.bytes().all(|b| b.is_ascii_hexdigit()) => {
                        let bytes =
                            std::fs::read(assets.path_for(&hash.0)).map_err(|e| e.to_string())?;
                        blobs.insert(hash.0.clone(), bytes);
                    }
                    ObjectKind::Footnote { body } | ObjectKind::Annotation { note: body } => {
                        objects.extend(&body.objects)
                    }
                    _ => {}
                }
            }
            writer_io::exchange::export_native_exchange_bundle(&root, "recovery", &drafts, &blobs)
                .map_err(|e| e.to_string())?;
            writer_io::exchange::import_native_exchange_bundle(&root).map_err(|e| e.to_string())?;
            Ok::<_, String>(root)
        });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |s, cx| {
                if generation == s.generation {
                    s.status_banner = match result {
                        Ok(root) => format!("Recovery copy · {}", root.display()),
                        Err(e) => format!("Recovery copy failed · {e}"),
                    };
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Guard synchronous command boundaries (also used by direct API callers).
    /// Interactive paths defer the command while receipts are outstanding.
    pub(super) fn saved(&mut self, cx: &mut Context<Self>) -> bool {
        self.drain_edits(cx);
        self.collect_receipts(cx);
        if self.saves.pending() && self.save_error.is_none() {
            if let Err(e) = self.store.flush() {
                self.block_save(e.to_string());
            }
            self.collect_receipts(cx);
        }
        if self.save_error.is_some() || self.saves.pending() {
            self.status_banner = "Resolve unsaved edits before continuing".into();
            cx.notify();
            return false;
        }
        true
    }

    pub(super) fn after_save(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        action: impl 'static + FnOnce(&mut Self, &mut Window, &mut Context<Self>),
    ) {
        self.after_barrier(false, window, cx, action);
    }
    fn after_barrier(
        &mut self,
        force: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
        action: impl 'static + FnOnce(&mut Self, &mut Window, &mut Context<Self>),
    ) {
        if self.waiting_for_save {
            return;
        }
        self.drain_edits(cx);
        self.collect_receipts(cx);
        if self.save_error.is_some() {
            cx.notify();
            return;
        }
        if !force && !self.saves.pending() {
            action(self, window, cx);
            return;
        }
        self.waiting_for_save = true;
        self.barrier_seq += 1;
        let seq = self.barrier_seq;
        self.ui.wait_focus = window.focused(cx);
        let generation = self.generation;
        let store = self.store.clone();
        let barrier = cx.background_spawn(async move { store.flush() });
        window.focus(&self.shell_focus, cx);
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = barrier.await;
            let _ = cx.update(|window, cx| {
                this.update(cx, |s, cx| {
                    if generation != s.generation || !s.waiting_for_save || seq != s.barrier_seq {
                        return;
                    }
                    if let Some(h) = s.ui.wait_focus.take() {
                        window.focus(&h, cx);
                    }
                    s.waiting_for_save = false;
                    s.collect_receipts(cx);
                    if let Err(e) = result {
                        s.block_save(e.to_string());
                    }
                    if s.save_error.is_none() {
                        s.after_save(window, cx, action);
                    }
                    cx.notify();
                })
            });
        })
        .detach();
    }

    pub(super) fn close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.waiting_for_save {
            return;
        }
        if self.sync.busy() {
            self.status_banner = self
                .ui
                .text(
                    "Sync in progress · retry close when finished",
                    "正在同步，完成后请再关闭窗口",
                )
                .into();
            cx.notify();
            return;
        }
        if self.has_child(cx) || self.backup_busy {
            self.status_banner = if self.backup_busy {
                self.ui.text(
                    "Wait for the backup operation before closing",
                    "请等待备份操作完成后再关闭",
                )
            } else {
                self.ui.text(
                    "Finish editing the open note, cell or composition before closing",
                    "请先确认或取消批注、单元格或输入法预编辑",
                )
            }
            .into();
            cx.notify();
            return;
        }
        self.drain_edits(cx);
        self.save_state(cx);
        // Wait for the queued layout as well, even when the last action was
        // only a selection change. This keeps shutdown off the UI thread.
        self.after_barrier(true, window, cx, Self::finish_close);
    }
}
