use super::*;
use crate::outline::{Outline, Row, Task};
use writer_core::{AnchorBias, CodeLineRole, TransactionId, coords::relocate_offset};

impl EditorSession {
    /// The visible insertion point never traverses the indentation, bullet
    /// or task prefix. Whole-document selections still include these bytes.
    pub(super) fn outline_caret(
        src: &str,
        pos: usize,
        objects: &[writer_core::InlineObject],
    ) -> ByteOffset {
        ByteOffset(Outline::new(src, objects).visible_offset(src, pos, true))
    }

    /// Insert and focus a fenced listing in a single undo step. A slash in
    /// the middle of a list item starts a continuation below the description.
    pub(super) fn insert_code_block(
        &mut self,
        range: Range<usize>,
        clipboard: Option<&str>,
    ) -> bool {
        let src = self.snapshot.text_string();
        let outline = Outline::new(&src, &self.snapshot.objects);
        let row = outline.at(&src, range.start);
        let start = src[..range.start].rfind('\n').map_or(0, |p| p + 1);
        let before = &src[start..range.start];
        let indent = row
            .and_then(|r| outline.row(r.owner))
            .map(|owner| continuation_prefix(&src, owner))
            .unwrap_or_default();
        let mut inserted = String::new();
        if row.is_some_and(|r| range.start > r.body) || row.is_none() && !before.trim().is_empty() {
            inserted.push('\n');
            inserted.push_str(&indent);
        }
        let text = clipboard.unwrap_or_default().replace("\r\n", "\n");
        let ticks = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
        let fence = "`".repeat(ticks.max(2) + 1);
        inserted.push_str(&fence);
        if clipboard.is_none() {
            inserted.push_str("rust");
        }
        let newline = format!("\n{indent}");
        inserted.push_str(&newline);
        let body = inserted.len();
        inserted.push_str(&text.replace('\n', &newline));
        inserted.push_str(&newline);
        inserted.push_str(&fence);
        let offset = if clipboard.is_some() {
            inserted.len()
        } else {
            body
        };
        if !src[range.end..].starts_with('\n') && range.end < src.len() {
            inserted.push_str(&newline);
        }
        self.commit_transaction(EditTransaction::simple_text(
            &self.snapshot,
            TextEdit::replace(ByteOffset(range.start), ByteOffset(range.end), inserted),
            self.selection,
            Selection::caret(ByteOffset(range.start + offset)),
            false,
            if clipboard.is_some() {
                "paste code"
            } else {
                "slash Code Block"
            },
        ))
    }

    /// In a code body Tab changes indentation of the code itself. From a
    /// fence line (or with whole items selected), Tab moves the whole branch.
    fn indent_code_lines(&mut self, model: &Outline, src: &str, outdent: bool) -> Option<bool> {
        let range = self.selection.ordered_usize();
        let first = model.at(src, range.start)?;
        if first.code != Some(CodeLineRole::Body) {
            return None;
        }
        let start = src[..range.start].matches('\n').count();
        let last = if range.is_empty() {
            range.end
        } else {
            range.end - 1
        };
        let end = start
            + src.as_bytes()[range.start..last]
                .iter()
                .filter(|&&b| b == b'\n')
                .count();
        let mut edits = Vec::new();
        for i in start..=end {
            let line = model.row(i)?;
            if line.code != Some(CodeLineRole::Body) || line.owner != first.owner {
                return Some(false);
            }
            if outdent {
                let content = &src[line.body..line.end];
                let count = if content.starts_with('\t') {
                    1
                } else {
                    content
                        .bytes()
                        .take(self.tab_width)
                        .take_while(|b| *b == b' ')
                        .count()
                };
                if count > 0 {
                    edits.push(TextEdit::delete(
                        ByteOffset(line.body),
                        ByteOffset(line.body + count),
                    ));
                }
            } else {
                edits.push(TextEdit::insert(
                    ByteOffset(line.body),
                    " ".repeat(self.tab_width),
                ));
            }
        }
        Some(!edits.is_empty() && self.change_prefixes(edits, "indent code lines", None))
    }

