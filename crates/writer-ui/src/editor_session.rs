use crate::projection::{DocumentProjection, PreeditOverlay};
use gpui_kit::{
    Bounds, Context, EntityInputHandler, FocusHandle, Focusable, Pixels, Point, UTF16Selection,
    Window, base::text::editor_host::LeafGeometry, px,
};
use std::collections::HashMap;
use std::ops::Range;
use writer_core::{
    ByteOffset, EditTransaction, HistoryStack, ObjectId, ObjectKind, ObjectOp, Revision, Selection,
    SheetId, SheetSnapshot, SubDocument, TextEdit, Utf16Offset, apply_transaction, byte_to_utf16,
    clamp_to_grapheme_boundary, next_grapheme_boundary, prev_grapheme_boundary, utf16_to_byte,
};

/// Active IME composition state bound to `(sheet_id, focus_generation, base_rev)`.
#[derive(Debug, Clone)]
pub struct ImeSessionState {
    pub sheet_id: SheetId,
    pub focus_generation: u64,
    pub base_rev: Revision,
    pub original_selection: Selection,
    pub overlay: PreeditOverlay,
}

/// Recorded layout geometry for a specific `layout_generation`.
#[derive(Clone, Default)]
pub struct HitMap {
    pub generation: u64,
    pub width_px: f32,
    pub leaves: HashMap<u64, LeafGeometry>,
}

/// Footnote popover editing state (child focus, commits into the same sheet's undo stack).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveFootnotePopover {
    pub object_id: ObjectId,
    pub draft_body: String,
    pub return_selection: Selection,
}

/// Available element commands shown in the `/` slash picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlashCommandKind {
    Heading1,
    Heading2,
    CodeBlock,
    MathEquation,
    Image,
    Table,
    Footnote,
    BlockQuote,
    Divider,
    Toc,
    BulletList,
    OrderedList,
}

impl SlashCommandKind {
    pub const ALL: [Self; 12] = [
        Self::Heading1,
        Self::Heading2,
        Self::CodeBlock,
        Self::MathEquation,
        Self::Image,
        Self::Table,
        Self::Footnote,
        Self::BlockQuote,
        Self::Divider,
        Self::Toc,
        Self::BulletList,
        Self::OrderedList,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Heading1 => "Heading 1",
            Self::Heading2 => "Heading 2",
            Self::CodeBlock => "Code Block",
            Self::MathEquation => "Math Equation",
            Self::Image => "Image",
            Self::Table => "Table",
            Self::Footnote => "Footnote",
            Self::BlockQuote => "Blockquote",
            Self::Divider => "Divider",
            Self::Toc => "Table of Contents",
            Self::BulletList => "Bullet List",
            Self::OrderedList => "Numbered List",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Self::Heading1 => "# Title",
            Self::Heading2 => "## Section",
            Self::CodeBlock => "```lang",
            Self::MathEquation => "$$ LaTeX $$",
            Self::Image => "![alt](path)",
            Self::Table => "(tbl) 3×4",
            Self::Footnote => "(fn)",
            Self::BlockQuote => "> Quote",
            Self::Divider => "----",
            Self::Toc => "(toc)",
            Self::BulletList => "- Item",
            Self::OrderedList => "1. Item",
        }
    }
}

/// Active `/` slash command picker anchored at the byte offset of the typed `/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlashMenuState {
    pub trigger_byte: ByteOffset,
    pub selected_index: usize,
}

/// Active interactive Table editor popover state (O04).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveTableEditor {
    pub object_id: ObjectId,
    pub caption: String,
    pub rows: Vec<Vec<writer_core::TableCell>>,
    pub active_row: usize,
    pub active_col: usize,
    pub return_selection: Selection,
}

/// Core interactive GPUI entity for the writing editor.
pub struct EditorSession {
    pub snapshot: SheetSnapshot,
    pub history: HistoryStack,
    pub selection: Selection,
    pub focus_handle: FocusHandle,
    pub focus_generation: u64,
    pub layout_generation: u64,
    pub hit_map: HitMap,
    pub desired_x_px: Option<f32>,
    pub ime_state: Option<ImeSessionState>,
    pub active_footnote: Option<ActiveFootnotePopover>,
    pub active_table: Option<ActiveTableEditor>,
    pub slash_menu: Option<SlashMenuState>,
    pub last_tx: Option<EditTransaction>,
}

impl EditorSession {
    pub fn new(snapshot: SheetSnapshot, cx: &mut Context<Self>) -> Self {
        Self {
            snapshot,
            history: HistoryStack::new(),
            selection: Selection::caret(ByteOffset::ZERO),
            focus_handle: cx.focus_handle(),
            focus_generation: 1,
            layout_generation: 0,
            hit_map: HitMap::default(),
            desired_x_px: None,
            ime_state: None,
            active_footnote: None,
            active_table: None,
            slash_menu: None,
            last_tx: None,
        }
    }

    pub fn projection(&self) -> DocumentProjection {
        let overlay = self.ime_state.as_ref().map(|s| &s.overlay);
        DocumentProjection::build(&self.snapshot, overlay)
    }

    pub fn set_selection(&mut self, sel: Selection) {
        let text = self.snapshot.text_string();
        let anchor = ByteOffset(clamp_to_grapheme_boundary(&text, sel.anchor.0));
        let head = ByteOffset(clamp_to_grapheme_boundary(&text, sel.head.0));
        self.selection = Selection {
            anchor,
            head,
            affinity: sel.affinity,
        };
        self.desired_x_px = None;
        self.slash_menu = None;
    }

    pub fn dismiss_slash_menu(&mut self) {
        self.slash_menu = None;
    }

    pub fn move_slash_selection(&mut self, delta: isize) {
        if let Some(menu) = &mut self.slash_menu {
            let len = SlashCommandKind::ALL.len() as isize;
            menu.selected_index = (menu.selected_index as isize + delta).rem_euclid(len) as usize;
        }
    }

    /// Execute the chosen `/` command by atomically replacing the trigger `/` with the element.
    pub fn apply_slash_command(&mut self, kind: SlashCommandKind) -> bool {
        let Some(menu) = self.slash_menu.take() else {
            return false;
        };
        let src = self.snapshot.text_string();
        let slash_start = menu.trigger_byte.0;
        let slash_end = slash_start + 1;
        if slash_end > src.len() || &src[slash_start..slash_end] != "/" {
            return false;
        }
        let s = ByteOffset(slash_start);
        let e = ByteOffset(slash_end);

        match kind {
            SlashCommandKind::Footnote => {
                let obj_id = ObjectId::generate();
                let fn_end = ByteOffset(slash_start + 4);
                let obj = writer_core::InlineObject {
                    id: obj_id.clone(),
                    start: s,
                    end: fn_end,
                    kind: ObjectKind::Footnote {
                        body: SubDocument::new(""),
                    },
                };
                let tx = EditTransaction {
                    id: writer_core::TransactionId::generate(),
                    base_rev: self.snapshot.rev,
                    edits: vec![TextEdit::replace(s, e, "(fn)")],
                    object_ops: vec![ObjectOp::Insert(obj)],
                    selection_before: self.selection,
                    selection_after: Selection::caret(fn_end),
                    mergeable: false,
                    label: "slash footnote".into(),
                };
                if self.commit_transaction(tx) {
                    self.open_footnote(&obj_id);
                    true
                } else {
                    false
                }
            }
            SlashCommandKind::Table => {
                let obj_id = ObjectId::generate();
                let tbl_end = ByteOffset(slash_start + 5);
                let obj = writer_core::InlineObject::default_table(obj_id.clone(), s, tbl_end);
                let tx = EditTransaction {
                    id: writer_core::TransactionId::generate(),
                    base_rev: self.snapshot.rev,
                    edits: vec![TextEdit::replace(s, e, "(tbl)")],
                    object_ops: vec![ObjectOp::Insert(obj)],
                    selection_before: self.selection,
                    selection_after: Selection::caret(tbl_end),
                    mergeable: false,
                    label: "slash table".into(),
                };
                if self.commit_transaction(tx) {
                    self.open_table(&obj_id);
                    true
                } else {
                    false
                }
            }
            _ => {
                let (replacement, caret_rel) = match kind {
                    SlashCommandKind::Heading1 => ("# ", 2),
                    SlashCommandKind::Heading2 => ("## ", 3),
                    SlashCommandKind::CodeBlock => ("```rust\n\n```", 7),
                    SlashCommandKind::MathEquation => ("$$$$", 2),
                    SlashCommandKind::Image => ("![](path/to/image.png)", 4),
                    SlashCommandKind::BlockQuote => ("> ", 2),
                    SlashCommandKind::Divider => ("----\n", 5),
                    SlashCommandKind::Toc => ("(toc)\n", 6),
                    SlashCommandKind::BulletList => ("- ", 2),
                    SlashCommandKind::OrderedList => ("1. ", 3),
                    SlashCommandKind::Footnote | SlashCommandKind::Table => unreachable!(),
                };
                let caret_after = ByteOffset(slash_start + caret_rel);
                let tx = EditTransaction::simple_text(
                    self.snapshot.rev,
                    TextEdit::replace(s, e, replacement),
                    self.selection,
                    Selection::caret(caret_after),
                    false,
                    format!("slash {}", kind.label()),
                );
                self.commit_transaction(tx)
            }
        }
    }

