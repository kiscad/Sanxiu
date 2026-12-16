//! D07-D09 Pure Statistics, Writing Goals, and Session History calculation module.
//! Shared by live counter, Dashboard Progress, Goals, and Export scope preview.

use crate::model::{Revision, SheetId, SheetSnapshot};
use crate::xl::{BlockKind, InlineSpanKind, parse_xl};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use unicode_segmentation::UnicodeSegmentation;

/// D07: Computed text statistics for a sheet or selection.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TextStatistics {
    /// Characters including spaces (counted by UAX #29 extended grapheme clusters).
    pub chars_with_spaces: usize,
    /// Characters excluding whitespace.
    pub chars_without_spaces: usize,
    /// Words (CJK ideographs counted individually; Latin/digit runs counted per word).
    pub words: usize,
    pub sentences: usize,
    pub paragraphs: usize,
    pub lines: usize,
    /// Standard pages (default 60 chars/line, 30 lines/page = 1800 chars/page).
    pub standard_pages: usize,
    /// Reading durations in seconds: slow (w/3), average (w/4), fast (w/5), read-aloud (w/2).
    pub reading_slow_secs: usize,
    pub reading_avg_secs: usize,
    pub reading_fast_secs: usize,
    pub reading_aloud_secs: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StandardPageConfig {
    pub chars_per_line: usize,
    pub lines_per_page: usize,
}

impl Default for StandardPageConfig {
    fn default() -> Self {
        Self {
            chars_per_line: 60,
            lines_per_page: 30,
        }
    }
}

/// Extract countable prose from a `SheetSnapshot` (excludes comments, deletions, and raw markers;
/// retains annotated body text as required by X33 / D07).
pub fn extract_countable_text(snapshot: &SheetSnapshot) -> String {
    let src = snapshot.text_string();
    let parsed = parse_xl(snapshot);
    let mut lines_out = Vec::new();

    for block in &parsed.blocks {
        if block.kind == BlockKind::LineComment || block.kind == BlockKind::Divider {
            continue;
        }
        let line_raw = &src[block.source_range.clone()];
        if line_raw.trim() == "(toc)" {
            continue;
        }
        let mut out = String::new();
        let start = block.source_range.start;
        let mut cursor = match &block.kind {
            BlockKind::Heading { title_range, .. } => title_range.start,
            BlockKind::BlockQuote => start + line_raw.len().min(2),
            _ => block.list.map_or(start, |row| row.body),
        };
        for span in &block.spans {
            if span.full_range.start < cursor {
                continue;
            }
            if span.full_range.start > cursor {
                out.push_str(&src[cursor..span.full_range.start]);
            }
            match &span.kind {
                InlineSpanKind::Deletion
                | InlineSpanKind::InlineComment
                | InlineSpanKind::FootnoteRef { .. } => {}
                _ => out.push_str(&src[span.content_range.clone()]),
            }
            cursor = span.full_range.end;
        }
        if cursor < block.source_range.end {
            out.push_str(&src[cursor..block.source_range.end]);
        }
        lines_out.push(out);
    }
    lines_out.join("\n")
}

/// Compute D07 statistics on raw text (used for both full sheet prose and selection stats).
pub fn compute_text_statistics(text: &str, page_cfg: StandardPageConfig) -> TextStatistics {
    let chars_with_spaces = text.graphemes(true).count();
    let chars_without_spaces = text
        .graphemes(true)
        .filter(|g| !g.chars().all(char::is_whitespace))
        .count();

    let words = count_cjk_and_latin_words(text);
    let sentences = count_sentences(text);
    let paragraphs = text.lines().filter(|l| !l.trim().is_empty()).count();
    let lines = if text.is_empty() {
        0
    } else {
        text.lines().count()
    };

    let chars_per_page = (page_cfg.chars_per_line * page_cfg.lines_per_page).max(1);
    let standard_pages = if chars_with_spaces == 0 {
        0
    } else {
        chars_with_spaces.div_ceil(chars_per_page)
    };

    TextStatistics {
        chars_with_spaces,
        chars_without_spaces,
        words,
        sentences,
        paragraphs,
        lines,
        standard_pages,
        reading_slow_secs: words.div_ceil(3),
        reading_avg_secs: words.div_ceil(4),
        reading_fast_secs: words.div_ceil(5),
        reading_aloud_secs: words.div_ceil(2),
    }
}

/// Compute D07 statistics for a full `SheetSnapshot` (excluding comments/deletions).
pub fn compute_sheet_statistics(
    snapshot: &SheetSnapshot,
    page_cfg: StandardPageConfig,
) -> TextStatistics {
    let countable = extract_countable_text(snapshot);
    compute_text_statistics(&countable, page_cfg)
}

