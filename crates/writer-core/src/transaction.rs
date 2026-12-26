use crate::coords::{
    AnchorBias, ByteOffset, clamp_to_grapheme_boundary, is_grapheme_boundary,
    next_grapheme_boundary, relocate_offset,
};
use crate::model::{
    InlineObject, ObjectId, ObjectKind, Revision, Selection, SheetId, SheetSnapshot, SubDocument,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TransactionId(pub String);

impl TransactionId {
    pub fn generate() -> Self {
        Self(Uuid::new_v4().to_string())
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum CoreError {
    #[error("revision mismatch: expected {expected:?}, actual {actual:?}")]
    RevisionMismatch {
        expected: Revision,
        actual: Revision,
    },
    #[error("Note content was replaced · 正文已被替换，请先另存这份草稿")]
    ReplacedContent,
    #[error("edit range {start}..{end} out of bounds for length {len}")]
    OutOfBounds {
        start: usize,
        end: usize,
        len: usize,
    },
    #[error("overlapping or unsorted edits in transaction")]
    OverlappingEdits,
    #[error("byte offset {offset} splits a UTF-8 char or extended grapheme cluster")]
    InvalidGraphemeBoundary { offset: usize },
    #[error("edit range {start}..{end} splits inline object {object_id:?}")]
    SplitsInlineObject {
        start: usize,
        end: usize,
        object_id: ObjectId,
    },
    #[error("object {0:?} not found")]
    ObjectNotFound(ObjectId),
    #[error("cannot merge sheets with different groups")]
    GroupMismatch,
}

/// A single half-open UTF-8 byte replacement `[start, end) -> replacement`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextEdit {
    pub start: ByteOffset,
    pub end: ByteOffset,
    pub replacement: String,
}

impl TextEdit {
    pub fn insert(at: ByteOffset, text: impl Into<String>) -> Self {
        Self {
            start: at,
            end: at,
            replacement: text.into(),
        }
    }

    pub fn replace(start: ByteOffset, end: ByteOffset, text: impl Into<String>) -> Self {
        Self {
            start,
            end,
            replacement: text.into(),
        }
    }

    pub fn delete(start: ByteOffset, end: ByteOffset) -> Self {
        Self {
            start,
            end,
            replacement: String::new(),
        }
    }
}

/// Structural object mutations that occur atomically with text edits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ObjectOp {
    Insert(InlineObject),
    Remove(ObjectId),
    UpdateFootnoteBody { id: ObjectId, body: SubDocument },
    UpdateKind { id: ObjectId, kind: ObjectKind },
}

/// Atomic edit transaction representing a single user intent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditTransaction {
    pub id: TransactionId,
    pub base_rev: Revision,
    /// Only live editing intents carry this precondition. Historical journal
    /// entries (including re-keyed conflict copies) remain replayable, but may
    /// never be resubmitted to the writer as fresh edits.
    #[serde(skip)]
    pub base_content: Option<[u8; 32]>,
    pub edits: Vec<TextEdit>,
    pub object_ops: Vec<ObjectOp>,
    pub selection_before: Selection,
    pub selection_after: Selection,
    pub mergeable: bool,
    pub label: String,
}

impl EditTransaction {
    pub fn simple_text(
        snapshot: &SheetSnapshot,
        edit: TextEdit,
        selection_before: Selection,
        selection_after: Selection,
        mergeable: bool,
        label: impl Into<String>,
    ) -> Self {
        Self {
            id: TransactionId::generate(),
            base_rev: snapshot.rev,
            base_content: Some(snapshot.content_id()),
            edits: vec![edit],
            object_ops: Vec::new(),
            selection_before,
            selection_after,
            mergeable,
            label: label.into(),
        }
    }
}

/// Inverse operation stored in the history stack; applying it produces a new monotonic revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub forward: EditTransaction,
    #[serde(skip)]
    pub inverse_base: Option<[u8; 32]>,
    pub inverse_edits: Vec<TextEdit>,
    pub inverse_object_ops: Vec<ObjectOp>,
}