    /// Do not turn the first/last code line into a fence's info string
    /// when deleting across an otherwise invisible structural prefix.
    pub(super) fn at_code_boundary(&self, forward: bool) -> bool {
        if !self.selection.is_collapsed() {
            return false;
        }
        let src = self.snapshot.text_string();
        let pos = self.selection.head.0;
        if forward && !src[pos..].starts_with('\n')
            || !forward && pos == 0
            || !src.contains("```") && !src.contains("'''")
        {
            return false;
        }
        let model = Outline::new(&src, &self.snapshot.objects);
        let i = src[..pos].matches('\n').count();
        let boundary = if forward {
            i
        } else if model
            .row(i)
            .map_or_else(|| !src[..pos].ends_with('\n'), |row| pos != row.body)
            || i == 0
        {
            return false;
        } else {
            i - 1
        };
        [boundary, boundary + 1].into_iter().any(|j| {
            model.row(j).is_some_and(|r| {
                matches!(
                    r.code,
                    Some(CodeLineRole::FenceOpen | CodeLineRole::FenceClose)
                )
            })
        })
    }

    /// At the first visible character a typed Markdown marker or a slash
    /// command changes the existing item. Keep tasks and the body intact.
    pub(super) fn switch_marker(
        &mut self,
        range: Range<usize>,
        text: &str,
        slash: bool,
    ) -> Option<bool> {
        // Skip the document scan on an ordinary space in running text.
        if !slash
            && text.starts_with(' ')
            && !matches!(
                self.snapshot.rope.get_byte(range.start.checked_sub(1)?),
                Some(b'-' | b'*' | b'.')
            )
        {
            return None;
        }
        let src = self.snapshot.text_string();
        let row = Outline::new(&src, &self.snapshot.objects).at(&src, range.start)?;
        if row.continued
            || row.code.is_some()
            || range.start < row.body
            || range.start - row.body > 2
            || slash && range.start != row.body
        {
            return None;
        }
        let (head, body) = text.split_once(' ')?;
        let marker = format!("{}{head}", &src[row.body..range.start]);
        match marker.as_str() {
            "-" | "*" if slash || row.number.is_some() => {}
            "1." if slash || row.number.is_none() => {}
            _ => return None,
        }
        let start = row.start + row.leading;
        let task = &src[row.marker_end()..row.body];
        let replacement = format!("{marker} {task}{body}");
        let caret = ByteOffset(start + replacement.len());
        let tx = EditTransaction::simple_text(
            &self.snapshot,
            TextEdit::replace(ByteOffset(start), ByteOffset(range.end), replacement),
            self.selection,
            Selection::caret(caret),
            false,
            "change list marker",
        );
        Some(self.commit_outline(tx, row))
    }

