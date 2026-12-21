//! Snapshot-based search (S01 in-sheet find/replace including footnotes, S03 quick-open ranking).

use crate::coords::{ByteOffset, is_grapheme_boundary};
use crate::model::{ObjectId, ObjectKind, Revision, SheetId, SheetSnapshot};
use crate::xl::parse_xl;
use serde::{Deserialize, Serialize};
use std::ops::Range;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MatchField {
    Body,
    Footnote(ObjectId),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchHit {
    pub sheet_id: SheetId,
    pub source_rev: Revision,
    pub field: MatchField,
    pub byte_range: Range<usize>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SearchOptions {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub word_prefix: bool,
}

/// S01: Find all matches inside a sheet's body AND footnote sub-documents.
pub fn find_in_sheet(snapshot: &SheetSnapshot, query: &str, opts: SearchOptions) -> Vec<SearchHit> {
    if query.is_empty() {
        return Vec::new();
    }
    let mut hits = Vec::new();
    let body = snapshot.text_string();
    for range in find_ranges(&body, query, opts) {
        hits.push(SearchHit {
            sheet_id: snapshot.id.clone(),
            source_rev: snapshot.rev,
            field: MatchField::Body,
            byte_range: range,
        });
    }
    for obj in &snapshot.objects {
        if let ObjectKind::Footnote { body: sub } = &obj.kind {
            for range in find_ranges(&sub.source, query, opts) {
                hits.push(SearchHit {
                    sheet_id: snapshot.id.clone(),
                    source_rev: snapshot.rev,
                    field: MatchField::Footnote(obj.id.clone()),
                    byte_range: range,
                });
            }
        }
    }
    let anchors = snapshot
        .objects
        .iter()
        .map(|o| (&o.id, o.start.0))
        .collect::<std::collections::HashMap<_, _>>();
    hits.sort_by_key(|h| match &h.field {
        MatchField::Body => h.byte_range.start,
        MatchField::Footnote(id) => anchors[id],
    });
    hits
}

fn find_ranges(haystack: &str, query: &str, opts: SearchOptions) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    if opts.case_sensitive {
        let mut offset = 0usize;
        while let Some(rel) = haystack[offset..].find(query) {
            let start = offset + rel;
            let end = start + query.len();
            if boundary_ok(haystack, start, end, opts) {
                out.push(start..end);
            }
            offset = end;
        }
        return out;
    }

    // Fold text while retaining the original byte boundaries. Expansion
    // (İ, ß) must neither corrupt subsequent offsets nor match half a letter.
    let fold = |ch: char| -> String {
        match ch {
            'ß' | 'ẞ' => "ss".to_string(),
            'ς' => "σ".to_string(),
            _ => ch.to_lowercase().collect(),
        }
    };
    let folded_query: String = query.chars().map(fold).collect();
    let mut folded = String::with_capacity(haystack.len());
    let mut boundaries = Vec::with_capacity(haystack.len() + 1);
    for (byte, ch) in haystack.char_indices() {
        boundaries.push((folded.len(), byte));
        if ch.is_ascii() {
            folded.push(ch.to_ascii_lowercase());
        } else {
            folded.push_str(&fold(ch));
        }
    }
    boundaries.push((folded.len(), haystack.len()));
    let source_index = |index| {
        boundaries
            .binary_search_by_key(&index, |row| row.0)
            .ok()
            .map(|i| boundaries[i].1)
    };
    for (at, text) in folded.match_indices(&folded_query) {
        if let Some(start) = source_index(at)
            && let Some(end) = source_index(at + text.len())
            && boundary_ok(haystack, start, end, opts)
        {
            out.push(start..end);
        }
    }
    out
}

fn boundary_ok(text: &str, start: usize, end: usize, opts: SearchOptions) -> bool {
    if !is_grapheme_boundary(text, start) || !is_grapheme_boundary(text, end) {
        return false;
    }
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    if opts.whole_word || opts.word_prefix {
        let before_ok = text[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !is_word(c));
        if !before_ok {
            return false;
        }
    }
    if opts.whole_word {
        let after_ok = text[end..].chars().next().is_none_or(|c| !is_word(c));
        if !after_ok {
            return false;
        }
    }
    true
}

/// Candidate returned by S03 Quick Open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuickOpenCandidate {
    pub sheet_id: SheetId,
    pub title: String,
    pub group_name: String,
    pub score: u32,
}

