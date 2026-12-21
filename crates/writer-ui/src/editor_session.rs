mod numbering;
pub(crate) mod outline;
pub use crate::editor_element::tracking::TextGeometry;
use crate::outline::Outline;
use crate::projection::{DocumentProjection, PreeditOverlay, ProjectedSegment};
use gpui_kit::{
    Bounds, Context, EntityInputHandler, FocusHandle, Focusable, Pixels, Point, UTF16Selection,
    Window,
    base::text::editor_host::{Caret, CaretAffinity, LeafGeometry},
    px,
};
use std::collections::HashMap;
use std::ops::Range;
use writer_core::{
    ByteOffset, EditTransaction, HistoryStack, ObjectId, ObjectKind, ObjectOp, Revision, Selection,
    SheetId, SheetSnapshot, SubDocument, TextEdit, Utf16Offset, apply_transaction, byte_to_utf16,
    clamp_to_grapheme_boundary, next_grapheme_boundary, prev_grapheme_boundary, utf16_to_byte,
};

/// A workspace, not the editor, owns persistence and validation of image data.
pub struct PasteImages(pub std::sync::Arc<gpui_kit::ClipboardItem>);
impl gpui_kit::EventEmitter<PasteImages> for EditorSession {}

pub struct DroppedFiles {
    pub paths: Vec<std::path::PathBuf>,
    pub block: usize,
}
impl gpui_kit::EventEmitter<DroppedFiles> for EditorSession {}

struct LocalFragment {
    scope: String,
    token: String,
    text: String,
    objects: Vec<writer_core::InlineObject>,
}

impl gpui_kit::Global for LocalFragment {}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PasteMode {
    Original,
    Plain,
    Quote,
}

/// Prefix pasted paragraphs once. Track offsets in the source fragment so a
/// footnote on a later line still references its own marker after quoting.
fn quote_fragment(text: &str, inside: bool, objects: &mut [writer_core::InlineObject]) -> String {
    let mut quoted = String::new();
    let mut line_offsets = Vec::new();
    let mut start = 0;
    for (index, raw) in text.split('\n').enumerate() {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if index > 0 {
            quoted.push('\n');
        }
        if index > 0 || !inside {
            quoted.push_str("> ");
        }
        let body = if line == ">" {
            ""
        } else {
            line.strip_prefix("> ").unwrap_or(line)
        };
        if !objects.is_empty() {
            line_offsets.push((start + line.len() - body.len(), quoted.len()));
        }
        quoted.push_str(body);
        start += raw.len() + 1;
    }
    for object in objects {
        let i = line_offsets.partition_point(|&(pos, _)| pos <= object.start.0);
        if let Some(&(old, new)) = line_offsets[..i].last() {
            object.start.0 = object.start.0 - old + new;
            object.end.0 = object.end.0 - old + new;
        }
    }
    quoted
}

fn has_asset_references(objects: &[writer_core::InlineObject]) -> bool {
    objects.iter().any(|obj| match &obj.kind {
        ObjectKind::Image { asset: Some(_), .. } => true,
        ObjectKind::Footnote { body } | ObjectKind::Annotation { note: body } => {
            has_asset_references(&body.objects)
        }
        _ => false,
    })
}

fn regenerate_object_ids(object: &mut writer_core::InlineObject) {
    object.id = ObjectId::generate();
    if let ObjectKind::Footnote { body } | ObjectKind::Annotation { note: body } = &mut object.kind
    {
        for child in &mut body.objects {
            regenerate_object_ids(child);
        }
    }
}

/// Snap selections to complete graphemes and object atoms. A committed
/// replacement can join the following character (e.g. an emoji ZWJ). Keep a
/// downstream insertion point *after* the newly formed cluster in that case.
fn snap_selection(text: &str, objects: &[writer_core::InlineObject], sel: Selection) -> Selection {
    let snap = |pos: ByteOffset, right: bool| {
        if let Some(obj) = objects.iter().find(|o| o.start <= pos && pos < o.end) {
            if pos > obj.start && right {
                obj.end
            } else {
                obj.start
            }
        } else if objects.iter().any(|o| o.end == pos) {
            pos
        } else if (right
            || sel.is_collapsed() && sel.affinity == writer_core::CaretAffinity::Downstream)
            && !writer_core::is_grapheme_boundary(text, pos.0)
        {
            ByteOffset(next_grapheme_boundary(text, pos.0))
        } else {
            ByteOffset(clamp_to_grapheme_boundary(text, pos.0))
        }
    };
    Selection {
        anchor: snap(sel.anchor, sel.anchor > sel.head),
        head: snap(sel.head, sel.head > sel.anchor),
        affinity: sel.affinity,
    }
}

/// Unlike a raw Unicode step, movement may cross a badge or stop between a
/// badge and an adjacent combining mark. Body and child editors agree on this.
fn step_boundary(
    text: &str,
    objects: &[writer_core::InlineObject],
    pos: usize,
    right: bool,
) -> usize {
    if let Some(obj) = objects.iter().find(|o| {
        if right {
            o.start.0 == pos
        } else {
            o.end.0 == pos
        }
    }) {
        return if right { obj.end.0 } else { obj.start.0 };
    }
    let target = if right {
        next_grapheme_boundary(text, pos)
    } else {
        prev_grapheme_boundary(text, pos)
    };
    if let Some(obj) = objects
        .iter()
        .find(|o| o.start.0 <= target && target < o.end.0)
    {
        if (right && obj.start.0 < target) || (!right && obj.end.0 < pos) {
            return obj.end.0;
        }
        return obj.start.0;
    }
    target
}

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
    pub leaves: HashMap<u64, TextGeometry>,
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
    InlineEquation,
    Image,
    Table,
    Footnote,
    BlockQuote,
    Divider,
    Toc,
    BulletList,
    OrderedList,
    Annotation,
    Link,
}