fn is_cjk_char(c: char) -> bool {
    matches!(
        c as u32,
        0x4E00..=0x9FFF
            | 0x3400..=0x4DBF
            | 0xF900..=0xFAFF
            | 0x3040..=0x30FF
            | 0xAC00..=0xD7AF
    )
}

fn count_cjk_and_latin_words(text: &str) -> usize {
    let mut words = 0usize;
    let mut in_latin_word = false;
    for ch in text.chars() {
        if is_cjk_char(ch) {
            if in_latin_word {
                in_latin_word = false;
            }
            words += 1;
        } else if ch.is_alphanumeric() || ch == '\'' || ch == '-' {
            if !in_latin_word {
                in_latin_word = true;
                words += 1;
            }
        } else {
            in_latin_word = false;
        }
    }
    words
}

fn count_sentences(text: &str) -> usize {
    let mut count = 0usize;
    let mut has_content = false;
    for ch in text.chars() {
        if matches!(ch, '。' | '！' | '？' | '.' | '!' | '?') {
            if has_content {
                count += 1;
                has_content = false;
            }
        } else if !ch.is_whitespace() {
            has_content = true;
        }
    }
    if has_content {
        count += 1;
    }
    count
}

/// D08: Goal comparison direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GoalDirection {
    About,
    AtLeast,
    AtMost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GoalUnit {
    Characters,
    Words,
    Pages,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WritingGoal {
    pub unit: GoalUnit,
    pub target: usize,
    pub direction: GoalDirection,
    pub remaining_writing_days: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoalProgress {
    /// Positive daily suggestion: `ceil(max(target - done, 0) / remaining_writing_days)`.
    DailyTarget {
        remaining: usize,
        suggested_per_day: usize,
    },
    /// Deadline reached with 0 writing days left.
    Due { remaining: usize },
    /// For `AtMost`: remaining budget before exceeding limit.
    RemainingQuota { quota_left: isize },
}

impl WritingGoal {
    pub fn evaluate(&self, current: usize) -> GoalProgress {
        match self.direction {
            GoalDirection::AtMost => GoalProgress::RemainingQuota {
                quota_left: self.target as isize - current as isize,
            },
            GoalDirection::AtLeast | GoalDirection::About => {
                let remaining = self.target.saturating_sub(current);
                if self.remaining_writing_days == 0 {
                    GoalProgress::Due { remaining }
                } else {
                    let suggested_per_day = remaining.div_ceil(self.remaining_writing_days);
                    GoalProgress::DailyTarget {
                        remaining,
                        suggested_per_day,
                    }
                }
            }
        }
    }
}

/// D09: Session history tracker recording net writing delta per local day,
/// deduplicated by transaction ID, never creating empty-day records.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct SessionHistory {
    /// Map from `YYYY-MM-DD` local date string to net delta written that day.
    days: BTreeMap<String, isize>,
    seen_tx_ids: HashSet<String>,
}

impl SessionHistory {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record an editing delta for a transaction. Duplicate `tx_id` is ignored.
    /// Undo simply submits a negative delta with its own `tx_id`.
    pub fn record_edit(&mut self, local_date: &str, tx_id: &str, net_delta: isize) {
        if net_delta == 0 || !self.seen_tx_ids.insert(tx_id.to_string()) {
            return;
        }
        let entry = self.days.entry(local_date.to_string()).or_insert(0);
        *entry += net_delta;
    }

    pub fn delete_session(&mut self, local_date: &str) -> bool {
        self.days.remove(local_date).is_some()
    }

    pub fn sessions(&self) -> &BTreeMap<String, isize> {
        &self.days
    }

    pub fn best_day(&self) -> Option<(&str, isize)> {
        self.days
            .iter()
            .max_by_key(|(_, v)| **v)
            .map(|(k, v)| (k.as_str(), *v))
    }

    pub fn average_per_active_day(&self) -> f64 {
        if self.days.is_empty() {
            return 0.0;
        }
        let sum: isize = self.days.values().sum();
        sum as f64 / self.days.len() as f64
    }

    /// Export full session history to CSV (`date,net_delta`).
    pub fn to_csv(&self) -> String {
        let mut out = String::from("date,net_delta\n");
        for (date, delta) in &self.days {
            out.push_str(&format!("{date},{delta}\n"));
        }
        out
    }
}

/// D06: Revision-bound proofreading suggestion. Stale suggestions cannot be applied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProofreadSuggestion {
    pub id: String,
    pub sheet_id: SheetId,
    pub expected_rev: Revision,
    pub category: String,
    pub byte_start: usize,
    pub byte_end: usize,
    pub expected_snippet: String,
    pub replacement: String,
    pub message: String,
}

