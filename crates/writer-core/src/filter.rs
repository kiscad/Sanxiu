//! S04 Persistent Filters: versioned predicate trees evaluated purely in Rust (never raw SQL).

use crate::model::{GroupId, SheetSnapshot};
use crate::xl::parse_xl;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FilterCombinator {
    All, // AND
    Any, // OR
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextFieldScope {
    Any,
    Title,
    Comment,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FilterCondition {
    TextContains {
        needle: String,
        field: TextFieldScope,
        negated: bool,
    },
    KeywordMatches {
        keywords: Vec<String>,
        match_all: bool,
        negated: bool,
    },
    EmptySheet {
        negated: bool,
    },
    CreatedWithinDays {
        days: i64,
    },
}

/// Versioned filter definition attached to a parent group (or space root).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilterDefinition {
    pub id: String,
    pub schema_version: u32,
    pub name: String,
    pub parent_group_id: Option<GroupId>,
    pub combinator: FilterCombinator,
    pub conditions: Vec<FilterCondition>,
}

impl FilterDefinition {
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        parent_group_id: Option<GroupId>,
        combinator: FilterCombinator,
        conditions: Vec<FilterCondition>,
    ) -> Self {
        Self {
            id: id.into(),
            schema_version: 1,
            name: name.into(),
            parent_group_id,
            combinator,
            conditions,
        }
    }

    /// Evaluate whether `sheet` (with its assigned `keywords`, `created_at_secs`, and `now_secs`)
    /// matches this filter's predicate tree.
    pub fn matches(
        &self,
        sheet: &SheetSnapshot,
        sheet_keywords: &[String],
        created_at_secs: i64,
        now_secs: i64,
    ) -> bool {
        if self.conditions.is_empty() {
            return true;
        }
        let eval_cond = |cond: &FilterCondition| -> bool {
            match cond {
                FilterCondition::TextContains {
                    needle,
                    field,
                    negated,
                } => {
                    let q = needle.to_lowercase();
                    let src = sheet.text_string();
                    let found = match field {
                        TextFieldScope::Any => src.to_lowercase().contains(&q),
                        TextFieldScope::Title => {
                            let parsed = parse_xl(sheet);
                            parsed.derived_title(&src).to_lowercase().contains(&q)
                        }
                        TextFieldScope::Comment => {
                            let parsed = parse_xl(sheet);
                            parsed.blocks.iter().any(|b| {
                                (b.kind == crate::xl::BlockKind::LineComment
                                    && src[b.source_range.clone()].to_lowercase().contains(&q))
                                    || b.spans.iter().any(|s| {
                                        s.kind == crate::xl::InlineSpanKind::InlineComment
                                            && src[s.content_range.clone()]
                                                .to_lowercase()
                                                .contains(&q)
                                    })
                            })
                        }
                    };
                    if *negated { !found } else { found }
                }
                FilterCondition::KeywordMatches {
                    keywords,
                    match_all,
                    negated,
                } => {
                    let normalized: Vec<String> =
                        sheet_keywords.iter().map(|k| k.to_lowercase()).collect();
                    let found = if *match_all {
                        keywords
                            .iter()
                            .all(|k| normalized.contains(&k.to_lowercase()))
                    } else {
                        keywords
                            .iter()
                            .any(|k| normalized.contains(&k.to_lowercase()))
                    };
                    if *negated { !found } else { found }
                }
                FilterCondition::EmptySheet { negated } => {
                    let is_empty = sheet.text_string().trim().is_empty();
                    if *negated { !is_empty } else { is_empty }
                }
                FilterCondition::CreatedWithinDays { days } => {
                    let cutoff = now_secs - (*days * 86_400);
                    created_at_secs >= cutoff
                }
            }
        };

        match self.combinator {
            FilterCombinator::All => self.conditions.iter().all(eval_cond),
            FilterCombinator::Any => self.conditions.iter().any(eval_cond),
        }
    }

    /// Update any keyword references when keyword `old_name` is renamed or merged into `new_name`.
    pub fn rename_keyword_refs(&mut self, old_name: &str, new_name: &str) {
        let old_lower = old_name.to_lowercase();
        for cond in &mut self.conditions {
            if let FilterCondition::KeywordMatches { keywords, .. } = cond {
                for kw in keywords.iter_mut() {
                    if kw.to_lowercase() == old_lower {
                        *kw = new_name.to_string();
                    }
                }
                keywords.sort();
                keywords.dedup();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::SheetId;

    #[test]
    fn filter_evaluates_keywords_text_and_recent_days_by_creation_time() {
        let now = 1_700_800_000i64;
        let eight_days_ago = now - 8 * 86_400;
        let today = now - 3600;

        let n1 = SheetSnapshot::new(SheetId("N1".into()), GroupId("travel".into()), "雨中写信");
        let n2 = SheetSnapshot::new(SheetId("N2".into()), GroupId("east".into()), "海风");

        let kw_city = FilterDefinition::new(
            "f1",
            "城市",
            Some(GroupId("travel".into())),
            FilterCombinator::All,
            vec![FilterCondition::KeywordMatches {
                keywords: vec!["城市".into()],
                match_all: false,
                negated: false,
            }],
        );
        assert!(kw_city.matches(&n1, &["雨".into(), "城市".into()], eight_days_ago, now));
        assert!(kw_city.matches(&n2, &["城市".into()], today, now));

        // Recent 7 days is strictly by creation time (L01): N1 created 8 days ago does NOT match
        let recent7 = FilterDefinition::new(
            "f-7d",
            "近 7 日",
            None,
            FilterCombinator::All,
            vec![FilterCondition::CreatedWithinDays { days: 7 }],
        );
        assert!(!recent7.matches(&n1, &[], eight_days_ago, now));
        assert!(recent7.matches(&n2, &[], today, now));
    }
}