    /// Return the window-space pixel anchor for the active `/` menu (just below the `/` character).
    pub fn slash_menu_anchor_point(&self) -> Option<Point<Pixels>> {
        let menu = self.slash_menu.as_ref()?;
        let proj = self.projection();
        let (blk_idx, disp_idx) = proj.source_to_display(menu.trigger_byte);
        let block = proj.blocks.get(blk_idx)?;
        let geom = self.hit_map.leaves.get(&block.leaf_key)?;
        let pt = geom.position_for_index(disp_idx.min(geom.len()));
        Some(Point::new(pt.x, pt.y + geom.line_height() + px(4.0)))
    }

    pub fn update_hit_map(&mut self, width_px: f32, leaves: HashMap<u64, LeafGeometry>) {
        self.layout_generation += 1;
        self.hit_map = HitMap {
            generation: self.layout_generation,
            width_px,
            leaves,
        };
    }

    /// Hit-test a window point ONLY if `expected_generation` matches the current `hit_map.generation`.
    /// Stale layout generations are rejected (T04 invariant).
    pub fn hit_test(
        &self,
        expected_generation: u64,
        point: Point<Pixels>,
    ) -> Option<(ByteOffset, Option<ObjectId>)> {
        if expected_generation != self.hit_map.generation {
            return None;
        }
        let proj = self.projection();
        for block in &proj.blocks {
            if let Some(geom) = self.hit_map.leaves.get(&block.leaf_key) {
                let bounds = geom.bounds();
                if point.y >= bounds.origin.y && point.y <= bounds.origin.y + bounds.size.height {
                    let display_idx = geom.index_for_position(point);
                    let src = proj.display_to_source(block.block_index, display_idx);
                    let obj = proj.object_at_display(block.block_index, display_idx);
                    return Some((src, obj));
                }
            }
        }
        // Fallback for drag points above, below, or in gaps between paragraphs:
        // pick the vertically nearest rendered paragraph so drag-selection stays smooth.
        let mut nearest: Option<(f32, usize, &LeafGeometry)> = None;
        for block in &proj.blocks {
            if let Some(geom) = self.hit_map.leaves.get(&block.leaf_key) {
                let bounds = geom.bounds();
                let top = f32::from(bounds.origin.y);
                let bottom = f32::from(bounds.origin.y + bounds.size.height);
                let py = f32::from(point.y);
                let dist = if py < top {
                    top - py
                } else if py > bottom {
                    py - bottom
                } else {
                    0.0
                };
                if nearest.is_none_or(|(best, _, _)| dist < best) {
                    nearest = Some((dist, block.block_index, geom));
                }
            }
        }
        if let Some((_, block_idx, geom)) = nearest {
            let bounds = geom.bounds();
            let clamped_y = if point.y < bounds.origin.y {
                bounds.origin.y + px(1.0)
            } else if point.y > bounds.origin.y + bounds.size.height {
                bounds.origin.y + bounds.size.height - px(1.0)
            } else {
                point.y
            };
            let clamped_pt = Point::new(point.x, clamped_y);
            let display_idx = geom.index_for_position(clamped_pt);
            let src = proj.display_to_source(block_idx, display_idx);
            let obj = proj.object_at_display(block_idx, display_idx);
            return Some((src, obj));
        }
        None
    }

    /// Move caret left by one grapheme or jump across an inline object atomically.
    /// When a selection is active and `extend_selection` is false, collapses caret to selection start.
    pub fn move_left(&mut self, extend_selection: bool) {
        self.desired_x_px = None;
        if !extend_selection && !self.selection.is_collapsed() {
            let start = self.selection.ordered_range().start;
            self.selection = Selection::caret(start);
            return;
        }
        let text = self.snapshot.text_string();
        let mut target = prev_grapheme_boundary(&text, self.selection.head.0);
        // Never land inside an inline object.
        if let Some(obj) = self.snapshot.object_at_offset(ByteOffset(target)) {
            target = obj.start.0;
        }
        if extend_selection {
            self.selection.head = ByteOffset(target);
        } else {
            self.selection = Selection::caret(ByteOffset(target));
        }
    }

    /// Move caret right by one grapheme or jump across an inline object atomically.
    /// When a selection is active and `extend_selection` is false, collapses caret to selection end.
    pub fn move_right(&mut self, extend_selection: bool) {
        self.desired_x_px = None;
        if !extend_selection && !self.selection.is_collapsed() {
            let end = self.selection.ordered_range().end;
            self.selection = Selection::caret(end);
            return;
        }
        let text = self.snapshot.text_string();
        let mut target = next_grapheme_boundary(&text, self.selection.head.0);
        if let Some(obj) = self.snapshot.object_at_offset(ByteOffset(target)) {
            target = obj.end.0;
        }
        if extend_selection {
            self.selection.head = ByteOffset(target);
        } else {
            self.selection = Selection::caret(ByteOffset(target));
        }
    }

    /// Backspace one grapheme or an entire inline object atomically (T03).
    pub fn backspace(&mut self) -> bool {
        if self.ime_state.is_some() {
            return false;
        }
        let (start, end) = if !self.selection.is_collapsed() {
            let r = self.selection.ordered_range();
            (r.start, r.end)
        } else {
            if self.selection.head.0 == 0 {
                return false;
            }
            // If caret is immediately after an object, delete the entire object atomically.
            if let Some(obj) = self
                .snapshot
                .objects
                .iter()
                .find(|o| o.end == self.selection.head)
            {
                (obj.start, obj.end)
            } else {
                let text = self.snapshot.text_string();
                let prev = prev_grapheme_boundary(&text, self.selection.head.0);
                (ByteOffset(prev), self.selection.head)
            }
        };

        let tx = EditTransaction::simple_text(
            self.snapshot.rev,
            TextEdit::delete(start, end),
            self.selection,
            Selection::caret(start),
            false,
            "backspace",
        );
        self.commit_transaction(tx)
    }

    /// Delete one grapheme or inline object forward of the caret (`Delete` key).
    pub fn delete_forward(&mut self) -> bool {
        if self.ime_state.is_some() {
            return false;
        }
        let len = self.snapshot.len_bytes();
        let (start, end) = if !self.selection.is_collapsed() {
            let r = self.selection.ordered_range();
            (r.start, r.end)
        } else {
            if self.selection.head.0 >= len {
                return false;
            }
            if let Some(obj) = self
                .snapshot
                .objects
                .iter()
                .find(|o| o.start == self.selection.head)
            {
                (obj.start, obj.end)
            } else {
                let text = self.snapshot.text_string();
                let next = next_grapheme_boundary(&text, self.selection.head.0);
                (self.selection.head, ByteOffset(next))
            }
        };
        let tx = EditTransaction::simple_text(
            self.snapshot.rev,
            TextEdit::delete(start, end),
            self.selection,
            Selection::caret(start),
            false,
            "delete forward",
        );
        self.commit_transaction(tx)
    }

    /// Return the currently selected plain text (empty if caret collapsed).
    pub fn selected_text(&self) -> String {
        if self.selection.is_collapsed() {
            return String::new();
        }
        let src = self.snapshot.text_string();
        let r = self.selection.ordered_usize();
        src[r].to_string()
    }

