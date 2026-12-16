//! Byte ranges are in the original XL source, never the projected text.
//! A physical line is either an item, a continued paragraph, or outside a list.
pub(crate) use writer_core::xl::{ListLine as Row, Task};
use writer_core::{InlineObject, Selection, xl::BlockScanner};

#[derive(Debug, Clone, Default)]
pub(crate) struct Outline {
    rows: Vec<Option<Row>>,
}

impl Outline {
    pub fn new(src: &str, objects: &[InlineObject]) -> Self {
        if !src.contains("- ") && !src.contains("* ") && !src.contains(". ") {
            return Self::default();
        }
        let mut scanner = BlockScanner::default();
        let mut start = 0;
        let rows = src
            .split('\n')
            .map(|line| {
                let (_, row) = scanner.scan(line, start, objects);
                start += line.len() + 1;
                row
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