impl ProofreadSuggestion {
    /// Verify that this suggestion still matches the sheet's current revision and snippet.
    pub fn is_applicable(&self, snapshot: &SheetSnapshot) -> bool {
        if snapshot.id != self.sheet_id || snapshot.rev != self.expected_rev {
            return false;
        }
        let src = snapshot.text_string();
        src.get(self.byte_start..self.byte_end) == Some(self.expected_snippet.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::GroupId;

    #[test]
    fn outline_markers_task_states_and_quotes_do_not_advance_writing_goals() {
        let src = "- [x] 写作\n\t13. [-] **draft**++note++\n    * [ ] 策划\n> 一段\n> 二段\n>\n- ";
        let sheet = SheetSnapshot::new(SheetId("s".into()), GroupId("g".into()), src);
        let prose = "写作\ndraft\n策划\n一段\n二段\n\n";
        assert_eq!(extract_countable_text(&sheet), prose);
        let page = StandardPageConfig::default();
        assert_eq!(
            compute_sheet_statistics(&sheet, page),
            compute_text_statistics(prose, page)
        );
        assert_eq!(sheet.text_string(), src);
    }

    #[test]
    fn outline_syntax_in_code_and_non_list_paragraphs_counts_as_written() {
        let src = "```text\n- [x] literal\n> literal\n```\n  paragraph\n2.0\n>no quote";
        let sheet = SheetSnapshot::new(SheetId("s".into()), GroupId("g".into()), src);
        assert_eq!(extract_countable_text(&sheet), src);
    }

    #[test]
    fn list_indentation_is_separate_from_indentation_inside_code() {
        let src = "- [x] ```rust\n  fn main() {\n    test();\n  }\n  ```";
        let sheet = SheetSnapshot::new(SheetId("s".into()), GroupId("g".into()), src);
        assert_eq!(
            extract_countable_text(&sheet),
            "```rust\nfn main() {\n  test();\n}\n```"
        );
    }

    #[test]
    fn t13_goals_sessions_csv_and_stale_suggestion_guard() {
        // Goal: remaining 101 across 2 writable days -> daily suggestion = ceil(101/2) = 51
        let goal = WritingGoal {
            unit: GoalUnit::Words,
            target: 101,
            direction: GoalDirection::AtLeast,
            remaining_writing_days: 2,
        };
        assert_eq!(
            goal.evaluate(0),
            GoalProgress::DailyTarget {
                remaining: 101,
                suggested_per_day: 51
            }
        );

        // Zero writable days -> Due
        let due_goal = WritingGoal {
            remaining_writing_days: 0,
            ..goal.clone()
        };
        assert_eq!(due_goal.evaluate(50), GoalProgress::Due { remaining: 51 });

        // Session history: deduplicates tx, corrects undo, never creates empty days, exports CSV
        let mut hist = SessionHistory::new();
        hist.record_edit("2026-12-14", "tx-1", 40);
        hist.record_edit("2026-12-14", "tx-1", 40); // duplicate ignored
        hist.record_edit("2026-12-14", "tx-undo", -10);
        // Skip 2026-12-15 (no writing -> must NOT appear)
        hist.record_edit("2026-12-16", "tx-2", 60);

        assert_eq!(hist.sessions().len(), 2);
        assert_eq!(hist.sessions().get("2026-12-14"), Some(&30));
        assert_eq!(hist.sessions().get("2026-12-15"), None);
        assert_eq!(hist.best_day(), Some(("2026-12-16", 60)));
        assert_eq!(
            hist.to_csv(),
            "date,net_delta\n2026-12-14,30\n2026-12-16,60\n"
        );

        // Stale suggestion rejected once sheet revision advances
        let mut snap = SheetSnapshot::new(SheetId("s1".into()), GroupId("g1".into()), "清晨的船");
        let suggestion = ProofreadSuggestion {
            id: "sug-1".into(),
            sheet_id: snap.id.clone(),
            expected_rev: Revision(0),
            category: "风格".into(),
            byte_start: 0,
            byte_end: 6,
            expected_snippet: "清晨".into(),
            replacement: "拂晓".into(),
            message: "可选更紧凑用词".into(),
        };
        assert!(suggestion.is_applicable(&snap));
        snap.rev = Revision(1);
        assert!(!suggestion.is_applicable(&snap));

        // CJK + Latin word count & comment exclusion
        let prose = SheetSnapshot::new(
            SheetId("s2".into()),
            GroupId("g1".into()),
            "你好 world++内部评论++",
        );
        let st = compute_sheet_statistics(&prose, StandardPageConfig::default());
        assert_eq!(st.words, 3); // 你, 好, world
    }
}