    /// Return None for ordinary paragraphs so fenced code and quotes retain
    /// their own newline behavior.
    pub(crate) fn outline_enter(&mut self, soft: bool, folded: bool) -> Option<bool> {
        if self.child_active() || self.ime_state.is_some() {
            return Some(false);
        }
        let src = self.snapshot.text_string();
        let model = Outline::new(&src, &self.snapshot.objects);
        let mut r = self.selection.ordered_usize();
        let line = model.at(&src, r.start)?;
        if r.start < line.body {
            return None;
        }
        let item = model.row(line.owner)?;
        if line.code == Some(CodeLineRole::Body) {
            // Let insert_newline handle quotes, braces and syntax indentation.
            return None;
        }
        if line.code == Some(CodeLineRole::FenceOpen) && r.start > line.body {
            let padding = continuation_prefix(&src, item);
            let mut newline = format!("\n{padding}");
            let after = ByteOffset(r.start + newline.len());
            let index = src[..r.start].matches('\n').count();
            if r.start == line.end
                && r.is_empty()
                && !(index + 1..model.after_text(item.owner)).any(|i| {
                    model
                        .row(i)
                        .is_some_and(|l| l.code == Some(CodeLineRole::FenceClose))
                })
            {
                let fence = src[line.body..line.end].trim_start();
                let len = fence
                    .bytes()
                    .take_while(|&b| b == fence.as_bytes()[0])
                    .count();
                newline.push_str(&format!("\n{padding}{}", &fence[..len]));
            }
            return Some(self.commit_transaction(EditTransaction::simple_text(
                &self.snapshot,
                TextEdit::replace(ByteOffset(r.start), ByteOffset(r.end), newline),
                self.selection,
                Selection::caret(after),
                false,
                "enter list code",
            )));
        }
        if !self.smart_list_continuation && !soft {
            return None;
        }
        let indent = &src[item.start..item.start + item.leading];
        let at_start = r.start == item.body && r.is_empty();
        let empty = src[item.body..item.end].trim().is_empty();
        let mut caret = None;
        let text = if soft {
            format!("\n{indent}  ")
        } else if empty
            && r.is_empty()
            && !line.continued
            && model.after_branch(item.owner) == item.owner + 1
        {
            if item.indent > 0 {
                return Some(self.indent_current_line(true));
            }
            r = item.start..item.end;
            String::new()
        } else if at_start && !empty {
            // Put a fresh sibling above the original; the original keeps its children.
            r = item.start..item.start;
            let marker = &src[item.start..item.marker_end()];
            caret = Some(item.marker_end());
            format!("{marker}\n")
        } else {
            let child = model.after_text(item.owner);
            let expanded = !folded && model.has_children(item.owner) && r.end <= line.end;
            let prefix = if expanded {
                let first = model.row(child)?;
                let spaces = &src[first.start..first.start + first.leading];
                if let Some(n) = first.number {
                    format!("{spaces}{n}. ")
                } else {
                    src[first.start..first.marker_end()].to_owned()
                }
            } else {
                if folded && r.end <= line.end && model.has_children(item.owner) {
                    let last = model.row(model.after_branch(item.owner) - 1)?;
                    if r.start < line.end {
                        // Do not transfer a collapsed branch's children to the new sibling.
                        let suffix = &src[r.end..line.end];
                        let marker = next_marker(item, &src);
                        let inserted = format!("\n{marker}{suffix}");
                        let start = r.start;
                        let mut tx = EditTransaction::simple_text(
                            &self.snapshot,
                            TextEdit::delete(ByteOffset(start), ByteOffset(line.end)),
                            self.selection,
                            Selection::caret(ByteOffset(
                                last.end - (line.end - start) + marker.len() + 1,
                            )),
                            false,
                            "split collapsed item",
                        );
                        tx.edits
                            .push(TextEdit::insert(ByteOffset(last.end), inserted));
                        for obj in self
                            .snapshot
                            .objects
                            .iter()
                            .filter(|o| o.start.0 >= r.end && o.end.0 <= line.end)
                        {
                            let mut moved = obj.clone();
                            moved.start.0 = tx.selection_after.head.0 + (obj.start.0 - r.end);
                            moved.end.0 = tx.selection_after.head.0 + (obj.end.0 - r.end);
                            tx.object_ops.push(ObjectOp::Insert(moved));
                        }
                        return Some(self.commit_outline(tx, item));
                    }
                    r = last.end..last.end;
                }
                next_marker(item, &src)
            };
            format!("\n{prefix}")
        };
        let after = ByteOffset(caret.unwrap_or(r.start + text.len()));
        let tx = EditTransaction::simple_text(
            &self.snapshot,
            TextEdit::replace(ByteOffset(r.start), ByteOffset(r.end), text),
            self.selection,
            Selection::caret(after),
            false,
            "new outline line",
        );
        Some(self.commit_outline(tx, item))
    }

    /// Tab operates on whole branches, preserving relative nesting, selection
    /// direction and any attached objects. Non-list selections use plain Tab.
    pub(super) fn outline_indent(&mut self, src: &str, outdent: bool) -> Option<bool> {
        let model = Outline::new(src, &self.snapshot.objects);
        if let Some(changed) = self.indent_code_lines(&model, src, outdent) {
            return Some(changed);
        }
        let Some(range) = selected_branches(&model, src, self.selection) else {
            // A partial selection that crosses levels must not split an unselected subtree.
            let r = self.selection.ordered_usize();
            let a = model.at(src, r.start)?;
            let b = model.at(src, r.end)?;
            return (a.owner..=b.owner)
                .all(|i| model.row(i).is_some())
                .then_some(false);
        };
        let first = model.row(range.start)?;
        let delta = if outdent {
            if first.indent == 0 {
                return Some(false);
            }
            let parent = (0..range.start)
                .rev()
                .map_while(|i| model.row(i))
                .find(|r| r.indent < first.indent);
            let to = parent.map_or(first.indent.saturating_sub(self.tab_width), |p| p.indent);
            to as isize - first.indent as isize
        } else {
            let Some(previous) = model.previous_sibling(range.start) else {
                return Some(false);
            };
            // Match existing children, including lists pasted with tabs or 4 spaces.
            let first_child = model.after_text(previous);
            if first_child < range.start {
                (model.row(first_child)?.indent - first.indent) as isize
            } else {
                self.tab_width as isize
            }
        };
        Some(self.reindent(&model, src, range, delta))
    }