    /// Insert one or more dragged image paths at a specific block index (`block_index == blocks.len()`
    /// appends at the end of the document; otherwise inserts right before that block's line, or
    /// replaces an empty target line cleanly). Moves caret after the inserted image line(s) so they
    /// render immediately in Preview mode.
    pub fn insert_images_at_block(
        &mut self,
        block_index: usize,
        paths: &[std::path::PathBuf],
    ) -> bool {
        if self.ime_state.is_some() {
            self.cancel_ime_composition();
        }
        let md_lines: Vec<String> = paths
            .iter()
            .filter(|p| crate::preview::is_image_path(p))
            .map(|p| crate::preview::format_markdown_image_for_path(p))
            .collect();
        if md_lines.is_empty() {
            return false;
        }
        let payload = md_lines.join("\n");
        let proj = self.projection();
        let src = self.snapshot.text_string();

        let (edit, caret_after) = if block_index >= proj.blocks.len() {
            // Insert at the end of the document on a new line
            let end = src.len();
            if src.is_empty() {
                let text = format!("{payload}\n");
                let after = text.len();
                (TextEdit::insert(ByteOffset(end), text), ByteOffset(after))
            } else if src.ends_with('\n') {
                let text = format!("{payload}\n");
                let after = end + text.len();
                (TextEdit::insert(ByteOffset(end), text), ByteOffset(after))
            } else {
                let text = format!("\n{payload}\n");
                let after = end + text.len();
                (TextEdit::insert(ByteOffset(end), text), ByteOffset(after))
            }
        } else {
            let blk = &proj.blocks[block_index];
            let line_start = blk.source_range.start;
            let line_end = blk.source_range.end;
            let is_empty_line = src[line_start..line_end].trim().is_empty();
            if is_empty_line {
                // Replace the empty line and place caret on a trailing line so preview activates
                let has_next_line = line_end < src.len();
                if has_next_line {
                    let after = line_start + payload.len() + 1;
                    (
                        TextEdit::replace(ByteOffset(line_start), ByteOffset(line_end), payload),
                        ByteOffset(after),
                    )
                } else {
                    let text = format!("{payload}\n");
                    let after = line_start + text.len();
                    (
                        TextEdit::replace(ByteOffset(line_start), ByteOffset(line_end), text),
                        ByteOffset(after),
                    )
                }
            } else {
                // Insert above `block_index`; place caret on the original block line so the new image previews
                let text = format!("{payload}\n");
                let after = line_start + text.len();
                (
                    TextEdit::insert(ByteOffset(line_start), text),
                    ByteOffset(after),
                )
            }
        };

        let tx = EditTransaction::simple_text(
            self.snapshot.rev,
            edit,
            self.selection,
            Selection::caret(caret_after),
            false,
            "drop image",
        );
        self.commit_transaction(tx)
    }

    /// Resolve a window-space drop position `point` to a target block insertion index
    /// (`0..=blocks.len()`, where `i` means "before block `i`" and `blocks.len()` means "at end").
    pub fn drop_target_block_for_point(&self, point: Point<Pixels>) -> usize {
        let proj = self.projection();
        let py = f32::from(point.y);
        let mut last_seen: Option<usize> = None;
        for block in &proj.blocks {
            if let Some(geom) = self.hit_map.leaves.get(&block.leaf_key) {
                let bounds = geom.bounds();
                let top = f32::from(bounds.origin.y);
                let mid = top + f32::from(bounds.size.height) * 0.5;
                if py < mid {
                    return block.block_index;
                }
                last_seen = Some(block.block_index);
            }
        }
        last_seen.map_or(proj.blocks.len(), |i| (i + 1).min(proj.blocks.len()))
    }

    /// Replace current selection with `text` (used by clipboard Paste).
    pub fn insert_text_plain(&mut self, text: &str, label: &str) -> bool {
        if self.ime_state.is_some() {
            self.cancel_ime_composition();
        }
        let normalized = text.replace("\r\n", "\n");
        let r = self.selection.ordered_range();
        let after = ByteOffset(r.start.0 + normalized.len());
        let tx = EditTransaction::simple_text(
            self.snapshot.rev,
            TextEdit::replace(r.start, r.end, normalized),
            self.selection,
            Selection::caret(after),
            false,
            label,
        );
        self.commit_transaction(tx)
    }

    /// Cut current selection and return the cut text.
    pub fn cut_selection(&mut self) -> Option<String> {
        if self.selection.is_collapsed() {
            return None;
        }
        let text = self.selected_text();
        let r = self.selection.ordered_range();
        let tx = EditTransaction::simple_text(
            self.snapshot.rev,
            TextEdit::delete(r.start, r.end),
            self.selection,
            Selection::caret(r.start),
            false,
            "cut",
        );
        if self.commit_transaction(tx) {
            Some(text)
        } else {
            None
        }
    }

    /// Move caret to start or end of current paragraph (`Home` / `End`).
    pub fn move_line_boundary(&mut self, to_end: bool, extend_selection: bool) {
        let src = self.snapshot.text_string();
        let pos = self.selection.head.0;
        let target = if to_end {
            src[pos..].find('\n').map_or(src.len(), |rel| pos + rel)
        } else {
            src[..pos].rfind('\n').map_or(0, |idx| idx + 1)
        };
        if extend_selection {
            self.selection.head = ByteOffset(target);
        } else {
            self.selection = Selection::caret(ByteOffset(target));
        }
    }

    /// Move caret by word (`Ctrl+Left` / `Ctrl+Right`).
    pub fn move_word(&mut self, forward: bool, extend_selection: bool) {
        let src = self.snapshot.text_string();
        let mut pos = self.selection.head.0;
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        if forward {
            while pos < src.len() {
                let ch = src[pos..].chars().next().unwrap();
                if is_word(ch) {
                    break;
                }
                pos = next_grapheme_boundary(&src, pos);
            }
            while pos < src.len() {
                let ch = src[pos..].chars().next().unwrap();
                if !is_word(ch) {
                    break;
                }
                pos = next_grapheme_boundary(&src, pos);
            }
        } else {
            while pos > 0 {
                let prev = prev_grapheme_boundary(&src, pos);
                let ch = src[prev..pos].chars().next().unwrap();
                pos = prev;
                if is_word(ch) {
                    break;
                }
            }
            while pos > 0 {
                let prev = prev_grapheme_boundary(&src, pos);
                let ch = src[prev..pos].chars().next().unwrap();
                if !is_word(ch) {
                    break;
                }
                pos = prev;
            }
        }
        if let Some(obj) = self.snapshot.object_at_offset(ByteOffset(pos)) {
            pos = if forward { obj.end.0 } else { obj.start.0 };
        }
        if extend_selection {
            self.selection.head = ByteOffset(pos);
        } else {
            self.selection = Selection::caret(ByteOffset(pos));
        }
    }

    /// Select the word surrounding `offset` (double-click).
    pub fn select_word_at(&mut self, offset: ByteOffset) {
        let src = self.snapshot.text_string();
        let pos = clamp_to_grapheme_boundary(&src, offset.0);
        if let Some(obj) = self.snapshot.object_at_offset(ByteOffset(pos)) {
            self.selection = Selection::range(obj.start, obj.end);
            return;
        }
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        let mut start = pos;
        while start > 0 {
            let prev = prev_grapheme_boundary(&src, start);
            let ch = src[prev..start].chars().next().unwrap();
            if !is_word(ch) {
                break;
            }
            start = prev;
        }
        let mut end = pos;
        while end < src.len() {
            let ch = src[end..].chars().next().unwrap();
            if !is_word(ch) {
                break;
            }
            end = next_grapheme_boundary(&src, end);
        }
        if start == end && end < src.len() {
            end = next_grapheme_boundary(&src, end);
        }
        self.selection = Selection::range(ByteOffset(start), ByteOffset(end));
    }

    /// Select the entire paragraph containing `offset` (triple-click).
    pub fn select_paragraph_at(&mut self, offset: ByteOffset) {
        let src = self.snapshot.text_string();
        let pos = offset.0.min(src.len());
        let start = src[..pos].rfind('\n').map_or(0, |i| i + 1);
        let end = src[pos..].find('\n').map_or(src.len(), |r| pos + r);
        self.selection = Selection::range(ByteOffset(start), ByteOffset(end));
    }