impl SlashCommandKind {
    /// Commands exposed by the `/` picker. Other command variants remain
    /// available to keyboard shortcuts and programmatic editor actions.
    pub const ALL: [Self; 7] = [
        Self::Table,
        Self::CodeBlock,
        Self::MathEquation,
        Self::Image,
        Self::Footnote,
        Self::Annotation,
        Self::Toc,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Heading1 => "Heading 1",
            Self::Heading2 => "Heading 2",
            Self::CodeBlock => "Code Block",
            Self::MathEquation => "Math Equation",
            Self::InlineEquation => "Inline Math",
            Self::Image => "Image",
            Self::Table => "Table",
            Self::Footnote => "Footnote",
            Self::BlockQuote => "Blockquote",
            Self::Divider => "Divider",
            Self::Toc => "Table of Contents",
            Self::BulletList => "Bullet List",
            Self::OrderedList => "Numbered List",
            Self::Annotation => "Annotation",
            Self::Link => "Link",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Self::Heading1 => "# Title",
            Self::Heading2 => "## Section",
            Self::CodeBlock => "```lang",
            Self::MathEquation => "$$ LaTeX $$",
            Self::InlineEquation => "$LaTeX$",
            Self::Image => "![alt](path)",
            Self::Table => "(tbl) 2×2",
            Self::Footnote => "(fn)",
            Self::BlockQuote => "> Quote",
            Self::Divider => "----",
            Self::Toc => "(toc)",
            Self::BulletList => "- Item",
            Self::OrderedList => "1. Item",
            Self::Annotation => "{text}",
            Self::Link => "[text]",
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

impl ActiveTableEditor {
    pub(crate) fn at_last_cell(&self) -> bool {
        self.active_row + 1 == self.rows.len() && self.active_col + 1 == self.rows[0].len()
    }

    fn append_row(&mut self) {
        self.active_row = self.rows.len();
        self.rows.push(vec![
            writer_core::TableCell::placeholder("");
            self.rows[0].len()
        ]);
    }
}

/// History confined to the open draft. GPUI and menu actions operate on the
/// same cursor and history. Nothing is sent to the store before confirmation.
#[derive(Clone)]
struct ChildState {
    note: Option<ActiveFootnotePopover>,
    table: Option<ActiveTableEditor>,
    objects: Vec<writer_core::InlineObject>,
    selection: Selection,
}

#[derive(Clone)]
pub(crate) struct InlineLayout {
    pub revision: Revision,
    pub selection: Selection,
    pub preedit: Option<PreeditOverlay>,
    pub projection: std::rc::Rc<DocumentProjection>,
}

/// Core interactive GPUI entity for the writing editor.
pub struct EditorSession {
    pub snapshot: SheetSnapshot,
    pub history: HistoryStack,
    pub selection: Selection,
    pub focus_handle: FocusHandle,
    pub focus_generation: u64,
    pub layout_generation: u64,
    /// Local line identities move with edits. Heading names and line numbers
    /// alone are ambiguous after an insertion or a rename.
    pub(crate) block_ids: Vec<u64>,
    next_block_id: u64,
    pub hit_map: HitMap,
    // Formulas and links change the display byte ranges. Keep the projection
    // paired with its geometry until a new frame replaces both.
    pub(crate) inline_layout: Option<InlineLayout>,
    pub desired_x_px: Option<f32>,
    pub ime_state: Option<ImeSessionState>,
    pub active_footnote: Option<ActiveFootnotePopover>,
    pub active_table: Option<ActiveTableEditor>,
    pub slash_menu: Option<SlashMenuState>,
    /// Last operation for clients that inspect a single edit. The workspace
    /// must drain pending_transactions instead, as GPUI coalesces notifications.
    pub last_tx: Option<EditTransaction>,
    pub read_only: bool,
    /// Search matches in source bytes for this revision. Invalidated on edits.
    pub find_ranges: Vec<Range<usize>>,
    /// Opaque vault identity. Local resource references are valid only here.
    pub clipboard_scope: String,
    pub(crate) paste_options: Option<(gpui_kit::ClipboardItem, usize)>,
    /// Selection local to a child popover, in UTF-8 bytes.
    child_selection: Selection,
    /// Preferred offset from the cell's left edge across vertical moves.
    child_goal_x: Option<Pixels>,
    pub(crate) child_geometry: Option<LeafGeometry>,
    pub(crate) ime_spot: std::cell::Cell<Option<Bounds<Pixels>>>,
    child_undo: Vec<ChildState>,
    child_redo: Vec<ChildState>,
    child_objects: Vec<writer_core::InlineObject>,
    pending_transactions: Vec<(SheetId, EditTransaction)>,
    /// A second Enter here exits a quote even after splitting a paragraph
    /// with text to the right. A new selection or edit cancels this shortcut.
    quote_split: Option<ByteOffset>,
    tab_width: usize,
    smart_list_continuation: bool,
    auto_pair_brackets: bool,
    /// Draft of a child removed or changed by another view. Never apply it
    /// automatically to a different object.
    pub interrupted_draft: Option<ObjectKind>,
}

impl EditorSession {
    pub fn new(snapshot: SheetSnapshot, cx: &mut Context<Self>) -> Self {
        let source = snapshot.text_string();
        let first = Self::outline_caret(&source, 0, &snapshot.objects);
        let n_lines = source.split('\n').count() as u64;
        Self {
            block_ids: (0..n_lines).collect(),
            next_block_id: n_lines,
            snapshot,
            history: HistoryStack::new(),
            selection: Selection::caret(first),
            focus_handle: cx.focus_handle(),
            focus_generation: 1,
            layout_generation: 0,
            hit_map: HitMap::default(),
            inline_layout: None,
            desired_x_px: None,
            ime_state: None,
            active_footnote: None,
            active_table: None,
            slash_menu: None,
            last_tx: None,
            read_only: false,
            find_ranges: Vec::new(),
            clipboard_scope: String::new(),
            paste_options: None,
            child_selection: Selection::default(),
            child_goal_x: None,
            child_geometry: None,
            ime_spot: std::cell::Cell::new(None),
            child_undo: Vec::new(),
            child_redo: Vec::new(),
            child_objects: Vec::new(),
            pending_transactions: Vec::new(),
            quote_split: None,
            tab_width: 2,
            smart_list_continuation: true,
            auto_pair_brackets: true,
            interrupted_draft: None,
        }
    }

    pub fn set_input_preferences(
        &mut self,
        tab_width: usize,
        smart_list_continuation: bool,
        auto_pair_brackets: bool,
    ) {
        self.tab_width = tab_width.clamp(1, 8);
        self.smart_list_continuation = smart_list_continuation;
        self.auto_pair_brackets = auto_pair_brackets;
    }

    pub fn has_pending_transactions(&self) -> bool {
        !self.pending_transactions.is_empty()
    }

    pub fn take_pending_transactions(&mut self) -> Vec<(SheetId, EditTransaction)> {
        self.last_tx = None;
        std::mem::take(&mut self.pending_transactions)
    }

    fn relocate_blocks(&mut self, tx: &EditTransaction) {
        if tx.edits.is_empty() {
            return;
        }
        if tx.label.ends_with(outline::MOVE_BRANCH)
            && let Some(movement) = outline::BranchMove::from_tx(&self.snapshot.text_string(), tx)
        {
            movement.rotate(&mut self.block_ids);
            return;
        }
        // Source coordinates always describe the pre-edit snapshot.
        let mut edits = tx.edits.iter().collect::<Vec<_>>();
        edits.sort_by_key(|e| (e.start, e.end));
        let mut source = None;
        for e in edits.into_iter().rev() {
            if e.start == e.end && !e.replacement.contains('\n') {
                continue;
            }
            let text = source.get_or_insert_with(|| self.snapshot.text_string());
            let Some(old) = text.get(e.start.0..e.end.0) else {
                continue;
            };
            let removed = old.matches('\n').count();
            let added = e.replacement.matches('\n').count();
            if removed == added {
                continue;
            }
            let start = text[..e.start.0].matches('\n').count();
            let at_line_start = e.start.0 == 0 || text.as_bytes()[e.start.0 - 1] == b'\n';
            let at = start + usize::from(!at_line_start);
            if at + removed > self.block_ids.len() {
                continue;
            }
            let ids = self.next_block_id..self.next_block_id + added as u64;
            self.next_block_id = ids.end;
            self.block_ids.splice(at..at + removed, ids);
        }
    }

    fn record_transaction(&mut self, tx: EditTransaction) {
        self.pending_transactions
            .push((self.snapshot.id.clone(), tx.clone()));
        self.last_tx = Some(tx);
        self.find_ranges.clear();
    }

    pub fn projection(&self) -> DocumentProjection {
        if let Some(layout) = &self.inline_layout
            && layout.revision == self.snapshot.rev
            && layout.selection == self.selection
            && layout.preedit.as_ref() == self.preedit()
        {
            return (*layout.projection).clone();
        }
        self.source_projection()
    }

    pub(crate) fn source_projection(&self) -> DocumentProjection {
        DocumentProjection::build(&self.snapshot, self.preedit())
    }

    pub(crate) fn preedit(&self) -> Option<&PreeditOverlay> {
        self.ime_state
            .as_ref()
            .filter(|_| !self.child_active())
            .map(|s| &s.overlay)
    }

    pub(crate) fn display_caret(&self, proj: &DocumentProjection) -> (usize, usize) {
        if !self.child_active()
            && let Some(state) = &self.ime_state
        {
            let byte = bytes_for_utf16(
                &state.overlay.text,
                state.overlay.selected_utf16_in_preedit.clone(),
            )
            .end;
            if let Some(at) = proj.composition_position(byte) {
                return at;
            }
        }
        proj.source_to_display(self.selection.head)
    }

    pub fn set_selection(&mut self, sel: Selection) {
        self.quote_split = None;
        let src = self.snapshot.text_string();
        self.selection = snap_selection(&src, &self.snapshot.objects, sel);
        if self.selection.is_collapsed() {
            self.selection = Selection::caret(Self::outline_caret(
                &src,
                self.selection.head.0,
                &self.snapshot.objects,
            ));
        }
        self.desired_x_px = None;
        self.slash_menu = None;
        self.paste_options = None;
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
            SlashCommandKind::Footnote | SlashCommandKind::Annotation | SlashCommandKind::Link => {
                self.insert_labeled_object(s.0..e.0, kind, "")
            }
            SlashCommandKind::CodeBlock => self.insert_code_block(s.0..e.0, None),
            SlashCommandKind::Divider | SlashCommandKind::Toc => {
                // Keep a marker on a line of its own even if "/" was typed
                // after paragraph text. Inserting it is a single undo step.
                let marker = if kind == SlashCommandKind::Divider {
                    "----"
                } else {
                    "(toc)"
                };
                let prefix = if slash_start == 0 || src[..slash_start].ends_with('\n') {
                    ""
                } else {
                    "\n"
                };
                let replacement = format!("{prefix}{marker}\n");
                let caret = ByteOffset(slash_start + replacement.len());
                self.commit_transaction(EditTransaction::simple_text(
                    &self.snapshot,
                    TextEdit::replace(s, e, replacement),
                    self.selection,
                    Selection::caret(caret),
                    false,
                    format!("slash {}", kind.label()),
                ))
            }
            SlashCommandKind::Table => {
                let obj_id = ObjectId::generate();
                let tbl_end = ByteOffset(slash_start + 5);
                let obj =
                    writer_core::InlineObject::default_editor_table(obj_id.clone(), s, tbl_end);
                let tx = EditTransaction {
                    id: writer_core::TransactionId::generate(),
                    base_rev: self.snapshot.rev,
                    base_content: Some(self.snapshot.content_id()),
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
                    SlashCommandKind::MathEquation => ("$$$$", 2),
                    SlashCommandKind::InlineEquation => ("$$", 1),
                    SlashCommandKind::Image => ("![](path/to/image.png)", 4),
                    SlashCommandKind::BlockQuote => ("> ", 2),
                    SlashCommandKind::BulletList => ("- ", 2),
                    SlashCommandKind::OrderedList => ("1. ", 3),
                    SlashCommandKind::Footnote
                    | SlashCommandKind::Divider
                    | SlashCommandKind::Toc
                    | SlashCommandKind::CodeBlock
                    | SlashCommandKind::Table
                    | SlashCommandKind::Link
                    | SlashCommandKind::Annotation => unreachable!(),
                };
                if matches!(
                    kind,
                    SlashCommandKind::BulletList | SlashCommandKind::OrderedList
                ) && let Some(changed) =
                    self.switch_marker(slash_start..slash_end, replacement, true)
                {
                    return changed;
                }
                let caret_after = ByteOffset(slash_start + caret_rel);
                let tx = EditTransaction::simple_text(
                    &self.snapshot,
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

    pub fn update_hit_map(&mut self, width_px: f32, leaves: HashMap<u64, TextGeometry>) {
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
        Self::hit_in_projection(&self.projection(), &self.hit_map.leaves, point)
    }

    pub(crate) fn hit_in_projection(
        proj: &DocumentProjection,
        leaves: &HashMap<u64, TextGeometry>,
        point: Point<Pixels>,
    ) -> Option<(ByteOffset, Option<ObjectId>)> {
        for block in &proj.blocks {
            if let Some(geom) = leaves.get(&block.leaf_key) {
                let bounds = geom.bounds();
                if point.y >= bounds.origin.y && point.y <= bounds.origin.y + bounds.size.height {
                    if let Some(atom) = geom.atom_at(point)
                        && let Some(hit) = block.equation_at(atom.start)
                    {
                        return Some(hit);
                    }
                    let display_idx = geom.index_for_position(point);
                    // Nearest-caret rounding puts both halves of a one-letter
                    // link on its outer boundaries. A click on the ink enters
                    // the label, while a click in adjacent prose stays outside.
                    for seg in &block.segments {
                        match seg {
                            ProjectedSegment::LinkMarkup {
                                opening,
                                source_range,
                                display_range,
                            } if display_range.start == display_idx => {
                                let edge = geom.position_for_index(display_idx);
                                if point.y >= edge.y
                                    && point.y < edge.y + geom.line_height()
                                    && (point.x >= edge.x) == *opening
                                {
                                    return Some((
                                        ByteOffset(if *opening {
                                            source_range.end
                                        } else {
                                            source_range.start
                                        }),
                                        None,
                                    ));
                                }
                            }
                            ProjectedSegment::Object {
                                is_link: true,
                                display_range,
                                object_id,
                                source_range,
                            } if display_idx == display_range.end
                                && point.x < geom.position_for_index(display_idx).x =>
                            {
                                return Some((
                                    ByteOffset(source_range.end),
                                    Some(object_id.clone()),
                                ));
                            }
                            _ => {}
                        }
                    }
                    let src = proj.display_to_source(block.block_index, display_idx);
                    let obj = proj.object_at_display(block.block_index, display_idx);
                    return Some((src, obj));
                }
            }
        }
        // Fallback for drag points above, below, or in gaps between paragraphs:
        // pick the vertically nearest rendered paragraph so drag-selection stays smooth.
        let mut nearest: Option<(f32, usize, &TextGeometry)> = None;
        for block in &proj.blocks {
            if let Some(geom) = leaves.get(&block.leaf_key) {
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

    fn step(&self, right: bool) -> usize {
        let src = self.snapshot.text_string();
        let pos = step_boundary(&src, &self.snapshot.objects, self.selection.head.0, right);
        Outline::new(&src, &self.snapshot.objects).visible_offset(&src, pos, right)
    }

    /// Move caret left by one grapheme or jump across an inline object atomically.
    /// When a selection is active and `extend_selection` is false, collapses caret to selection start.
    pub fn move_left(&mut self, extend_selection: bool) {
        self.quote_split = None;
        self.desired_x_px = None;
        if !extend_selection && !self.selection.is_collapsed() {
            let start = self.selection.ordered_range().start;
            self.set_selection(Selection::caret(start));
            return;
        }
        let target = self.step(false);
        if extend_selection {
            self.selection.head = ByteOffset(target);
        } else {
            self.selection = Selection::caret(ByteOffset(target));
        }
    }

    /// Move caret right by one grapheme or jump across an inline object atomically.
    /// When a selection is active and `extend_selection` is false, collapses caret to selection end.
    pub fn move_right(&mut self, extend_selection: bool) {
        self.quote_split = None;
        self.desired_x_px = None;
        if !extend_selection && !self.selection.is_collapsed() {
            let end = self.selection.ordered_range().end;
            self.set_selection(Selection::caret(end));
            return;
        }
        let target = self.step(true);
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
        if let Some(changed) = self.delete_selected_branches() {
            return changed;
        }
        if self.at_code_boundary(false) {
            return false;
        }
        if let Some(changed) = self.outline_backspace() {
            return changed;
        }
        let (start, end) = if !self.selection.is_collapsed() {
            let r = self.selection.ordered_range();
            (r.start, r.end)
        } else {
            if self.selection.head.0 == 0 {
                return false;
            }
            (ByteOffset(self.step(false)), self.selection.head)
        };

        let tx = EditTransaction::simple_text(
            &self.snapshot,
            TextEdit::delete(start, end),
            self.selection,
            Selection::caret(start),
            false,
            "backspace",
        );
        self.commit_deletion(tx)
    }

    /// Delete one grapheme or inline object forward of the caret (`Delete` key).
    pub fn delete_forward(&mut self) -> bool {
        if self.ime_state.is_some() {
            return false;
        }
        if let Some(changed) = self.delete_selected_branches() {
            return changed;
        }
        if self.at_code_boundary(true) {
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
            (self.selection.head, ByteOffset(self.step(true)))
        };
        let tx = EditTransaction::simple_text(
            &self.snapshot,
            TextEdit::delete(start, end),
            self.selection,
            Selection::caret(start),
            false,
            "delete forward",
        );
        self.commit_deletion(tx)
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
            .filter(|p| crate::preview::is_image_path(p) || crate::preview::is_dotlottie_path(p))
            .map(|p| {
                if crate::preview::is_dotlottie_path(p) {
                    crate::preview::format_markdown_dotlottie_for_path(p)
                } else {
                    crate::preview::format_markdown_image_for_path(p)
                }
            })
            .collect();
        if md_lines.is_empty() {
            return false;
        }
        let tx = self.block_insert_edit(block_index, &md_lines.join("\n"));
        self.commit_transaction(tx)
    }

    /// Resolve the insertion point once, against the snapshot used by the
    /// workspace to validate a completed batch.
    pub fn block_insert_edit(&self, block_index: usize, payload: &str) -> EditTransaction {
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

        EditTransaction::simple_text(
            &self.snapshot,
            edit,
            self.selection,
            Selection::caret(caret_after),
            false,
            "drop files",
        )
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
            &self.snapshot,
            TextEdit::replace(r.start, r.end, normalized),
            self.selection,
            Selection::caret(after),
            false,
            label,
        );
        self.commit_transaction(tx)
    }

    pub fn copy_or_cut(&mut self, cut: bool, cx: &mut Context<Self>) -> bool {
        let child = self.child_active();
        let (text, range, objects) = if child {
            let range = self.child_selection.ordered_usize();
            let Some(text) = self.child_text().and_then(|s| s.get(range)) else {
                return false;
            };
            (
                text.to_owned(),
                self.child_selection.ordered_range(),
                &self.child_objects,
            )
        } else {
            (
                self.selected_text(),
                self.selection.ordered_range(),
                &self.snapshot.objects,
            )
        };
        if text.is_empty() {
            return false;
        }
        let objects: Vec<_> = objects
            .iter()
            .filter(|o| o.start >= range.start && o.end <= range.end)
            .map(|o| {
                let mut obj = o.clone();
                obj.start.0 -= range.start.0;
                obj.end.0 -= range.start.0;
                obj
            })
            .collect();
        let text = if !child && objects.is_empty() && text.contains('\n') {
            self.copy_code_lines(range.start.0..range.end.0)
                .unwrap_or(text)
        } else {
            text
        };
        if cut {
            let removed = if child {
                self.edit_child(range.start.0..range.end.0, "")
            } else {
                self.cut_selection().is_some()
            };
            if !removed {
                return false;
            }
        }
        // Native clipboard metadata is an opaque ownership token. A plain
        // external copy of the same bytes must never resurrect private notes.
        let token = format!("writer/v1/{}", ObjectId::generate().0);
        cx.set_global(LocalFragment {
            scope: self.clipboard_scope.clone(),
            token: token.clone(),
            text: text.clone(),
            objects,
        });
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string_with_metadata(
            text, token,
        ));
        cx.notify();
        true
    }

    pub(crate) const PASTE_MODES: [&'static str; 4] = [
        "Original · keep objects",
        "Plain text",
        "Blockquote",
        "Code block",
    ];

    pub fn show_paste_options(&mut self, cx: &mut Context<Self>) -> bool {
        if self.read_only || self.child_active() || self.ime_state.is_some() {
            return false;
        }
        let Some(item) = cx
            .read_from_clipboard()
            .filter(|item| item.text().is_some())
        else {
            return false;
        };
        self.slash_menu = None;
        self.paste_options = Some((item, 0));
        cx.notify();
        true
    }

    pub(crate) fn paste_option_key(&mut self, key: &str, shift: bool, cx: &mut Context<Self>) {
        let Some((item, index)) = self.paste_options.take() else {
            return;
        };
        match key {
            "up" | "down" | "tab" => {
                let n = Self::PASTE_MODES.len();
                let step = if key == "up" || (key == "tab" && shift) {
                    n - 1
                } else {
                    1
                };
                self.paste_options = Some((item, (index + step) % n));
            }
            "enter" if cx.read_from_clipboard().as_ref() == Some(&item) => {
                if let Some(text) = item.text() {
                    match index {
                        0..=2 => {
                            let mode =
                                [PasteMode::Original, PasteMode::Plain, PasteMode::Quote][index];
                            self.paste_item(&item, mode, cx);
                        }
                        _ => {
                            self.insert_code_block(self.selection.ordered_usize(), Some(&text));
                        }
                    }
                }
            }
            _ => {}
        }
        cx.notify();
    }

    pub fn paste(&mut self, plain: bool, cx: &mut Context<Self>) -> bool {
        if self.read_only {
            return false;
        }
        let Some(item) = cx.read_from_clipboard() else {
            return false;
        };
        if !plain
            && !self.child_active()
            && self.ime_state.is_none()
            && item
                .entries()
                .iter()
                .any(|e| matches!(e, gpui_kit::ClipboardEntry::Image(_)))
        {
            cx.emit(PasteImages(std::sync::Arc::new(item)));
            return true;
        }
        self.paste_item(
            &item,
            if plain {
                PasteMode::Plain
            } else {
                PasteMode::Original
            },
            cx,
        )
    }

    fn paste_item(
        &mut self,
        item: &gpui_kit::ClipboardItem,
        mode: PasteMode,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(text) = item.text() else {
            return false;
        };
        self.cancel_ime_composition();
        let mut objects = Vec::new();
        let sel = if self.child_active() {
            self.child_selection
        } else {
            self.selection
        }
        .ordered_range();
        if mode != PasteMode::Plain
            && let Some(fragment) = cx.try_global::<LocalFragment>()
            && item.metadata() == Some(&fragment.token)
            && text == fragment.text
            && (self.clipboard_scope == fragment.scope || !has_asset_references(&fragment.objects))
        {
            objects = fragment.objects.clone();
        }
        if !self.child_active()
            && mode != PasteMode::Quote
            && (text.contains('\n') || !objects.is_empty())
            && let Some(changed) = self.paste_code_lines(&text)
        {
            if changed {
                cx.notify();
            }
            return changed;
        }
        let in_quote = !self.child_active()
            && mode != PasteMode::Plain
            && (mode == PasteMode::Quote || text.contains('\n') || text.starts_with("> "))
            && writer_core::parse_xl(&self.snapshot)
                .blocks
                .iter()
                .any(|b| {
                    matches!(b.kind, writer_core::BlockKind::BlockQuote)
                        && b.source_range.start + 2 <= sel.start.0
                        && sel.start.0 <= b.source_range.end
                });
        let text = if in_quote || mode == PasteMode::Quote {
            quote_fragment(&text, in_quote, &mut objects)
        } else if mode == PasteMode::Original
            && !self.child_active()
            && let Some(changed) = self.paste_outline(&text, &objects)
        {
            if changed {
                cx.notify();
            }
            return changed;
        } else {
            text
        };
        let objects = objects
            .into_iter()
            .map(|mut obj| {
                regenerate_object_ids(&mut obj);
                obj.start.0 += sel.start.0;
                obj.end.0 += sel.start.0;
                ObjectOp::Insert(obj)
            })
            .collect::<Vec<_>>();
        let changed = if self.child_active() {
            // Only notes and annotations carry nested object references.
            let nested = self
                .active_footnote
                .as_ref()
                .and_then(|note| self.snapshot.object_by_id(&note.object_id))
                .is_some_and(|obj| {
                    matches!(
                        &obj.kind,
                        ObjectKind::Footnote { .. } | ObjectKind::Annotation { .. }
                    )
                });
            self.edit_child_with_objects(
                sel.start.0..sel.end.0,
                &text,
                if nested { objects } else { Vec::new() },
            )
        } else if !objects.is_empty() {
            let mut tx = EditTransaction::simple_text(
                &self.snapshot,
                TextEdit::replace(sel.start, sel.end, &text),
                self.selection,
                Selection::caret(ByteOffset(sel.start.0 + text.len())),
                false,
                "paste with objects",
            );
            tx.object_ops = objects;
            self.commit_transaction(tx)
        } else {
            self.insert_text_plain(&text, "paste text")
        };
        if changed {
            cx.notify();
        }
        changed
    }

    /// Cut current selection and return the cut text.
    pub fn cut_selection(&mut self) -> Option<String> {
        if self.selection.is_collapsed() {
            return None;
        }
        let text = self.selected_text();
        if let Some(changed) = self.delete_selected_branches() {
            return changed.then_some(text);
        }
        let r = self.selection.ordered_range();
        let tx = EditTransaction::simple_text(
            &self.snapshot,
            TextEdit::delete(r.start, r.end),
            self.selection,
            Selection::caret(r.start),
            false,
            "cut",
        );
        if self.commit_deletion(tx) {
            Some(text)
        } else {
            None
        }
    }

    /// Move caret to start or end of current paragraph (`Home` / `End`).
    pub fn move_line_boundary(&mut self, to_end: bool, extend_selection: bool) {
        self.quote_split = None;
        let src = self.snapshot.text_string();
        let pos = self.selection.head.0;
        let target = if to_end {
            src[pos..].find('\n').map_or(src.len(), |rel| pos + rel)
        } else {
            src[..pos].rfind('\n').map_or(0, |idx| idx + 1)
        };
        let target = Outline::new(&src, &self.snapshot.objects).visible_offset(&src, target, true);
        if extend_selection {
            self.selection.head = ByteOffset(target);
        } else {
            self.selection = Selection::caret(ByteOffset(target));
        }
    }

    /// Move caret by word (`Ctrl+Left` / `Ctrl+Right`).
    pub fn move_word(&mut self, forward: bool, extend_selection: bool) {
        self.quote_split = None;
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
        if let Some(obj) = self.snapshot.object_at_offset(ByteOffset(pos))
            && obj.start.0 < pos
        {
            pos = if forward { obj.end.0 } else { obj.start.0 };
        }
        let pos = Outline::new(&src, &self.snapshot.objects).visible_offset(&src, pos, forward);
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
    /// - Enter continues a quote. A second Enter or one on an empty paragraph exits it.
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

            let tab = " ".repeat(self.tab_width);
            let (insert_text, caret_offset) = if between_pair {
                // Split `{|}` -> `{\n  |\n}` with caret on the indented middle line
                let text = format!("\n{base_indent}{tab}\n{base_indent}");
                let caret = r.start.0 + 1 + base_indent.len() + self.tab_width;
                (text, caret)
            } else if opens_block {
                let text = format!("\n{base_indent}{tab}");
                let caret = r.start.0 + text.len();
                (text, caret)
            } else {
                let text = format!("\n{base_indent}");
                let caret = r.start.0 + text.len();
                (text, caret)
            };

            let tx = EditTransaction::simple_text(
                &self.snapshot,
                TextEdit::replace(r.start, r.end, insert_text),
                self.selection,
                Selection::caret(ByteOffset(caret_offset)),
                false,
                "code newline auto-indent",
            );
            return self.commit_transaction(tx);
        }

        // Quote continuation is independent of the list preference. The code
        // fence branch above has already handled literal lines starting in >.
        if line_prefix.starts_with("> ") || (line_prefix == ">" && line_suffix.is_empty()) {
            let exit = self.selection.is_collapsed()
                && line_prefix[1..].trim().is_empty()
                && (line_suffix.trim().is_empty() || self.quote_split == Some(r.start));
            let (start, end, replacement, label) = if exit {
                // Keep the preceding newline as the start of a normal paragraph.
                let end = if line_suffix.trim().is_empty() {
                    ByteOffset(line_end)
                } else {
                    r.start
                };
                (ByteOffset(line_start), end, "", "exit quote")
            } else {
                (r.start, r.end, "\n> ", "continue quote")
            };
            let changed = self.commit_transaction(EditTransaction::simple_text(
                &self.snapshot,
                TextEdit::replace(start, end, replacement),
                self.selection,
                Selection::caret(ByteOffset(start.0 + replacement.len())),
                false,
                label,
            ));
            if changed && !exit && !line_suffix.is_empty() {
                self.quote_split = Some(self.selection.head);
            }
            return changed;
        }

        if let Some(changed) = self.outline_enter(false, false) {
            return changed;
        }
        let continuation = "\n";
        let after = ByteOffset(r.start.0 + continuation.len());
        let tx = EditTransaction::simple_text(
            &self.snapshot,
            TextEdit::replace(r.start, r.end, continuation),
            self.selection,
            Selection::caret(after),
            false,
            "insert newline",
        );
        self.commit_transaction(tx)
    }

    /// Indent or outdent the current line (`Tab` / `Shift+Tab`).
    /// A list branch can only indent beneath an existing previous sibling.
    /// Tab width controls new levels. Existing levels keep their indentation.
    pub fn indent_current_line(&mut self, outdent: bool) -> bool {
        if self.ime_state.is_some() {
            return false;
        }
        let src = self.snapshot.text_string();
        if let Some(changed) = self.outline_indent(&src, outdent) {
            return changed;
        }
        let tab = " ".repeat(self.tab_width);
        let outdent_count = |line: &str| {
            if line.starts_with('\t') {
                1
            } else {
                line.bytes()
                    .take(self.tab_width)
                    .take_while(|b| *b == b' ')
                    .count()
            }
        };
        let ordered = self.selection.ordered_range();

        // Multi-line selection: indent or outdent every line intersecting the selection (E07)
        if !self.selection.is_collapsed() && src[ordered.start.0..ordered.end.0].contains('\n') {
            let first_line_start = src[..ordered.start.0].rfind('\n').map_or(0, |i| i + 1);
            let mut edits = Vec::new();
            let mut cursor = first_line_start;
            let mut total_delta: isize = 0;
            while cursor < ordered.end.0 {
                if outdent {
                    let remove_len = outdent_count(&src[cursor..]);
                    if remove_len > 0 {
                        edits.push(TextEdit::delete(
                            ByteOffset(cursor),
                            ByteOffset(cursor + remove_len),
                        ));
                        total_delta -= remove_len as isize;
                    }
                } else {
                    edits.push(TextEdit::insert(ByteOffset(cursor), &tab));
                    total_delta += self.tab_width as isize;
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
                base_content: Some(self.snapshot.content_id()),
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
        if outdent {
            let remove_len = outdent_count(&src[line_start..]);
            if remove_len == 0 {
                return false;
            }
            let new_head = pos.saturating_sub(remove_len).max(line_start);
            let tx = EditTransaction::simple_text(
                &self.snapshot,
                TextEdit::delete(ByteOffset(line_start), ByteOffset(line_start + remove_len)),
                self.selection,
                Selection::caret(ByteOffset(new_head)),
                false,
                "outdent line",
            );
            self.commit_transaction(tx)
        } else {
            let tx = EditTransaction::simple_text(
                &self.snapshot,
                TextEdit::insert(ByteOffset(line_start), &tab),
                self.selection,
                Selection::caret(ByteOffset(pos + self.tab_width)),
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
        if prefix.is_empty() || suffix.is_empty() {
            return false;
        }
        let doc = writer_core::parse_xl_str(&src, &self.snapshot.objects);
        // Collapsed caret: insert `prefix + suffix` and place caret between delimiters (E06)
        if r.start == r.end {
            if !doc.blocks.iter().any(|b| {
                b.source_range.start <= r.start.0
                    && r.end.0 <= b.source_range.end
                    && body_start(b, &src, &self.snapshot.objects).is_some()
            }) {
                return false;
            }
            let pair = format!("{prefix}{suffix}");
            let caret_mid = ByteOffset(r.start.0 + prefix.len());
            let tx = EditTransaction::simple_text(
                &self.snapshot,
                TextEdit::insert(r.start, pair),
                self.selection,
                Selection::caret(caret_mid),
                false,
                label,
            );
            return self.commit_transaction(tx);
        }

        let mut parts = Vec::new();
        for block in &doc.blocks {
            let Some(body_start) = body_start(block, &src, &self.snapshot.objects) else {
                continue;
            };
            let mut a = body_start.max(r.start.0);
            let mut b = block.source_range.end.min(r.end.0);
            if a >= b {
                continue;
            }
            // Keep indentation, whitespace and structural markers outside spans.
            let segment = &src[a..b];
            if segment.trim().is_empty() {
                continue;
            }
            a += segment.len() - segment.trim_start().len();
            b -= segment.len() - segment.trim_end().len();
            let wrapped = b - a >= prefix.len() + suffix.len()
                && src[a..b].starts_with(prefix)
                && src[a..b].ends_with(suffix);
            parts.push((a, b, wrapped));
        }
        let remove = parts.iter().all(|p| p.2);
        let mut edits = Vec::new();
        for (a, b, wrapped) in parts {
            if remove {
                edits.push(TextEdit::delete(
                    ByteOffset(a),
                    ByteOffset(a + prefix.len()),
                ));
                edits.push(TextEdit::delete(
                    ByteOffset(b - suffix.len()),
                    ByteOffset(b),
                ));
            } else if !wrapped {
                edits.push(TextEdit::insert(ByteOffset(a), prefix));
                edits.push(TextEdit::insert(ByteOffset(b), suffix));
            }
        }
        self.format_edits(edits, label)
    }

    /// Apply a block command across each selected line. An existing heading
    /// changes level in place. Fences and code contents are never modified.
    pub fn toggle_line_prefix(&mut self, prefix: &str, label: &str) -> bool {
        if self.ime_state.is_some() || prefix.is_empty() {
            return false;
        }
        let src = self.snapshot.text_string();
        let sel = self.selection.ordered_usize();
        let doc = writer_core::parse_xl_str(&src, &self.snapshot.objects);
        let mut lines = Vec::new();
        for b in &doc.blocks {
            let start = b.source_range.start;
            let end = b.source_range.end;
            if sel.start > end || start > sel.end || (start == sel.end && !sel.is_empty()) {
                continue;
            }
            let Some(body) = body_start(b, &src, &self.snapshot.objects) else {
                continue;
            };
            if !sel.is_empty() && src[start..end].trim().is_empty() {
                continue;
            }
            let current = &src[start..body];
            let same = current == prefix
                || prefix.starts_with('#') && current.trim_end() == prefix.trim_end();
            lines.push((start, body, same));
        }
        let remove = lines.iter().all(|line| line.2);
        let edits = lines
            .into_iter()
            .filter(|line| remove || !line.2)
            .map(|(start, body, _)| {
                TextEdit::replace(
                    ByteOffset(start),
                    ByteOffset(body),
                    if remove { "" } else { prefix },
                )
            })
            .collect();
        self.format_edits(edits, label)
    }

    fn format_edits(&mut self, edits: Vec<TextEdit>, label: &str) -> bool {
        if edits.is_empty() {
            return false;
        }
        let mut after = self.selection;
        for edit in edits.iter().rev() {
            for position in [&mut after.anchor, &mut after.head] {
                let bias = if !self.selection.is_collapsed()
                    && *position == self.selection.ordered_range().start
                {
                    writer_core::AnchorBias::Left
                } else {
                    writer_core::AnchorBias::Right
                };
                *position = writer_core::coords::relocate_offset(
                    *position,
                    bias,
                    edit.start,
                    edit.end,
                    edit.replacement.len(),
                );
            }
        }
        self.commit_transaction(EditTransaction {
            id: writer_core::TransactionId::generate(),
            base_rev: self.snapshot.rev,
            base_content: Some(self.snapshot.content_id()),
            edits,
            object_ops: Vec::new(),
            selection_before: self.selection,
            selection_after: after,
            mergeable: false,
            label: label.to_string(),
        })
    }

    /// Insert the note at the end of a selection, preserving its contents.
    pub fn insert_footnote(&mut self) -> bool {
        let at = self.selection.ordered_range().end.0;
        self.insert_labeled_object(at..at, SlashCommandKind::Footnote, "")
    }

    pub fn note_link_at(
        &self,
        at: ByteOffset,
        object: Option<&writer_core::ObjectId>,
    ) -> Option<String> {
        if let Some(ObjectKind::Link { url: Some(url), .. }) = object
            .and_then(|id| self.snapshot.object_by_id(id))
            .map(|o| &o.kind)
            && url.starts_with("writer-local://sheet/")
        {
            return Some(url.clone());
        }
        let text = self.snapshot.text_string();
        for block in writer_core::xl::parse_for_display(&self.snapshot).blocks {
            for span in block.spans {
                if span.has_link_destination()
                    && span.full_range.start <= at.0
                    && at.0 <= span.full_range.end
                {
                    let value = text[span.content_range.end + 2..span.full_range.end - 1].trim();
                    let url = value
                        .strip_prefix('<')
                        .and_then(|s| s.split_once('>'))
                        .map(|(url, _)| url)
                        .unwrap_or_else(|| value.split_whitespace().next().unwrap_or(""));
                    if url.starts_with("writer-local://sheet/") {
                        return Some(url.to_owned());
                    }
                }
            }
        }
        None
    }

    pub fn insert_link(&mut self) -> bool {
        let selection = self.selection.ordered_usize();
        if self.selected_text().contains('\n')
            || self
                .snapshot
                .objects
                .iter()
                .any(|o| selection.start < o.end.0 && selection.end > o.start.0)
        {
            self.toggle_inline_wrapper("[", "]", "toggle link")
        } else {
            self.insert_labeled_object(selection, SlashCommandKind::Link, &self.selected_text())
        }
    }

    fn insert_labeled_object(
        &mut self,
        range: Range<usize>,
        kind: SlashCommandKind,
        label: &str,
    ) -> bool {
        if self.ime_state.is_some() || self.child_active() {
            return false;
        }
        let (source, payload) = match kind {
            SlashCommandKind::Footnote => (
                "(fn)".to_string(),
                ObjectKind::Footnote {
                    body: SubDocument::new(""),
                },
            ),
            SlashCommandKind::Annotation => (
                "{Note}".to_string(),
                ObjectKind::Annotation {
                    note: SubDocument::new(""),
                },
            ),
            SlashCommandKind::Link => {
                let label = if label.is_empty() { "Link" } else { label };
                (
                    format!("[{label}]"),
                    ObjectKind::Link {
                        target_heading: None,
                        url: None,
                        fallback_label: label.into(),
                    },
                )
            }
            _ => return false,
        };
        let start = ByteOffset(range.start);
        let end = ByteOffset(range.start + source.len());
        let id = ObjectId::generate();
        let mut tx = EditTransaction::simple_text(
            &self.snapshot,
            TextEdit::replace(start, ByteOffset(range.end), source),
            self.selection,
            Selection::caret(end),
            false,
            format!("insert {}", kind.label()),
        );
        tx.object_ops
            .push(ObjectOp::Insert(writer_core::InlineObject {
                id: id.clone(),
                start,
                end,
                kind: payload,
            }));
        self.commit_transaction(tx) && self.open_footnote(&id)
    }

    /// Move caret up/down by one VISUAL (wrapped) line using collected `LeafGeometry`,
    /// preserving horizontal `desired_x_px` across consecutive vertical moves.
    /// Falls back to paragraph-level navigation if layout geometry is unavailable (e.g. headless tests).
    pub fn move_vertical(&mut self, delta: isize, extend_selection: bool) {
        self.quote_split = None;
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
                    proj.display_to_source(cur_block, 0)
                } else {
                    ByteOffset(proj.blocks[cur_block].source_range.end)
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

    pub fn child_dirty(&self) -> bool {
        !self.child_undo.is_empty()
    }

    pub fn child_active(&self) -> bool {
        self.active_table.is_some() || self.active_footnote.is_some()
    }

    fn child_text(&self) -> Option<&str> {
        if let Some(note) = &self.active_footnote {
            return Some(&note.draft_body);
        }
        let t = self.active_table.as_ref()?;
        let cell = t.rows.get(t.active_row)?.get(t.active_col)?;
        Some(if cell.is_placeholder { "" } else { &cell.text })
    }

    fn child_state(&self) -> ChildState {
        ChildState {
            note: self.active_footnote.clone(),
            table: self.active_table.clone(),
            objects: self.child_objects.clone(),
            selection: self.child_selection,
        }
    }

    fn checkpoint_child(&mut self) {
        self.child_undo.push(self.child_state());
        self.child_redo.clear();
    }

    fn restore_child(&mut self, redo: bool) -> bool {
        if self.read_only || !self.child_active() {
            return false;
        }
        let stack = if redo {
            &mut self.child_redo
        } else {
            &mut self.child_undo
        };
        let Some(state) = stack.pop() else {
            return false;
        };
        let previous = self.child_state();
        if redo {
            self.child_undo.push(previous);
        } else {
            self.child_redo.push(previous);
        }
        let ret = self
            .active_footnote
            .as_ref()
            .map(|n| n.return_selection)
            .or_else(|| self.active_table.as_ref().map(|t| t.return_selection))
            .unwrap();
        self.active_table = state.table;
        if let Some(t) = &mut self.active_table {
            t.return_selection = ret;
        }
        self.active_footnote = state.note;
        if let Some(n) = &mut self.active_footnote {
            n.return_selection = ret;
        }
        self.child_objects = state.objects;
        self.child_selection = state.selection;
        self.child_goal_x = None;
        self.child_geometry = None;
        self.ime_state = None;
        true
    }

    /// Search results use source bytes inside the active note or table cell.
    pub fn select_child_range(&mut self, range: Range<usize>) {
        self.child_goal_x = None;
        if let Some(text) = self.child_text() {
            self.child_selection = snap_selection(
                text,
                &self.child_objects,
                Selection::range(ByteOffset(range.start), ByteOffset(range.end)),
            );
        }
    }

    fn edit_child(&mut self, range: Range<usize>, text: &str) -> bool {
        self.edit_child_with_objects(range, text, Vec::new())
    }

    fn edit_child_with_objects(
        &mut self,
        range: Range<usize>,
        text: &str,
        object_ops: Vec<ObjectOp>,
    ) -> bool {
        if self.read_only {
            return false;
        }
        let Some(src) = self.child_text() else {
            return false;
        };
        if range.is_empty() && text.is_empty() {
            return false;
        }
        let mut draft = SheetSnapshot::new(
            self.snapshot.id.clone(),
            self.snapshot.group_id.clone(),
            src,
        );
        if self.active_footnote.is_some() {
            draft.objects = self.child_objects.clone();
        }
        let after = Selection::caret(ByteOffset(range.start + text.len()));
        let mut tx = EditTransaction::simple_text(
            &draft,
            TextEdit::replace(ByteOffset(range.start), ByteOffset(range.end), text),
            self.child_selection,
            after,
            false,
            "edit object draft",
        );
        tx.object_ops = object_ops;
        let Ok((next, _)) = apply_transaction(&draft, &tx) else {
            return false;
        };
        self.checkpoint_child();
        if let Some(note) = self.active_footnote.as_mut() {
            note.draft_body = next.text_string();
            self.child_objects = next.objects;
        } else if let Some(t) = self.active_table.as_mut() {
            t.rows[t.active_row][t.active_col] = writer_core::TableCell::value(next.text_string());
        } else {
            return false;
        }
        self.select_child_range(after.ordered_usize());
        true
    }

    fn reset_child(&mut self) {
        self.child_undo.clear();
        self.child_redo.clear();
        self.child_geometry = None;
        self.child_objects.clear();
        self.paste_options = None;
        self.slash_menu = None;
    }

    fn enter_child(&mut self) {
        self.ime_state = None;
        self.child_goal_x = None;
        self.child_selection = Selection::caret(ByteOffset(self.child_text().map_or(0, str::len)));
        self.child_geometry = None;
        self.focus_generation += 1;
    }

    pub fn select_table_cell(&mut self, row: usize, col: usize) {
        if let Some(t) = &mut self.active_table
            && t.rows.get(row).is_some_and(|r| col < r.len())
        {
            t.active_row = row;
            t.active_col = col;
            self.enter_child();
        }
    }

    pub(crate) fn child_key(&mut self, key: &str, ctrl: bool, shift: bool) {
        let table = self.active_table.is_some();
        if self.ime_state.is_some() {
            if key == "escape" {
                self.cancel_ime_composition();
            }
            return;
        }
        if ctrl && key == "z" {
            self.restore_child(shift);
            return;
        }
        if key == "escape" || (key == "enter" && ctrl) {
            if table {
                self.close_table(key == "enter");
            } else {
                self.close_footnote(key == "enter");
            }
            return;
        }
        if let Some(table) = &self.active_table {
            if ctrl && shift {
                match key {
                    "down" => return self.table_add_row(),
                    "up" => return self.table_remove_row(),
                    "right" => return self.table_add_col(),
                    "left" => return self.table_remove_col(),
                    _ => {}
                }
            }
            match key {
                "tab" if !shift && !ctrl && table.at_last_cell() => {
                    return self.edit_table_shape(|table| {
                        table.append_row();
                        table.active_col = 0;
                    });
                }
                "tab" => {
                    let cols = table.rows.first().map_or(0, Vec::len);
                    if cols == 0 {
                        return;
                    }
                    let i = (table.active_row * cols + table.active_col)
                        .saturating_add_signed(if shift { -1 } else { 1 });
                    self.select_table_cell(i / cols, i % cols);
                    return;
                }
                // Enter advances one row. Arrows belong to the text editor
                // even at the first and last grapheme of a cell.
                "enter" if !shift && !ctrl => {
                    self.table_move_cell(1, 0);
                    return;
                }
                _ => {}
            }
        }
        let Some(src) = self.child_text() else {
            return;
        };
        let pos = self.child_selection.head.0;
        let range = self.child_selection.ordered_usize();
        let step = |right| step_boundary(src, &self.child_objects, pos, right);
        let target = match key {
            "a" if ctrl => {
                self.select_child_range(0..src.len());
                return;
            }
            "left" if !shift && !range.is_empty() => range.start,
            "right" if !shift && !range.is_empty() => range.end,
            "left" => step(false),
            "right" => step(true),
            "home" if !ctrl => src[..pos].rfind('\n').map_or(0, |i| i + 1),
            "end" if !ctrl => src[pos..].find('\n').map_or(src.len(), |i| pos + i),
            "up" | "down" if !ctrl && self.child_geometry.is_some() => {
                let g = self.child_geometry.as_ref().unwrap();
                let mut point = Self::child_caret_position(g, self.child_selection);
                let bounds = g.bounds();
                let x = self.child_goal_x.unwrap_or(point.x - bounds.left());
                point.x = bounds.left() + x;
                point.y += g.line_height() * if key == "up" { -0.5 } else { 1.5 };
                let target = if point.y < bounds.top() {
                    Caret::new(0)
                } else if point.y >= bounds.bottom() {
                    Caret::new(src.len())
                } else {
                    g.caret_for_position(point)
                };
                self.select_child_caret(target, shift);
                self.child_goal_x = Some(x);
                return;
            }
            "home" | "up" => 0,
            "end" | "down" => src.len(),
            "backspace" | "delete" => {
                let remove = if !range.is_empty() {
                    range
                } else if key == "backspace" {
                    step(false)..pos
                } else {
                    pos..step(true)
                };
                self.edit_child(remove, "");
                return;
            }
            "enter" | "tab" => {
                self.edit_child(range, if key == "enter" { "\n" } else { "\t" });
                return;
            }
            _ => return,
        };
        let anchor = if shift {
            self.child_selection.anchor.0
        } else {
            target
        };
        self.select_child_range(anchor..target);
    }

    pub(crate) fn child_display(&self) -> (String, Selection) {
        let mut text = self.child_text().unwrap_or_default().to_owned();
        let cursor = if let Some(state) = &self.ime_state {
            let range = state.overlay.replace_source_range.clone();
            text.replace_range(range.clone(), &state.overlay.text);
            let selection = bytes_for_utf16(
                &state.overlay.text,
                state.overlay.selected_utf16_in_preedit.clone(),
            );
            Selection::range(
                ByteOffset(range.start + selection.start),
                ByteOffset(range.start + selection.end),
            )
        } else {
            self.child_selection
        };
        (text, cursor)
    }

    // A soft wrap has a single byte offset but two visual caret positions.
    // Use the same affinity for navigation, painting, scrolling and the IME.
    pub(crate) fn child_caret_position(g: &LeafGeometry, selection: Selection) -> Point<Pixels> {
        let byte = selection.head.0.min(g.len());
        g.position_for_caret(match selection.affinity {
            writer_core::CaretAffinity::Upstream => Caret::upstream(byte),
            writer_core::CaretAffinity::Downstream => Caret::new(byte),
        })
    }

    fn select_child_caret(&mut self, caret: Caret, extend: bool) {
        let anchor = if extend {
            self.child_selection.anchor.0
        } else {
            caret.index
        };
        self.select_child_range(anchor..caret.index);
        if caret.affinity == CaretAffinity::Upstream {
            self.child_selection.affinity = writer_core::CaretAffinity::Upstream;
        }
    }

    pub(crate) fn child_hit(&mut self, point: Point<Pixels>, extend: bool) {
        if let Some(geometry) = &self.child_geometry {
            let caret = geometry.caret_for_position(point);
            self.cancel_ime_composition();
            self.select_child_caret(caret, extend);
        }
    }

    pub(crate) fn is_equation(&self, id: &ObjectId) -> bool {
        self.snapshot
            .object_by_id(id)
            .is_some_and(|o| matches!(o.kind, ObjectKind::Equation { .. }))
    }

    /// Non-table objects share the draft editor. Only the editable field
    /// changes. Asset references, labels, and equation mode stay intact.
    pub fn open_footnote(&mut self, object_id: &ObjectId) -> bool {
        if self.child_dirty() {
            return false;
        }
        let Some(obj) = self.snapshot.object_by_id(object_id) else {
            return false;
        };
        let mut nested = Vec::new();
        let draft_body = match &obj.kind {
            ObjectKind::Footnote { body } | ObjectKind::Annotation { note: body } => {
                nested = body.objects.clone();
                body.source.clone()
            }
            ObjectKind::Link { url, .. } => url.clone().unwrap_or_default(),
            ObjectKind::Image { caption, .. } => caption.clone(),
            ObjectKind::Video { url, .. } => url.clone(),
            ObjectKind::Equation { latex, .. } => latex.clone(),
            ObjectKind::Table { .. } => return false,
        };
        let note = ActiveFootnotePopover {
            object_id: obj.id.clone(),
            draft_body,
            return_selection: Selection::range(obj.start, obj.end),
        };
        self.cancel_ime_composition();
        self.reset_child();
        self.active_table = None;
        self.child_objects = nested;
        self.active_footnote = Some(note);
        self.enter_child();
        true
    }

    pub(crate) fn child_title(&self) -> &'static str {
        match self
            .active_footnote
            .as_ref()
            .and_then(|n| self.snapshot.object_by_id(&n.object_id))
            .map(|o| &o.kind)
        {
            Some(ObjectKind::Annotation { .. }) => "Annotation",
            Some(ObjectKind::Link { .. }) => "Link · URL or #heading",
            Some(ObjectKind::Image { .. }) => "Image caption",
            Some(ObjectKind::Video { .. }) => "Video URL",
            Some(ObjectKind::Equation { .. }) => "Equation · LaTeX",
            _ => "Footnote",
        }
    }

    fn edited_kind(&self, note: &ActiveFootnotePopover) -> Option<ObjectKind> {
        let mut kind = self.snapshot.object_by_id(&note.object_id)?.kind.clone();
        let text = note.draft_body.clone();
        match &mut kind {
            ObjectKind::Footnote { body } | ObjectKind::Annotation { note: body } => {
                *body = SubDocument {
                    source: text,
                    objects: self.child_objects.clone(),
                };
            }
            ObjectKind::Link { url, .. } => *url = (!text.trim().is_empty()).then_some(text),
            ObjectKind::Image { caption, .. } => *caption = text,
            ObjectKind::Video { url, .. } => *url = text,
            ObjectKind::Equation { latex, .. } => *latex = text,
            ObjectKind::Table { .. } => return None,
        }
        Some(kind)
    }

    pub fn close_footnote(&mut self, commit: bool) {
        self.cancel_ime_composition();
        let Some(popover) = self.active_footnote.take() else {
            return;
        };
        let after_sel = if commit {
            Selection::caret(popover.return_selection.ordered_range().end)
        } else {
            popover.return_selection
        };
        if commit
            && let Some(kind) = self.edited_kind(&popover)
            && self
                .snapshot
                .object_by_id(&popover.object_id)
                .is_some_and(|obj| obj.kind != kind)
        {
            let tx = EditTransaction {
                id: writer_core::TransactionId::generate(),
                base_rev: self.snapshot.rev,
                base_content: Some(self.snapshot.content_id()),
                edits: Vec::new(),
                object_ops: vec![ObjectOp::UpdateKind {
                    id: popover.object_id,
                    kind: kind.clone(),
                }],
                selection_before: self.selection,
                selection_after: after_sel,
                mergeable: false,
                label: "Edit object".into(),
            };
            if !self.commit_transaction(tx) {
                self.interrupted_draft = Some(kind);
            }
        }
        self.set_selection(after_sel);
        self.reset_child();
        self.focus_generation += 1;
    }

    pub(crate) fn copy_interrupted(&mut self, cx: &mut Context<Self>) {
        let Some(kind) = self.interrupted_draft.take() else {
            return;
        };
        let source = match &kind {
            ObjectKind::Footnote { .. } => "(fn)".to_owned(),
            ObjectKind::Table { .. } => "(tbl)".to_owned(),
            ObjectKind::Annotation { .. } => "{Note}".to_owned(),
            ObjectKind::Link { fallback_label, .. } => format!("[{fallback_label}]"),
            ObjectKind::Equation { latex, is_block } => {
                let delim = if *is_block { "$$" } else { "$" };
                format!("{delim}{latex}{delim}")
            }
            ObjectKind::Image { caption, .. } => format!("![{caption}]"),
            ObjectKind::Video { url, .. } => url.clone(),
        };
        let token = format!("writer/v1/{}", ObjectId::generate().0);
        let objects = vec![writer_core::InlineObject {
            id: ObjectId::generate(),
            start: ByteOffset::ZERO,
            end: ByteOffset(source.len()),
            kind,
        }];
        cx.set_global(LocalFragment {
            scope: self.clipboard_scope.clone(),
            token: token.clone(),
            text: source.clone(),
            objects,
        });
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string_with_metadata(
            source, token,
        ));
        cx.notify();
    }

    /// Open interactive Table editor popover for a `(tbl)` object (O04).
    pub fn open_table(&mut self, object_id: &ObjectId) -> bool {
        if self.child_dirty() {
            return false;
        }
        let Some((id, start, end, caption, mut rows)) =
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
        self.reset_child();
        self.active_footnote = None;
        self.slash_menu = None;
        // Imported tables may be empty or ragged. Keep the editable draft
        // rectangular so navigation and structural edits always have a cell.
        let columns = rows.iter().map(Vec::len).max().unwrap_or(0).max(1);
        if rows.is_empty() {
            rows.push(Vec::new());
        }
        for row in &mut rows {
            row.resize_with(columns, || writer_core::TableCell::placeholder(""));
        }
        self.active_table = Some(ActiveTableEditor {
            object_id: id,
            caption,
            rows,
            active_row: 0,
            active_col: 0,
            return_selection: Selection::range(start, end),
        });
        self.enter_child();
        true
    }

    /// Close interactive Table editor; `commit == true` persists cells into an atomic undoable transaction.
    pub fn close_table(&mut self, commit: bool) {
        self.cancel_ime_composition();
        let Some(tbl) = self.active_table.take() else {
            return;
        };
        let after_sel = if commit {
            Selection::caret(tbl.return_selection.ordered_range().end)
        } else {
            tbl.return_selection
        };
        let kind = ObjectKind::Table {
            caption: tbl.caption,
            rows: tbl.rows,
        };
        if commit
            && self.child_dirty()
            && self
                .snapshot
                .object_by_id(&tbl.object_id)
                .is_some_and(|obj| obj.kind != kind)
        {
            let tx = EditTransaction {
                id: writer_core::TransactionId::generate(),
                base_rev: self.snapshot.rev,
                base_content: Some(self.snapshot.content_id()),
                edits: Vec::new(),
                object_ops: vec![ObjectOp::UpdateKind {
                    id: tbl.object_id,
                    kind: kind.clone(),
                }],
                selection_before: self.selection,
                selection_after: after_sel,
                mergeable: false,
                label: "edit table".to_string(),
            };
            if !self.commit_transaction(tx) {
                self.interrupted_draft = Some(kind);
            }
        }
        self.set_selection(after_sel);
        self.reset_child();
        self.focus_generation += 1;
    }

    /// Type text into the currently active cell of the open Table editor (clears placeholder on first edit).
    pub fn table_input_text(&mut self, text: &str) -> bool {
        self.active_table.is_some() && self.edit_child(self.child_selection.ordered_usize(), text)
    }

    pub fn table_backspace(&mut self) -> bool {
        if self.active_table.is_none() {
            return false;
        }
        self.child_key("backspace", false, false);
        true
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
        self.enter_child();
        true
    }

    // All four operations share the same draft history as cell text. Never
    // consume a history entry when the last row or column cannot be removed.
    fn edit_table_shape(&mut self, edit: impl FnOnce(&mut ActiveTableEditor)) {
        if self.read_only || self.ime_state.is_some() || self.active_table.is_none() {
            return;
        }
        self.checkpoint_child();
        if let Some(tbl) = &mut self.active_table {
            edit(tbl);
            self.enter_child();
        }
    }

    pub fn table_add_row(&mut self) {
        self.edit_table_shape(ActiveTableEditor::append_row);
    }

    pub fn table_add_col(&mut self) {
        self.edit_table_shape(|table| {
            table.active_col = table.rows[0].len();
            for row in &mut table.rows {
                row.push(writer_core::TableCell::placeholder(""));
            }
        });
    }

    pub fn table_remove_row(&mut self) {
        if self.active_table.as_ref().is_some_and(|t| t.rows.len() > 1) {
            self.edit_table_shape(|table| {
                table.rows.remove(table.active_row);
                table.active_row = table.active_row.min(table.rows.len() - 1);
            });
        }
    }

    pub fn table_remove_col(&mut self) {
        if self
            .active_table
            .as_ref()
            .is_some_and(|t| t.rows[0].len() > 1)
        {
            self.edit_table_shape(|table| {
                for row in &mut table.rows {
                    row.remove(table.active_col);
                }
                table.active_col = table.active_col.min(table.rows[0].len() - 1);
            });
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
        self.reset_child();
        self.active_footnote = None;
        self.active_table = None;
        self.slash_menu = None;
        self.paste_options = None;
        self.next_block_id = next.text_string().split('\n').count() as u64;
        self.block_ids = (0..self.next_block_id).collect();
        self.snapshot = next;
        self.find_ranges.clear();
        self.history = HistoryStack::new();
        self.set_selection(Selection::caret(ByteOffset::ZERO));
        self.focus_generation += 1;
        self.layout_generation += 1;
        self.inline_layout = None;
        self.hit_map = HitMap::default();
    }

    pub fn cancel_ime_composition(&mut self) {
        if let Some(state) = self.ime_state.take() {
            self.selection = state.original_selection;
        }
    }

    /// The per-keystroke path needs the language of one fence. Do not
    /// construct an AST or parse every inline equation on every character.
    pub fn code_block_language_at(&self, pos: usize) -> Option<String> {
        let src = self.snapshot.text_string();
        let before = src.get(..pos)?;
        if !before.contains("```") && !before.contains("'''") {
            return None;
        }
        let mut scanner = writer_core::xl::BlockScanner::default();
        let mut offset = 0;
        for line in src.split('\n') {
            let (kind, _) = scanner.scan(line, offset, &self.snapshot.objects);
            if pos <= offset + line.len() {
                return match kind {
                    writer_core::BlockKind::CodeBlock {
                        fence_lang,
                        role: writer_core::CodeLineRole::Body,
                    } => Some(fence_lang),
                    _ => None,
                };
            }
            offset += line.len() + 1;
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
        self.apply_peer_sync_batch(next_snapshot, peer_history, std::slice::from_ref(peer_tx));
    }

    pub fn apply_peer_sync_batch(
        &mut self,
        next_snapshot: SheetSnapshot,
        peer_history: HistoryStack,
        peer_txs: &[EditTransaction],
    ) {
        if self.snapshot.id != next_snapshot.id || self.snapshot.rev >= next_snapshot.rev {
            return;
        }
        self.cancel_ime_composition();
        let mut sel = self.selection;
        let base_rev = self.snapshot.rev;
        let unchanged = |snapshot: &SheetSnapshot, id: &ObjectId| {
            let new = next_snapshot.object_by_id(id)?;
            (snapshot.object_by_id(id)?.kind == new.kind)
                .then(|| Selection::range(new.start, new.end))
        };
        if let Some(mut note) = self.active_footnote.take() {
            if let Some(range) = unchanged(&self.snapshot, &note.object_id) {
                note.return_selection = range;
                self.active_footnote = Some(note);
            } else {
                self.interrupted_draft = self.edited_kind(&note);
                self.reset_child();
                self.focus_generation += 1;
            }
        }
        if let Some(mut table) = self.active_table.take() {
            if let Some(range) = unchanged(&self.snapshot, &table.object_id) {
                table.return_selection = range;
                self.active_table = Some(table);
            } else {
                self.interrupted_draft = Some(ObjectKind::Table {
                    caption: table.caption,
                    rows: table.rows,
                });
                self.reset_child();
                self.focus_generation += 1;
            }
        }
        let edits: Vec<_> = peer_txs
            .iter()
            .filter(|tx| tx.base_rev >= base_rev)
            .collect();
        for (i, tx) in edits.iter().enumerate() {
            if tx.label.ends_with(outline::MOVE_BRANCH)
                && let Some(movement) =
                    outline::BranchMove::from_tx(&self.snapshot.text_string(), tx)
            {
                sel = movement.selection(sel);
                movement.rotate(&mut self.block_ids);
            } else {
                // Each transaction is expressed in *pre-edit* coordinates.
                // Relocate right to left within a transaction, oldest tx first.
                let mut edits: Vec<_> = tx.edits.iter().collect();
                edits.sort_by_key(|e| (e.start, e.end));
                for e in edits.into_iter().rev() {
                    for position in [&mut sel.head, &mut sel.anchor] {
                        *position = writer_core::coords::relocate_offset(
                            *position,
                            writer_core::AnchorBias::Right,
                            e.start,
                            e.end,
                            e.replacement.len(),
                        );
                    }
                }
                self.relocate_blocks(tx);
            }
            if i + 1 < edits.len()
                && let Ok((next, _)) = apply_transaction(&self.snapshot, tx)
            {
                self.snapshot = next;
            }
        }
        let count = next_snapshot.text_string().split('\n').count();
        if self.block_ids.len() != count {
            self.block_ids = (self.next_block_id..self.next_block_id + count as u64).collect();
            self.next_block_id += count as u64;
        }
        self.snapshot = next_snapshot;
        self.find_ranges.clear();
        self.history = peer_history;
        self.set_selection(sel);
        self.inline_layout = None;
        self.hit_map = HitMap::default();
    }

    pub fn undo(&mut self) -> bool {
        if self.read_only || self.child_active() {
            return false;
        }
        self.cancel_ime_composition();
        match self.history.undo(&self.snapshot) {
            Ok(Some((next, sel, tx))) => {
                self.relocate_blocks(&tx);
                self.snapshot = next;
                self.set_selection(sel);
                self.record_transaction(tx);
                true
            }
            _ => false,
        }
    }

    pub fn redo(&mut self) -> bool {
        if self.read_only || self.child_active() {
            return false;
        }
        self.cancel_ime_composition();
        match self.history.redo(&self.snapshot) {
            Ok(Some((next, sel, tx))) => {
                self.relocate_blocks(&tx);
                self.snapshot = next;
                self.set_selection(sel);
                self.record_transaction(tx);
                true
            }
            _ => false,
        }
    }

    pub fn commit_transaction(&mut self, tx: EditTransaction) -> bool {
        if self.read_only || self.child_active() {
            return false;
        }
        match apply_transaction(&self.snapshot, &tx) {
            Ok((next, entry)) => {
                self.finish_transaction(tx, next, entry);
                true
            }
            Err(_) => false,
        }
    }

    fn finish_transaction(
        &mut self,
        tx: EditTransaction,
        next: SheetSnapshot,
        entry: writer_core::transaction::HistoryEntry,
    ) {
        self.relocate_blocks(&tx);
        self.snapshot = next;
        self.set_selection(tx.selection_after);
        self.history.push(entry);
        self.record_transaction(tx);
    }

    fn source_bytes_to_utf16_range(&self, r: Range<usize>) -> Range<usize> {
        if let Some(src) = self.child_text() {
            let convert = |i: usize| src[..src.floor_char_boundary(i)].encode_utf16().count();
            return convert(r.start)..convert(r.end);
        }
        byte_to_utf16(&self.snapshot.rope, ByteOffset(r.start)).0
            ..byte_to_utf16(&self.snapshot.rope, ByteOffset(r.end)).0
    }

    fn input_range(&self, requested: Option<Range<usize>>) -> Range<usize> {
        let mut range = match requested {
            Some(r) => r,
            None => {
                return self
                    .ime_state
                    .as_ref()
                    .map(|s| s.overlay.replace_source_range.clone())
                    .unwrap_or_else(|| {
                        if self.child_active() {
                            self.child_selection
                        } else {
                            self.selection
                        }
                        .ordered_usize()
                    });
            }
        };
        if let Some(state) = &self.ime_state {
            // IMEs send offsets in the *displayed* string. The preedit overlay
            // may be longer or shorter than the original selection.
            let old = self.source_bytes_to_utf16_range(state.overlay.replace_source_range.clone());
            let end = old.start + state.overlay.text.encode_utf16().count();
            let map = |offset: usize, right: bool| {
                if offset <= old.start {
                    offset
                } else if offset >= end {
                    old.end.saturating_add(offset - end)
                } else if right {
                    old.end
                } else {
                    old.start
                }
            };
            range = map(range.start, false)..map(range.end, true);
        }
        if let Some(text) = self.child_text() {
            return bytes_for_utf16(text, range);
        }
        let convert = |i| utf16_to_byte(&self.snapshot.rope, Utf16Offset(i)).0;
        convert(range.start)..convert(range.end.max(range.start))
    }
}

/// Byte after structural XL markers. Parsing decides which lines are editable.
fn body_start(
    block: &writer_core::ParsedBlock,
    text: &str,
    objects: &[writer_core::InlineObject],
) -> Option<usize> {
    use writer_core::BlockKind;
    let line = &text[block.source_range.clone()];
    let at = block.source_range.start;
    match &block.kind {
        BlockKind::Paragraph => Some(at),
        BlockKind::Heading { title_range, .. } => Some(title_range.start),
        BlockKind::BlockQuote => Some(at + line.len().min(2)),
        BlockKind::UnorderedList { .. } | BlockKind::OrderedList { .. } => {
            Some(at + writer_core::xl::list_prefix(line, at, objects).len_bytes)
        }
        _ => None,
    }
}

fn bytes_for_utf16(text: &str, r: Range<usize>) -> Range<usize> {
    let to_byte = |i| {
        let mut offset = 0;
        for (byte, ch) in text.char_indices() {
            offset += ch.len_utf16();
            if offset > i {
                return byte;
            }
        }
        text.len()
    };
    to_byte(r.start)..to_byte(r.end.max(r.start))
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
        let mut text = self
            .child_text()
            .map(str::to_string)
            .unwrap_or_else(|| self.snapshot.text_string());
        if let Some(state) = &self.ime_state {
            text.replace_range(
                state.overlay.replace_source_range.clone(),
                &state.overlay.text,
            );
        }
        let bytes = bytes_for_utf16(&text, range_utf16);
        let start = text[..bytes.start].encode_utf16().count();
        let selected = &text[bytes];
        *adjusted_range = Some(start..start + selected.encode_utf16().count());
        Some(selected.to_owned())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        if let Some(state) = &self.ime_state {
            let base_u16 = self
                .source_bytes_to_utf16_range(state.overlay.replace_source_range.clone())
                .start;
            let s = base_u16 + state.overlay.selected_utf16_in_preedit.start;
            let e = base_u16 + state.overlay.selected_utf16_in_preedit.end;
            return Some(UTF16Selection {
                range: s..e,
                reversed: false,
            });
        }
        let sel = if self.child_active() {
            self.child_selection
        } else {
            self.selection
        };
        Some(UTF16Selection {
            range: self.source_bytes_to_utf16_range(sel.ordered_usize()),
            reversed: sel.is_reversed(),
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        let state = self.ime_state.as_ref()?;
        let base_u16 = self
            .source_bytes_to_utf16_range(state.overlay.replace_source_range.clone())
            .start;
        let preedit_u16_len = state.overlay.text.encode_utf16().count();
        Some(base_u16..base_u16 + preedit_u16_len)
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(state) = self.ime_state.as_ref() {
            let text = state.overlay.text.clone();
            self.replace_text_in_range(None, &text, _window, cx);
        }
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only || self.paste_options.is_some() {
            return;
        }
        self.slash_menu = None;
        let range = self.input_range(range_utf16);
        let ime = self.ime_state.take();
        if let Some(state) = &ime {
            if state.sheet_id != self.snapshot.id
                || state.focus_generation != self.focus_generation
                || state.base_rev != self.snapshot.rev
            {
                cx.notify();
                return;
            }
            if new_text.is_empty() && range == state.overlay.replace_source_range {
                self.selection = state.original_selection;
                cx.notify();
                return;
            }
        }
        if self.child_active() {
            self.edit_child(range, new_text);
            cx.notify();
            return;
        }
        let start = ByteOffset(range.start);
        let end = ByteOffset(range.end);
        if let Some(state) = ime {
            let tx = EditTransaction::simple_text(
                &self.snapshot,
                TextEdit::replace(start, end, new_text),
                state.original_selection,
                Selection::caret(ByteOffset(start.0 + new_text.len())),
                false,
                "ime commit",
            );
            self.commit_transaction(tx);
            cx.notify();
            return;
        }

        if start == end
            && new_text.find(' ').is_some_and(|i| i <= 2)
            && !new_text.contains('\n')
            && self.switch_marker(range, new_text, false).is_some()
        {
            cx.notify();
            return;
        }

        // IDE-style editing inside fenced CodeBlock bodies:
        // 1. Typing `}`, `)`, or `]` on an indentation-only line auto-outdents 2 spaces.
        // 2. Typing `{`, `(`, `[`, `"`, `'`, or `` ` `` auto-closes the matching pair.
        // 3. Typing a closing delimiter when the same delimiter is immediately ahead skips over it.
        // 4. Typing `/` inside a CodeBlock stays literal (does NOT pop up the Markdown `/` picker).
        let in_code_body = self.code_block_language_at(start.0).is_some();
        if self.auto_pair_brackets && start == end && new_text.len() == 1 {
            let src = self.snapshot.text_string();
            let ch = new_text.as_bytes()[0] as char;
            let next_ch = src[start.0..].chars().next();

            // Skip-over existing closing delimiter: `}` `)` `]` `"` `'` `` ` ``
            if (matches!(ch, '}' | ')' | ']') || (in_code_body && matches!(ch, '"' | '\'' | '`')))
                && next_ch == Some(ch)
            {
                self.set_selection(Selection::caret(ByteOffset(start.0 + 1)));
                self.slash_menu = None;
                cx.notify();
                return;
            }

            // Auto-dedent closing bracket when typed at the start of an indented line
            if in_code_body && matches!(ch, '}' | ')' | ']') {
                let line_start = src[..start.0].rfind('\n').map_or(0, |i| i + 1);
                let code_start = Outline::new(&src, &self.snapshot.objects)
                    .at(&src, start.0)
                    .map_or(line_start, |row| row.body.min(start.0));
                let before_caret = &src[code_start..start.0];
                if before_caret.len() >= self.tab_width && before_caret.bytes().all(|b| b == b' ') {
                    let dedent_start = ByteOffset(start.0 - self.tab_width);
                    let after = ByteOffset(dedent_start.0 + 1);
                    let tx = EditTransaction::simple_text(
                        &self.snapshot,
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
                && (in_code_body || matches!(ch, '(' | '[' | '{'))
                && ok_to_close
            {
                let pair = format!("{ch}{close}");
                let after = ByteOffset(start.0 + 1);
                let tx = EditTransaction::simple_text(
                    &self.snapshot,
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
            &self.snapshot,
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

        if self.read_only || self.paste_options.is_some() {
            return;
        }
        let replace_source_range = self.input_range(range_utf16);
        if let Some(existing) = &mut self.ime_state {
            existing.overlay.replace_source_range = replace_source_range;
            existing.overlay.text = new_text.to_string();
            existing.overlay.selected_utf16_in_preedit = selected_in_preedit;
        } else {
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
        if self.child_active() {
            let (text, selection) = self.child_display();
            let geometry = self.child_geometry.as_ref()?;
            let byte = bytes_for_utf16(&text, range_utf16).start;
            let caret = if byte == selection.head.0 {
                selection
            } else {
                Selection::caret(ByteOffset(byte))
            };
            return Some(Bounds::new(
                Self::child_caret_position(geometry, caret),
                gpui_kit::size(px(2.), geometry.line_height()),
            ));
        }
        let proj = self.projection();
        let mut position = None;
        if let Some(state) = &self.ime_state {
            let start = self
                .source_bytes_to_utf16_range(state.overlay.replace_source_range.clone())
                .start;
            if let Some(i) = range_utf16.start.checked_sub(start)
                && i <= state.overlay.text.encode_utf16().count()
            {
                position =
                    proj.composition_position(bytes_for_utf16(&state.overlay.text, i..i).start);
            }
        }
        let (block_idx, display_idx) = position.unwrap_or_else(|| {
            proj.source_to_display(ByteOffset(self.input_range(Some(range_utf16)).start))
        });
        if let Some(block) = proj.blocks.get(block_idx)
            && let Some(geom) = self.hit_map.leaves.get(&block.leaf_key)
        {
            let pt = geom.position_for_index(display_idx);
            return Some(Bounds::new(pt, gpui_kit::size(px(2.0), geom.line_height())));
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
        if self.child_active() {
            let (text, _) = self.child_display();
            let i = self.child_geometry.as_ref()?.index_for_position(point);
            return Some(text[..text.floor_char_boundary(i)].encode_utf16().count());
        }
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