    fn reindent(&mut self, model: &Outline, src: &str, range: Range<usize>, delta: isize) -> bool {
        if delta == 0 {
            return false;
        }
        let Some(first) = model.row(range.start) else {
            return false;
        };
        // An empty placeholder follows the style of its new preceding sibling.
        // A populated branch keeps its own list type when it moves.
        let inherit = if range.len() == 1 && first.body == first.end && first.task.is_none() {
            let indent = first.indent.saturating_add_signed(delta);
            (0..range.start)
                .rev()
                .map_while(|i| model.row(i))
                .find(|r| !r.continued && r.indent <= indent)
                .filter(|r| r.indent == indent)
        } else {
            None
        };
        let mut edits = Vec::new();
        for i in range {
            let Some(row) = model.row(i) else {
                return false;
            };
            let Some(mut prefix) = shifted_indent(src, row, delta) else {
                return false;
            };
            let mut end = row.start + row.leading;
            if let Some(sibling) = inherit {
                end = row.marker_end();
                if let Some(n) = sibling.number {
                    prefix.push_str(&format!("{}. ", n.saturating_add(1)));
                } else {
                    prefix.push_str(&src[sibling.start + sibling.leading..sibling.marker_end()]);
                }
            }
            edits.push(TextEdit::replace(
                ByteOffset(row.start),
                ByteOffset(end),
                prefix,
            ));
        }
        self.change_prefixes(edits, "indent outline branch", Some(first))
    }

    fn change_prefixes(&mut self, edits: Vec<TextEdit>, label: &str, origin: Option<Row>) -> bool {
        let mut selection = self.selection;
        let start = selection.ordered_range().start;
        for edit in edits.iter().rev() {
            for p in [&mut selection.anchor, &mut selection.head] {
                let bias = if !self.selection.is_collapsed() && *p == start && start == edit.start {
                    AnchorBias::Left
                } else {
                    AnchorBias::Right
                };
                *p = relocate_offset(*p, bias, edit.start, edit.end, edit.replacement.len());
            }
        }
        let tx = EditTransaction {
            id: TransactionId::generate(),
            base_rev: self.snapshot.rev,
            base_content: Some(self.snapshot.content_id()),
            edits,
            object_ops: vec![],
            selection_before: self.selection,
            selection_after: selection,
            mergeable: false,
            label: label.into(),
        };
        if let Some(row) = origin {
            self.commit_outline(tx, row)
        } else {
            self.commit_transaction(tx)
        }
    }

    pub(crate) fn outline_task(&mut self, index: Option<usize>) -> bool {
        if self.ime_state.is_some() || self.child_active() {
            return false;
        }
        let src = self.snapshot.text_string();
        let model = Outline::new(&src, &self.snapshot.objects);
        let clicked = index.is_some();
        let Some(line) =
            index.map_or_else(|| model.at(&src, self.selection.head.0), |i| model.row(i))
        else {
            return false;
        };
        let Some(row) = model.row(line.owner) else {
            return false;
        };
        let next = match (row.task, clicked) {
            (None, _) | (Some(Task::Done), true) => "[ ] ",
            (Some(Task::Todo), false) => "[-] ",
            (Some(Task::Done), false) => "",
            _ => "[x] ",
        };
        self.change_prefixes(
            vec![TextEdit::replace(
                ByteOffset(row.marker_end()),
                ByteOffset(row.body),
                next,
            )],
            "cycle outline task",
            None,
        )
    }