    /// Smart Enter:
    /// - Inside a fenced `CodeBlock` body: IDE-style syntax-aware 2-space auto-indent (increases
    ///   indent after `{`, `(`, `[`, `:` (Python/YAML), `=>`, `->`; splits `{|}` into two lines
    ///   with closing delimiter aligned on the line below).
    /// - Outside code blocks: continues unordered (`- `, `* `) and ordered (`1. `) lists
    ///   automatically, or clears an empty list item; otherwise inserts a plain `\n`.
    pub fn insert_newline(&mut self) -> bool {
        if self.ime_state.is_some() {
            return false;
        }
        let r = self.selection.ordered_range();
        let src = self.snapshot.text_string();
        let line_start = src[..r.start.0].rfind('\n').map_or(0, |i| i + 1);
        let line_end = src[r.end.0..].find('\n').map_or(src.len(), |i| r.end.0 + i);
        let line_prefix = &src[line_start..r.start.0];
        let line_suffix = &src[r.end.0..line_end];

        // IDE-style syntax-aware auto-indent inside fenced CodeBlocks
        if let Some(code_lang) = self.code_block_language_at(r.start.0) {
            let base_indent_len = line_prefix
                .bytes()
                .take_while(|&b| b == b' ' || b == b'\t')
                .count();
            let base_indent = &line_prefix[..base_indent_len];
            let trimmed_before = line_prefix.trim_end();
            let trimmed_after = line_suffix.trim_start();

            let opens_block = code_line_opens_indent(trimmed_before, &code_lang);
            let between_pair = matches!(
                (trimmed_before.chars().last(), trimmed_after.chars().next()),
                (Some('{'), Some('}')) | (Some('('), Some(')')) | (Some('['), Some(']'))
            );

            let (insert_text, caret_offset) = if between_pair {
                // Split `{|}` -> `{\n  |\n}` with caret on the indented middle line
                let text = format!("\n{base_indent}  \n{base_indent}");
                let caret = r.start.0 + 1 + base_indent.len() + 2;
                (text, caret)
            } else if opens_block {
                let text = format!("\n{base_indent}  ");
                let caret = r.start.0 + text.len();
                (text, caret)
            } else {
                let text = format!("\n{base_indent}");
                let caret = r.start.0 + text.len();
                (text, caret)
            };

            let tx = EditTransaction::simple_text(
                self.snapshot.rev,
                TextEdit::replace(r.start, r.end, insert_text),
                self.selection,
                Selection::caret(ByteOffset(caret_offset)),
                false,
                "code newline auto-indent",
            );
            return self.commit_transaction(tx);
        }

        let indent_len = line_prefix
            .bytes()
            .take_while(|&b| b == b' ' || b == b'\t')
            .count();
        let indent = &line_prefix[..indent_len];
        let rest = &line_prefix[indent_len..];

        let continuation = if rest == "- " || rest == "* " {
            // Empty list item -> exit list
            let tx = EditTransaction::simple_text(
                self.snapshot.rev,
                TextEdit::delete(ByteOffset(line_start), r.end),
                self.selection,
                Selection::caret(ByteOffset(line_start)),
                false,
                "exit list",
            );
            return self.commit_transaction(tx);
        } else if let Some(marker) = rest
            .strip_prefix("- ")
            .map(|_| "- ")
            .or_else(|| rest.strip_prefix("* ").map(|_| "* "))
        {
            format!("\n{indent}{marker}")
        } else {
            let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
            if digits > 0 && rest[digits..].starts_with(". ") {
                if rest.len() == digits + 2 {
                    let tx = EditTransaction::simple_text(
                        self.snapshot.rev,
                        TextEdit::delete(ByteOffset(line_start), r.end),
                        self.selection,
                        Selection::caret(ByteOffset(line_start)),
                        false,
                        "exit ordered list",
                    );
                    return self.commit_transaction(tx);
                }
                if let Ok(num) = rest[..digits].parse::<u32>() {
                    format!("\n{indent}{}. ", num + 1)
                } else {
                    "\n".to_string()
                }
            } else {
                "\n".to_string()
            }
        };

        let after = ByteOffset(r.start.0 + continuation.len());
        let tx = EditTransaction::simple_text(
            self.snapshot.rev,
            TextEdit::replace(r.start, r.end, continuation),
            self.selection,
            Selection::caret(after),
            false,
            "insert newline",
        );
        self.commit_transaction(tx)
    }

    /// Indent or outdent the current line (`Tab` / `Shift+Tab`).
    /// For list items, enforces the hierarchy invariant that a list item may be indented
    /// at most one level (2 columns) deeper than the list item immediately above it
    /// (and a first list item cannot be indented below level 0).
    pub fn indent_current_line(&mut self, outdent: bool) -> bool {
        if self.ime_state.is_some() {
            return false;
        }
        let src = self.snapshot.text_string();
        let ordered = self.selection.ordered_range();

        // Multi-line selection: indent or outdent every line intersecting the selection (E07)
        if !self.selection.is_collapsed() && src[ordered.start.0..ordered.end.0].contains('\n') {
            let first_line_start = src[..ordered.start.0].rfind('\n').map_or(0, |i| i + 1);
            let mut edits = Vec::new();
            let mut cursor = first_line_start;
            let mut total_delta: isize = 0;
            while cursor < ordered.end.0 {
                if outdent {
                    let remove_len = if src[cursor..].starts_with("  ") {
                        2
                    } else if src[cursor..].starts_with('\t') || src[cursor..].starts_with(' ') {
                        1
                    } else {
                        0
                    };
                    if remove_len > 0 {
                        edits.push(TextEdit::delete(
                            ByteOffset(cursor),
                            ByteOffset(cursor + remove_len),
                        ));
                        total_delta -= remove_len as isize;
                    }
                } else {
                    edits.push(TextEdit::insert(ByteOffset(cursor), "  "));
                    total_delta += 2;
                }
                match src[cursor..].find('\n') {
                    Some(rel) => cursor += rel + 1,
                    None => break,
                }
            }
            if edits.is_empty() {
                return false;
            }
            let new_end =
                (ordered.end.0 as isize + total_delta).max(first_line_start as isize) as usize;
            let tx = EditTransaction {
                id: writer_core::TransactionId::generate(),
                base_rev: self.snapshot.rev,
                edits,
                object_ops: Vec::new(),
                selection_before: self.selection,
                selection_after: Selection::range(
                    ByteOffset(first_line_start),
                    ByteOffset(new_end),
                ),
                mergeable: false,
                label: if outdent {
                    "outdent selection".to_string()
                } else {
                    "indent selection".to_string()
                },
            };
            return self.commit_transaction(tx);
        }

        let pos = self.selection.head.0.min(src.len());
        let line_start = src[..pos].rfind('\n').map_or(0, |i| i + 1);
        let line_end = src[pos..].find('\n').map_or(src.len(), |r| pos + r);
        let cur_line = &src[line_start..line_end];

        if outdent {
            let remove_len = if src[line_start..].starts_with("  ") {
                2
            } else if src[line_start..].starts_with('\t') || src[line_start..].starts_with(' ') {
                1
            } else {
                0
            };
            if remove_len == 0 {
                return false;
            }
            let new_head = pos.saturating_sub(remove_len).max(line_start);
            let tx = EditTransaction::simple_text(
                self.snapshot.rev,
                TextEdit::delete(ByteOffset(line_start), ByteOffset(line_start + remove_len)),
                self.selection,
                Selection::caret(ByteOffset(new_head)),
                false,
                "outdent line",
            );
            self.commit_transaction(tx)
        } else {
            // Enforce max +1 level relative to previous list item when indenting a list item
            if let Some(cur_indent_cols) = list_line_indent_cols(cur_line) {
                let prev_indent_cols = if line_start == 0 {
                    None
                } else {
                    let prev_end = line_start - 1;
                    let prev_start = src[..prev_end].rfind('\n').map_or(0, |i| i + 1);
                    list_line_indent_cols(&src[prev_start..prev_end])
                };
                let max_allowed_cols = match prev_indent_cols {
                    Some(prev) => prev + 2,
                    None => 0,
                };
                if cur_indent_cols + 2 > max_allowed_cols {
                    return false;
                }
            }

            let tx = EditTransaction::simple_text(
                self.snapshot.rev,
                TextEdit::insert(ByteOffset(line_start), "  "),
                self.selection,
                Selection::caret(ByteOffset(pos + 2)),
                false,
                "indent line",
            );
            self.commit_transaction(tx)
        }
    }

