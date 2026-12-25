//! Developer-only file library editor. A single owner drives panes and consumes
//! completions. Only the worker performs saves, barriers and acknowledgements.
mod recovery;
mod worker;

pub use recovery::{Recovery, restore};

use super::{Action, Attachment, Key, Receipt, Request, Result, Snapshot, Writer, invalid};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, OnceLock, mpsc},
    time::Instant,
};
use uuid::Uuid;
use worker::{Command, Event};
use writer_core::{
    ByteOffset, EditTransaction, HistoryStack, ObjectId, ObjectKind, ObjectOp, Selection,
    SheetSnapshot, TransactionId, apply_transaction,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveState {
    Saving,
    Local,
    Remote,
    Failed(String),
    NeedsCheck(String),
    Unresolved,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    Save,
    SwitchNote,
    Export,
    Backup,
    Sync,
    Receive,
    Command,
    SwitchLibrary,
    Quit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WaitStatus {
    Pending,
    Ready { sequence: u64, logical: String },
    Changed,
    Cancelled,
    Unresolved,
}

type Checkpoint = Arc<OnceLock<std::result::Result<Snapshot, String>>>;

/// A ticket is valid only for the input generation that requested it.
/// Exporters and sync readers consume its pinned view, never a later CURRENT.
pub struct Wait {
    editor: Uuid,
    generation: Uuid,
    purpose: Purpose,
    cancelled: bool,
    checkpoint: Checkpoint,
}

impl Wait {
    pub fn cancel(&mut self) {
        self.cancelled = true;
    }

    pub fn purpose(&self) -> Purpose {
        self.purpose
    }
}

#[derive(Clone, Debug)]
pub struct Pane {
    token: Uuid,
    id: String,
}

impl Pane {
    pub fn id(&self) -> &str {
        &self.id
    }
}

/// A child editor lives independently of its parent, including while an older
/// parent save is in progress. Its base must still match when it is applied.
#[derive(Clone, Debug)]
pub struct ChildDraft {
    pub object: ObjectId,
    pub kind: ObjectKind,
    pub assets: Vec<Attachment>,
    revision: u64,
    content: [u8; 32],
}

struct Draft {
    sheet: SheetSnapshot,
    confirmed: SheetSnapshot,
    history: HistoryStack,
    next: Key,
    pending: VecDeque<Arc<Request>>,
    issue: Option<SaveState>,
    failed_batch: usize,
    children: BTreeMap<ObjectId, ChildDraft>,
}

pub struct Editor {
    writer: Writer,
    session: u64,
    id: Uuid,
    generation: Uuid,
    remote: Option<u64>,
    panes: BTreeMap<Uuid, String>,
    composing: BTreeMap<String, Uuid>,
    drafts: BTreeMap<String, Draft>,
    commands: mpsc::Sender<Command>,
    events: mpsc::Receiver<Event>,
    delivered: VecDeque<Receipt>,
    closing: Option<mpsc::Receiver<Result<()>>>,
    closed: bool,
}

impl Editor {
    /// Opening a session and attaching a new sheet perform synchronous reads.
    /// Run these setup operations outside the input callback.
    pub fn new(writer: Writer) -> Result<Self> {
        let session = writer.begin()?;
        let (commands, events) = match worker::start(writer.clone()) {
            Ok(endpoints) => endpoints,
            Err(e) => {
                writer.close(session)?;
                return Err(e);
            }
        };
        Ok(Self {
            writer,
            session,
            commands,
            events,
            id: Uuid::new_v4(),
            generation: Uuid::new_v4(),
            remote: None,
            panes: BTreeMap::new(),
            composing: BTreeMap::new(),
            drafts: BTreeMap::new(),
            delivered: VecDeque::new(),
            closing: None,
            closed: false,
        })
    }

    fn active(&self) -> Result<()> {
        if self.closed || self.closing.is_some() {
            return Err(invalid("editor is closing or closed"));
        }
        Ok(())
    }

    fn send(&self, command: Command) -> Result<()> {
        self.active()?;
        self.commands
            .send(command)
            .map_err(|_| invalid("save worker disconnected"))
    }

    fn changed(&mut self) {
        self.generation = Uuid::new_v4();
        self.remote = None;
    }

    /// Includes recovered notes whose panes have not yet been reopened.
    pub fn sheet_ids(&self) -> impl Iterator<Item = &str> {
        self.drafts.keys().map(String::as_str)
    }

    /// Multiple panes share a single editable snapshot and ordered request lane.
    pub fn attach(&mut self, id: &str) -> Result<Pane> {
        self.active()?;
        if !self.drafts.contains_key(id) {
            let sheet = self.writer.snapshot()?.load(id)?;
            let next = self.writer.next(self.session, Some(id))?;
            self.drafts.insert(
                id.into(),
                Draft {
                    confirmed: sheet.clone(),
                    sheet,
                    next,
                    history: HistoryStack::new(),
                    pending: VecDeque::new(),
                    issue: None,
                    failed_batch: 0,
                    children: BTreeMap::new(),
                },
            );
        }
        let token = Uuid::new_v4();
        self.panes.insert(token, id.into());
        Ok(Pane {
            token,
            id: id.into(),
        })
    }

    fn draft(&self, pane: &Pane) -> Result<&Draft> {
        self.active()?;
        if self.panes.get(&pane.token) != Some(&pane.id) {
            return Err(invalid("stale pane"));
        }
        Ok(&self.drafts[&pane.id])
    }

    pub fn detach(&mut self, pane: &Pane) -> Result<()> {
        self.draft(pane)?;
        if self.composing.get(&pane.id) == Some(&pane.token) {
            return Err(invalid("finish composition before detaching"));
        }
        self.panes.remove(&pane.token);
        Ok(())
    }

    pub fn snapshot(&self, pane: &Pane) -> Result<&SheetSnapshot> {
        Ok(&self.draft(pane)?.sheet)
    }

    pub fn status(&self, pane: &Pane) -> Result<SaveState> {
        let draft = self.draft(pane)?;
        Ok(if self.writer.frozen() {
            SaveState::NeedsCheck("writer frozen after a storage error".into())
        } else if let Some(issue) = &draft.issue {
            issue.clone()
        } else if !draft.children.is_empty() || self.composing.contains_key(&pane.id) {
            SaveState::Unresolved
        } else if !draft.pending.is_empty() {
            SaveState::Saving
        } else if self.remote.is_some() {
            SaveState::Remote
        } else {
            SaveState::Local
        })
    }

    /// Preedit text remains owned by the IME. Only its committed result is an edit.
    pub fn composition(&mut self, pane: &Pane, active: bool) -> Result<()> {
        self.draft(pane)?;
        if self
            .composing
            .get(&pane.id)
            .is_some_and(|token| *token != pane.token)
        {
            return Err(invalid("composition owned by another pane"));
        }
        if active {
            self.composing.insert(pane.id.clone(), pane.token);
        } else {
            self.composing.remove(&pane.id);
        }
        self.changed();
        Ok(())
    }

    fn editable(&self, pane: &Pane) -> Result<&Draft> {
        let draft = self.draft(pane)?;
        if self.composing.contains_key(&pane.id) {
            return Err(invalid("cannot edit during composition"));
        }
        if draft.next.number == u64::MAX || draft.sheet.created_at.is_none() {
            return Err(invalid("invalid sheet edit identity"));
        }
        Ok(draft)
    }

    pub fn edit(
        &mut self,
        pane: &Pane,
        tx: EditTransaction,
        assets: Vec<Attachment>,
        now: i64,
    ) -> Result<Key> {
        let draft = self.editable(pane)?;
        if tx.base_content.is_none()
            || tx.label.starts_with("Undo: ")
            || tx.label.starts_with("Redo: ")
        {
            return Err(invalid("expected a live editing intent"));
        }
        let (sheet, entry) = apply_transaction(&draft.sheet, &tx)?;
        self.drafts.get_mut(&pane.id).unwrap().history.push(entry);
        self.enqueue(pane, sheet, tx, assets, now)
    }

    fn enqueue(
        &mut self,
        pane: &Pane,
        sheet: SheetSnapshot,
        tx: EditTransaction,
        assets: Vec<Attachment>,
        now: i64,
    ) -> Result<Key> {
        let draft = self.drafts.get_mut(&pane.id).unwrap();
        let key = draft.next.clone();
        let request = Arc::new(Request {
            key: key.clone(),
            now,
            assets,
            action: Action::Edit {
                created_at: draft.sheet.created_at.unwrap(),
                tx,
            },
        });
        draft.next.number += 1;
        draft.sheet = sheet;
        draft.pending.push_back(request.clone());
        let submit = draft.issue.is_none();
        self.changed();
        if submit && let Err(e) = self.send(Command::Edit(request, Instant::now())) {
            self.drafts.get_mut(&pane.id).unwrap().issue =
                Some(SaveState::NeedsCheck(e.to_string()));
            return Err(e);
        }
        Ok(key)
    }

    pub fn undo(&mut self, pane: &Pane, now: i64) -> Result<Option<Selection>> {
        self.history(pane, now, false)
    }

    pub fn redo(&mut self, pane: &Pane, now: i64) -> Result<Option<Selection>> {
        self.history(pane, now, true)
    }

    fn history(&mut self, pane: &Pane, now: i64, redo: bool) -> Result<Option<Selection>> {
        self.editable(pane)?;
        let draft = self.drafts.get_mut(&pane.id).unwrap();
        let result = if redo {
            draft.history.redo(&draft.sheet)?
        } else {
            draft.history.undo(&draft.sheet)?
        };
        let Some((sheet, selection, tx)) = result else {
            return Ok(None);
        };
        self.enqueue(pane, sheet, tx, vec![], now)?;
        Ok(Some(selection))
    }

    /// Reuse the original identities, preimages, timestamps and staged bytes.
    pub fn retry(&mut self, pane: &Pane) -> Result<()> {
        let draft = self.draft(pane)?;
        if self.writer.frozen()
            || !matches!(draft.issue, Some(SaveState::Failed(_)))
            || draft.pending.is_empty()
        {
            return Err(invalid("no retryable save failure"));
        }
        self.send(Command::Retry(
            pane.id.clone(),
            draft.pending.iter().cloned().collect(),
            draft.failed_batch,
        ))?;
        self.drafts.get_mut(&pane.id).unwrap().issue = None;
        self.changed();
        Ok(())
    }

    pub fn stage_child(
        &mut self,
        pane: &Pane,
        object: ObjectId,
        kind: ObjectKind,
        assets: Vec<Attachment>,
    ) -> Result<()> {
        let draft = self.editable(pane)?;
        let current = draft
            .sheet
            .object_by_id(&object)
            .ok_or_else(|| invalid("missing parent object"))?;
        if !matches!(
            (&current.kind, &kind),
            (ObjectKind::Footnote { .. }, ObjectKind::Footnote { .. })
                | (ObjectKind::Annotation { .. }, ObjectKind::Annotation { .. })
                | (ObjectKind::Table { .. }, ObjectKind::Table { .. })
        ) {
            return Err(invalid("incompatible child object type"));
        }
        let (revision, content) = draft
            .children
            .get(&object)
            .map(|c| (c.revision, c.content))
            .unwrap_or_else(|| (draft.sheet.rev.0, draft.sheet.content_id()));
        self.drafts.get_mut(&pane.id).unwrap().children.insert(
            object.clone(),
            ChildDraft {
                object,
                kind,
                assets,
                revision,
                content,
            },
        );
        self.changed();
        Ok(())
    }

    pub fn children(&self, pane: &Pane) -> Result<impl Iterator<Item = &ChildDraft>> {
        Ok(self.draft(pane)?.children.values())
    }

    pub fn discard_child(&mut self, pane: &Pane, object: &ObjectId) -> Result<()> {
        self.draft(pane)?;
        if self
            .drafts
            .get_mut(&pane.id)
            .unwrap()
            .children
            .remove(object)
            .is_none()
        {
            return Err(invalid("missing child draft"));
        }
        self.changed();
        Ok(())
    }

    pub fn apply_child(&mut self, pane: &Pane, object: &ObjectId, now: i64) -> Result<Key> {
        let draft = self.editable(pane)?;
        let child = draft
            .children
            .get(object)
            .ok_or_else(|| invalid("missing child draft"))?;
        let selection = Selection::caret(ByteOffset(0));
        let tx = EditTransaction {
            id: TransactionId::generate(),
            base_rev: writer_core::Revision(child.revision),
            base_content: Some(child.content),
            edits: vec![],
            object_ops: vec![ObjectOp::UpdateKind {
                id: object.clone(),
                kind: child.kind.clone(),
            }],
            selection_before: selection,
            selection_after: selection,
            mergeable: false,
            label: "Edit child".into(),
        };
        let old = (child.revision, child.content);
        let key = self.edit(pane, tx, child.assets.clone(), now)?;
        self.discard_child(pane, object)?;
        // UpdateKind changes just this one parent object. Sibling drafts with
        // the same exact base remain applicable. Never rebase over text edits.
        let draft = self.drafts.get_mut(&pane.id).unwrap();
        if !draft.children.is_empty() {
            let next = (draft.sheet.rev.0, draft.sheet.content_id());
            for sibling in draft.children.values_mut() {
                if (sibling.revision, sibling.content) == old {
                    (sibling.revision, sibling.content) = next;
                }
            }
        }
        Ok(key)
    }

    /// This is nonblocking, including when a commit is currently syncing files.
    pub fn barrier(&mut self, purpose: Purpose) -> Result<Wait> {
        let checkpoint = Arc::new(OnceLock::new());
        self.send(Command::Barrier(checkpoint.clone()))?;
        Ok(Wait {
            editor: self.id,
            generation: self.generation,
            purpose,
            cancelled: false,
            checkpoint,
        })
    }

    fn receive(&mut self, event: Event) -> Result<()> {
        match event {
            Event::Saved(id, receipts, confirmed) => {
                let draft = self
                    .drafts
                    .get_mut(&id)
                    .ok_or_else(|| invalid("unknown save lane"))?;
                if receipts.len() > draft.pending.len()
                    || !draft
                        .pending
                        .iter()
                        .zip(&receipts)
                        .all(|(request, receipt)| request.key == receipt.key)
                {
                    draft.issue = Some(SaveState::NeedsCheck("out of order delivery".into()));
                    return Err(invalid("out of order delivery"));
                }
                draft.pending.drain(..receipts.len());
                draft.confirmed = confirmed;
                // An older save never replaces a later in-memory revision. Preview
                // permissions are installed only for the exact current revision.
                if draft.pending.is_empty() {
                    draft.sheet.bound_assets = draft.confirmed.bound_assets.clone();
                }
                let keys = receipts.iter().map(|r| r.key.clone()).collect();
                self.delivered.extend(receipts);
                self.send(Command::Ack(keys))?;
            }
            Event::Failed(id, issue, count) => {
                let draft = self
                    .drafts
                    .get_mut(&id)
                    .ok_or_else(|| invalid("unknown save lane"))?;
                draft.issue = Some(issue);
                draft.failed_batch = count;
            }
            Event::Checkpoint(slot, result) => {
                slot.set(result)
                    .map_err(|_| invalid("duplicate checkpoint"))?;
            }
        }
        Ok(())
    }

    fn pump(&mut self) -> Result<()> {
        self.active()?;
        loop {
            match self.events.try_recv() {
                Ok(event) => self.receive(event)?,
                Err(mpsc::TryRecvError::Empty) => return Ok(()),
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Err(invalid("save worker disconnected"));
                }
            }
        }
    }

    /// Return each completion once, including ones observed while waiting.
    pub fn poll(&mut self) -> Result<Vec<Receipt>> {
        self.pump()?;
        Ok(self.delivered.drain(..).collect())
    }

    fn unresolved(&self) -> bool {
        self.writer.frozen()
            || !self.composing.is_empty()
            || self.drafts.values().any(|draft| {
                !draft.children.is_empty() || !draft.pending.is_empty() || draft.issue.is_some()
            })
    }

    pub fn try_finish(&mut self, ticket: &Wait) -> Result<WaitStatus> {
        self.pump()?;
        if ticket.editor != self.id || ticket.cancelled {
            return Ok(WaitStatus::Cancelled);
        }
        if ticket.generation != self.generation {
            return Ok(WaitStatus::Changed);
        }
        let Some(checkpoint) = ticket.checkpoint.get() else {
            return Ok(WaitStatus::Pending);
        };
        if self.unresolved() {
            return Ok(WaitStatus::Unresolved);
        }
        let snapshot = checkpoint.as_ref().map_err(|e| invalid(e))?;
        Ok(WaitStatus::Ready {
            sequence: snapshot.seq(),
            logical: snapshot.logical().into(),
        })
    }

    /// Blocking adapter for CLI/tests. UI callbacks use try_finish instead.
    pub fn wait(&mut self, ticket: &Wait) -> Result<WaitStatus> {
        loop {
            let status = self.try_finish(ticket)?;
            if status != WaitStatus::Pending {
                return Ok(status);
            }
            let event = self
                .events
                .recv()
                .map_err(|_| invalid("save worker disconnected"))?;
            self.receive(event)?;
        }
    }

    pub fn checkpoint<'a>(&mut self, ticket: &'a Wait) -> Result<&'a Snapshot> {
        if !matches!(self.try_finish(ticket)?, WaitStatus::Ready { .. }) {
            return Err(invalid("checkpoint is not ready"));
        }
        ticket
            .checkpoint
            .get()
            .unwrap()
            .as_ref()
            .map_err(|e| invalid(e))
    }

    /// Accept a committed structural or inbound update only if nothing changed
    /// locally while it was prepared. A removed note invalidates all its panes.
    pub fn refresh(&mut self, ticket: &Wait, snapshot: &Snapshot) -> Result<()> {
        if !matches!(ticket.purpose, Purpose::Command | Purpose::Receive) {
            return Err(invalid("expected a structural or inbound barrier"));
        }
        let original = self.checkpoint(ticket)?;
        if snapshot.instance() != original.instance()
            || snapshot.seq() < original.seq()
            || (snapshot.seq() == original.seq() && snapshot.logical() != original.logical())
        {
            return Err(invalid("stale or foreign update"));
        }
        let mut replacements = Vec::new();
        for id in self.drafts.keys() {
            let value = match snapshot.load(id) {
                Ok(sheet) => Some(sheet),
                Err(crate::schema::StoreError::NotFound(_)) => None,
                Err(e) => return Err(e),
            };
            replacements.push((id.clone(), value));
        }
        for (id, replacement) in replacements {
            if let Some(sheet) = replacement {
                let draft = self.drafts.get_mut(&id).unwrap();
                if sheet.created_at != draft.sheet.created_at
                    || sheet.content_id() != draft.sheet.content_id()
                {
                    draft.history = HistoryStack::new();
                }
                draft.confirmed = sheet.clone();
                draft.sheet = sheet;
            } else {
                self.panes.retain(|_, note| note != &id);
                self.drafts.remove(&id);
            }
        }
        self.changed();
        Ok(())
    }

    pub fn confirm_remote(&mut self, ticket: &Wait, logical: &str) -> Result<()> {
        if ticket.purpose != Purpose::Sync {
            return Err(invalid("a sync checkpoint is required"));
        }
        let snapshot = self.checkpoint(ticket)?;
        if snapshot.logical() != logical {
            return Err(invalid("remote confirmation mismatch"));
        }
        self.remote = Some(snapshot.seq());
        Ok(())
    }

    fn start_close(&mut self) -> Result<()> {
        self.pump()?;
        if self.unresolved() {
            return Err(invalid("unresolved changes block closing the editor"));
        }
        let (tx, rx) = mpsc::channel();
        self.send(Command::Close(self.session, tx))?;
        self.closing = Some(rx);
        Ok(())
    }

    /// Commit a previously approved shutdown. Cancellation is possible until
    /// this point. The event loop can now poll try_closed without blocking.
    pub fn close_after(&mut self, ticket: &Wait) -> Result<()> {
        if !matches!(ticket.purpose, Purpose::SwitchLibrary | Purpose::Quit)
            || !matches!(self.try_finish(ticket)?, WaitStatus::Ready { .. })
        {
            return Err(invalid("missing current approval to close the editor"));
        }
        self.start_close()
    }

    pub fn try_closed(&mut self) -> Result<bool> {
        let Some(rx) = &self.closing else {
            return Ok(self.closed);
        };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return Ok(false),
            Err(mpsc::TryRecvError::Disconnected) => Err(invalid("save worker disconnected")),
        };
        self.closing = None;
        result?;
        self.closed = true;
        Ok(true)
    }

    /// Blocking CLI adapter. The worker drains delivery acknowledgements
    /// before closing. Dropping an editor never acknowledges undelivered work.
    pub fn finish(&mut self) -> Result<()> {
        if self.closing.is_none() {
            self.start_close()?;
        }
        self.closing
            .take()
            .unwrap()
            .recv()
            .map_err(|_| invalid("save worker disconnected"))??;
        self.closed = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