    /// Cutting or deleting whole items removes exactly one adjoining newline.
    /// Keep the clipboard itself free of leading and trailing separators.
    pub(super) fn delete_selected_branches(&mut self) -> Option<bool> {
        if self.selection.is_collapsed() {
            return None;
        }
        let src = self.snapshot.text_string();
        let model = Outline::new(&src, &self.snapshot.objects);
        let (first, _) = model.whole_branches(&src, self.selection)?;
        let mut r = self.selection.ordered_usize();
        if r.end < src.len() {
            r.end += 1;
        } else {
            r.start = r.start.saturating_sub(1);
        }
        Some(self.commit_outline(
            EditTransaction::simple_text(
                &self.snapshot,
                TextEdit::delete(ByteOffset(r.start), ByteOffset(r.end)),
                self.selection,
                Selection::caret(ByteOffset(r.start)),
                false,
                "delete outline branches",
            ),
            model.row(first)?,
        ))
    }

    /// Clipboard text originating strictly within the same code body does
    /// not include the list padding of subsequent lines. Whole-item copies
    /// still preserve the complete source syntax.
    pub(super) fn copy_code_lines(&self, range: Range<usize>) -> Option<String> {
        let src = self.snapshot.text_string();
        let model = Outline::new(&src, &self.snapshot.objects);
        let first = model.at(&src, range.start)?;
        if first.code != Some(CodeLineRole::Body) || range.start < first.body {
            return None;
        }
        let mut copied = src[range.start..first.end.min(range.end)].to_owned();
        let mut i = src[..range.start].matches('\n').count();
        while model.row(i)?.end < range.end {
            i += 1;
            let line = model.row(i)?;
            if line.owner != first.owner
                || line.code != Some(CodeLineRole::Body)
                || range.end < line.body
            {
                return None;
            }
            copied.push('\n');
            copied.push_str(&src[line.body..line.end.min(range.end)]);
        }
        Some(copied)
    }

    /// Code is literal. Do not insert footnotes or interpret a leading dash
    /// as a new list branch. Reapply the receiving item's structural indent
    /// to each pasted line while preserving code-internal whitespace.
    pub(super) fn paste_code_lines(&mut self, text: &str) -> Option<bool> {
        let src = self.snapshot.text_string();
        let model = Outline::new(&src, &self.snapshot.objects);
        let range = self.selection.ordered_usize();
        let row = model.at(&src, range.start)?;
        if row.code != Some(CodeLineRole::Body) || range.start < row.body {
            return None;
        }
        let end = model.at(&src, range.end)?;
        if end.owner != row.owner || end.code != Some(CodeLineRole::Body) {
            return None;
        }
        let mut escaped = text.replace("\r\n", "\n");
        if row.body > row.start {
            escaped = escaped.replace('\n', &format!("\n{}", &src[row.start..row.body]));
        }
        Some(self.insert_text_plain(&escaped, "paste list code"))
    }

    /// A copied subtree replaces an empty bullet at its destination depth.
    /// Rebase each line separately, since tabs and spaces can differ in bytes.
    pub(super) fn paste_outline(
        &mut self,
        text: &str,
        objects: &[writer_core::InlineObject],
    ) -> Option<bool> {
        if !self.selection.is_collapsed() || text.contains('\r') && !objects.is_empty() {
            return None;
        }
        let text = text.strip_suffix('\n').unwrap_or(text);
        let normalized;
        let text = if text.contains('\r') {
            normalized = text.replace("\r\n", "\n");
            normalized.trim_end_matches('\r')
        } else {
            text
        };
        let copied = Outline::new(text, objects);
        let first = copied.row(0)?;
        let src = self.snapshot.text_string();
        let target = Outline::new(&src, &self.snapshot.objects).at(&src, self.selection.head.0)?;
        if target.continued || target.body != target.end || target.task.is_some() {
            return None;
        }
        let delta = target.indent as isize - first.indent as isize;
        let mut paste = String::new();
        let mut starts = Vec::new();
        for i in 0..copied.len() {
            let row = copied.row(i)?;
            if row.indent < first.indent {
                return None;
            }
            let lead = shifted_indent(text, row, delta)?;
            if i > 0 {
                paste.push('\n');
            }
            paste.push_str(&lead);
            starts.push((row.start + row.leading, target.start + paste.len()));
            paste.push_str(&text[row.start + row.leading..row.end]);
        }
        let caret = ByteOffset(target.start + paste.len());
        let mut tx = EditTransaction::simple_text(
            &self.snapshot,
            TextEdit::replace(ByteOffset(target.start), ByteOffset(target.end), paste),
            self.selection,
            Selection::caret(caret),
            false,
            "paste outline branches",
        );
        for mut object in objects.iter().cloned() {
            let i = starts.partition_point(|&(at, _)| at <= object.start.0);
            let &(old, new) = starts[..i].last()?;
            regenerate_object_ids(&mut object);
            object.start.0 = new + (object.start.0 - old);
            object.end.0 = new + (object.end.0 - old);
            tx.object_ops.push(ObjectOp::Insert(object));
        }
        Some(self.commit_outline(tx, target))
    }

