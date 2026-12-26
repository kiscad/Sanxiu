//! Repair list markers as part of the edit that changed the tree. Reading
//! an old sheet, folding it or typing ordinary prose never rewrites markers.
use super::*;
use crate::outline::Row;
use sanxiu_core::{AnchorBias, CodeLineRole, coords::relocate_offset};

impl EditorSession {
    /// All outline operations supply sorted, disjoint source edits. Use their
    /// inverse ranges to distinguish newly inserted text from surviving XL.
    pub(super) fn commit_outline(&mut self, mut tx: EditTransaction, origin: Row) -> bool {
        if self.read_only || self.child_active() {
            return false;
        }
        let Ok((next, entry)) = apply_transaction(&self.snapshot, &tx) else {
            return false;
        };
        let src = next.text_string();
        if src.contains(". ") {
            let tree = Outline::numbered(&src, &next.objects, Some(origin));
            let fixes = marker_edits(&tree, &src, origin.owner);
            if !fixes.is_empty() {
                combine(&mut tx, &entry.inverse_edits, fixes);
                return self.commit_transaction(tx);
            }
        }
        self.finish_transaction(tx, next, entry);
        true
    }

    /// Delete/Backspace across a line boundary can consume the next marker.
    pub(super) fn commit_deletion(&mut self, tx: EditTransaction) -> bool {
        let e = &tx.edits[0];
        let start = self.snapshot.rope.byte_to_line(e.start.0);
        if start != self.snapshot.rope.byte_to_line(e.end.0) {
            let src = self.snapshot.text_string();
            let tree = Outline::new(&src, &self.snapshot.objects);
            if let Some(row) = tree.at(&src, e.start.0) {
                // Joining the first child into its parent vacates the first
                // slot in that child list (including a custom starting value).
                let origin = tree
                    .row(start + 1)
                    .filter(|r| !r.continued && r.indent > row.indent)
                    .unwrap_or(row);
                return self.commit_outline(tx, origin);
            }
        }
        self.commit_transaction(tx)
    }
}

/// Only touch the edited run, stopping at the first non-list paragraph.
/// The scanner ignores continuations and code that happens to look numbered.
fn marker_edits(tree: &Outline, src: &str, first: usize) -> Vec<TextEdit> {
    let mut fixes = Vec::new();
    for i in first..tree.len() {
        let Some(row) = tree.row(i) else { break };
        let Some(number) = row.number else { continue };
        let start = row.start + row.leading;
        let end = row.marker_end() - 2; // ". "
        if src[start..end].parse::<u32>() == Ok(number) {
            continue;
        }
        let digits = number.to_string();
        let width = digits.len();
        fixes.push(TextEdit::replace(
            ByteOffset(start),
            ByteOffset(end),
            digits,
        ));
        // The fence's structural padding depends on the literal marker width.
        // Shift it with 9 <-> 10 without touching the code's own indentation.
        if row.code == Some(CodeLineRole::FenceOpen) && width != end - start {
            let indent = &src[row.start..start];
            let padding = format!("{indent}{}", " ".repeat(end - start + 2));
            let replacement = format!("{indent}{}", " ".repeat(width + 2));
            for j in i + 1..tree.after_text(i) {
                let line = tree.row(j).unwrap();
                if src[line.start..line.end].starts_with(&padding) {
                    fixes.push(TextEdit::replace(
                        ByteOffset(line.start),
                        ByteOffset(line.start + padding.len()),
                        &replacement,
                    ));
                }
            }
        }
    }
    fixes
}

/// Marker fixes are in post-edit coordinates. A marker is either fully
/// inside an insertion (paste, move, Enter), or part of untouched text.
/// Translate the latter back to the source; never replace whole paragraphs
/// just to change a digit, since that would discard their anchored objects.
fn combine(tx: &mut EditTransaction, inverse: &[TextEdit], fixes: Vec<TextEdit>) {
    let mut extra = Vec::new();
    for edit in fixes.into_iter().rev() {
        let i = inverse.partition_point(|before| before.end <= edit.start);
        if let Some(range) = inverse.get(i).filter(|r| r.start < edit.end) {
            if range.start > edit.start || range.end < edit.end {
                continue;
            }
            tx.edits[i].replacement.replace_range(
                edit.start.0 - range.start.0..edit.end.0 - range.start.0,
                &edit.replacement,
            );
        } else {
            let offset = |p: ByteOffset| {
                if i == 0 {
                    p
                } else {
                    ByteOffset(tx.edits[i - 1].end.0 + (p.0 - inverse[i - 1].end.0))
                }
            };
            extra.push(TextEdit::replace(
                offset(edit.start),
                offset(edit.end),
                &edit.replacement,
            ));
        }
        let shift = |p: &mut ByteOffset| {
            if *p > edit.start {
                *p = relocate_offset(
                    *p,
                    AnchorBias::Right,
                    edit.start,
                    edit.end,
                    edit.replacement.len(),
                );
            }
        };
        shift(&mut tx.selection_after.head);
        shift(&mut tx.selection_after.anchor);
        for op in &mut tx.object_ops {
            if let ObjectOp::Insert(obj) = op {
                shift(&mut obj.start);
                shift(&mut obj.end);
            }
        }
    }
    tx.edits.extend(extra);
    tx.edits.sort_by_key(|e| (e.start, e.end));
}
