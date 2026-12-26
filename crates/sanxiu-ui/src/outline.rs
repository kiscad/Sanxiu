//! Byte ranges are in the original XL source, never the projected text.
//! A physical line is either an item, a continued paragraph, or outside a list.
pub(crate) use sanxiu_core::xl::{ListLine as Row, Task};
use sanxiu_core::{InlineObject, Selection, xl::BlockScanner};

#[derive(Debug, Clone, Default)]
pub(crate) struct Outline {
    rows: Vec<Option<Row>>,
}

impl Outline {
    pub fn new(src: &str, objects: &[InlineObject]) -> Self {
        Self::numbered(src, objects, None)
    }

    /// Keep byte ranges tied to the literal XL markers. Only the number
    /// shown in the gutter and used for continuation is derived. An edit
    /// that replaces the head of a run can supply its previous starting
    /// number, e.g. deleting "9. A" should move "10. B" into slot 9.
    pub fn numbered(src: &str, objects: &[InlineObject], origin: Option<Row>) -> Self {
        if !src.contains("- ") && !src.contains("* ") && !src.contains(". ") {
            return Self::default();
        }
        let mut scanner = BlockScanner::default();
        let mut start = 0;
        let mut levels = Vec::<Row>::new();
        let rows = src
            .split('\n')
            .map(|line| {
                let (_, row) = scanner.scan(line, start, objects);
                start += line.len() + 1;
                let Some(mut row) = row else {
                    levels.clear();
                    return None;
                };
                if !row.continued {
                    let previous = levels
                        .get(row.depth)
                        .filter(|p| p.indent == row.indent)
                        .copied();
                    levels.truncate(row.depth);
                    if let Some(n) = row.number {
                        row.number = Some(match previous.and_then(|p| p.number) {
                            Some(prev) => prev.saturating_add(1),
                            // An ordered sublist is independent of the parent's
                            // ordinal, even in drafts with inherited numbers.
                            None if previous.is_none()
                                && levels.last().is_some_and(|p| p.number.is_some()) =>
                            {
                                1
                            }
                            _ => match origin.filter(|r| r.owner == row.owner) {
                                Some(old) if old.indent != row.indent => 1,
                                Some(old) => old.number.unwrap_or(n),
                                None => n,
                            },
                        });
                    }
                    levels.push(row);
                }
                Some(row)
            })
            .collect();
        Self { rows }
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn row(&self, i: usize) -> Option<Row> {
        self.rows.get(i).copied().flatten()
    }

    pub fn at(&self, src: &str, pos: usize) -> Option<Row> {
        if self.rows.is_empty() {
            return None;
        }
        self.row(src.get(..pos)?.matches('\n').count())
    }

    /// Inclusive root indices of an exact selection of whole siblings.
    pub fn whole_branches(&self, src: &str, selection: Selection) -> Option<(usize, usize)> {
        if selection.is_collapsed() {
            return None;
        }
        let range = selection.ordered_usize();
        let first = self.at(src, range.start)?;
        if first.continued || first.start != range.start {
            return None;
        }
        let mut last = first.owner;
        loop {
            let next = self.after_branch(last);
            match self.row(next - 1)?.end.cmp(&range.end) {
                std::cmp::Ordering::Equal => return Some((first.owner, last)),
                std::cmp::Ordering::Less if self.row(next)?.indent == first.indent => last = next,
                _ => return None,
            }
        }
    }

    /// First line after the item (including Shift+Enter continuation lines).
    pub fn after_text(&self, i: usize) -> usize {
        let mut j = i + 1;
        while self.row(j).is_some_and(|r| r.continued) {
            j += 1;
        }
        j
    }

    /// Exclusive boundary of a whole branch. Never cross a non-list paragraph.
    pub fn after_branch(&self, i: usize) -> usize {
        let Some(r) = self.row(i) else { return i + 1 };
        let mut j = self.after_text(i);
        while self.row(j).is_some_and(|child| child.indent > r.indent) {
            j += 1;
        }
        j
    }

    pub fn has_children(&self, i: usize) -> bool {
        self.row(i).is_some_and(|r| {
            !r.continued
                && self
                    .row(self.after_text(i))
                    .is_some_and(|c| c.indent > r.indent)
        })
    }

    pub fn previous_sibling(&self, i: usize) -> Option<usize> {
        let indent = self.row(i)?.indent;
        for j in (0..i).rev() {
            let r = self.row(j)?;
            if r.indent < indent {
                break;
            }
            if r.indent == indent {
                return Some(r.owner);
            }
        }
        None
    }

    /// A cursor can only enter the text, never an invisible marker.
    pub fn visible_offset(&self, src: &str, pos: usize, forward: bool) -> usize {
        match self.at(src, pos) {
            Some(r) if pos < r.body => {
                if !forward && r.start > 0 {
                    r.start - 1
                } else {
                    r.body
                }
            }
            _ => pos,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_outlines_render_by_sibling_and_keep_source_coordinates() {
        let src =
            "6. 甲\n  7. 子\n    8. 孙\n  8. 乙\n    9. 丙\n9. 丁\n10. 戊\n\n9. 新\n  续行\n9. 末";
        let tree = Outline::new(src, &[]);
        let numbers: Vec<_> = tree
            .rows
            .iter()
            .flatten()
            .filter_map(|r| r.number)
            .collect();
        assert_eq!(numbers, [6, 1, 1, 2, 1, 7, 8, 9, 10]);
        for row in tree.rows.iter().flatten() {
            assert_eq!(
                src[row.body..row.end].chars().count(),
                if row.continued { 2 } else { 1 }
            );
        }
    }
}