    pub(super) fn outline_backspace(&mut self) -> Option<bool> {
        if !self.selection.is_collapsed() {
            return None;
        }
        let src = self.snapshot.text_string();
        let pos = self.selection.head.0;
        let model = Outline::new(&src, &self.snapshot.objects);
        let row = model.at(&src, pos)?;
        if pos != row.body {
            return None;
        }
        let start = if row.start > 0 && model.row(src[..pos].matches('\n').count() - 1).is_some() {
            row.start - 1
        } else if row.task.is_some() {
            row.marker_end()
        } else {
            row.start
        };
        Some(self.commit_deletion(EditTransaction::simple_text(
            &self.snapshot,
            TextEdit::delete(ByteOffset(start), ByteOffset(pos)),
            self.selection,
            Selection::caret(ByteOffset(start)),
            false,
            "join list item",
        )))
    }
}

fn continuation_prefix(src: &str, item: Row) -> String {
    format!(
        "{}{}",
        &src[item.start..item.start + item.leading],
        " ".repeat(item.content_column() - item.indent),
    )
}

fn next_marker(row: Row, src: &str) -> String {
    if let Some(n) = row.number {
        format!(
            "{}{}. ",
            &src[row.start..row.start + row.leading],
            n.saturating_add(1)
        )
    } else {
        src[row.start..row.marker_end()].to_owned()
    }
}

fn selected_branches(model: &Outline, src: &str, selection: Selection) -> Option<Range<usize>> {
    let range = selection.ordered_usize();
    let first = model.at(src, range.start)?;
    let mut last = range.end;
    if last > range.start && src.as_bytes()[last - 1] == b'\n' {
        last -= 1;
    }
    let last = model.at(src, last)?;
    // Select roots, not physical lines. When the selection ends inside
    // a sibling's first child, include that sibling's other children too.
    let mut end = model.after_branch(first.owner);
    while end <= last.owner {
        if model.row(end)?.indent != first.indent {
            return None;
        }
        end = model.after_branch(end);
    }
    Some(first.owner..end)
}

