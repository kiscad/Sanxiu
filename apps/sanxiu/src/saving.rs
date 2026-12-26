//! Submission and durability are different events. Retain the original transaction,
//! including its idempotency key, until the writer acknowledges it.
use super::*;
use std::collections::{BTreeMap, VecDeque};
use sanxiu_store::writer_queue::{DurableReceipt, PendingCommit};

/// Keep the user's intent attached to this one close request. Cancelling the
/// save barrier or the final exchange drops it along with the continuation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CloseAction {
    Window,
    Quit,
}

struct Write {
    tx: EditTransaction,
    pane: EditorPaneSide,
    receipt: Option<PendingCommit>,
    assets: Vec<sanxiu_store::assets::PendingAsset>,
}

#[derive(Default)]
pub(super) struct Saves {
    by_sheet: BTreeMap<NoteId, VecDeque<Write>>,
    pub(super) drafts: BTreeMap<NoteId, NoteSnapshot>,
    pub(super) committed: u64,
    pub(super) last_rev: Option<u64>,
    pub(super) polling: bool,
    pub(super) recovery: Option<PathBuf>,
    pub(super) recovering: bool,
}

impl Saves {
    pub(super) fn pending(&self) -> bool {
        !self.by_sheet.is_empty()
    }

    fn matches(&self, snapshots: &[NoteSnapshot]) -> bool {
        self.drafts.len() == snapshots.len()
            && snapshots.iter().all(|s| {
                self.drafts
                    .get(&s.id)
                    .is_some_and(|d| d.content_id() == s.content_id())
            })
    }

    fn submit(
        &mut self,
        pane: EditorPaneSide,
        store: &WriterStore,
        sid: NoteId,
        tx: EditTransaction,
        assets: Vec<sanxiu_store::assets::PendingAsset>,
    ) -> Result<(), String> {
        let queue = self.by_sheet.entry(sid.clone()).or_default();
        let blocked = queue.front().is_some_and(|w| w.receipt.is_none());
        queue.push_back(Write {
            tx,
            pane,
            receipt: None,
            assets,
        });
        if !blocked {
            let write = queue.back_mut().unwrap();
            write.receipt = Some(
                store
                    .commit_transaction_with_assets_async(
                        sid,
                        write.tx.clone(),
                        now_secs(),
                        write.assets.clone(),
                    )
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
    ) -> (Vec<DurableReceipt>, Option<String>) {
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
                        if queue.is_empty() {
                            changed.push(receipt);
                        }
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
        }
        for receipt in &changed {
            self.by_sheet.remove(&receipt.sheet_id);
            self.drafts.remove(&receipt.sheet_id);
        }
        (changed, failure)
    }

    fn retry(&mut self, store: &WriterStore) -> Result<(), String> {
        for (sid, queue) in &mut self.by_sheet {
            for w in queue.iter_mut().filter(|w| w.receipt.is_none()) {
                w.receipt = Some(
                    store
                        .commit_transaction_with_assets_async(
                            sid.clone(),
                            w.tx.clone(),
                            now_secs(),
                            w.assets.clone(),
                        )
                        .map_err(|e| e.to_string())?,
                );
            }
        }
        Ok(())
    }
}

impl WriterWorkspace {
    pub(super) fn draft_resolved(
        &mut self,
        entity: Entity<EditorSession>,
        event: &DraftResolved,
        cx: &mut Context<Self>,
    ) {
        let pane = if entity == self.editor_session {
            EditorPaneSide::Primary
        } else if self.secondary_session.as_ref() == Some(&entity) {
            EditorPaneSide::Secondary
        } else {
            return;
        };
        if matches!(event, DraftResolved::Inserted) {
            self.active_editor_pane = pane;
        }
        cx.notify();
    }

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
        self.saves.recovery = None;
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
            let assets = self.attachments.pending.remove(&tx.id).unwrap_or_default();
            if let Err(err) = self.saves.submit(pane, &self.store, id, tx, assets) {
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
            self.sync.saved();
            self.invalidate_quick_open();
            for saved in changed {
                for session in std::iter::once(&self.editor_session).chain(&self.secondary_session)
                {
                    let sheet = &session.read(cx).snapshot;
                    if sheet.id == saved.sheet_id
                        && sheet.rev == saved.rev
                        && sheet.bound_assets != saved.bound_assets
                    {
                        session.update(cx, |editor, cx| {
                            editor.snapshot.bound_assets = saved.bound_assets.clone();
                            cx.notify();
                        });
                    }
                }
                self.changed_sheets.insert(saved.sheet_id);
            }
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
        let Some(home) = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
        else {
            self.status_banner = "Cannot locate home directory · 无法确定恢复目录".into();
            cx.notify();
            return;
        };
        self.save_copy_at(home, cx);
    }