/// S03 Quick Open ranking: exact title > prefix title > body/title substring > stable sheet_id tiebreak.
/// Duplicate titles are never merged.
pub fn rank_quick_open(sheets: &[(SheetSnapshot, String)], query: &str) -> Vec<QuickOpenCandidate> {
    let q = query.trim().to_lowercase();
    let mut ranked = Vec::new();
    for (snap, group_name) in sheets {
        let src = snap.text_string();
        let parsed = parse_xl(snap);
        let title = parsed.derived_title(&src).to_string();
        let title_lower = title.to_lowercase();

        let score = if q.is_empty() {
            10
        } else if title_lower == q {
            1000
        } else if title_lower.starts_with(&q) {
            500
        } else if title_lower.contains(&q) {
            250
        } else if src.to_lowercase().contains(&q) {
            100
        } else {
            continue;
        };

        ranked.push(QuickOpenCandidate {
            sheet_id: snap.id.clone(),
            title,
            group_name: group_name.clone(),
            score,
        });
    }

    ranked.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.sheet_id.cmp(&b.sheet_id))
    });
    ranked
}

/// Build safe non-overlapping body `TextEdit`s for Replace All, rejecting edits that would split inline objects.
pub fn build_replace_all_edits(
    snapshot: &SheetSnapshot,
    query: &str,
    replacement: &str,
    opts: SearchOptions,
) -> Vec<crate::transaction::TextEdit> {
    let hits = find_in_sheet(snapshot, query, opts);
    let mut edits = Vec::new();
    for hit in hits {
        if hit.field != MatchField::Body {
            continue;
        }
        let s = hit.byte_range.start;
        let e = hit.byte_range.end;
        let touches_object = snapshot
            .objects
            .iter()
            .any(|o| s < o.end.0 && e > o.start.0);
        if !touches_object {
            edits.push(crate::transaction::TextEdit::replace(
                ByteOffset(s),
                ByteOffset(e),
                replacement,
            ));
        }
    }
    edits
}

/// A search result is a write capability only for the specific revision
/// and field that produced it. Keep objects (including nested notes) intact.
pub fn can_replace_hit(snapshot: &SheetSnapshot, hit: &SearchHit) -> bool {
    if hit.sheet_id != snapshot.id || hit.source_rev != snapshot.rev {
        return false;
    }
    let objects = match &hit.field {
        MatchField::Body => &snapshot.objects,
        MatchField::Footnote(id) => {
            let Some(ObjectKind::Footnote { body }) = snapshot.object_by_id(id).map(|o| &o.kind)
            else {
                return false;
            };
            &body.objects
        }
    };
    !objects
        .iter()
        .any(|o| hit.byte_range.start < o.end.0 && hit.byte_range.end > o.start.0)
}