fn shifted_indent(src: &str, row: Row, delta: isize) -> Option<String> {
    let leading = &src[row.start..row.start + row.leading];
    let mut spaces = delta.unsigned_abs();
    // Flush-left snippets and blank lines need no structural reindent.
    if matches!(
        row.code,
        Some(CodeLineRole::Body | CodeLineRole::FenceClose)
    ) {
        if leading.is_empty() {
            return Some(String::new());
        }
        if delta < 0 {
            let columns = leading
                .bytes()
                .map(|b| if b == b'\t' { 2 } else { 1 })
                .sum::<usize>();
            spaces = spaces.min(columns);
        }
    }
    if delta > 0 {
        return Some(format!("{}{leading}", " ".repeat(spaces)));
    }
    let mut it = leading.as_bytes().iter();
    while spaces > 0 {
        let width = if *it.next()? == b'\t' { 2 } else { 1 };
        if width > spaces {
            return Some(format!(" {}", std::str::from_utf8(it.as_slice()).ok()?));
        }
        spaces -= width;
    }
    Some(std::str::from_utf8(it.as_slice()).ok()?.to_owned())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Placement {
    Before,
    After,
    Child,
}

impl EditorSession {
    /// Alt+Up/Down selects complete adjacent branches. Store a real source
    /// selection so clipboard, history and peer panes see the same range.
    pub(crate) fn select_branches(&mut self, model: &Outline, src: &str, down: bool) -> bool {
        let sel = self.selection;
        let (first, last, forward) = if let Some((first, last)) = model.whole_branches(src, sel) {
            let forward = sel.head > sel.anchor;
            if first != last && forward != down {
                if forward {
                    let Some(prev) = model.previous_sibling(last) else {
                        return false;
                    };
                    (first, prev, true)
                } else {
                    (model.after_branch(first), last, false)
                }
            } else if down {
                let after = model.after_branch(last);
                if !model
                    .row(after)
                    .is_some_and(|r| r.indent == model.row(first).unwrap().indent)
                {
                    return false;
                }
                (first, after, true)
            } else {
                let Some(prev) = model.previous_sibling(first) else {
                    return false;
                };
                (prev, last, false)
            }
        } else {
            let Some(item) = model.at(src, sel.head.0) else {
                return false;
            };
            (item.owner, item.owner, down)
        };
        let start = ByteOffset(model.row(first).unwrap().start);
        let end = ByteOffset(model.row(model.after_branch(last) - 1).unwrap().end);
        self.set_selection(if forward {
            Selection::range(start, end)
        } else {
            Selection::range(end, start)
        });
        true
    }

    pub(crate) fn move_sibling(&mut self, down: bool) -> bool {
        let src = self.snapshot.text_string();
        let model = Outline::new(&src, &self.snapshot.objects);
        let Some(range) = selected_branches(&model, &src, self.selection) else {
            return false;
        };
        let first = model.row(range.start).unwrap();
        let dest = if down {
            if !model
                .row(range.end)
                .is_some_and(|r| r.indent == first.indent)
            {
                return false;
            }
            model.after_branch(range.end)
        } else {
            let Some(prev) = model.previous_sibling(range.start) else {
                return false;
            };
            prev
        };
        self.move_rows(&model, &src, range, dest, 0)
    }

    pub(crate) fn drop_branch(
        &mut self,
        index: usize,
        target: usize,
        placement: Placement,
    ) -> bool {
        let src = self.snapshot.text_string();
        let model = Outline::new(&src, &self.snapshot.objects);
        let (Some(first), Some(to)) = (model.row(index), model.row(target)) else {
            return false;
        };
        let range = index..model.after_branch(index);
        if range.contains(&to.owner) || first.continued || to.continued {
            return false;
        }
        let dest = match placement {
            Placement::Before => target,
            Placement::After => model.after_branch(target),
            Placement::Child => model.after_text(target),
        };
        let indent = if placement == Placement::Child {
            model
                .row(dest)
                .filter(|r| r.indent > to.indent)
                .map_or(to.indent + self.tab_width, |r| r.indent)
        } else {
            to.indent
        };
        let delta = indent as isize - first.indent as isize;
        self.move_rows(&model, &src, range, dest, delta)
    }

    /// Exchange two complete runs of lines, leaving their separator in place.
    /// Only the moved branch changes indentation. Objects and selections follow
    /// their original lines in both panes, including undo and redo.
    fn move_rows(
        &mut self,
        model: &Outline,
        src: &str,
        range: Range<usize>,
        dest: usize,
        delta: isize,
    ) -> bool {
        if self.ime_state.is_some() || self.child_active() || self.read_only {
            return false;
        }
        if dest == range.start || dest == range.end {
            return self.reindent(model, src, range, delta);
        }
        let (a, b) = if dest < range.start {
            (dest..range.start, range.clone())
        } else if dest > range.end {
            (range.clone(), range.end..dest)
        } else {
            return false;
        };
        let section = |r: Range<usize>| -> Option<Range<usize>> {
            Some(model.row(r.start)?.start..model.row(r.end - 1)?.end)
        };
        let (Some(left), Some(right)) = (section(a), section(b)) else {
            return false;
        };
        let mut moved = String::new();
        for i in range.clone() {
            let Some(row) = model.row(i) else {
                return false;
            };
            let Some(lead) = shifted_indent(src, row, delta) else {
                return false;
            };
            if i != range.start {
                moved.push('\n');
            }
            moved.push_str(&lead);
            moved.push_str(&src[row.start + row.leading..row.end]);
        }
        let (new_left, new_right) = if dest < range.start {
            (moved, src[left.clone()].to_owned())
        } else {
            (src[right.clone()].to_owned(), moved)
        };
        let mut tx = EditTransaction {
            id: TransactionId::generate(),
            base_rev: self.snapshot.rev,
            base_content: Some(self.snapshot.content_id()),
            edits: vec![
                TextEdit::replace(ByteOffset(left.start), ByteOffset(left.end), new_left),
                TextEdit::replace(ByteOffset(right.start), ByteOffset(right.end), new_right),
            ],
            object_ops: vec![],
            selection_before: self.selection,
            selection_after: self.selection,
            mergeable: false,
            label: MOVE_BRANCH.into(),
        };
        let Some(movement) = BranchMove::from_tx(src, &tx) else {
            return false;
        };
        let after = movement.selection(self.selection);
        let mut ops = Vec::new();
        for obj in self
            .snapshot
            .objects
            .iter()
            .filter(|o| o.start.0 >= left.start && o.end.0 <= right.end)
        {
            let mut next = obj.clone();
            next.start = movement.map(obj.start);
            next.end = movement.map(obj.end);
            ops.push(ObjectOp::Insert(next));
        }
        tx.selection_after = after;
        tx.object_ops = ops;
        self.commit_outline(tx, model.row(range.start.min(dest)).unwrap())
    }
}

pub(super) const MOVE_BRANCH: &str = "move outline branch";

pub(super) struct BranchMove<'a> {
    first: usize,
    left: &'a str,
    right: &'a str,
    start: usize,
    second: usize,
    new_left: &'a str,
    new_right: &'a str,
    following: &'a [TextEdit],
}
impl<'a> BranchMove<'a> {
    pub(super) fn from_tx(src: &'a str, tx: &'a EditTransaction) -> Option<Self> {
        if !tx.label.ends_with(MOVE_BRANCH) {
            return None;
        }
        let [a, b, following @ ..] = tx.edits.as_slice() else {
            return None;
        };
        if a.end.0 + 1 != b.start.0 {
            return None;
        }
        let left = src.get(a.start.0..a.end.0)?;
        let right = src.get(b.start.0..b.end.0)?;
        if left.lines().count() != b.replacement.lines().count()
            || right.lines().count() != a.replacement.lines().count()
        {
            return None;
        }
        Some(Self {
            first: src[..a.start.0].matches('\n').count(),
            left,
            right,
            start: a.start.0,
            second: b.start.0,
            new_left: &a.replacement,
            new_right: &b.replacement,
            following,
        })
    }
    pub(super) fn rotate(&self, ids: &mut [u64]) {
        let a = self.left.split('\n').count();
        let b = self.right.split('\n').count();
        if let Some(range) = ids.get_mut(self.first..self.first + a + b) {
            range.rotate_left(a);
        }
    }
    fn map(&self, p: ByteOffset) -> ByteOffset {
        if p.0 < self.start {
            return p;
        }
        let last = self.second + self.right.len();
        let base = self.start + self.new_left.len() + 1;
        if p.0 > last {
            let p = self.following.iter().rev().fold(p, |pos, e| {
                relocate_offset(pos, AnchorBias::Right, e.start, e.end, e.replacement.len())
            });
            return ByteOffset(base + self.new_right.len() + p.0 - last);
        }
        let (offset, old, new, at) = if p.0 >= self.second {
            (p.0 - self.second, self.right, self.new_left, self.start)
        } else {
            (p.0 - self.start, self.left, self.new_right, base)
        };
        let mut old_start = 0;
        let mut new_start = at;
        for (before, after) in old.split('\n').zip(new.split('\n')) {
            if offset == old_start {
                return ByteOffset(new_start);
            }
            if offset <= old_start + before.len() {
                // Indentation and ordinal width can change, but not the body.
                return ByteOffset(
                    new_start
                        + after
                            .len()
                            .saturating_sub(old_start + before.len() - offset),
                );
            }
            old_start += before.len() + 1;
            new_start += after.len() + 1;
        }
        p
    }
    pub(super) fn selection(&self, sel: Selection) -> Selection {
        Selection {
            anchor: self.map(sel.anchor),
            head: self.map(sel.head),
            ..sel
        }
    }
}