/// An inline badge is an atom. A combining mark next to its source
/// delimiter belongs to the adjacent plain text, never to the badge.
fn is_edit_boundary(source: &str, i: usize, objects: &[InlineObject]) -> bool {
    is_grapheme_boundary(source, i)
        || (source.is_char_boundary(i) && objects.iter().any(|o| o.start.0 == i || o.end.0 == i))
}

/// Apply an `EditTransaction` to a `SheetSnapshot`, returning the next snapshot and inverse entry.
pub fn apply_transaction(
    snapshot: &SheetSnapshot,
    tx: &EditTransaction,
) -> Result<(SheetSnapshot, HistoryEntry), CoreError> {
    if snapshot.rev != tx.base_rev {
        return Err(CoreError::RevisionMismatch {
            expected: tx.base_rev,
            actual: snapshot.rev,
        });
    }

    if tx
        .base_content
        .is_some_and(|expected| expected != snapshot.content_id())
    {
        return Err(CoreError::ReplacedContent);
    }
    let source = snapshot.text_string();
    let len = source.len();

    // Validate and sort edits ascending by start offset.
    let mut sorted_edits = tx.edits.clone();
    sorted_edits.sort_by_key(|e| (e.start, e.end));

    let mut prev_end = 0usize;
    for edit in &sorted_edits {
        let s = edit.start.0;
        let e = edit.end.0;
        if s > e || e > len {
            return Err(CoreError::OutOfBounds {
                start: s,
                end: e,
                len,
            });
        }
        if s < prev_end {
            return Err(CoreError::OverlappingEdits);
        }
        if !is_edit_boundary(&source, s, &snapshot.objects) {
            return Err(CoreError::InvalidGraphemeBoundary { offset: s });
        }
        if !is_edit_boundary(&source, e, &snapshot.objects) {
            return Err(CoreError::InvalidGraphemeBoundary { offset: e });
        }
        // Reject edits that partially cut across an existing inline object
        // unless that object is being explicitly removed in this transaction.
        for obj in &snapshot.objects {
            let being_removed = tx
                .object_ops
                .iter()
                .any(|op| matches!(op, ObjectOp::Remove(id) if id == &obj.id));
            if being_removed {
                continue;
            }
            let os = obj.start.0;
            let oe = obj.end.0;
            let strictly_inside_start = s > os && s < oe;
            let strictly_inside_end = e > os && e < oe;
            let partial_left = s < os && e > os && e < oe;
            let partial_right = s > os && s < oe && e > oe;
            if strictly_inside_start || strictly_inside_end || partial_left || partial_right {
                return Err(CoreError::SplitsInlineObject {
                    start: s,
                    end: e,
                    object_id: obj.id.clone(),
                });
            }
        }
        prev_end = e;
    }

    // Build inverse edits and apply edits in reverse order onto cloned Rope.
    let mut next_rope = snapshot.rope.clone();
    let mut inverse_edits = Vec::with_capacity(sorted_edits.len());

    // Calculate shifted positions for inverse edits (ascending order).
    let mut delta: isize = 0;
    for edit in &sorted_edits {
        let old_slice = &source[edit.start.0..edit.end.0];
        let new_start = (edit.start.0 as isize + delta) as usize;
        let new_end = new_start + edit.replacement.len();
        inverse_edits.push(TextEdit {
            start: ByteOffset(new_start),
            end: ByteOffset(new_end),
            replacement: old_slice.to_string(),
        });
        delta += edit.replacement.len() as isize - (edit.end.0 - edit.start.0) as isize;
    }

    for edit in sorted_edits.iter().rev() {
        let start_char = next_rope.byte_to_char(edit.start.0);
        let end_char = next_rope.byte_to_char(edit.end.0);
        next_rope.remove(start_char..end_char);
        if !edit.replacement.is_empty() {
            next_rope.insert(start_char, &edit.replacement);
        }
    }

    // Relocate surviving objects & record removed objects for inverse ops.
    let mut next_objects = Vec::with_capacity(snapshot.objects.len());
    let mut inverse_object_ops = Vec::new();

    for obj in &snapshot.objects {
        let explicitly_removed = tx
            .object_ops
            .iter()
            .any(|op| matches!(op, ObjectOp::Remove(id) if id == &obj.id));
        if explicitly_removed {
            inverse_object_ops.push(ObjectOp::Insert(obj.clone()));
            continue;
        }
        // If an edit completely covers the object `[edit.start <= obj.start && edit.end >= obj.end]`
        // and replaces it, remove the object and record inverse restore.
        let fully_deleted = sorted_edits
            .iter()
            .any(|e| e.start <= obj.start && e.end >= obj.end && e.start < e.end);
        if fully_deleted {
            inverse_object_ops.push(ObjectOp::Insert(obj.clone()));
            continue;
        }

        let mut relocated = obj.clone();
        for edit in sorted_edits.iter().rev() {
            let zero_len = relocated.start == relocated.end;
            relocated.start = relocate_offset(
                relocated.start,
                AnchorBias::Right,
                edit.start,
                edit.end,
                edit.replacement.len(),
            );
            relocated.end = relocate_offset(
                relocated.end,
                if zero_len {
                    AnchorBias::Right
                } else {
                    AnchorBias::Left
                },
                edit.start,
                edit.end,
                edit.replacement.len(),
            );
            if relocated.end < relocated.start {
                relocated.end = relocated.start;
            }
        }
        next_objects.push(relocated);
    }

    // Apply explicit object ops (Insert / UpdateFootnoteBody).
    let next_len = next_rope.len_bytes();
    for op in &tx.object_ops {
        match op {
            ObjectOp::Insert(obj) => {
                if obj.start > obj.end || obj.end.0 > next_len {
                    return Err(CoreError::OutOfBounds {
                        start: obj.start.0,
                        end: obj.end.0,
                        len: next_len,
                    });
                }
                inverse_object_ops.push(ObjectOp::Remove(obj.id.clone()));
                next_objects.push(obj.clone());
            }
            ObjectOp::Remove(id) => {
                if !snapshot.objects.iter().any(|o| &o.id == id) {
                    return Err(CoreError::ObjectNotFound(id.clone()));
                }
            }
            ObjectOp::UpdateFootnoteBody { id, body } => {
                let target = next_objects
                    .iter_mut()
                    .find(|o| &o.id == id)
                    .ok_or_else(|| CoreError::ObjectNotFound(id.clone()))?;
                if let ObjectKind::Footnote { body: old_body } = &mut target.kind {
                    let prev = old_body.clone();
                    *old_body = body.clone();
                    inverse_object_ops.push(ObjectOp::UpdateFootnoteBody {
                        id: id.clone(),
                        body: prev,
                    });
                } else {
                    return Err(CoreError::ObjectNotFound(id.clone()));
                }
            }
            ObjectOp::UpdateKind { id, kind } => {
                let target = next_objects
                    .iter_mut()
                    .find(|o| &o.id == id)
                    .ok_or_else(|| CoreError::ObjectNotFound(id.clone()))?;
                let prev = target.kind.clone();
                target.kind = kind.clone();
                inverse_object_ops.push(ObjectOp::UpdateKind {
                    id: id.clone(),
                    kind: prev,
                });
            }
        }
    }

    next_objects.sort_by_key(|o| (o.start, o.end));

    // Inserting a combining mark or ZWJ may have joined formerly separate
    // graphemes. Undo must replace each affected *whole* cluster so that its
    // transaction is valid both here and when replayed by the storage queue.
    if !inverse_edits.is_empty() {
        let updated = next_rope.to_string();
        let mut safe = Vec::<TextEdit>::new();
        for edit in inverse_edits.into_iter().rev() {
            let start = if is_edit_boundary(&updated, edit.start.0, &next_objects) {
                edit.start.0
            } else {
                clamp_to_grapheme_boundary(&updated, edit.start.0)
            };
            let end = if is_edit_boundary(&updated, edit.end.0, &next_objects) {
                edit.end.0
            } else {
                next_grapheme_boundary(&updated, edit.end.0)
            };
            if let Some(previous) = safe.last_mut()
                && end > previous.start.0
            {
                // Both edits landed in the same cluster. Their original
                // ranges were disjoint. Apply them right to left.
                previous
                    .replacement
                    .insert_str(0, &updated[start..previous.start.0]);
                previous.start = ByteOffset(start);
                previous
                    .replacement
                    .replace_range(edit.start.0 - start..edit.end.0 - start, &edit.replacement);
            } else {
                let mut replacement = updated[start..end].to_owned();
                replacement
                    .replace_range(edit.start.0 - start..edit.end.0 - start, &edit.replacement);
                safe.push(TextEdit::replace(
                    ByteOffset(start),
                    ByteOffset(end),
                    replacement,
                ));
            }
        }
        safe.reverse();
        inverse_edits = safe;
    }

    let next_snapshot = SheetSnapshot {
        id: snapshot.id.clone(),
        created_at: snapshot.created_at,
        bound_assets: snapshot.bound_assets.clone(),
        group_id: snapshot.group_id.clone(),
        rev: snapshot.rev.next(),
        markup: snapshot.markup.clone(),
        material: snapshot.material,
        favorite: snapshot.favorite,
        rope: next_rope,
        objects: next_objects,
    };

    // Reverse inverse object ops so multi-op mutations on the same object undo
    // in exact reverse order, and drop redundant updates for objects that are
    // being removed (inserted and updated in the same forward transaction).
    inverse_object_ops.reverse();
    let removed_in_inverse: Vec<ObjectId> = inverse_object_ops
        .iter()
        .filter_map(|op| match op {
            ObjectOp::Remove(id) => Some(id.clone()),
            _ => None,
        })
        .collect();
    if !removed_in_inverse.is_empty() {
        inverse_object_ops.retain(|op| match op {
            ObjectOp::UpdateFootnoteBody { id, .. } | ObjectOp::UpdateKind { id, .. } => {
                !removed_in_inverse.contains(id)
            }
            _ => true,
        });
    }

    let entry = HistoryEntry {
        forward: tx.clone(),
        inverse_base: Some(next_snapshot.content_id()),
        inverse_edits,
        inverse_object_ops,
    };

    Ok((next_snapshot, entry))
}

