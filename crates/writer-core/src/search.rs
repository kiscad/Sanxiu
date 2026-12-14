//! Snapshot-based search (S01 in-sheet find/replace including footnotes, S03 quick-open ranking).

use crate::coords::ByteOffset;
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

#[derive(Debug, Clone, Copy, Default)]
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

    let q_lower = query.to_lowercase();
    let h_chars: Vec<(usize, char)> = haystack.char_indices().collect();
    let q_chars: Vec<char> = q_lower.chars().collect();
    if q_chars.is_empty() || h_chars.len() < q_chars.len() {
        return out;
    }

    let mut i = 0usize;
    while i + q_chars.len() <= h_chars.len() {
        let mut matched = true;
        for (j, qc) in q_chars.iter().enumerate() {
            let hc = h_chars[i + j]
                .1
                .to_lowercase()
                .next()
                .unwrap_or(h_chars[i + j].1);
            if hc != *qc {
                matched = false;
                break;
            }
        }
        if matched {
            let start = h_chars[i].0;
            let end = if i + q_chars.len() < h_chars.len() {
                h_chars[i + q_chars.len()].0
            } else {
                haystack.len()
            };
            if boundary_ok(haystack, start, end, opts) {
                out.push(start..end);
                i += q_chars.len();
                continue;
            }
        }
        i += 1;
    }
    out
}

fn boundary_ok(text: &str, start: usize, end: usize, opts: SearchOptions) -> bool {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{GroupId, InlineObject, SubDocument};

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