    pub(super) fn save_copy_at(&mut self, parent: PathBuf, cx: &mut Context<Self>) {
        self.drain_edits(cx);
        if self.saves.recovering || self.saves.drafts.is_empty() {
            return;
        }
        if self.has_child(cx) {
            self.status_banner = self
                .ui
                .text(
                    "Finish the open cell, note or composition first",
                    "请先完成单元格、批注或输入法预编辑",
                )
                .into();
            cx.notify();
            return;
        }
        let drafts = self.saves.drafts.values().cloned().collect::<Vec<_>>();
        let pending = self
            .saves
            .by_sheet
            .iter()
            .map(|(id, writes)| {
                (
                    id.clone(),
                    recovery::PendingDraft {
                        base: writes
                            .front()
                            .and_then(|write| Some((write.tx.base_rev, write.tx.base_content?))),
                        assets: writes
                            .iter()
                            .flat_map(|write| write.assets.iter().cloned())
                            .collect(),
                    },
                )
            })
            .collect();
        let assets = self.store.assets().clone();
        let generation = self.generation;
        self.saves.recovering = true;
        self.status_banner = self
            .ui
            .text("Saving recovery copy…", "正在保存恢复副本…")
            .into();
        cx.notify();
        let job = cx.background_spawn(async move {
            let result = recovery::save_with_pending(&parent, &drafts, &assets, &pending);
            (result, drafts)
        });
        cx.spawn(async move |this, cx| {
            let (result, drafts) = job.await;
            let _ = this.update(cx, |s, cx| {
                if generation != s.generation {
                    return;
                }
                s.saves.recovering = false;
                s.drain_edits(cx);
                s.status_banner = match result {
                    Ok(root) if s.saves.matches(&drafts) => {
                        s.saves.recovery = Some(root.clone());
                        format!("Recovery copy · 恢复副本 · {}", root.display())
                    }
                    Ok(root) => format!("Draft changed · 请再保存最新草稿 · {}", root.display()),
                    Err(e) => format!("Recovery copy failed · 另存失败 · {e}"),
                };
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn open_recovery_copy(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.drain_edits(cx);
        let Some(root) = self.saves.recovery.clone() else {
            return;
        };
        if self.saves.recovering || self.sync.busy() || self.has_child(cx) {
            self.status_banner = self
                .ui
                .text(
                    "Finish editing or wait for the current operation",
                    "请先结束编辑或等待当前操作完成",
                )
                .into();
            cx.notify();
            return;
        }
        let generation = self.generation;
        self.saves.recovering = true;
        let job = cx.background_spawn(async move {
            let target = root.join(format!("Recovered-{}", uuid::Uuid::new_v4()));
            recovery::prepare(&root, target)
        });
        cx.spawn_in(w, async move |this, cx| {
            let result = job.await;
            let _ = cx.update(|w, cx| {
                this.update(cx, |s, cx| {
                    if s.generation != generation {
                        return;
                    }
                    s.saves.recovering = false;
                    s.drain_edits(cx);
                    s.collect_receipts(cx);
                    match result {
                        Ok(ready)
                            if s.save_error.is_some()
                                && !s.has_child(cx)
                                && !s.sync.busy()
                                && s.saves.matches(&ready.sheets) =>
                        {
                            // Do not persist the recovery vault as the normal default.
                            let mut next = Self::new(
                                ready.store,
                                ready.repo,
                                ready.target.clone(),
                                w,
                                cx,
                            );
                            next.generation = generation + 1;
                            next.status_banner = format!(
                                "Independent copy · 独立副本{} · {}",
                                ready.link_warning,
                                ready.target.display()
                            );
                            *s = next;
                            s.focus_editor(w, cx);
                        }
                        Ok(_) => {
                            s.status_banner = "Draft changed · 草稿有新变化，未切换文库".into()
                        }
                        Err(e) => s.status_banner = format!("Recovery failed · 未切换文库 · {e}"),
                    }
                    cx.notify();
                })
            });
        })
        .detach();
        cx.notify();
    }

    /// Check the idle background-sync boundary without blocking the UI thread.
    /// The sync worker calls `flush()` after capturing any newly queued edits.
    pub(super) fn background_sync_ready(&mut self, cx: &mut Context<Self>) -> bool {
        self.drain_edits(cx);
        self.collect_receipts(cx);
        self.save_error.is_none()
            && !self.saves.pending()
            && !self.has_child(cx)
            && !self.has_interrupted_draft(cx)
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
        if self.has_interrupted_draft(cx) {
            self.status_banner = self
                .ui
                .text(
                    "Resolve the unsaved draft before continuing",
                    "请先处理未保存的草稿",
                )
                .into();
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
        self.close_when_safe(CloseAction::Window, window, cx)
    }

    pub(super) fn close_when_safe(
        &mut self,
        action: CloseAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.waiting_for_save {
            return;
        }
        if self.capture.writing {
            self.status_banner = "资料正在保存，请稍后再关闭".into();
            self.capture.status = self.status_banner.clone();
            cx.notify();
            return;
        }
        if self.importing_attachments() {
            self.status_banner = self
                .ui
                .text(
                    "Wait for the attachment import to finish",
                    "请等待附件导入完成",
                )
                .into();
            cx.notify();
            return;
        }
        if self.sync.waiting_to_leave() {
            return;
        }
        if self.has_child(cx) {
            self.status_banner = if self.has_interrupted_draft(cx) {
                self.ui.text(
                    "Resolve the unsaved draft before closing",
                    "请先处理未保存的草稿，再关闭窗口",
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
        // Cancel any in-flight network sync immediately so offline/sleeping peers
        // never block closing the window or quitting the app.
        self.sync.cancel_network();
        if self.sync.busy() {
            // Only a brief local atomic commit is in progress; queue close to finish automatically.
            self.sync.pending_close = Some(action);
            self.status_banner = self
                .ui
                .text(
                    "Finishing local write before closing…",
                    "正在完成本地写入，即将关闭…",
                )
                .into();
            cx.notify();
            return;
        }
        self.capture_progress();
        self.drain_edits(cx);
        self.save_state(cx);
        // Wait for the queued layout as well, even when the last action was
        // only a selection change. This keeps shutdown off the UI thread.
        self.after_barrier(true, window, cx, move |s, w, cx| {
            s.finish_close(action, w, cx)
        });
    }

    pub(super) fn finish_close(
        &mut self,
        action: CloseAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.store.is_read_only() {
            let _ = self.store.compact_now();
        }
        if !self.store.is_read_only() && self.sync.has_enabled_peers() {
            let store = Arc::clone(&self.store);
            let peers: Vec<String> = self
                .sync
                .config
                .peers
                .iter()
                .filter(|p| p.enabled)
                .map(|p| p.address.clone())
                .collect();
            let _ = std::thread::Builder::new()
                .name("sanxiu-p2p-close-notify".into())
                .spawn(move || {
                    for addr in peers {
                        let _ = sanxiu_sync::notify_peer(&store, &addr);
                    }
                });
        }
        match action {
            CloseAction::Window => window.remove_window(),
            CloseAction::Quit => cx.quit(),
        }
    }
}