/// Maximum undo history entries retained per open sheet to bound memory usage.
const MAX_HISTORY_ENTRIES: usize = 500;

/// Undo/redo stack that ALWAYS advances sheet `Revision` monotonically.
#[derive(Debug, Default, Clone)]
pub struct HistoryStack {
    undo_stack: Vec<HistoryEntry>,
    redo_stack: Vec<HistoryEntry>,
}

impl HistoryStack {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn undo_len(&self) -> usize {
        self.undo_stack.len()
    }

    pub fn redo_len(&self) -> usize {
        self.redo_stack.len()
    }

    pub fn push(&mut self, entry: HistoryEntry) {
        if self.undo_stack.len() >= MAX_HISTORY_ENTRIES {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(entry);
        self.redo_stack.clear();
    }

    pub fn undo(
        &mut self,
        current: &SheetSnapshot,
    ) -> Result<Option<(SheetSnapshot, Selection, EditTransaction)>, CoreError> {
        let Some(entry) = self.undo_stack.last() else {
            return Ok(None);
        };
        let undo_tx = EditTransaction {
            id: TransactionId::generate(),
            base_rev: current.rev,
            base_content: Some(entry.inverse_base.ok_or(CoreError::ReplacedContent)?),
            edits: entry.inverse_edits.clone(),
            object_ops: entry.inverse_object_ops.clone(),
            selection_before: entry.forward.selection_after,
            selection_after: entry.forward.selection_before,
            mergeable: false,
            label: format!("Undo: {}", entry.forward.label),
        };
        let (next_snapshot, redo_entry) = apply_transaction(current, &undo_tx)?;
        self.undo_stack.pop();
        self.redo_stack.push(redo_entry);
        Ok(Some((next_snapshot, undo_tx.selection_after, undo_tx)))
    }

    pub fn redo(
        &mut self,
        current: &SheetSnapshot,
    ) -> Result<Option<(SheetSnapshot, Selection, EditTransaction)>, CoreError> {
        let Some(entry) = self.redo_stack.last() else {
            return Ok(None);
        };
        let redo_tx = EditTransaction {
            id: TransactionId::generate(),
            base_rev: current.rev,
            base_content: Some(entry.inverse_base.ok_or(CoreError::ReplacedContent)?),
            edits: entry.inverse_edits.clone(),
            object_ops: entry.inverse_object_ops.clone(),
            selection_before: entry.forward.selection_after,
            selection_after: entry.forward.selection_before,
            mergeable: false,
            label: format!("Redo: {}", entry.forward.label),
        };
        let (next_snapshot, undo_entry) = apply_transaction(current, &redo_tx)?;
        self.redo_stack.pop();
        self.undo_stack.push(undo_entry);
        Ok(Some((next_snapshot, redo_tx.selection_after, redo_tx)))
    }
}

/// Result of splitting a single sheet at `split_offset`.
#[derive(Debug, Clone)]
pub struct SplitResult {
    pub left: SheetSnapshot,
    pub right: SheetSnapshot,
    pub auto_glued: bool,
}

/// Split `sheet` at `split_offset`, preserving left sheet ID and creating a new right sheet ID.
/// Objects are partitioned by anchor; splitting inside an inline object is rejected.
pub fn split_sheet(
    sheet: &SheetSnapshot,
    split_offset: ByteOffset,
    manual_order_group: bool,
) -> Result<SplitResult, CoreError> {
    let source = sheet.text_string();
    let pos = split_offset.0;
    if pos > source.len() {
        return Err(CoreError::OutOfBounds {
            start: pos,
            end: pos,
            len: source.len(),
        });
    }
    if !is_edit_boundary(&source, pos, &sheet.objects) {
        return Err(CoreError::InvalidGraphemeBoundary { offset: pos });
    }
    for obj in &sheet.objects {
        if pos > obj.start.0 && pos < obj.end.0 {
            return Err(CoreError::SplitsInlineObject {
                start: pos,
                end: pos,
                object_id: obj.id.clone(),
            });
        }
    }

    let (left_text, right_text) = source.split_at(pos);
    let mut left_objects = Vec::new();
    let mut right_objects = Vec::new();

    for obj in &sheet.objects {
        if obj.end.0 <= pos {
            left_objects.push(obj.clone());
        } else {
            let mut shifted = obj.clone();
            shifted.start = ByteOffset(obj.start.0 - pos);
            shifted.end = ByteOffset(obj.end.0 - pos);
            right_objects.push(shifted);
        }
    }

    let left = SheetSnapshot {
        id: sheet.id.clone(),
        created_at: sheet.created_at,
        bound_assets: sheet.bound_assets.clone(),
        group_id: sheet.group_id.clone(),
        rev: sheet.rev.next(),
        markup: sheet.markup.clone(),
        material: sheet.material,
        favorite: sheet.favorite,
        rope: ropey::Rope::from_str(left_text),
        objects: left_objects,
    };

    let right = SheetSnapshot {
        id: SheetId::generate(),
        created_at: None,
        bound_assets: sheet.bound_assets.clone(),
        group_id: sheet.group_id.clone(),
        rev: Revision(0),
        markup: sheet.markup.clone(),
        material: sheet.material,
        favorite: false,
        rope: ropey::Rope::from_str(right_text),
        objects: right_objects,
    };

    Ok(SplitResult {
        left,
        right,
        auto_glued: manual_order_group,
    })
}

/// Merged sheet result with preserved IDs for undo/restore.
#[derive(Debug, Clone)]
pub struct MergePlan {
    pub merged: SheetSnapshot,
    pub removed_right_id: SheetId,
    pub separator: String,
}

/// Merge `left` and `right` sheets in the same group into `left`, preserving all inline objects.
pub fn merge_sheets(
    left: &SheetSnapshot,
    right: &SheetSnapshot,
    separator: &str,
) -> Result<MergePlan, CoreError> {
    if left.group_id != right.group_id {
        return Err(CoreError::GroupMismatch);
    }
    let left_text = left.text_string();
    let right_text = right.text_string();
    let right_base = left_text.len() + separator.len();

    let mut combined = String::with_capacity(right_base + right_text.len());
    combined.push_str(&left_text);
    combined.push_str(separator);
    combined.push_str(&right_text);

    let mut objects = left.objects.clone();
    for obj in &right.objects {
        let mut shifted = obj.clone();
        shifted.start = ByteOffset(obj.start.0 + right_base);
        shifted.end = ByteOffset(obj.end.0 + right_base);
        objects.push(shifted);
    }

    let mut bound_assets = (*left.bound_assets).clone();
    bound_assets.extend(right.bound_assets.iter().cloned());

    let merged = SheetSnapshot {
        id: left.id.clone(),
        created_at: left.created_at,
        bound_assets: std::sync::Arc::new(bound_assets),
        group_id: left.group_id.clone(),
        rev: left.rev.next(),
        markup: left.markup.clone(),
        material: left.material,
        favorite: left.favorite,
        rope: ropey::Rope::from_str(&combined),
        objects,
    };

    Ok(MergePlan {
        merged,
        removed_right_id: right.id.clone(),
        separator: separator.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coords::{byte_to_utf16, relocate_offset, utf16_to_byte};
    use crate::model::GroupId;

    #[test]
    fn grapheme_and_utf16_roundtrip_on_f3_samples() {
        let s = SheetSnapshot::new(SheetId("s1".into()), GroupId("g1".into()), "中A🙂尾");
        for &b in &[0usize, 3, 4, 8, 11] {
            let u16_off = byte_to_utf16(&s.rope, ByteOffset(b));
            let back = utf16_to_byte(&s.rope, u16_off);
            assert_eq!(back, ByteOffset(b));
        }

        // ZWJ family emoji cannot be split
        let zwj = SheetSnapshot::new(SheetId("s2".into()), GroupId("g1".into()), "中👩‍👧(fn)尾");
        let bad_tx = EditTransaction::simple_text(
            &zwj,
            TextEdit::replace(ByteOffset(3), ByteOffset(7), "X"),
            Selection::caret(ByteOffset(3)),
            Selection::caret(ByteOffset(4)),
            false,
            "bad split",
        );
        assert!(matches!(
            apply_transaction(&zwj, &bad_tx),
            Err(CoreError::InvalidGraphemeBoundary { .. })
        ));
    }

    #[test]
    fn multiple_inserts_can_join_one_cluster_and_failed_history_is_retryable() {
        let snap = SheetSnapshot::new(SheetId("s1".into()), GroupId("g1".into()), "👩👧👧");
        let mut tx = EditTransaction::simple_text(
            &snap,
            TextEdit::insert(ByteOffset(4), "\u{200d}"),
            Selection::caret(ByteOffset(4)),
            Selection::caret(ByteOffset(18)),
            false,
            "family",
        );
        tx.edits.push(TextEdit::insert(ByteOffset(8), "\u{200d}"));
        let (joined, entry) = apply_transaction(&snap, &tx).unwrap();
        assert_eq!(joined.text_string(), "👩‍👧‍👧");
        assert_eq!(entry.inverse_edits.len(), 1);
        let empty = SheetSnapshot::new(snap.id.clone(), snap.group_id.clone(), "");
        let mut history = HistoryStack::new();
        history.push(entry);
        assert!(history.undo(&empty).is_err());
        assert_eq!((history.undo_len(), history.redo_len()), (1, 0));
        let (restored, _, _) = history.undo(&joined).unwrap().unwrap();
        assert_eq!(restored.text_string(), snap.text_string());
        assert!(history.redo(&empty).is_err());
        assert_eq!((history.undo_len(), history.redo_len()), (0, 1));
        let (again, _, _) = history.redo(&restored).unwrap().unwrap();
        assert_eq!(again.text_string(), joined.text_string());
    }

    #[test]
    fn anchor_relocation_and_monotonic_undo_revision() {
        let mut snap = SheetSnapshot::new(SheetId("s1".into()), GroupId("g1".into()), "雨(fn)停");
        let fn_id = ObjectId("f1".into());
        snap.objects.push(InlineObject {
            id: fn_id.clone(),
            start: ByteOffset(3),
            end: ByteOffset(7),
            kind: ObjectKind::Footnote {
                body: SubDocument::new("清晨"),
            },
        });

        // Insert "大" (3 bytes) at byte 0 -> footnote shifts from [3,7) to [6,10)
        let tx = EditTransaction::simple_text(
            &snap,
            TextEdit::insert(ByteOffset(0), "大"),
            Selection::caret(ByteOffset(0)),
            Selection::caret(ByteOffset(3)),
            true,
            "insert",
        );
        let mut history = HistoryStack::new();
        let (snap1, entry) = apply_transaction(&snap, &tx).unwrap();
        history.push(entry);

        assert_eq!(snap1.rev, Revision(1));
        assert_eq!(snap1.text_string(), "大雨(fn)停");
        assert_eq!(snap1.objects[0].start, ByteOffset(6));
        assert_eq!(snap1.objects[0].end, ByteOffset(10));

        // Zero-width insert at anchor pos 3: Left stays 3, Right moves to 6
        assert_eq!(
            relocate_offset(ByteOffset(3), AnchorBias::Left, ByteOffset(3), ByteOffset(3), 3),
            ByteOffset(3)
        );
        assert_eq!(
            relocate_offset(ByteOffset(3), AnchorBias::Right, ByteOffset(3), ByteOffset(3), 3),
            ByteOffset(6)
        );

        // Undo advances revision to 2 (never rolls back to 0)
        let (snap2, sel, _) = history.undo(&snap1).unwrap().unwrap();
        assert_eq!(snap2.rev, Revision(2));
        assert_eq!(snap2.text_string(), "雨(fn)停");
        assert_eq!(snap2.objects[0].start, ByteOffset(3));
        assert_eq!(snap2.objects[0].end, ByteOffset(7));
        assert_eq!(sel, Selection::caret(ByteOffset(0)));

        // Redo advances revision to 3
        let (snap3, _, _) = history.redo(&snap2).unwrap().unwrap();
        assert_eq!(snap3.rev, Revision(3));
        assert_eq!(snap3.text_string(), "大雨(fn)停");
    }

    #[test]
    fn reject_splitting_inline_object_and_support_sheet_split_merge() {
        let mut snap = SheetSnapshot::new(SheetId("s1".into()), GroupId("g1".into()), "雨(fn)停");
        let fn_id = ObjectId("f1".into());
        snap.objects.push(InlineObject {
            id: fn_id.clone(),
            start: ByteOffset(3),
            end: ByteOffset(7),
            kind: ObjectKind::Footnote {
                body: SubDocument::new("清晨"),
            },
        });

        // Cannot split inside (fn) [3,7)
        assert!(matches!(
            split_sheet(&snap, ByteOffset(5), true),
            Err(CoreError::SplitsInlineObject { .. })
        ));

        // Split right before (fn) at byte 3
        let split = split_sheet(&snap, ByteOffset(3), true).unwrap();
        assert!(split.auto_glued);
        assert_eq!(split.left.id, snap.id);
        assert_ne!(split.right.id, snap.id);
        assert_eq!(split.left.text_string(), "雨");
        assert_eq!(split.right.text_string(), "(fn)停");
        assert!(split.left.objects.is_empty());
        assert_eq!(split.right.objects.len(), 1);
        assert_eq!(split.right.objects[0].start, ByteOffset(0));
        assert_eq!(split.right.objects[0].end, ByteOffset(4));

        // Merge back with empty separator
        let merged = merge_sheets(&split.left, &split.right, "").unwrap();
        assert_eq!(merged.merged.text_string(), "雨(fn)停");
        assert_eq!(merged.merged.objects[0].id, fn_id);
        assert_eq!(merged.merged.objects[0].start, ByteOffset(3));
        assert_eq!(merged.merged.objects[0].end, ByteOffset(7));
    }
}

#[cfg(test)]
mod origin_tests {
    use super::*;
    use crate::GroupId;

    #[test]
    fn equal_revision_different_text_or_inline_content_rejects_edits_undo_and_redo() {
        let mut base = SheetSnapshot::new(
            SheetId("id".into()),
            GroupId("inbox".into()),
            "from Aba(fn)",
        );
        base.objects.push(InlineObject {
            id: ObjectId("footnote".into()),
            start: ByteOffset(8),
            end: ByteOffset(12),
            kind: ObjectKind::Footnote {
                body: SubDocument::new("初稿"),
            },
        });
        let tx = EditTransaction::simple_text(
            &base,
            TextEdit::insert(ByteOffset(8), "x"),
            Selection::caret(ByteOffset(8)),
            Selection::caret(ByteOffset(9)),
            false,
            "type",
        );
        let mut changed = base.clone();
        changed.objects[0].kind = ObjectKind::Footnote {
            body: SubDocument::new("改稿"),
        };
        assert!(matches!(
            apply_transaction(&changed, &tx),
            Err(CoreError::ReplacedContent)
        ));
        let (typed, entry) = apply_transaction(&base, &tx).unwrap();
        let mut history = HistoryStack::new();
        history.push(entry);
        let mut other = typed.clone();
        other.rope.remove(7..8);
        other.rope.insert(7, "c");
        assert!(matches!(
            history.undo(&other),
            Err(CoreError::ReplacedContent)
        ));
        let (undone, _, _) = history.undo(&typed).unwrap().unwrap();
        changed.rev = undone.rev;
        assert!(matches!(
            history.redo(&changed),
            Err(CoreError::ReplacedContent)
        ));
        assert_eq!(
            history.redo(&undone).unwrap().unwrap().0.text_string(),
            "from Abax(fn)"
        );
    }

    #[test]
    fn multi_op_insert_and_update_same_object_undoes_cleanly() {
        let base = SheetSnapshot::new(SheetId("id".into()), GroupId("g".into()), "hello (fn)");
        let obj_id = ObjectId("fn1".into());
        let tx = EditTransaction {
            id: TransactionId::generate(),
            base_rev: base.rev,
            base_content: Some(base.content_id()),
            edits: vec![],
            object_ops: vec![
                ObjectOp::Insert(InlineObject {
                    id: obj_id.clone(),
                    start: ByteOffset(6),
                    end: ByteOffset(10),
                    kind: ObjectKind::Footnote {
                        body: SubDocument::new("v1"),
                    },
                }),
                ObjectOp::UpdateFootnoteBody {
                    id: obj_id.clone(),
                    body: SubDocument::new("v2"),
                },
            ],
            selection_before: Selection::caret(ByteOffset(6)),
            selection_after: Selection::caret(ByteOffset(10)),
            mergeable: false,
            label: "insert+update".into(),
        };
        let (applied, entry) = apply_transaction(&base, &tx).unwrap();
        assert_eq!(applied.objects.len(), 1);
        let mut history = HistoryStack::new();
        history.push(entry);
        let (undone, _, _) = history.undo(&applied).unwrap().unwrap();
        assert!(undone.objects.is_empty());
    }

    #[test]
    fn zero_length_object_does_not_invert_on_insert_at_offset() {
        let mut base = SheetSnapshot::new(SheetId("id".into()), GroupId("g".into()), "ab");
        base.objects.push(InlineObject {
            id: ObjectId("z".into()),
            start: ByteOffset(1),
            end: ByteOffset(1),
            kind: ObjectKind::Footnote {
                body: SubDocument::new("c"),
            },
        });
        let tx = EditTransaction::simple_text(
            &base,
            TextEdit::insert(ByteOffset(1), "XYZ"),
            Selection::caret(ByteOffset(1)),
            Selection::caret(ByteOffset(4)),
            false,
            "insert",
        );
        let (next, _) = apply_transaction(&base, &tx).unwrap();
        assert!(next.objects[0].start <= next.objects[0].end);
        assert_eq!(next.objects[0].start, ByteOffset(4));
        assert_eq!(next.objects[0].end, ByteOffset(4));
    }

    #[test]
    fn split_and_merge_preserve_bound_assets() {
        let mut base = SheetSnapshot::new(SheetId("s1".into()), GroupId("g".into()), "left\nright");
        std::sync::Arc::make_mut(&mut base.bound_assets).insert("a".repeat(64));
        let split = split_sheet(&base, ByteOffset(5), false).unwrap();
        assert!(split.left.bound_assets.contains(&"a".repeat(64)));
        assert!(split.right.bound_assets.contains(&"a".repeat(64)));

        let mut right = split.right;
        std::sync::Arc::make_mut(&mut right.bound_assets).insert("b".repeat(64));
        let merged = merge_sheets(&split.left, &right, "\n").unwrap();
        assert!(merged.merged.bound_assets.contains(&"a".repeat(64)));
        assert!(merged.merged.bound_assets.contains(&"b".repeat(64)));
    }
}
