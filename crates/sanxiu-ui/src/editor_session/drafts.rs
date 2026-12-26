//! Recover edits whose parent object changed before the child could commit.
use super::*;

pub(super) struct Origin {
    sheet: SheetId,
    created_at: Option<i64>,
    marker: String,
}

impl EditorSession {
    pub fn has_pending_input(&self) -> bool {
        self.child_active() || self.ime_state.is_some() || self.interrupted_draft.is_some()
    }

    pub(super) fn rebase_child(&mut self, next: &SheetSnapshot) {
        let (id, selection) = if let Some(note) = &mut self.active_footnote {
            (&note.object_id, &mut note.return_selection)
        } else if let Some(table) = &mut self.active_table {
            (&table.object_id, &mut table.return_selection)
        } else {
            return;
        };
        if let Some((old, new)) = self.snapshot.object_by_id(id).zip(next.object_by_id(id))
            && old.kind == new.kind
        {
            *selection = Selection::range(new.start, new.end);
        } else {
            self.interrupt_child();
            self.focus_generation += 1;
        }
    }

    pub(super) fn interrupt_child(&mut self) {
        let note = self.active_footnote.take();
        let table = self.active_table.take();
        if self.child_dirty() {
            if let Some(note) = note
                && let Some(kind) = self.edited_kind(&note)
            {
                self.keep_interrupted(&note.object_id, kind);
            }
            if let Some(table) = table {
                self.keep_interrupted(
                    &table.object_id,
                    ObjectKind::Table {
                        caption: table.caption,
                        rows: table.rows,
                    },
                );
            }
        }
        self.reset_child();
    }

    pub(super) fn keep_interrupted(&mut self, id: &ObjectId, kind: ObjectKind) {
        // Capture the original marker while the old snapshot is still available.
        // Never synthesize a marker from private fields like a note or caption.
        let object = self.snapshot.object_by_id(id);
        if object.is_some_and(|object| object.kind == kind) {
            return;
        }
        let origin = object.and_then(|object| {
            Some(Origin {
                sheet: self.snapshot.id.clone(),
                created_at: self.snapshot.created_at,
                marker: self
                    .snapshot
                    .rope
                    .get_byte_slice(object.byte_range())?
                    .to_string(),
            })
        });
        self.enqueue_interrupted(origin, kind);
    }

    fn enqueue_interrupted(&mut self, origin: Option<Origin>, kind: ObjectKind) {
        if self.interrupted_draft.is_none() {
            self.interrupted_draft = Some(kind);
            self.draft_origin = origin;
        } else {
            self.queued_drafts.push_back((origin, kind));
        }
    }

    /// A forced workspace reload may remove either pane or the original note.
    /// Move only unsaved drafts. The destination has its own snapshot and history.
    pub fn take_interrupted_from(&mut self, old: &mut Self) {
        old.cancel_ime_composition();
        old.interrupt_child();
        if let Some(kind) = old.interrupted_draft.take() {
            self.enqueue_interrupted(old.draft_origin.take(), kind);
        }
        self.queued_drafts.append(&mut old.queued_drafts);
    }

    pub(crate) fn discard_interrupted(&mut self) {
        (self.draft_origin, self.interrupted_draft) = match self.queued_drafts.pop_front() {
            Some((origin, kind)) => (origin, Some(kind)),
            None => (None, None),
        };
    }

    pub(crate) fn interrupted_count(&self) -> usize {
        usize::from(self.interrupted_draft.is_some()) + self.queued_drafts.len()
    }

    pub(crate) fn can_restore_interrupted(&self) -> bool {
        !self.read_only
            && !self.child_active()
            && self.ime_state.is_none()
            && self.draft_origin.as_ref().is_some_and(|origin| {
                origin.sheet == self.snapshot.id && origin.created_at == self.snapshot.created_at
            })
    }

    /// Insert a fresh object without replacing selected text or the peer's edit.
    /// The complete operation is one undo step, including nested inline objects.
    pub fn restore_interrupted(&mut self) -> bool {
        let (Some(kind), Some(origin)) = (&self.interrupted_draft, &self.draft_origin) else {
            return false;
        };
        if !self.can_restore_interrupted() {
            return false;
        }
        let start = self.selection.ordered_range().end;
        let end = ByteOffset(start.0 + origin.marker.len());
        let mut tx = EditTransaction::simple_text(
            &self.snapshot,
            TextEdit::insert(start, &origin.marker),
            self.selection,
            Selection::caret(end),
            false,
            "restore interrupted draft",
        );
        let mut object = sanxiu_core::InlineObject {
            id: ObjectId::generate(),
            start,
            end,
            kind: kind.clone(),
        };
        regenerate_nested_ids(&mut object.kind);
        tx.object_ops.push(ObjectOp::Insert(object));
        if !self.commit_transaction(tx) {
            return false;
        }
        self.discard_interrupted();
        true
    }

    // Plain text remains useful after closing the app or losing the original
    // note. A clipboard write alone must never acknowledge or discard a draft.
    pub(crate) fn copy_interrupted(&self, cx: &mut Context<Self>) {
        let Some(kind) = &self.interrupted_draft else {
            return;
        };
        let text = match kind {
            ObjectKind::Footnote { body } | ObjectKind::Annotation { note: body } => {
                body.source.clone()
            }
            ObjectKind::Table { rows, .. } => rows
                .iter()
                .map(|row| {
                    row.iter()
                        .map(|cell| if cell.is_placeholder { "" } else { &cell.text })
                        .collect::<Vec<_>>()
                        .join("\t")
                })
                .collect::<Vec<_>>()
                .join("\n"),
            ObjectKind::Link { url, .. } => url.clone().unwrap_or_default(),
            ObjectKind::Equation { latex, .. } => latex.clone(),
            ObjectKind::Image { caption, .. } => caption.clone(),
            ObjectKind::Video { url, .. } => url.clone(),
        };
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text));
    }
}