    /// Wrap/toggle the current selection with Markdown XL delimiters (e.g. `**` or `_`).
    /// Preserves all existing inline objects inside the selection by inserting/removing delimiters
    /// at the selection boundaries instead of replacing the selected slice (B04 / E06).
    pub fn toggle_inline_wrapper(&mut self, prefix: &str, suffix: &str, label: &str) -> bool {
        if self.ime_state.is_some() {
            return false;
        }
        let r = self.selection.ordered_range();
        let src = self.snapshot.text_string();
        let selected = &src[r.start.0..r.end.0];

        // Collapsed caret: insert `prefix + suffix` and place caret between delimiters (E06)
        if r.start == r.end {
            let pair = format!("{prefix}{suffix}");
            let caret_mid = ByteOffset(r.start.0 + prefix.len());
            let tx = EditTransaction::simple_text(
                self.snapshot.rev,
                TextEdit::insert(r.start, pair),
                self.selection,
                Selection::caret(caret_mid),
                false,
                label,
            );
            return self.commit_transaction(tx);
        }

        // Unwrap if selection is already wrapped with `prefix`..`suffix` (preserving inner objects!)
        let min_wrapped = prefix.len() + suffix.len();
        if selected.len() >= min_wrapped
            && selected.starts_with(prefix)
            && selected.ends_with(suffix)
        {
            let prefix_end = ByteOffset(r.start.0 + prefix.len());
            let suffix_start = ByteOffset(r.end.0 - suffix.len());
            let new_end = ByteOffset(r.end.0 - min_wrapped);
            let tx = EditTransaction {
                id: writer_core::TransactionId::generate(),
                base_rev: self.snapshot.rev,
                edits: vec![
                    TextEdit::delete(r.start, prefix_end),
                    TextEdit::delete(suffix_start, r.end),
                ],
                object_ops: Vec::new(),
                selection_before: self.selection,
                selection_after: Selection::range(r.start, new_end),
                mergeable: false,
                label: label.to_string(),
            };
            return self.commit_transaction(tx);
        }

        // Wrap by inserting `prefix` before `r.start` and `suffix` after `r.end`:
        // zero bytes inside `[r.start, r.end)` are deleted, so all inline objects (footnotes,
        // tables, images, links) are relocated intact with zero data loss!
        let new_end = ByteOffset(r.end.0 + prefix.len() + suffix.len());
        let tx = EditTransaction {
            id: writer_core::TransactionId::generate(),
            base_rev: self.snapshot.rev,
            edits: vec![
                TextEdit::insert(r.start, prefix),
                TextEdit::insert(r.end, suffix),
            ],
            object_ops: Vec::new(),
            selection_before: self.selection,
            selection_after: Selection::range(r.start, new_end),
            mergeable: false,
            label: label.to_string(),
        };
        self.commit_transaction(tx)
    }

    /// Toggle a Markdown block-level prefix (e.g. `"## "`, `"> "`, `"- "`) at the start of
    /// the current line without replacing selected text or destroying inline objects (B04 / E06).
    pub fn toggle_line_prefix(&mut self, prefix: &str, label: &str) -> bool {
        if self.ime_state.is_some() {
            return false;
        }
        let src = self.snapshot.text_string();
        let pos = self.selection.head.0.min(src.len());
        let line_start = src[..pos].rfind('\n').map_or(0, |i| i + 1);
        let line_rest = &src[line_start..];
        if line_rest.starts_with(prefix) {
            let new_pos = pos.saturating_sub(prefix.len()).max(line_start);
            let tx = EditTransaction::simple_text(
                self.snapshot.rev,
                TextEdit::delete(
                    ByteOffset(line_start),
                    ByteOffset(line_start + prefix.len()),
                ),
                self.selection,
                Selection::caret(ByteOffset(new_pos)),
                false,
                label,
            );
            self.commit_transaction(tx)
        } else {
            let tx = EditTransaction::simple_text(
                self.snapshot.rev,
                TextEdit::insert(ByteOffset(line_start), prefix),
                self.selection,
                Selection::caret(ByteOffset(pos + prefix.len())),
                false,
                label,
            );
            self.commit_transaction(tx)
        }
    }

    /// Insert a new footnote `(fn)` at caret and immediately open its popover.
    pub fn insert_footnote(&mut self) -> bool {
        if self.ime_state.is_some() {
            return false;
        }
        let r = self.selection.ordered_range();
        let fn_start = r.start;
        let fn_end = ByteOffset(fn_start.0 + 4);
        let obj_id = ObjectId::generate();
        let obj = writer_core::InlineObject {
            id: obj_id.clone(),
            start: fn_start,
            end: fn_end,
            kind: ObjectKind::Footnote {
                body: SubDocument::new(""),
            },
        };
        let tx = EditTransaction {
            id: writer_core::TransactionId::generate(),
            base_rev: self.snapshot.rev,
            edits: vec![TextEdit::replace(r.start, r.end, "(fn)")],
            object_ops: vec![ObjectOp::Insert(obj)],
            selection_before: self.selection,
            selection_after: Selection::caret(fn_end),
            mergeable: false,
            label: "insert footnote".to_string(),
        };
        if self.commit_transaction(tx) {
            self.open_footnote(&obj_id);
            true
        } else {
            false
        }
    }

    /// Move caret up/down by one VISUAL (wrapped) line using collected `LeafGeometry`,
    /// preserving horizontal `desired_x_px` across consecutive vertical moves.
    /// Falls back to paragraph-level navigation if layout geometry is unavailable (e.g. headless tests).
    pub fn move_vertical(&mut self, delta: isize, extend_selection: bool) {
        if delta == 0 {
            return;
        }
        let proj = self.projection();
        let (cur_block, cur_disp) = proj.source_to_display(self.selection.head);

        // Visual-line path when LeafGeometry is available for the current block
        if let Some(cur_geom) = self.hit_map.leaves.get(&proj.blocks[cur_block].leaf_key) {
            let cur_pt = cur_geom.position_for_index(cur_disp.min(cur_geom.len()));
            let target_x = px(self.desired_x_px.unwrap_or_else(|| f32::from(cur_pt.x)));
            self.desired_x_px = Some(f32::from(target_x));

            let lh = f32::from(cur_geom.line_height()).max(16.0);
            let bounds = cur_geom.bounds();
            let top = f32::from(bounds.origin.y);
            let bottom = f32::from(bounds.origin.y + bounds.size.height);
            let cur_y = f32::from(cur_pt.y);

            let candidate_y = cur_y + (delta as f32) * lh;

            // Case 1: Target visual line lies inside the SAME wrapped paragraph
            if candidate_y >= top - 1.0 && candidate_y < bottom - 1.0 {
                let sample_y = (candidate_y + lh * 0.4).clamp(top + 1.0, bottom - 1.0);
                let new_disp = cur_geom.index_for_position(Point::new(target_x, px(sample_y)));
                let target_src = proj.display_to_source(cur_block, new_disp);
                if target_src != self.selection.head {
                    if extend_selection {
                        self.selection.head = target_src;
                    } else {
                        self.selection = Selection::caret(target_src);
                    }
                    return;
                }
            }

            // Case 2: Cross into the previous/next VISIBLE rendered block
            let next_block_opt = if delta < 0 {
                (0..cur_block)
                    .rev()
                    .find(|&i| self.hit_map.leaves.contains_key(&proj.blocks[i].leaf_key))
            } else {
                (cur_block + 1..proj.blocks.len())
                    .find(|&i| self.hit_map.leaves.contains_key(&proj.blocks[i].leaf_key))
            };

            if let Some(next_block) = next_block_opt
                && let Some(next_geom) = self.hit_map.leaves.get(&proj.blocks[next_block].leaf_key)
            {
                let nb = next_geom.bounds();
                let nlh = f32::from(next_geom.line_height()).max(16.0);
                let ntop = f32::from(nb.origin.y);
                let nbot = f32::from(nb.origin.y + nb.size.height);
                // Moving up enters the LAST visual line of the previous block; moving down enters the FIRST visual line of the next block.
                let sample_y = if delta < 0 {
                    (nbot - nlh * 0.5).clamp(ntop + 1.0, nbot - 1.0)
                } else {
                    (ntop + nlh * 0.5).clamp(ntop + 1.0, nbot - 1.0)
                };
                let new_disp = next_geom.index_for_position(Point::new(target_x, px(sample_y)));
                let target_src = proj.display_to_source(next_block, new_disp);
                if extend_selection {
                    self.selection.head = target_src;
                } else {
                    self.selection = Selection::caret(target_src);
                }
                return;
            } else {
                // At very top/bottom of document: clamp to start (up) or end (down)
                let edge = if delta < 0 {
                    ByteOffset::ZERO
                } else {
                    ByteOffset(self.snapshot.len_bytes())
                };
                if extend_selection {
                    self.selection.head = edge;
                } else {
                    self.selection = Selection::caret(edge);
                }
                return;
            }
        }

        // Fallback when no layout geometry is present
        let next_block = if delta < 0 {
            cur_block.saturating_sub(delta.unsigned_abs())
        } else {
            (cur_block + delta as usize).min(proj.blocks.len().saturating_sub(1))
        };
        if next_block == cur_block {
            return;
        }
        let target_disp = cur_disp.min(proj.blocks[next_block].display_text.len());
        let target_src = proj.display_to_source(next_block, target_disp);
        if extend_selection {
            self.selection.head = target_src;
        } else {
            self.selection = Selection::caret(target_src);
        }
    }