/// Build one undoable replacement over body and footnote ranges. Apply note
/// replacements through the same transaction machinery so nested anchors
/// move with the text. Any invalid range rejects the entire request.
pub fn replacement_transaction(
    snapshot: &SheetSnapshot,
    hits: &[SearchHit],
    replacement: &str,
    selection: crate::Selection,
) -> Option<crate::EditTransaction> {
    use crate::{EditTransaction, ObjectOp, Selection, TextEdit, TransactionId, apply_transaction};
    let mut tx = EditTransaction {
        id: TransactionId::generate(),
        base_rev: snapshot.rev,
        base_content: Some(snapshot.content_id()),
        edits: vec![],
        object_ops: vec![],
        selection_before: selection,
        selection_after: selection,
        mergeable: false,
        label: "Replace".to_string(),
    };
    let mut notes = std::collections::HashMap::<_, Vec<TextEdit>>::new();
    for hit in hits {
        if !can_replace_hit(snapshot, hit) {
            return None;
        }
        let edit = TextEdit::replace(
            ByteOffset(hit.byte_range.start),
            ByteOffset(hit.byte_range.end),
            replacement,
        );
        match &hit.field {
            MatchField::Body => tx.edits.push(edit),
            MatchField::Footnote(id) => notes.entry(id).or_default().push(edit),
        }
    }
    tx.edits.sort_by_key(|edit| edit.start);
    let mut after = selection.head;
    for edit in tx.edits.iter().rev() {
        after = crate::coords::relocate_offset(
            after,
            crate::AnchorBias::Right,
            edit.start,
            edit.end,
            replacement.len(),
        );
    }
    tx.selection_after = Selection::caret(after);
    for (id, edits) in notes {
        let ObjectKind::Footnote { body } = &snapshot.object_by_id(id)?.kind else {
            return None;
        };
        let mut draft =
            SheetSnapshot::new(snapshot.id.clone(), snapshot.group_id.clone(), &body.source);
        draft.objects = body.objects.clone();
        let sub_tx = EditTransaction {
            id: TransactionId::generate(),
            base_rev: draft.rev,
            base_content: Some(draft.content_id()),
            edits,
            object_ops: vec![],
            selection_before: Selection::default(),
            selection_after: Selection::default(),
            mergeable: false,
            label: "Replace inside note".into(),
        };
        let (draft, _) = apply_transaction(&draft, &sub_tx).ok()?;
        tx.object_ops.push(ObjectOp::UpdateFootnoteBody {
            id: id.clone(),
            body: crate::SubDocument {
                source: draft.text_string(),
                objects: draft.objects,
            },
        });
    }
    (!hits.is_empty()).then_some(tx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{GroupId, InlineObject, SubDocument};

    #[test]
    fn mapped_case_expansion_and_undo_across_fields() {
        let mut snapshot =
            SheetSnapshot::new(SheetId("s".into()), GroupId("g".into()), "İ Straße(fn)");
        let end = snapshot.len_bytes();
        snapshot.objects.push(InlineObject {
            start: ByteOffset(end - 4),
            end: ByteOffset(end),
            id: ObjectId("fn".into()),
            kind: ObjectKind::Footnote {
                body: SubDocument::new("STRASSE 路"),
            },
        });
        let opts = SearchOptions::default();
        assert_eq!(find_in_sheet(&snapshot, "İ", opts)[0].byte_range, 0..2);
        let hits = find_in_sheet(&snapshot, "strasse", opts);
        assert_eq!(hits.len(), 2);
        let tx =
            replacement_transaction(&snapshot, &hits, "路", crate::Selection::default()).unwrap();
        let (next, entry) = crate::apply_transaction(&snapshot, &tx).unwrap();
        assert_eq!(next.text_string(), "İ 路(fn)");
        assert!(matches!(&next.objects[0].kind,ObjectKind::Footnote{body} if body.source=="路 路"));
        assert!(replacement_transaction(&next, &hits, "", crate::Selection::default()).is_none());
        let mut history = crate::HistoryStack::new();
        history.push(entry);
        let (restored, _, _) = history.undo(&next).unwrap().unwrap();
        assert_eq!(restored.text_string(), snapshot.text_string());
        assert_eq!(restored.objects, snapshot.objects);
    }

    #[test]
    fn finds_body_and_footnote_and_ranks_quick_open() {
        let mut s1 = SheetSnapshot::new(
            SheetId("s1".into()),
            GroupId("g1".into()),
            "# 潮汐\n潮起(fn)",
        );
        s1.objects.push(InlineObject {
            id: ObjectId("fn1".into()),
            start: ByteOffset("# 潮汐\n潮起".len()),
            end: ByteOffset("# 潮汐\n潮起(fn)".len()),
            kind: ObjectKind::Footnote {
                body: SubDocument::new("海图记录"),
            },
        });
        let s2 = SheetSnapshot::new(
            SheetId("s2".into()),
            GroupId("g1".into()),
            "# 潮汐观察\n普通正文",
        );

        let hits = find_in_sheet(&s1, "海图", SearchOptions::default());
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].field, MatchField::Footnote(ObjectId("fn1".into())));

        let ranked = rank_quick_open(&[(s2, "旅行".into()), (s1, "旅行".into())], "潮汐");
        assert_eq!(ranked.len(), 2);
        assert_eq!(ranked[0].sheet_id, SheetId("s1".into())); // exact title beats prefix
        assert_eq!(ranked[1].sheet_id, SheetId("s2".into()));
    }
}