    /// Open a footnote popover for `object_id` while saving the return selection.
    pub fn open_footnote(&mut self, object_id: &ObjectId) -> bool {
        if self.ime_state.is_some() {
            self.cancel_ime_composition();
        }
        let Some(obj) = self.snapshot.object_by_id(object_id) else {
            return false;
        };
        if let ObjectKind::Footnote { body } = &obj.kind {
            self.active_footnote = Some(ActiveFootnotePopover {
                object_id: obj.id.clone(),
                draft_body: body.source.clone(),
                return_selection: Selection::range(obj.start, obj.end),
            });
            self.focus_generation += 1;
            true
        } else {
            false
        }
    }

    /// Commit footnote edits into the parent sheet's transaction/undo stack and restore focus.
    /// Per B02 / 9.1:
    /// - `commit == true` (Ctrl+Enter): commits draft body and places caret immediately AFTER the footnote object.
    /// - `commit == false` (Esc): discards draft without mutating parent sheet and leaves the footnote object selected.
    pub fn close_footnote(&mut self, commit: bool) {
        let Some(popover) = self.active_footnote.take() else {
            return;
        };
        let after_sel = if commit {
            Selection::caret(popover.return_selection.ordered_range().end)
        } else {
            popover.return_selection
        };
        if commit {
            let tx = EditTransaction {
                id: writer_core::TransactionId::generate(),
                base_rev: self.snapshot.rev,
                edits: Vec::new(),
                object_ops: vec![ObjectOp::UpdateFootnoteBody {
                    id: popover.object_id,
                    body: SubDocument::new(popover.draft_body),
                }],
                selection_before: self.selection,
                selection_after: after_sel,
                mergeable: false,
                label: "edit footnote".to_string(),
            };
            let _ = self.commit_transaction(tx);
        }
        self.selection = after_sel;
        self.focus_generation += 1;
    }

    /// Open interactive Table editor popover for a `(tbl)` object (O04).
    pub fn open_table(&mut self, object_id: &ObjectId) -> bool {
        let Some((id, start, end, caption, rows)) =
            self.snapshot.object_by_id(object_id).and_then(|obj| {
                if let ObjectKind::Table { caption, rows } = &obj.kind {
                    Some((
                        obj.id.clone(),
                        obj.start,
                        obj.end,
                        caption.clone(),
                        rows.clone(),
                    ))
                } else {
                    None
                }
            })
        else {
            return false;
        };
        self.cancel_ime_composition();
        self.active_footnote = None;
        self.slash_menu = None;
        self.active_table = Some(ActiveTableEditor {
            object_id: id,
            caption,
            rows,
            active_row: 0,
            active_col: 0,
            return_selection: Selection::range(start, end),
        });
        self.focus_generation += 1;
        true
    }

    /// Close interactive Table editor; `commit == true` persists cells into an atomic undoable transaction.
    pub fn close_table(&mut self, commit: bool) {
        let Some(tbl) = self.active_table.take() else {
            return;
        };
        let after_sel = if commit {
            Selection::caret(tbl.return_selection.ordered_range().end)
        } else {
            tbl.return_selection
        };
        if commit {
            let tx = EditTransaction {
                id: writer_core::TransactionId::generate(),
                base_rev: self.snapshot.rev,
                edits: Vec::new(),
                object_ops: vec![ObjectOp::UpdateKind {
                    id: tbl.object_id,
                    kind: ObjectKind::Table {
                        caption: tbl.caption,
                        rows: tbl.rows,
                    },
                }],
                selection_before: self.selection,
                selection_after: after_sel,
                mergeable: false,
                label: "edit table".to_string(),
            };
            let _ = self.commit_transaction(tx);
        }
        self.selection = after_sel;
        self.focus_generation += 1;
    }

    /// Type text into the currently active cell of the open Table editor (clears placeholder on first edit).
    pub fn table_input_text(&mut self, text: &str) -> bool {
        let Some(tbl) = &mut self.active_table else {
            return false;
        };
        if let Some(row) = tbl.rows.get_mut(tbl.active_row)
            && let Some(cell) = row.get_mut(tbl.active_col)
        {
            if cell.is_placeholder {
                cell.text.clear();
                cell.is_placeholder = false;
            }
            cell.text.push_str(text);
            return true;
        }
        false
    }

    pub fn table_backspace(&mut self) -> bool {
        let Some(tbl) = &mut self.active_table else {
            return false;
        };
        if let Some(row) = tbl.rows.get_mut(tbl.active_row)
            && let Some(cell) = row.get_mut(tbl.active_col)
        {
            if cell.is_placeholder {
                cell.text.clear();
                cell.is_placeholder = false;
            } else {
                cell.text.pop();
            }
            return true;
        }
        false
    }

    pub fn table_move_cell(&mut self, d_row: isize, d_col: isize) -> bool {
        let Some(tbl) = &mut self.active_table else {
            return false;
        };
        let n_rows = tbl.rows.len();
        let n_cols = tbl.rows.first().map_or(0, Vec::len);
        if n_rows == 0 || n_cols == 0 {
            return false;
        }
        tbl.active_row = (tbl.active_row as isize + d_row).clamp(0, n_rows as isize - 1) as usize;
        tbl.active_col = (tbl.active_col as isize + d_col).clamp(0, n_cols as isize - 1) as usize;
        true
    }

    pub fn table_add_row(&mut self) {
        if let Some(tbl) = &mut self.active_table {
            let cols = tbl.rows.first().map_or(3, Vec::len);
            let r_idx = tbl.rows.len() + 1;
            tbl.rows.push(
                (0..cols)
                    .map(|c| writer_core::TableCell::placeholder(format!("Cell {r_idx}-{}", c + 1)))
                    .collect(),
            );
            tbl.active_row = tbl.rows.len() - 1;
        }
    }

    pub fn table_add_col(&mut self) {
        if let Some(tbl) = &mut self.active_table {
            for (r, row) in tbl.rows.iter_mut().enumerate() {
                let c = row.len() + 1;
                row.push(writer_core::TableCell::placeholder(format!(
                    "Cell {}-{c}",
                    r + 1
                )));
            }
        }
    }

    /// Resolve a heading anchor target by title substring inside the current sheet (O02).
    pub fn jump_to_internal_heading(&mut self, query: &str) -> bool {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return false;
        }
        let parsed = writer_core::parse_xl(&self.snapshot);
        let src = self.snapshot.text_string();
        for blk in &parsed.blocks {
            if let writer_core::BlockKind::Heading { title_range, .. } = &blk.kind {
                let title = src
                    .get(title_range.clone())
                    .unwrap_or("")
                    .trim()
                    .to_lowercase();
                if title == q || title.contains(&q) {
                    self.set_selection(Selection::caret(ByteOffset(blk.source_range.start)));
                    return true;
                }
            }
        }
        false
    }

    /// Switch active sheet safely: converge any active IME session first so late events cannot leak.
    pub fn switch_sheet(&mut self, next: SheetSnapshot) {
        self.cancel_ime_composition();
        self.active_footnote = None;
        self.active_table = None;
        self.slash_menu = None;
        self.snapshot = next;
        self.history = HistoryStack::new();
        self.selection = Selection::caret(ByteOffset::ZERO);
        self.focus_generation += 1;
        self.layout_generation += 1;
        self.hit_map = HitMap::default();
    }

    pub fn cancel_ime_composition(&mut self) {
        if let Some(state) = self.ime_state.take() {
            self.selection = state.original_selection;
        }
    }

    /// If byte offset `pos` lies inside a fenced `CodeBlock` body line, return its fence language.
    pub fn code_block_language_at(&self, pos: usize) -> Option<String> {
        let parsed = writer_core::parse_xl(&self.snapshot);
        for block in &parsed.blocks {
            if pos >= block.source_range.start && pos <= block.source_range.end {
                return match &block.kind {
                    writer_core::BlockKind::CodeBlock {
                        fence_lang,
                        role: writer_core::CodeLineRole::Body,
                    } => Some(fence_lang.clone()),
                    _ => None,
                };
            }
        }
        None
    }

    /// Sync a peer session's transaction + snapshot + shared undo/redo history into this session
    /// when both panes view the same sheet (B05). Relocates this pane's independent selection
    /// through the peer's edits so Undo/Redo always operates on the unified document history
    /// without ever corrupting text at stale byte coordinates.
    pub fn apply_peer_sync(
        &mut self,
        next_snapshot: SheetSnapshot,
        peer_history: HistoryStack,
        peer_tx: &EditTransaction,
    ) {
        if self.snapshot.id != next_snapshot.id || self.snapshot.rev >= next_snapshot.rev {
            return;
        }
        self.cancel_ime_composition();
        // Relocate our independent selection through the peer's text edits
        let mut anchor = self.selection.anchor.0;
        let mut head = self.selection.head.0;
        for edit in &peer_tx.edits {
            let s = edit.start.0;
            let e = edit.end.0;
            let rep_len = edit.replacement.len();
            let relocate = |pos: usize| -> usize {
                if pos < s {
                    pos
                } else if pos >= e {
                    s + rep_len + (pos - e)
                } else {
                    s + rep_len
                }
            };
            anchor = relocate(anchor);
            head = relocate(head);
        }
        self.snapshot = next_snapshot;
        self.history = peer_history;
        self.set_selection(Selection::range(ByteOffset(anchor), ByteOffset(head)));
    }

    pub fn undo(&mut self) -> bool {
        self.cancel_ime_composition();
        match self.history.undo(&self.snapshot) {
            Ok(Some((next, sel, tx))) => {
                self.snapshot = next;
                self.selection = sel;
                self.last_tx = Some(tx);
                true
            }
            _ => false,
        }
    }

    pub fn redo(&mut self) -> bool {
        self.cancel_ime_composition();
        match self.history.redo(&self.snapshot) {
            Ok(Some((next, sel, tx))) => {
                self.snapshot = next;
                self.selection = sel;
                self.last_tx = Some(tx);
                true
            }
            _ => false,
        }
    }

    pub fn commit_transaction(&mut self, tx: EditTransaction) -> bool {
        match apply_transaction(&self.snapshot, &tx) {
            Ok((next, entry)) => {
                self.snapshot = next;
                self.selection = tx.selection_after;
                self.history.push(entry);
                self.last_tx = Some(tx);
                true
            }
            Err(_) => false,
        }
    }

    fn utf16_range_to_source_bytes(&self, range_utf16: Range<usize>) -> Range<usize> {
        let s = utf16_to_byte(&self.snapshot.rope, Utf16Offset(range_utf16.start)).0;
        let e = utf16_to_byte(&self.snapshot.rope, Utf16Offset(range_utf16.end)).0;
        s..e
    }

    fn source_bytes_to_utf16_range(&self, range_bytes: Range<usize>) -> Range<usize> {
        let s = byte_to_utf16(&self.snapshot.rope, ByteOffset(range_bytes.start)).0;
        let e = byte_to_utf16(&self.snapshot.rope, ByteOffset(range_bytes.end)).0;
        s..e
    }
}

impl Focusable for EditorSession {
    fn focus_handle(&self, _cx: &gpui_kit::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for EditorSession {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let len_u16 = self.snapshot.rope.len_utf16_cu();
        let clamped_start = range_utf16.start.min(len_u16);
        let clamped_end = range_utf16.end.min(len_u16).max(clamped_start);
        let byte_range = self.utf16_range_to_source_bytes(clamped_start..clamped_end);
        let actual_u16 = self.source_bytes_to_utf16_range(byte_range.clone());
        *adjusted_range = Some(actual_u16);
        let text = self.snapshot.text_string();
        Some(text[byte_range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        if let Some(state) = &self.ime_state {
            let base_u16 = byte_to_utf16(
                &self.snapshot.rope,
                ByteOffset(state.overlay.replace_source_range.start),
            )
            .0;
            let s = base_u16 + state.overlay.selected_utf16_in_preedit.start;
            let e = base_u16 + state.overlay.selected_utf16_in_preedit.end;
            return Some(UTF16Selection {
                range: s..e,
                reversed: false,
            });
        }
        let ordered = self.selection.ordered_usize();
        let range = self.source_bytes_to_utf16_range(ordered);
        Some(UTF16Selection {
            range,
            reversed: self.selection.is_reversed(),
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        let state = self.ime_state.as_ref()?;
        let base_u16 = byte_to_utf16(
            &self.snapshot.rope,
            ByteOffset(state.overlay.replace_source_range.start),
        )
        .0;
        let preedit_u16_len = state.overlay.text.encode_utf16().count();
        Some(base_u16..base_u16 + preedit_u16_len)
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        // Commit retained preedit text as a single undoable transaction if non-empty.
        if let Some(state) = self.ime_state.take() {
            if state.sheet_id != self.snapshot.id
                || state.focus_generation != self.focus_generation
                || state.base_rev != self.snapshot.rev
            {
                cx.notify();
                return;
            }
            if !state.overlay.text.is_empty() {
                let start = ByteOffset(state.overlay.replace_source_range.start);
                let end = ByteOffset(state.overlay.replace_source_range.end);
                let after = ByteOffset(start.0 + state.overlay.text.len());
                let tx = EditTransaction::simple_text(
                    self.snapshot.rev,
                    TextEdit::replace(start, end, state.overlay.text),
                    state.original_selection,
                    Selection::caret(after),
                    false,
                    "ime unmark commit",
                );
                let _ = self.commit_transaction(tx);
            } else {
                self.selection = state.original_selection;
            }
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // When a footnote popover is open, route direct text input (and IME commits) exclusively
        // into the popover's draft_body so nothing leaks into the parent sheet body (B02).
        if let Some(pop) = &mut self.active_footnote {
            let _ = self.ime_state.take();
            if !new_text.is_empty() {
                pop.draft_body.push_str(new_text);
            }
            cx.notify();
            return;
        }

        // O04: When an interactive Table editor popover is open, route text into the active cell.
        if self.active_table.is_some() {
            let _ = self.ime_state.take();
            if !new_text.is_empty() {
                self.table_input_text(new_text);
            }
            cx.notify();
            return;
        }

        let active_ime = self.ime_state.take();

        // Reject stale IME commit if sheet/focus/rev changed mid-composition.
        if let Some(ref state) = active_ime
            && (state.sheet_id != self.snapshot.id
                || state.focus_generation != self.focus_generation
                || state.base_rev != self.snapshot.rev)
        {
            cx.notify();
            return;
        }

        // Direct IME commit dismisses any open `/` picker.
        self.slash_menu = None;

        // Handling active IME composition commit or cancellation (B03):
        // Wayland/X11 backends may cancel preedit by passing either `range_utf16 = None` OR
        // `range_utf16 = Some(marked_range)` with `new_text = ""`. In both cases, map the
        // marked range back to `state.overlay.replace_source_range`; if `new_text` is empty
        // and the original replace range was collapsed (caret), treat it as pure cancellation
        // (restore original selection, zero snapshot mutation, zero undo history).
        if let Some(state) = active_ime {
            let base_u16 = byte_to_utf16(
                &self.snapshot.rope,
                ByteOffset(state.overlay.replace_source_range.start),
            )
            .0;
            let marked_u16_end = base_u16 + state.overlay.text.encode_utf16().count();
            let marked_u16 = base_u16..marked_u16_end;

            let matches_marked = range_utf16.is_none() || range_utf16.as_ref() == Some(&marked_u16);
            if new_text.is_empty() && matches_marked {
                // Pure cancellation of preedit (even if original selection was non-empty, canceling
                // composition restores original selection without deleting underlying source text).
                self.selection = state.original_selection;
                cx.notify();
                return;
            }
            let byte_range = if matches_marked {
                state.overlay.replace_source_range
            } else {
                let r = range_utf16.unwrap();
                // Translate coordinates past the temporary preedit overlay back to source UTF-16
                let preedit_len = marked_u16.end - marked_u16.start;
                let orig_u16 =
                    self.source_bytes_to_utf16_range(state.overlay.replace_source_range.clone());
                let orig_len = orig_u16.end - orig_u16.start;
                let remap = |u: usize| -> usize {
                    if u <= marked_u16.start {
                        u
                    } else if u >= marked_u16.end {
                        orig_u16.end + (u - marked_u16.end)
                    } else {
                        orig_u16.start + (u - marked_u16.start).min(orig_len)
                    }
                };
                let _ = preedit_len;
                self.utf16_range_to_source_bytes(remap(r.start)..remap(r.end))
            };
            let start = ByteOffset(byte_range.start);
            let end = ByteOffset(byte_range.end);
            let after = ByteOffset(start.0 + new_text.len());
            let tx = EditTransaction::simple_text(
                self.snapshot.rev,
                TextEdit::replace(start, end, new_text),
                state.original_selection,
                Selection::caret(after),
                false,
                "ime commit",
            );
            let _ = self.commit_transaction(tx);
            cx.notify();
            return;
        }

        // Direct text input (non-composition).
        let byte_range = match range_utf16 {
            Some(r) => self.utf16_range_to_source_bytes(r),
            None => self.selection.ordered_usize(),
        };
        let start = ByteOffset(byte_range.start);
        let end = ByteOffset(byte_range.end);

        // IDE-style editing inside fenced CodeBlock bodies:
        // 1. Typing `}`, `)`, or `]` on an indentation-only line auto-outdents 2 spaces.
        // 2. Typing `{`, `(`, `[`, `"`, `'`, or `` ` `` auto-closes the matching pair.
        // 3. Typing a closing delimiter when the same delimiter is immediately ahead skips over it.
        // 4. Typing `/` inside a CodeBlock stays literal (does NOT pop up the Markdown `/` picker).
        let in_code_body = self.code_block_language_at(start.0).is_some();
        if in_code_body && start == end && new_text.len() == 1 {
            let src = self.snapshot.text_string();
            let ch = new_text.as_bytes()[0] as char;
            let next_ch = src[start.0..].chars().next();

            // Skip-over existing closing delimiter: `}` `)` `]` `"` `'` `` ` ``
            if matches!(ch, '}' | ')' | ']' | '"' | '\'' | '`') && next_ch == Some(ch) {
                self.set_selection(Selection::caret(ByteOffset(start.0 + 1)));
                self.slash_menu = None;
                cx.notify();
                return;
            }

            // Auto-dedent closing bracket when typed at the start of an indented line
            if matches!(ch, '}' | ')' | ']') {
                let line_start = src[..start.0].rfind('\n').map_or(0, |i| i + 1);
                let before_caret = &src[line_start..start.0];
                if before_caret.len() >= 2 && before_caret.bytes().all(|b| b == b' ') {
                    let dedent_start = ByteOffset(start.0 - 2);
                    let after = ByteOffset(dedent_start.0 + 1);
                    let tx = EditTransaction::simple_text(
                        self.snapshot.rev,
                        TextEdit::replace(dedent_start, start, new_text),
                        self.selection,
                        Selection::caret(after),
                        false,
                        "code auto-dedent",
                    );
                    let _ = self.commit_transaction(tx);
                    self.slash_menu = None;
                    cx.notify();
                    return;
                }
            }

            // Auto-close opening brackets/quotes when next char is whitespace, closing delimiter, or EOL
            let closing_pair = match ch {
                '{' => Some("}"),
                '(' => Some(")"),
                '[' => Some("]"),
                '"' => Some("\""),
                '\'' => Some("'"),
                _ => None,
            };
            let ok_to_close = next_ch.is_none_or(|n| {
                n.is_whitespace() || matches!(n, ')' | ']' | '}' | ',' | ';' | ':')
            });
            if let Some(close) = closing_pair
                && ok_to_close
            {
                let pair = format!("{ch}{close}");
                let after = ByteOffset(start.0 + 1);
                let tx = EditTransaction::simple_text(
                    self.snapshot.rev,
                    TextEdit::replace(start, end, pair),
                    self.selection,
                    Selection::caret(after),
                    false,
                    "code auto-pair",
                );
                let _ = self.commit_transaction(tx);
                self.slash_menu = None;
                cx.notify();
                return;
            }
        }

        let after = ByteOffset(start.0 + new_text.len());
        let tx = EditTransaction::simple_text(
            self.snapshot.rev,
            TextEdit::replace(start, end, new_text),
            self.selection,
            Selection::caret(after),
            true,
            "insert text",
        );
        if self.commit_transaction(tx) {
            if new_text == "/" && !in_code_body {
                self.slash_menu = Some(SlashMenuState {
                    trigger_byte: start,
                    selected_index: 0,
                });
            } else {
                // Continuing to type any other character auto-dismisses the picker,
                // leaving `/` as an ordinary literal character.
                self.slash_menu = None;
            }
        }
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Starting IME preedit immediately dismisses any open `/` picker.
        self.slash_menu = None;

        // Empty preedit cancels active composition without mutating the document or undo history.
        if new_text.is_empty() {
            self.cancel_ime_composition();
            cx.notify();
            return;
        }

        let preedit_u16_len = new_text.encode_utf16().count();
        let selected_in_preedit = new_selected_range_utf16
            .map(|r| r.start.min(preedit_u16_len)..r.end.min(preedit_u16_len))
            .unwrap_or(preedit_u16_len..preedit_u16_len);

        if let Some(existing) = &mut self.ime_state {
            // Update existing composition overlay in place; never append key-by-key.
            if let Some(r) = range_utf16 {
                let s = utf16_to_byte(&self.snapshot.rope, Utf16Offset(r.start)).0;
                let e = utf16_to_byte(&self.snapshot.rope, Utf16Offset(r.end)).0;
                existing.overlay.replace_source_range = s..e;
            }
            existing.overlay.text = new_text.to_string();
            existing.overlay.selected_utf16_in_preedit = selected_in_preedit;
        } else {
            let replace_source_range = match range_utf16 {
                Some(r) => self.utf16_range_to_source_bytes(r),
                None => self.selection.ordered_usize(),
            };
            self.ime_state = Some(ImeSessionState {
                sheet_id: self.snapshot.id.clone(),
                focus_generation: self.focus_generation,
                base_rev: self.snapshot.rev,
                original_selection: self.selection,
                overlay: PreeditOverlay {
                    replace_source_range,
                    text: new_text.to_string(),
                    selected_utf16_in_preedit: selected_in_preedit,
                },
            });
        }
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let proj = self.projection();
        let src_start = utf16_to_byte(&self.snapshot.rope, Utf16Offset(range_utf16.start));
        let (block_idx, display_idx) = proj.source_to_display(src_start);
        if let Some(block) = proj.blocks.get(block_idx)
            && let Some(geom) = self.hit_map.leaves.get(&block.leaf_key)
        {
            let pt = geom.position_for_index(display_idx);
            return Some(Bounds::new(pt, gpui_kit::size(px(2.0), px(22.0))));
        }
        Some(Bounds::new(
            bounds.origin,
            gpui_kit::size(px(2.0), px(22.0)),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let (src_offset, _) = self.hit_test(self.hit_map.generation, point)?;
        Some(byte_to_utf16(&self.snapshot.rope, src_offset).0)
    }
}

/// Determine whether a code line ending in `trimmed_before` should increase indentation by 2 spaces
/// on the next line (language-aware for brace languages, Python/YAML colons, match/arrow blocks).
fn code_line_opens_indent(trimmed_before: &str, lang: &str) -> bool {
    if trimmed_before.is_empty() {
        return false;
    }
    let last = trimmed_before.chars().last().unwrap_or(' ');
    if matches!(last, '{' | '(' | '[') {
        return true;
    }
    if trimmed_before.ends_with("=>") || trimmed_before.ends_with("->") {
        return true;
    }
    let lower = lang.trim().to_ascii_lowercase();
    if last == ':'
        && matches!(
            lower.as_str(),
            "py" | "python" | "python3" | "yaml" | "yml" | "toml" | "css" | "sql"
        )
    {
        return true;
    }
    // Ruby / Lua / Bash block openers
    if matches!(lower.as_str(), "bash" | "sh" | "zsh" | "shell")
        && (trimmed_before.ends_with("then") || trimmed_before.ends_with("do"))
    {
        return true;
    }
    false
}

/// If `line` is an unordered (`- `, `* `) or ordered (`1. `) list item, return its normalized
/// leading indentation in columns (`' '` = 1, `'\t'` = 2); otherwise `None`.
fn list_line_indent_cols(line: &str) -> Option<usize> {
    let indent_bytes = line
        .bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .count();
    let rest = &line[indent_bytes..];
    let is_unordered = rest.starts_with("- ") || rest.starts_with("* ");
    let is_ordered = {
        let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        digits > 0 && rest[digits..].starts_with(". ")
    };
    if !is_unordered && !is_ordered {
        return None;
    }
    let cols: usize = line[..indent_bytes]
        .bytes()
        .map(|b| if b == b'\t' { 2 } else { 1 })
        .sum();
    Some(cols)
}
