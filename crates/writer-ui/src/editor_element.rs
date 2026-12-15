use crate::code_highlight::{
    StyledCodeSpan, code_ligature_features, code_no_ligature_features, display_language_name,
    highlight_code_lines_styled, resolve_code_font_family, resolve_installed_font_family,
};
use crate::editor_session::{EditorSession, SlashCommandKind};
use crate::preview::{
    MathNode, parse_display_equation_line, parse_latex_preview, parse_markdown_image_line,
    resolve_image_path,
};
use crate::projection::ProjectedSegment;
use gpui_kit::{
    AnyElement, App, Bounds, ClipboardItem, Context, DragMoveEvent, Element, ElementId,
    ElementInputHandler, Entity, ExternalPaths, GlobalElementId, Hsla, InspectorElementId,
    KeyBinding, KeyDownEvent, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ObjectFit, Pixels, Render, Window, actions,
    base::text::editor_host::{
        BlockNode, FlowPosition, InlineNode, LeafGeometry, Paragraph, RenderContext, TextMark,
        collect_leaf_geometry,
    },
    component::scroll::ScrollableElement,
    div, fill, img,
    prelude::*,
    px, rgb, rgba, size,
};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use writer_core::{
    BlockKind, ByteOffset, CodeLineRole, InlineSpanKind, ParsedDocument, Revision, Selection,
    SheetId, TextStatistics, parse_xl,
};

actions!(writer_editor, [EditorTab, EditorOutdent]);

/// Key context string attached to `EditorView` so editor-scoped bindings (`Tab` / `Shift+Tab`)
/// take precedence over `gpui-base`'s `Root` focus-traversal bindings.
pub const EDITOR_KEY_CONTEXT: &str = "WriterEditor";

/// Register editor keybindings (`tab` -> `EditorTab`, `shift-tab` -> `EditorOutdent`) in the
/// `WriterEditor` context. Call once during app initialization after `gpui_kit::init(cx)`.
pub fn init_editor_keybindings(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("tab", EditorTab, Some(EDITOR_KEY_CONTEXT)),
        KeyBinding::new("shift-tab", EditorOutdent, Some(EDITOR_KEY_CONTEXT)),
    ]);
}

/// Custom GPUI Element wrapping `editor_host` blocks, collecting `LeafGeometry`,
/// painting multi-line selection highlight + caret, and registering `ElementInputHandler`.
pub struct EditorElement {
    session: Entity<EditorSession>,
    inner: Option<AnyElement>,
    captured_leaves: Rc<RefCell<HashMap<u64, LeafGeometry>>>,
    width_px: f32,
}

impl EditorElement {
    pub fn new(session: Entity<EditorSession>, inner: AnyElement, width_px: f32) -> Self {
        Self {
            session,
            inner: Some(inner),
            captured_leaves: Rc::new(RefCell::new(HashMap::new())),
            width_px,
        }
    }
}

impl Element for EditorElement {
    type RequestLayoutState = AnyElement;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, AnyElement) {
        let mut inner = self.inner.take().expect("EditorElement inner present");
        let layout_id = inner.request_layout(window, cx);
        (layout_id, inner)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        inner: &mut AnyElement,
        window: &mut Window,
        cx: &mut App,
    ) {
        let (_, leaves) = collect_leaf_geometry(HashMap::new(), || inner.prepaint(window, cx));
        self.captured_leaves.replace(leaves.clone());
        let width_px = self.width_px;
        self.session.update(cx, |sess, _| {
            sess.update_hit_map(width_px, leaves);
        });
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        inner: &mut AnyElement,
        _prepaint: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.session.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.session.clone()),
            cx,
        );

        let (proj, sel, has_ime) = {
            let sess = self.session.read(cx);
            (sess.projection(), sess.selection, sess.ime_state.is_some())
        };
        let leaves = self.captured_leaves.borrow();

        let is_focused = focus_handle.is_focused(window);
        let sel_bg = if is_focused {
            rgba(0x2563eb3a)
        } else {
            rgba(0x9a9a9a30)
        };

        // Paint selection highlight per block (supporting wrapped multi-line blocks; muted when unfocused — E03/W03).
        if !sel.is_collapsed() {
            let ordered = sel.ordered_range();
            let (s_blk, s_idx) = proj.source_to_display(ordered.start);
            let (e_blk, e_idx) = proj.source_to_display(ordered.end);
            for blk_idx in s_blk..=e_blk {
                if let Some(block) = proj.blocks.get(blk_idx)
                    && let Some(geom) = leaves.get(&block.leaf_key)
                {
                    let from = if blk_idx == s_blk { s_idx } else { 0 }.min(geom.len());
                    let to = if blk_idx == e_blk {
                        e_idx
                    } else {
                        block.display_text.len()
                    }
                    .min(geom.len());
                    let lh = geom.line_height();
                    let p0 = geom.position_for_index(from);
                    let p1 = geom.position_for_index(to);
                    let lb = geom.bounds();

                    if (f32::from(p1.y) - f32::from(p0.y)).abs() < 2.0 {
                        let w = (p1.x - p0.x).max(px(6.0));
                        window.paint_quad(fill(Bounds::new(p0, size(w, lh)), sel_bg));
                    } else {
                        // First wrapped line: p0.x -> right edge
                        let w_first = (lb.origin.x + lb.size.width - p0.x).max(px(6.0));
                        window.paint_quad(fill(Bounds::new(p0, size(w_first, lh)), sel_bg));
                        // Middle full lines (if any)
                        let mid_y = p0.y + lh;
                        if p1.y > mid_y + px(1.0) {
                            let mid_h = p1.y - mid_y;
                            window.paint_quad(fill(
                                Bounds::new(
                                    gpui_kit::point(lb.origin.x, mid_y),
                                    size(lb.size.width, mid_h),
                                ),
                                sel_bg,
                            ));
                        }
                        // Last wrapped line: left edge -> p1.x
                        let w_last = (p1.x - lb.origin.x).max(px(6.0));
                        window.paint_quad(fill(
                            Bounds::new(gpui_kit::point(lb.origin.x, p1.y), size(w_last, lh)),
                            sel_bg,
                        ));
                    }
                }
            }
        }

        inner.paint(window, cx);

        // E03 / W03: Paint caret bar ONLY when this editor pane has keyboard focus AND
        // selection is collapsed (or active IME composition is in progress).
        if is_focused && (sel.is_collapsed() || has_ime) {
            let (head_blk, head_idx) = proj.source_to_display(sel.head);
            if let Some(block) = proj.blocks.get(head_blk)
                && let Some(geom) = leaves.get(&block.leaf_key)
            {
                let pt = geom.position_for_index(head_idx.min(geom.len()));
                let caret_h = geom.caret_height();
                let caret_color = if has_ime {
                    rgb(0xd97706)
                } else {
                    rgb(0x2563eb)
                };
                let caret_rect = Bounds::new(pt, size(px(2.0), caret_h));
                window.paint_quad(fill(caret_rect, caret_color));
            }
        }
    }
}

/// A read-only neighboring sheet displayed seamlessly above or below the active sheet
/// in Continuous Group Stream mode (just like Ulysses's seamless multi-sheet editor scrolling).
#[derive(Debug, Clone)]
pub struct ContinuousSheetItem {
    pub id: SheetId,
    pub title: String,
    pub source: String,
    pub is_material: bool,
}

/// Callback invoked when the user clicks a neighboring sheet section or crosses a top/bottom
/// boundary with the keyboard (`Up`/`Down`/`Left`/`Right`) in Continuous Group Stream mode.
/// `caret_at_end`: `true` places caret at the end of the target sheet (when moving upward);
/// `false` places caret at the start (when moving downward or clicking).
pub type SheetActivateCallback = Rc<dyn Fn(SheetId, bool, &mut Window, &mut App) + 'static>;

struct CachedRenderAnalysis {
    sheet_id: SheetId,
    rev: Revision,
    parsed: ParsedDocument,
    stats: TextStatistics,
}

/// Top-level GPUI view hosting an `EditorSession` with keyboard, drag-select, clipboard,
/// heading folding, visible scrollbar, continuous group sheet stream, and Ulysses XL styling.
pub struct EditorView {
    pub session: Entity<EditorSession>,
    pub editor_width_px: f32,
    pub font_size_px: f32,
    pub line_height: f32,
    /// Optional user-selected Latin / English font family (`None` = System Default).
    pub font_latin: Option<String>,
    /// Optional user-selected Chinese / CJK font family (`None` = System Default).
    pub font_cjk: Option<String>,
    /// Optional user-selected Code monospace font family (`None` = Auto).
    pub font_code: Option<String>,
    /// Enable OpenType programming ligatures (`calt`, `liga`, `dlig`) in code blocks & inline code.
    pub code_ligatures: bool,
    pub dark_theme: bool,
    pub show_markup_bar: bool,
    /// Render standalone `$$...$$` math and image previews when caret is outside the block.
    pub show_math_image_preview: bool,
    /// E08: Paragraph focus dimming mode (dims non-active blocks while writing).
    pub focus_mode_dimming: bool,
    /// Seamless Ulysses-style continuous sheet browsing within the active group.
    pub continuous_mode: bool,
    /// Ordered list of sheets in the current group/view for continuous stream rendering.
    pub stream_sheets: Vec<ContinuousSheetItem>,
    /// Callback to activate a neighboring sheet when clicked or crossed via keyboard.
    pub on_activate_sheet: Option<SheetActivateCallback>,
    pub folded_headings: HashSet<usize>,
    /// E07: Stable fold keys `(heading_or_list_line_text)` so inserting blocks above preserves folds.
    folded_keys: HashSet<String>,
    folded_sheet_id: Option<SheetId>,
    dragging_selection: bool,
    /// Block index (`0..=blocks.len()`) where an externally dragged image will be inserted.
    drag_drop_target_block: Option<usize>,
    cached_analysis: Option<CachedRenderAnalysis>,
}

impl EditorView {
    pub fn new(session: Entity<EditorSession>, editor_width_px: f32) -> Self {
        Self {
            session,
            editor_width_px,
            font_size_px: 16.5,
            line_height: 1.6,
            font_latin: None,
            font_cjk: None,
            font_code: None,
            code_ligatures: true,
            dark_theme: false,
            show_markup_bar: true,
            show_math_image_preview: true,
            focus_mode_dimming: false,
            continuous_mode: true,
            stream_sheets: Vec::new(),
            on_activate_sheet: None,
            folded_headings: HashSet::new(),
            folded_keys: HashSet::new(),
            folded_sheet_id: None,
            dragging_selection: false,
            drag_drop_target_block: None,
            cached_analysis: None,
        }
    }

    /// Update the ordered list of sheets in the active group for seamless continuous browsing.
    pub fn set_stream_sheets(&mut self, sheets: Vec<ContinuousSheetItem>) {
        self.stream_sheets = sheets;
    }

    /// Register the callback invoked when the user transitions to a neighboring sheet.
    pub fn set_on_activate_sheet(
        &mut self,
        cb: impl Fn(SheetId, bool, &mut Window, &mut App) + 'static,
    ) {
        self.on_activate_sheet = Some(Rc::new(cb));
    }

    /// Return `(prev_sheet_id, next_sheet_id)` adjacent to the currently active sheet in `stream_sheets`.
    pub fn adjacent_stream_sheets(
        &self,
        active_id: &SheetId,
    ) -> (Option<SheetId>, Option<SheetId>) {
        let Some(pos) = self.stream_sheets.iter().position(|s| &s.id == active_id) else {
            return (None, None);
        };
        let prev = pos
            .checked_sub(1)
            .and_then(|i| self.stream_sheets.get(i))
            .map(|s| s.id.clone());
        let next = self.stream_sheets.get(pos + 1).map(|s| s.id.clone());
        (prev, next)
    }

    /// Create an `EditorView` that automatically re-renders whenever its `EditorSession` notifies
    /// (required for Split View peer synchronization).
    pub fn new_observing(
        session: Entity<EditorSession>,
        editor_width_px: f32,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&session, |_, _, cx| {
            cx.notify();
        })
        .detach();
        Self::new(session, editor_width_px)
    }

    pub fn toggle_heading_fold(&mut self, block_index: usize) {
        if !self.folded_headings.remove(&block_index) {
            self.folded_headings.insert(block_index);
        }
    }

    pub fn toggle_fold_with_key(&mut self, block_index: usize, key: String) {
        if self.folded_headings.remove(&block_index) {
            self.folded_keys.remove(&key);
        } else {
            self.folded_headings.insert(block_index);
            self.folded_keys.insert(key);
        }
    }

    fn handle_tab_action(&mut self, outdent: bool, cx: &mut Context<Self>) {
        // O04: If Table editor popover is open, Tab / Shift+Tab moves between cells
        if self.session.read(cx).active_table.is_some() {
            self.session.update(cx, |sess, cx| {
                if let Some(tbl) = &mut sess.active_table {
                    let n_rows = tbl.rows.len();
                    let n_cols = tbl.rows.first().map_or(0, Vec::len);
                    if n_rows > 0 && n_cols > 0 {
                        if outdent {
                            if tbl.active_col > 0 {
                                tbl.active_col -= 1;
                            } else if tbl.active_row > 0 {
                                tbl.active_row -= 1;
                                tbl.active_col = n_cols - 1;
                            }
                        } else if tbl.active_col + 1 < n_cols {
                            tbl.active_col += 1;
                        } else if tbl.active_row + 1 < n_rows {
                            tbl.active_row += 1;
                            tbl.active_col = 0;
                        }
                    }
                    cx.notify();
                }
            });
            return;
        }
        // If `/` Slash Picker is open, plain Tab confirms the selected command.
        if !outdent && self.session.read(cx).slash_menu.is_some() {
            self.session.update(cx, |sess, cx| {
                if let Some(menu) = &sess.slash_menu {
                    let kind = SlashCommandKind::ALL[menu.selected_index];
                    sess.apply_slash_command(kind);
                    cx.notify();
                }
            });
            return;
        }
        self.session.update(cx, |sess, cx| {
            if sess.indent_current_line(outdent) {
                cx.notify();
            }
        });
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let ctrl = event.keystroke.modifiers.control;
        let shift = event.keystroke.modifiers.shift;
        let alt = event.keystroke.modifiers.alt;

        // O04: If interactive Table editor popover is open, route navigation/commit/cancel here.
        if self.session.read(cx).active_table.is_some() {
            cx.stop_propagation();
            self.session.update(cx, |sess, cx| {
                match key {
                    "escape" => sess.close_table(false),
                    "enter" if ctrl => sess.close_table(true),
                    "enter" => {
                        sess.table_move_cell(1, 0);
                    }
                    "up" => {
                        sess.table_move_cell(-1, 0);
                    }
                    "down" => {
                        sess.table_move_cell(1, 0);
                    }
                    "left" => {
                        sess.table_move_cell(0, -1);
                    }
                    "right" => {
                        sess.table_move_cell(0, 1);
                    }
                    "backspace" => {
                        sess.table_backspace();
                    }
                    _ => {}
                }
                cx.notify();
            });
            return;
        }

        // If Footnote popover is open, route Escape / Ctrl+Enter / Backspace / Ctrl+V here
        // and let `EntityInputHandler::replace_text_in_range` handle ordinary & IME characters
        // exclusively into `draft_body` (no double-write into both draft and parent sheet! B02).
        let footnote_open = self.session.read(cx).active_footnote.is_some();
        if footnote_open {
            cx.stop_propagation();
            if ctrl && !shift && key == "v" {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.session.update(cx, |sess, cx| {
                        if let Some(pop) = &mut sess.active_footnote {
                            pop.draft_body.push_str(&text);
                        }
                        cx.notify();
                    });
                }
                return;
            }
            self.session.update(cx, |sess, cx| {
                if key == "escape" {
                    sess.close_footnote(false);
                    cx.notify();
                    return;
                }
                if ctrl && key == "enter" {
                    sess.close_footnote(true);
                    cx.notify();
                    return;
                }
                if key == "backspace" {
                    if let Some(pop) = &mut sess.active_footnote {
                        pop.draft_body.pop();
                    }
                    cx.notify();
                }
            });
            return;
        }

        // If `/` Slash Picker is open: Up/Down navigates, Enter/Tab confirms, Esc/Left/Right/Backspace dismisses.
        let slash_open = self.session.read(cx).slash_menu.is_some();
        if slash_open {
            match key {
                "up" => {
                    self.session.update(cx, |sess, cx| {
                        sess.move_slash_selection(-1);
                        cx.notify();
                    });
                    return;
                }
                "down" => {
                    self.session.update(cx, |sess, cx| {
                        sess.move_slash_selection(1);
                        cx.notify();
                    });
                    return;
                }
                "enter" | "tab" => {
                    self.session.update(cx, |sess, cx| {
                        if let Some(menu) = &sess.slash_menu {
                            let kind = SlashCommandKind::ALL[menu.selected_index];
                            sess.apply_slash_command(kind);
                            cx.notify();
                        }
                    });
                    return;
                }
                "escape" => {
                    self.session.update(cx, |sess, cx| {
                        sess.dismiss_slash_menu();
                        cx.notify();
                    });
                    return;
                }
                _ => {
                    // Any other key (typing next char, Left/Right, Backspace, etc.) dismisses the picker
                    // and notifies so it disappears immediately, leaving `/` as literal text.
                    self.session.update(cx, |sess, cx| {
                        sess.dismiss_slash_menu();
                        cx.notify();
                    });
                }
            }
        }

        // System Clipboard: exact modifier matching so Ctrl+Shift+V / Ctrl+Alt+C never trigger plain clipboard (B12)
        if ctrl && !shift && !alt && key == "c" {
            cx.stop_propagation();
            let selected = self.session.read(cx).selected_text();
            if !selected.is_empty() {
                cx.write_to_clipboard(ClipboardItem::new_string(selected));
            }
            return;
        }
        if ctrl && !shift && !alt && key == "x" {
            cx.stop_propagation();
            let cut = self.session.update(cx, |sess, cx| {
                let res = sess.cut_selection();
                if res.is_some() {
                    cx.notify();
                }
                res
            });
            if let Some(text) = cut {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
            return;
        }
        if ctrl && !shift && !alt && key == "v" {
            cx.stop_propagation();
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                self.session.update(cx, |sess, cx| {
                    if sess.insert_text_plain(&text, "paste") {
                        cx.notify();
                    }
                });
            }
            return;
        }

        // Exact-modifier editor shortcuts (B12: never fire Ctrl+B when Shift is held for Ctrl+Shift+B Split!)
        if ctrl && !alt && key == "z" {
            cx.stop_propagation();
            self.session.update(cx, |sess, cx| {
                if shift {
                    sess.redo();
                } else {
                    sess.undo();
                }
                cx.notify();
            });
            return;
        }

        if ctrl && !shift && !alt && key == "a" {
            cx.stop_propagation();
            self.session.update(cx, |sess, cx| {
                let len = sess.snapshot.len_bytes();
                sess.set_selection(Selection::range(ByteOffset(0), ByteOffset(len)));
                cx.notify();
            });
            return;
        }

        if ctrl && !shift && !alt && key == "b" {
            cx.stop_propagation();
            self.session.update(cx, |sess, cx| {
                sess.toggle_inline_wrapper("**", "**", "toggle bold");
                cx.notify();
            });
            return;
        }
        if ctrl && !shift && !alt && key == "i" {
            cx.stop_propagation();
            self.session.update(cx, |sess, cx| {
                sess.toggle_inline_wrapper("_", "_", "toggle emphasis");
                cx.notify();
            });
            return;
        }
        if ctrl && !shift && !alt && key == "k" {
            cx.stop_propagation();
            self.session.update(cx, |sess, cx| {
                sess.toggle_inline_wrapper("[", "]", "toggle link");
                cx.notify();
            });
            return;
        }

        // Ignore unhandled Ctrl/Alt chords so they propagate cleanly to the workspace shell
        if ctrl && !matches!(key, "left" | "right" | "home" | "end") {
            return;
        }
        if alt {
            return;
        }

        // Continuous Group Stream: seamlessly cross sheet boundaries with Up / Down / Left / Right
        // when at the very start or end of the active sheet (without Shift selection).
        if self.continuous_mode && !ctrl && !shift && !alt {
            let (active_id, is_collapsed, head_byte, len_bytes) = {
                let s = self.session.read(cx);
                (
                    s.snapshot.id.clone(),
                    s.selection.is_collapsed(),
                    s.selection.head.0,
                    s.snapshot.len_bytes(),
                )
            };
            if is_collapsed {
                let (prev_id, next_id) = self.adjacent_stream_sheets(&active_id);
                let cross_prev = (key == "left" && head_byte == 0)
                    || (key == "up" && {
                        let proj = self.session.read(cx).projection();
                        let (blk, _) = proj.source_to_display(ByteOffset(head_byte));
                        blk == 0 && head_byte == 0
                    });
                let cross_next = (key == "right" && head_byte >= len_bytes)
                    || (key == "down" && {
                        let proj = self.session.read(cx).projection();
                        let (blk, _) = proj.source_to_display(ByteOffset(head_byte));
                        blk + 1 >= proj.blocks.len() && head_byte >= len_bytes
                    });

                if cross_prev
                    && let Some(pid) = prev_id
                    && let Some(cb) = self.on_activate_sheet.clone()
                {
                    cx.stop_propagation();
                    cb(pid, true, window, cx);
                    return;
                }
                if cross_next
                    && let Some(nid) = next_id
                    && let Some(cb) = self.on_activate_sheet.clone()
                {
                    cx.stop_propagation();
                    cb(nid, false, window, cx);
                    return;
                }
            }
        }

        let before_head = self.session.read(cx).selection.head;
        let active_id_before = self.session.read(cx).snapshot.id.clone();

        self.session.update(cx, |sess, cx| match key {
            "left" => {
                if ctrl {
                    sess.move_word(false, shift);
                } else {
                    sess.move_left(shift);
                }
                cx.notify();
            }
            "right" => {
                if ctrl {
                    sess.move_word(true, shift);
                } else {
                    sess.move_right(shift);
                }
                cx.notify();
            }
            "home" => {
                sess.move_line_boundary(false, shift);
                cx.notify();
            }
            "end" => {
                sess.move_line_boundary(true, shift);
                cx.notify();
            }
            "up" => {
                sess.move_vertical(-1, shift);
                cx.notify();
            }
            "down" => {
                sess.move_vertical(1, shift);
                cx.notify();
            }
            "tab" => {
                cx.stop_propagation();
                sess.indent_current_line(shift);
                cx.notify();
            }
            "enter" => {
                sess.insert_newline();
                cx.notify();
            }
            "backspace" => {
                sess.backspace();
                cx.notify();
            }
            "delete" => {
                sess.delete_forward();
                cx.notify();
            }
            "escape" => {
                sess.cancel_ime_composition();
                cx.notify();
            }
            _ => {}
        });

        // If Up/Down on the first/last visual line didn't move the caret at all (already at top/bottom),
        // seamlessly cross into the previous/next sheet in Continuous mode.
        if self.continuous_mode && !ctrl && !shift && !alt && matches!(key, "up" | "down") {
            let after_head = self.session.read(cx).selection.head;
            if after_head == before_head {
                let (prev_id, next_id) = self.adjacent_stream_sheets(&active_id_before);
                if key == "up"
                    && let Some(pid) = prev_id
                    && let Some(cb) = self.on_activate_sheet.clone()
                {
                    cx.stop_propagation();
                    cb(pid, true, window, cx);
                } else if key == "down"
                    && let Some(nid) = next_id
                    && let Some(cb) = self.on_activate_sheet.clone()
                {
                    cx.stop_propagation();
                    cb(nid, false, window, cx);
                }
            }
        }
    }

    fn handle_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus = self.session.read(cx).focus_handle.clone();
        window.focus(&focus, cx);

        let shift = event.modifiers.shift;
        let ctrl = event.modifiers.control;
        let click_count = event.click_count;
        let pos = event.position;
        let mut started_drag = false;

        self.session.update(cx, |sess, cx| {
            let gen_id = sess.hit_map.generation;
            if let Some((offset, hit_obj)) = sess.hit_test(gen_id, pos) {
                // O02: Ctrl+Click on an internal link `[label]` jumps to matching heading in current sheet
                if ctrl && !shift {
                    let parsed = parse_xl(&sess.snapshot);
                    let src = sess.snapshot.text_string();
                    for blk in &parsed.blocks {
                        for span in &blk.spans {
                            if matches!(span.kind, InlineSpanKind::Link { .. })
                                && offset.0 >= span.full_range.start
                                && offset.0 <= span.full_range.end
                            {
                                let target =
                                    src.get(span.content_range.clone()).unwrap_or("").trim();
                                if sess.jump_to_internal_heading(target) {
                                    cx.notify();
                                    return;
                                }
                            }
                        }
                    }
                }
                if click_count == 2 {
                    if let Some(obj_id) = hit_obj {
                        if !sess.open_footnote(&obj_id) {
                            let _ = sess.open_table(&obj_id);
                        }
                    } else {
                        sess.select_word_at(offset);
                    }
                    cx.notify();
                    return;
                }
                if click_count >= 3 {
                    sess.select_paragraph_at(offset);
                    cx.notify();
                    return;
                }
                if shift {
                    let anchor = sess.selection.anchor;
                    sess.set_selection(Selection::range(anchor, offset));
                } else {
                    sess.set_selection(Selection::caret(offset));
                }
                started_drag = true;
                cx.notify();
            }
        });
        self.dragging_selection = started_drag;
    }

    fn handle_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.dragging_selection {
            return;
        }
        if event.pressed_button != Some(MouseButton::Left) {
            self.dragging_selection = false;
            return;
        }
        let pos = event.position;
        self.session.update(cx, |sess, cx| {
            let gen_id = sess.hit_map.generation;
            if let Some((offset, _)) = sess.hit_test(gen_id, pos) {
                let anchor = sess.selection.anchor;
                if sess.selection.head != offset {
                    sess.set_selection(Selection::range(anchor, offset));
                    cx.notify();
                }
            }
        });
    }

    fn handle_mouse_up(
        &mut self,
        _event: &MouseUpEvent,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        self.dragging_selection = false;
    }
}

/// Color palette for Ulysses-style Markdown XL syntax highlighting inside the editor.
struct XlPalette {
    marker_muted: Hsla,
    heading: Hsla,
    list_marker: Hsla,
    list_guide: Hsla,
    comment: Hsla,
    link: Hsla,
    code: Hsla,
    highlight_bg: Hsla,
    object_badge: Hsla,
    equation: Hsla,
    preedit: Hsla,
}

impl XlPalette {
    fn for_theme(dark: bool) -> Self {
        if dark {
            Self {
                marker_muted: rgb(0x6e6e76).into(),
                // V01: Headings use same high-contrast neutral ink as body (not saturated blue)
                heading: rgb(0xf2f2f2).into(),
                list_marker: rgb(0x888890).into(),
                list_guide: rgb(0x333336).into(),
                comment: rgb(0x787880).into(),
                link: rgb(0x60a5fa).into(),
                code: rgb(0xe5c07b).into(),
                highlight_bg: rgba(0xfbbf2438).into(),
                object_badge: rgb(0xa78bfa).into(),
                equation: rgb(0x34d399).into(),
                preedit: rgb(0xf59e0b).into(),
            }
        } else {
            Self {
                marker_muted: rgb(0x9a9a9a).into(),
                // V01: Crisp neutral #1A1A1A headings matching Mac Ulysses M1/M4
                heading: rgb(0x1a1a1a).into(),
                list_marker: rgb(0x696969).into(),
                list_guide: rgb(0xe6e6e6).into(),
                comment: rgb(0x8c959f).into(),
                link: rgb(0x2563eb).into(),
                code: rgb(0x9a3412).into(),
                highlight_bg: rgba(0xfef08acc).into(),
                object_badge: rgb(0x7c3aed).into(),
                equation: rgb(0x047857).into(),
                preedit: rgb(0xd97706).into(),
            }
        }
    }
}

/// Convert a source byte range within a block into its display byte range inside `block.display_text`.
fn map_source_range_in_block(
    proj: &crate::projection::DocumentProjection,
    block_index: usize,
    src_range: &Range<usize>,
) -> Option<Range<usize>> {
    let (b0, d0) = proj.source_to_display(ByteOffset(src_range.start));
    let (b1, d1) = proj.source_to_display(ByteOffset(src_range.end));
    if b0 == block_index && b1 == block_index && d0 < d1 {
        Some(d0..d1)
    } else {
        None
    }
}

/// Return the visual bullet glyph for an unordered list item at nesting `depth`
/// (0 = filled circle, 1 = hollow circle, 2 = filled square, 3 = filled triangle, cycling).
pub fn unordered_bullet_glyph(depth: usize) -> &'static str {
    match depth % 4 {
        0 => "●",
        1 => "○",
        2 => "▪",
        _ => "▸",
    }
}

/// Extract the normalized indentation level of a list item block (if any).
pub fn list_item_indent(kind: &BlockKind) -> Option<usize> {
    match kind {
        BlockKind::UnorderedList { indent } | BlockKind::OrderedList { indent, .. } => {
            Some(*indent)
        }
        _ => None,
    }
}

/// Return true if block `idx` is a list item that has at least one nested sub-list item immediately under it.
pub fn has_sublist(blocks: &[writer_core::ParsedBlock], idx: usize) -> bool {
    let Some(my_indent) = blocks.get(idx).and_then(|b| list_item_indent(&b.kind)) else {
        return false;
    };
    blocks
        .get(idx + 1)
        .and_then(|b| list_item_indent(&b.kind))
        .is_some_and(|next_indent| next_indent > my_indent)
}

#[derive(Debug, Clone, Copy)]
enum ActiveFold {
    Heading { fold_idx: usize, level: u8 },
    List { fold_idx: usize, indent: usize },
}

/// Compute which block indices are hidden under folded headings or folded list items
/// (and how many blocks each folded heading/list item hides).
pub fn compute_folded_visibility(
    blocks: &[writer_core::ParsedBlock],
    folded_blocks: &HashSet<usize>,
) -> (Vec<bool>, HashMap<usize, usize>) {
    let mut visible = vec![true; blocks.len()];
    let mut hidden_counts: HashMap<usize, usize> = HashMap::new();
    let mut active_fold: Option<ActiveFold> = None;

    for (idx, pb) in blocks.iter().enumerate() {
        let heading_level = match pb.kind {
            BlockKind::Heading { level, .. } => Some(level),
            _ => None,
        };
        let list_indent = list_item_indent(&pb.kind);

        if let Some(fold) = active_fold {
            match fold {
                ActiveFold::Heading { fold_idx, level } => {
                    if let Some(lvl) = heading_level
                        && lvl <= level
                    {
                        active_fold = None;
                    } else {
                        visible[idx] = false;
                        *hidden_counts.entry(fold_idx).or_insert(0) += 1;
                        continue;
                    }
                }
                ActiveFold::List { fold_idx, indent } => {
                    if let Some(item_indent) = list_indent
                        && item_indent > indent
                    {
                        visible[idx] = false;
                        *hidden_counts.entry(fold_idx).or_insert(0) += 1;
                        continue;
                    } else {
                        active_fold = None;
                    }
                }
            }
        }

        if let Some(lvl) = heading_level
            && folded_blocks.contains(&idx)
        {
            active_fold = Some(ActiveFold::Heading {
                fold_idx: idx,
                level: lvl,
            });
        } else if let Some(indent) = list_indent
            && folded_blocks.contains(&idx)
            && has_sublist(blocks, idx)
        {
            active_fold = Some(ActiveFold::List {
                fold_idx: idx,
                indent,
            });
        }
    }

    (visible, hidden_counts)
}

impl Render for EditorView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Clear fold state when switching to a different sheet.
        let current_sheet_id = self.session.read(cx).snapshot.id.clone();
        if self.folded_sheet_id.as_ref() != Some(&current_sheet_id) {
            self.folded_headings.clear();
            self.folded_keys.clear();
            self.folded_sheet_id = Some(current_sheet_id);
        }

        let session_ref = self.session.read(cx);
        let focus_handle = session_ref.focus_handle.clone();
        let active_sel = session_ref.selection.ordered_usize();
        let proj = session_ref.projection();
        let snap_id = session_ref.snapshot.id.clone();
        let snap_rev = session_ref.snapshot.rev;

        // Reuse parsed AST and word/char statistics across frames when the sheet revision
        // has not changed (e.g. cursor moves, mouse hovers, selection drags).
        let needs_reparse = self
            .cached_analysis
            .as_ref()
            .is_none_or(|c| c.sheet_id != snap_id || c.rev != snap_rev);
        if needs_reparse {
            let parsed = parse_xl(&session_ref.snapshot);
            let stats = writer_core::compute_sheet_statistics(
                &session_ref.snapshot,
                writer_core::StandardPageConfig::default(),
            );
            // E07: Re-sync folded block indices from stable fold keys whenever lines shift above
            if !self.folded_keys.is_empty() {
                let mut synced = HashSet::new();
                for (b_idx, pb) in proj.blocks.iter().enumerate() {
                    let key = pb.display_text.trim().to_string();
                    if self.folded_keys.contains(&key) {
                        synced.insert(b_idx);
                    }
                }
                self.folded_headings = synced;
            }
            self.cached_analysis = Some(CachedRenderAnalysis {
                sheet_id: snap_id,
                rev: snap_rev,
                parsed,
                stats,
            });
        }
        let cached = self.cached_analysis.as_ref().unwrap();
        let parsed = &cached.parsed;
        let stats = &cached.stats;
        let (visible_blocks, hidden_counts) =
            compute_folded_visibility(&parsed.blocks, &self.folded_headings);
        let footnote_popover = session_ref.active_footnote.clone();
        let table_popover = session_ref.active_table.clone();
        let slash_menu = session_ref.slash_menu.clone();
        let slash_anchor = session_ref.slash_menu_anchor_point();
        let width_px = self.editor_width_px;
        let dark = self.dark_theme;
        let palette = XlPalette::for_theme(dark);

        let code_font: gpui_kit::SharedString = self
            .font_code
            .as_deref()
            .and_then(resolve_installed_font_family)
            .unwrap_or_else(|| resolve_code_font_family().to_string())
            .into();
        let resolved_latin = self
            .font_latin
            .as_deref()
            .and_then(resolve_installed_font_family);
        let resolved_cjk = self
            .font_cjk
            .as_deref()
            .and_then(resolve_installed_font_family);
        let (effective_body_font, body_fallbacks): (
            Option<gpui_kit::SharedString>,
            Option<gpui_kit::FontFallbacks>,
        ) = match (resolved_cjk, resolved_latin) {
            // Chinese / CJK font takes primary priority so CJK glyphs ALWAYS render with the chosen
            // CJK font (e.g. LXGW WenKai GB Screen) instead of being intercepted by Latin/system
            // fallback chains. Latin font is placed in fallbacks for any glyph absent from the CJK face.
            (Some(cjk), Some(latin)) => (
                Some(cjk.into()),
                Some(gpui_kit::FontFallbacks::from_fonts(vec![latin])),
            ),
            (Some(cjk), None) => (Some(cjk.into()), None),
            (None, Some(latin)) => (Some(latin.into()), None),
            (None, None) => (None, None),
        };
        let code_ligatures = if self.code_ligatures {
            code_ligature_features()
        } else {
            code_no_ligature_features()
        };
        let mut inline_code_refinement = gpui_kit::StyleRefinement::default();
        inline_code_refinement.text.font_family = Some(code_font.clone());
        inline_code_refinement.text.font_features = Some(code_ligatures.clone());
        let base_style = RenderContext::from_app(cx)
            .style()
            .clone()
            .with_inline_code_style(inline_code_refinement);
        let mut render_ctx = RenderContext::from_app(cx)
            .with_style(base_style)
            .with_body_font_size(px(self.font_size_px));
        let mut block_nodes: Vec<BlockNode> = Vec::with_capacity(proj.blocks.len());

        // Pre-compute multi-line Tree-sitter (primary) / syntect (fallback) syntax highlighting
        // for every fenced code block so AST scopes, comments, and strings stay accurate across lines.
        let mut code_line_tokens: HashMap<usize, Vec<StyledCodeSpan>> = HashMap::new();
        {
            let mut i = 0usize;
            while i < parsed.blocks.len() {
                if let BlockKind::CodeBlock {
                    fence_lang,
                    role: CodeLineRole::FenceOpen,
                } = &parsed.blocks[i].kind
                {
                    let lang = fence_lang.clone();
                    let mut body_indices = Vec::new();
                    let mut body_lines: Vec<&str> = Vec::new();
                    let mut j = i + 1;
                    while j < parsed.blocks.len() {
                        if let BlockKind::CodeBlock { role, .. } = &parsed.blocks[j].kind {
                            match role {
                                CodeLineRole::Body => {
                                    if let Some(pb_proj) = proj.blocks.get(j) {
                                        body_indices.push(j);
                                        body_lines.push(pb_proj.display_text.as_str());
                                    }
                                    j += 1;
                                }
                                CodeLineRole::FenceClose => {
                                    j += 1;
                                    break;
                                }
                                _ => break,
                            }
                        } else {
                            break;
                        }
                    }
                    if !body_lines.is_empty() {
                        let highlighted = highlight_code_lines_styled(&lang, &body_lines, dark);
                        for (b_idx, spans) in body_indices.into_iter().zip(highlighted) {
                            code_line_tokens.insert(b_idx, spans);
                        }
                    }
                    i = j;
                } else {
                    i += 1;
                }
            }
        }

        for (idx, block) in proj.blocks.iter().enumerate() {
            let parsed_block = parsed.blocks.get(idx);
            let mut marks: Vec<(Range<usize>, TextMark)> = Vec::new();
            let mut fg_ranges: Vec<(Range<usize>, Hsla)> = Vec::new();
            let d_len = block.display_text.len();

            if let Some(pb) = parsed_block {
                // Block-level styling (headings, comments, code, blockquote)
                match &pb.kind {
                    BlockKind::Heading { title_range, .. } => {
                        let hash_end = title_range
                            .start
                            .saturating_sub(pb.source_range.start)
                            .min(d_len);
                        if hash_end > 0 {
                            fg_ranges.push((0..hash_end, palette.marker_muted));
                        }
                        if hash_end < d_len {
                            fg_ranges.push((hash_end..d_len, palette.heading));
                            marks.push((hash_end..d_len, TextMark::default().bold()));
                        }
                    }
                    BlockKind::LineComment => {
                        if d_len > 0 {
                            fg_ranges.push((0..d_len, palette.comment));
                            marks.push((0..d_len, TextMark::default().italic()));
                        }
                    }
                    BlockKind::CodeBlock { role, .. } => {
                        if d_len > 0 {
                            match role {
                                CodeLineRole::FenceOpen | CodeLineRole::FenceClose => {
                                    fg_ranges.push((0..d_len, palette.marker_muted));
                                }
                                CodeLineRole::Body => {
                                    if let Some(tokens) = code_line_tokens.get(&idx) {
                                        for tok in tokens {
                                            let r = tok.range.start.min(d_len)
                                                ..tok.range.end.min(d_len);
                                            if r.start < r.end {
                                                if let Some(color) = tok.color {
                                                    fg_ranges.push((r.clone(), color));
                                                }
                                                if tok.bold {
                                                    marks.push((
                                                        r.clone(),
                                                        TextMark::default().bold(),
                                                    ));
                                                }
                                                if tok.italic {
                                                    marks.push((r, TextMark::default().italic()));
                                                }
                                            }
                                        }
                                    }
                                }
                                CodeLineRole::SingleLine => {
                                    let prefix_len = 2.min(d_len);
                                    fg_ranges.push((0..prefix_len, palette.marker_muted));
                                    if d_len > prefix_len {
                                        fg_ranges.push((prefix_len..d_len, palette.code));
                                    }
                                    marks.push((0..d_len, TextMark::default().code()));
                                }
                            }
                        }
                    }
                    BlockKind::RawSourceBlock => {
                        if d_len > 0 {
                            fg_ranges.push((0..d_len, palette.code));
                            marks.push((0..d_len, TextMark::default().code()));
                        }
                    }
                    BlockKind::BlockQuote => {
                        if d_len > 0 {
                            fg_ranges.push((0..d_len, palette.comment));
                            marks.push((0..d_len, TextMark::default().italic()));
                        }
                    }
                    BlockKind::UnorderedList { .. } => {
                        let start = block
                            .display_text
                            .bytes()
                            .take_while(|&b| b == b' ' || b == b'\t')
                            .count()
                            .min(d_len);
                        let marker_end = (start + 2).min(d_len);
                        if marker_end > 0 {
                            fg_ranges.push((0..marker_end, palette.marker_muted));
                        }
                    }
                    BlockKind::OrderedList { .. } => {
                        let start = block
                            .display_text
                            .bytes()
                            .take_while(|&b| b == b' ' || b == b'\t')
                            .count()
                            .min(d_len);
                        let rest = block.display_text.get(start..).unwrap_or("");
                        let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
                        let marker_len = if digits > 0 && rest[digits..].starts_with(". ") {
                            digits + 2
                        } else {
                            digits
                        };
                        let marker_end = (start + marker_len).min(d_len);
                        if start > 0 {
                            fg_ranges.push((0..start, palette.marker_muted));
                        }
                        if marker_end > start {
                            fg_ranges.push((start..marker_end, palette.list_marker));
                            marks.push((start..marker_end, TextMark::default().bold()));
                        }
                    }
                    BlockKind::Divider if d_len > 0 => {
                        fg_ranges.push((0..d_len, palette.marker_muted));
                    }
                    _ => {}
                }

                // Inline XL spans: dim delimiters, style inner content like Ulysses
                for span in &pb.spans {
                    let Some(full_d) = map_source_range_in_block(&proj, idx, &span.full_range)
                    else {
                        continue;
                    };
                    let inner_d = map_source_range_in_block(&proj, idx, &span.content_range)
                        .unwrap_or_else(|| full_d.clone());

                    // Dim opening/closing markup tokens
                    if inner_d.start > full_d.start {
                        fg_ranges.push((full_d.start..inner_d.start, palette.marker_muted));
                    }
                    if full_d.end > inner_d.end {
                        fg_ranges.push((inner_d.end..full_d.end, palette.marker_muted));
                    }

                    match &span.kind {
                        InlineSpanKind::Bold => {
                            marks.push((inner_d, TextMark::default().bold()));
                        }
                        InlineSpanKind::Emphasis => {
                            marks.push((inner_d, TextMark::default().italic()));
                        }
                        InlineSpanKind::Highlight => {
                            marks.push((
                                inner_d,
                                TextMark::default().highlight(palette.highlight_bg),
                            ));
                        }
                        InlineSpanKind::Deletion => {
                            fg_ranges.push((inner_d.clone(), palette.comment));
                            marks.push((inner_d, TextMark::default().strikethrough()));
                        }
                        InlineSpanKind::InlineComment => {
                            fg_ranges.push((inner_d.clone(), palette.comment));
                            marks.push((inner_d, TextMark::default().italic()));
                        }
                        InlineSpanKind::InlineCode | InlineSpanKind::RawSourceInline => {
                            fg_ranges.push((inner_d.clone(), palette.code));
                            marks.push((inner_d, TextMark::default().code()));
                        }
                        InlineSpanKind::Link { .. } => {
                            fg_ranges.push((inner_d.clone(), palette.link));
                            marks.push((inner_d, TextMark::default().underline()));
                        }
                        InlineSpanKind::Annotation => {
                            marks.push((
                                inner_d,
                                TextMark::default().highlight(palette.highlight_bg),
                            ));
                        }
                        InlineSpanKind::EquationInline => {
                            fg_ranges.push((inner_d.clone(), palette.equation));
                            marks.push((inner_d, TextMark::default().code()));
                        }
                        InlineSpanKind::FootnoteRef { .. } | InlineSpanKind::TableRef => {}
                    }
                }
            }

            // Style projected object badges (e.g. 〔脚注〕) and active IME preedit underline
            for seg in &block.segments {
                match seg {
                    ProjectedSegment::Object { display_range, .. } => {
                        fg_ranges.push((display_range.clone(), palette.object_badge));
                        marks.push((display_range.clone(), TextMark::default().bold()));
                    }
                    ProjectedSegment::Composition { display_range, .. } => {
                        fg_ranges.push((display_range.clone(), palette.preedit));
                        marks.push((display_range.clone(), TextMark::default().underline()));
                    }
                    ProjectedSegment::Text { .. } => {}
                }
            }

            if !fg_ranges.is_empty() {
                render_ctx = render_ctx.with_foreground_ranges(block.leaf_key, fg_ranges);
            }

            let mut p = Paragraph::default().with_leaf_key(block.leaf_key);
            if block.display_text.is_empty() {
                p.push(InlineNode::new(" "));
            } else {
                let inline = if marks.is_empty() {
                    InlineNode::new(block.display_text.clone())
                } else {
                    InlineNode::new(block.display_text.clone()).marks(marks)
                };
                p.push(inline);
            }

            let node = match parsed_block.map(|b| &b.kind) {
                Some(BlockKind::Heading { level, .. }) => BlockNode::Heading {
                    level: *level,
                    children: p,
                    span: None,
                },
                Some(BlockKind::BlockQuote) => BlockNode::Blockquote {
                    children: vec![BlockNode::Paragraph(p)],
                    span: None,
                },
                _ => BlockNode::Paragraph(p),
            };
            block_nodes.push(node);
        }

        let refs: Vec<&BlockNode> = block_nodes.iter().collect();
        let mut content_col = div()
            .flex()
            .flex_col()
            .gap(px((self.line_height * 3.5).clamp(3.0, 12.0)))
            .w_full()
            .max_w(px(width_px))
            .when_some(effective_body_font.clone(), |el, fam| el.font_family(fam));
        if let Some(fb) = body_fallbacks.clone() {
            content_col.style().text.font_fallbacks = Some(fb);
        }

        let fold_btn_color = if dark { rgb(0x9ca3af) } else { rgb(0x64748b) };
        let fold_btn_bg = if dark { rgb(0x2b313c) } else { rgb(0xeeece4) };
        let fold_btn_hover_bg = if dark { rgb(0x374151) } else { rgb(0xe2dfd5) };
        let fold_btn_border = if dark { rgb(0x3f4754) } else { rgb(0xd8d5ca) };
        let fold_pill_bg = if dark { rgb(0x2d333b) } else { rgb(0xeeece4) };

        let code_bg = if dark { rgb(0x161b22) } else { rgb(0xf3f2ec) };
        let code_border = if dark { rgb(0x30363d) } else { rgb(0xe2dfd5) };
        let code_gutter_fg = if dark { rgb(0x6e7681) } else { rgb(0x9ca3af) };
        let code_badge_bg = if dark { rgb(0x21262d) } else { rgb(0xe7e5dc) };
        let code_badge_fg = if dark { rgb(0x9ca3af) } else { rgb(0x57606a) };
        let code_fg = if dark { rgb(0xe6edf3) } else { rgb(0x24292f) };
        let code_font_size = px((self.font_size_px - 2.0).max(12.5));
        let preview_bg = if dark { rgb(0x1b2028) } else { rgb(0xf6f5f0) };
        let preview_border = if dark { rgb(0x30363d) } else { rgb(0xe2dfd5) };
        let preview_fg = if dark { rgb(0xe6edf3) } else { rgb(0x1f2328) };
        let preview_muted = if dark { rgb(0x8b949e) } else { rgb(0x6e7781) };
        let drop_line_color = if dark { rgb(0x60a5fa) } else { rgb(0x2563eb) };
        let drop_target = self.drag_drop_target_block;

        let render_drop_indicator = || {
            div()
                .w_full()
                .h(px(2.0))
                .rounded(px(1.0))
                .bg(drop_line_color)
                .my(px(2.0))
        };

        let mut idx = 0usize;
        while idx < block_nodes.len() {
            if !visible_blocks.get(idx).copied().unwrap_or(true) {
                idx += 1;
                continue;
            }
            if drop_target == Some(idx) {
                content_col = content_col.child(render_drop_indicator());
            }

            // Preview mode for standalone Math Equation (`$$...$$`) and Image (`![alt](src)`)
            // blocks when the caret/selection is NOT currently editing that block.
            if self.show_math_image_preview
                && let Some(pb) = parsed.blocks.get(idx)
                && matches!(pb.kind, BlockKind::Paragraph)
            {
                let blk_range = &pb.source_range;
                let is_editing_block =
                    active_sel.start <= blk_range.end && active_sel.end >= blk_range.start;

                if !is_editing_block
                    && let Some(disp) = proj.blocks.get(idx).map(|b| b.display_text.as_str())
                {
                    if let Some(latex) = parse_display_equation_line(disp) {
                        let nodes = parse_latex_preview(&latex);
                        let edit_offset = ByteOffset(blk_range.start + 2.min(blk_range.len()));
                        let math_size = px((self.font_size_px + 3.0).min(24.0));
                        let frac_size = px((self.font_size_px - 1.5).max(12.0));

                        let mut formula_row = div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_center()
                            .gap(px(4.0))
                            .text_size(math_size)
                            .text_color(preview_fg);

                        for node in nodes {
                            match node {
                                MathNode::Text(t) => {
                                    formula_row = formula_row.child(div().child(t));
                                }
                                MathNode::Frac { num, den } => {
                                    formula_row = formula_row.child(
                                        div()
                                            .mx(px(3.0))
                                            .flex()
                                            .flex_col()
                                            .items_center()
                                            .text_size(frac_size)
                                            .child(div().px(px(4.0)).pb(px(1.0)).child(num))
                                            .child(div().w_full().h(px(1.0)).bg(preview_fg))
                                            .child(div().px(px(4.0)).pt(px(1.0)).child(den)),
                                    );
                                }
                                MathNode::Sqrt(body) => {
                                    formula_row = formula_row.child(
                                        div()
                                            .mx(px(2.0))
                                            .flex()
                                            .items_center()
                                            .child(div().child("√"))
                                            .child(
                                                div()
                                                    .border_t_1()
                                                    .border_color(preview_fg)
                                                    .px(px(3.0))
                                                    .child(body),
                                            ),
                                    );
                                }
                            }
                        }

                        let card = div()
                            .id(ElementId::Name(format!("math-preview-{idx}").into()))
                            .w_full()
                            .my(px(2.0))
                            .px(px(16.0))
                            .py(px(12.0))
                            .rounded(px(8.0))
                            .border_1()
                            .border_color(preview_border)
                            .bg(preview_bg)
                            .cursor_pointer()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(4.0))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    let focus = this.session.read(cx).focus_handle.clone();
                                    window.focus(&focus, cx);
                                    this.session.update(cx, |sess, cx| {
                                        sess.set_selection(Selection::caret(edit_offset));
                                        cx.notify();
                                    });
                                }),
                            )
                            .child(formula_row);

                        content_col = content_col.child(card);
                        idx += 1;
                        continue;
                    }

                    if let Some(parsed_img) = parse_markdown_image_line(disp) {
                        let edit_offset = ByteOffset(blk_range.start);
                        let resolved_path = resolve_image_path(&parsed_img.src);
                        let is_remote = parsed_img.src.starts_with("http://")
                            || parsed_img.src.starts_with("https://");

                        let mut card = div()
                            .id(ElementId::Name(format!("img-preview-{idx}").into()))
                            .w_full()
                            .my(px(2.0))
                            .p(px(10.0))
                            .rounded(px(8.0))
                            .border_1()
                            .border_color(preview_border)
                            .bg(preview_bg)
                            .cursor_pointer()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(6.0))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    let focus = this.session.read(cx).focus_handle.clone();
                                    window.focus(&focus, cx);
                                    this.session.update(cx, |sess, cx| {
                                        sess.set_selection(Selection::caret(edit_offset));
                                        cx.notify();
                                    });
                                }),
                            );

                        if let Some(path) = resolved_path {
                            card = card.child(
                                img(path)
                                    .max_w_full()
                                    .max_h(px(360.0))
                                    .object_fit(ObjectFit::Contain)
                                    .rounded(px(4.0)),
                            );
                        } else if is_remote {
                            card = card.child(
                                img(parsed_img.src.clone())
                                    .max_w_full()
                                    .max_h(px(360.0))
                                    .object_fit(ObjectFit::Contain)
                                    .rounded(px(4.0)),
                            );
                        } else {
                            card = card.child(
                                div()
                                    .px(px(12.0))
                                    .py(px(18.0))
                                    .text_xs()
                                    .text_color(preview_muted)
                                    .child(format!("Image not found: {}", parsed_img.src)),
                            );
                        }

                        content_col = content_col.child(card);
                        idx += 1;
                        continue;
                    }
                }
            }

            // Fenced code block card: group FenceOpen + Body* + FenceClose into a single
            // styled programming-font container while keeping every line's LeafGeometry intact.
            if let Some(BlockKind::CodeBlock {
                fence_lang,
                role: CodeLineRole::FenceOpen,
            }) = parsed.blocks.get(idx).map(|b| &b.kind)
            {
                let lang_label = display_language_name(fence_lang);
                let mut code_card = div()
                    .w_full()
                    .my(px(2.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(code_border)
                    .bg(code_bg)
                    .font_family(code_font.clone())
                    .font_features(code_ligatures.clone())
                    .text_size(code_font_size)
                    .text_color(code_fg)
                    .py(px(8.0))
                    .px(px(12.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0));

                // Render FenceOpen line with language badge on the right
                let open_elem = block_nodes[idx].render_with_id(
                    ElementId::Name(format!("para-{idx}").into()),
                    FlowPosition::at(&refs, idx, true).first(true),
                    &render_ctx,
                    window,
                    cx,
                );
                code_card = code_card.child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .pb(px(4.0))
                        .mb(px(2.0))
                        .border_b_1()
                        .border_color(code_border)
                        .child(div().flex_1().min_w_0().child(open_elem))
                        .child(
                            div()
                                .px(px(6.0))
                                .py(px(1.0))
                                .rounded(px(4.0))
                                .bg(code_badge_bg)
                                .text_xs()
                                .text_color(code_badge_fg)
                                .child(lang_label),
                        ),
                );
                idx += 1;

                let mut line_num = 1usize;
                while idx < block_nodes.len() {
                    if !visible_blocks.get(idx).copied().unwrap_or(true) {
                        idx += 1;
                        continue;
                    }
                    let Some(BlockKind::CodeBlock { role, .. }) =
                        parsed.blocks.get(idx).map(|b| &b.kind)
                    else {
                        break;
                    };
                    match role {
                        CodeLineRole::Body => {
                            let body_elem = block_nodes[idx].render_with_id(
                                ElementId::Name(format!("para-{idx}").into()),
                                FlowPosition::at(&refs, idx, true).first(true),
                                &render_ctx,
                                window,
                                cx,
                            );
                            code_card = code_card.child(
                                div()
                                    .w_full()
                                    .flex()
                                    .items_start()
                                    .gap(px(10.0))
                                    .child(
                                        div()
                                            .w(px(26.0))
                                            .flex_shrink_0()
                                            .text_right()
                                            .text_xs()
                                            .text_color(code_gutter_fg)
                                            .pt(px(2.0))
                                            .child(format!("{line_num}")),
                                    )
                                    .child(div().flex_1().min_w_0().child(body_elem)),
                            );
                            line_num += 1;
                            idx += 1;
                        }
                        CodeLineRole::FenceClose => {
                            let close_elem = block_nodes[idx].render_with_id(
                                ElementId::Name(format!("para-{idx}").into()),
                                FlowPosition::at(&refs, idx, true).first(true),
                                &render_ctx,
                                window,
                                cx,
                            );
                            code_card = code_card.child(
                                div()
                                    .w_full()
                                    .pt(px(4.0))
                                    .mt(px(2.0))
                                    .border_t_1()
                                    .border_color(code_border)
                                    .child(close_elem),
                            );
                            idx += 1;
                            break;
                        }
                        _ => break,
                    }
                }

                content_col = content_col.child(code_card);
                continue;
            }

            let block = &block_nodes[idx];
            let heading_level = match parsed.blocks.get(idx).map(|b| &b.kind) {
                Some(BlockKind::Heading { level, .. }) => Some(*level),
                _ => None,
            };
            let is_list_item = parsed
                .blocks
                .get(idx)
                .and_then(|b| list_item_indent(&b.kind))
                .is_some();

            // Group consecutive visible list items into a compact list container (gap 4px)
            // so list items sit tightly together instead of inheriting paragraph-sized spacing.
            if is_list_item {
                let mut list_col = div().w_full().flex().flex_col().gap(px(4.0));
                while idx < block_nodes.len() {
                    if !visible_blocks.get(idx).copied().unwrap_or(true) {
                        idx += 1;
                        continue;
                    }
                    let Some(raw_indent) = parsed
                        .blocks
                        .get(idx)
                        .and_then(|b| list_item_indent(&b.kind))
                    else {
                        break;
                    };

                    let item_elem = block_nodes[idx].render_with_id(
                        ElementId::Name(format!("para-{idx}").into()),
                        FlowPosition::at(&refs, idx, true).first(true),
                        &render_ctx,
                        window,
                        cx,
                    );
                    let depth = (raw_indent / 2).min(8);
                    let is_unordered = matches!(
                        parsed.blocks.get(idx).map(|b| &b.kind),
                        Some(BlockKind::UnorderedList { .. })
                    );
                    let list_fold_key = proj
                        .blocks
                        .get(idx)
                        .map(|b| b.display_text.trim().to_string())
                        .unwrap_or_default();
                    let list_fold_key_pill = list_fold_key.clone();
                    let can_fold = has_sublist(&parsed.blocks, idx);
                    let is_folded = self.folded_headings.contains(&idx);
                    let hidden_n = hidden_counts.get(&idx).copied().unwrap_or(0);
                    let group_name: gpui_kit::SharedString = format!("list-row-{idx}").into();

                    let mut item_wrap = div().flex_1().min_w_0().flex().items_start().gap(px(6.0));
                    if depth > 0 {
                        item_wrap = item_wrap
                            .ml(px(depth as f32 * 16.0))
                            .pl(px(10.0))
                            .border_l_1()
                            .border_color(palette.list_guide);
                    }
                    if is_unordered {
                        item_wrap = item_wrap.child(
                            div()
                                .w(px(14.0))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .pt(px(2.0))
                                .text_sm()
                                .text_color(palette.list_marker)
                                .child(unordered_bullet_glyph(depth)),
                        );
                    }
                    item_wrap = item_wrap.child(div().flex_1().min_w_0().child(item_elem));

                    let mut row = div()
                        .group(group_name.clone())
                        .ml(px(-28.0))
                        .w_full()
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .w(px(28.0))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .when(can_fold, |slot| {
                                    slot.child(
                                        div()
                                            .id(ElementId::Name(
                                                format!("list-fold-btn-{idx}").into(),
                                            ))
                                            .w(px(20.0))
                                            .h(px(20.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .rounded(px(5.0))
                                            .border_1()
                                            .border_color(if is_folded {
                                                fold_btn_border
                                            } else {
                                                rgba(0x00000000)
                                            })
                                            .bg(if is_folded {
                                                fold_btn_bg
                                            } else {
                                                rgba(0x00000000)
                                            })
                                            .text_xs()
                                            .text_color(fold_btn_color)
                                            .cursor_pointer()
                                            .opacity(if is_folded { 1.0 } else { 0.0 })
                                            .group_hover(group_name, move |s| {
                                                s.opacity(1.0)
                                                    .bg(fold_btn_bg)
                                                    .border_color(fold_btn_border)
                                            })
                                            .hover(move |s| s.bg(fold_btn_hover_bg))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.toggle_fold_with_key(
                                                        idx,
                                                        list_fold_key.clone(),
                                                    );
                                                    cx.notify();
                                                }),
                                            )
                                            .child(if is_folded { "▸" } else { "▾" }),
                                    )
                                }),
                        )
                        .child(item_wrap);

                    if can_fold && is_folded && hidden_n > 0 {
                        row = row.child(
                            div()
                                .id(ElementId::Name(format!("list-fold-pill-{idx}").into()))
                                .ml(px(8.0))
                                .px(px(7.0))
                                .py(px(2.0))
                                .rounded(px(10.0))
                                .border_1()
                                .border_color(fold_btn_border)
                                .bg(fold_pill_bg)
                                .text_xs()
                                .text_color(fold_btn_color)
                                .cursor_pointer()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.toggle_fold_with_key(idx, list_fold_key_pill.clone());
                                        cx.notify();
                                    }),
                                )
                                .child(format!("··· {hidden_n}")),
                        );
                    }

                    list_col = list_col.child(row);
                    idx += 1;
                }
                content_col = content_col.child(list_col);
                continue;
            }

            // Pass `.first(true)` on headings so `editor_host` does NOT inject asymmetric top spacing
            // inside the heading element; we apply heading top margin on the outer `row` instead,
            // guaranteeing the fold button always centers on the exact visual midline of H1..H6.
            let flow = if heading_level.is_some() {
                FlowPosition::at(&refs, idx, true).first(true)
            } else {
                FlowPosition::at(&refs, idx, true)
            };
            let elem = block.render_with_id(
                ElementId::Name(format!("para-{idx}").into()),
                flow,
                &render_ctx,
                window,
                cx,
            );

            if let Some(level) = heading_level {
                let heading_fold_key = proj
                    .blocks
                    .get(idx)
                    .map(|b| b.display_text.trim().to_string())
                    .unwrap_or_default();
                let heading_fold_key_pill = heading_fold_key.clone();
                let is_folded = self.folded_headings.contains(&idx);
                let hidden_n = hidden_counts.get(&idx).copied().unwrap_or(0);
                let group_name: gpui_kit::SharedString = format!("heading-row-{idx}").into();
                let row_mt = if idx == 0 {
                    px(0.0)
                } else {
                    match level {
                        1 => px(14.0),
                        2 => px(10.0),
                        3 => px(6.0),
                        _ => px(4.0),
                    }
                };
                // E01: Outdent `#` heading markers slightly into the left gutter so heading title text
                // aligns cleanly with body prose left edge (just like Ulysses).
                let hash_outdent = (level as f32 * 8.5 + 4.0).min(48.0);

                // Pull row left by 28px + hash_outdent so the fold button stays outside the hashes
                // and inside the group's hover hitbox!
                let mut row = div()
                    .group(group_name.clone())
                    .mt(row_mt)
                    .ml(px(-28.0 - hash_outdent))
                    .w_full()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .w(px(28.0))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                div()
                                    .id(ElementId::Name(format!("fold-btn-{idx}").into()))
                                    .w(px(20.0))
                                    .h(px(20.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(5.0))
                                    .border_1()
                                    .border_color(if is_folded {
                                        fold_btn_border
                                    } else {
                                        rgba(0x00000000)
                                    })
                                    .bg(if is_folded {
                                        fold_btn_bg
                                    } else {
                                        rgba(0x00000000)
                                    })
                                    .text_xs()
                                    .text_color(fold_btn_color)
                                    .cursor_pointer()
                                    .opacity(if is_folded { 1.0 } else { 0.0 })
                                    .group_hover(group_name, move |s| {
                                        s.opacity(1.0).bg(fold_btn_bg).border_color(fold_btn_border)
                                    })
                                    .hover(move |s| s.bg(fold_btn_hover_bg))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.toggle_fold_with_key(
                                                idx,
                                                heading_fold_key.clone(),
                                            );
                                            cx.notify();
                                        }),
                                    )
                                    .child(if is_folded { "▸" } else { "▾" }),
                            ),
                    )
                    .child(div().flex_1().min_w_0().child(elem));

                if is_folded && hidden_n > 0 {
                    row = row.child(
                        div()
                            .id(ElementId::Name(format!("fold-pill-{idx}").into()))
                            .ml(px(8.0))
                            .px(px(7.0))
                            .py(px(2.0))
                            .rounded(px(10.0))
                            .border_1()
                            .border_color(fold_btn_border)
                            .bg(fold_pill_bg)
                            .text_xs()
                            .text_color(fold_btn_color)
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_fold_with_key(idx, heading_fold_key_pill.clone());
                                    cx.notify();
                                }),
                            )
                            .child(format!("··· {hidden_n}")),
                    );
                }

                content_col = content_col.child(row);
            } else {
                // E08: Paragraph focus dimming when enabled
                let is_active_block = proj.blocks.get(idx).is_some_and(|b| {
                    active_sel.start <= b.source_range.end && active_sel.end >= b.source_range.start
                });
                if self.focus_mode_dimming && !is_active_block {
                    content_col = content_col.child(div().opacity(0.35).child(elem));
                } else {
                    content_col = content_col.child(elem);
                }
            }
            idx += 1;
        }
        if drop_target.is_some_and(|t| t >= block_nodes.len()) {
            content_col = content_col.child(render_drop_indicator());
        }

        let editor_elem = EditorElement::new(
            self.session.clone(),
            content_col.into_any_element(),
            width_px,
        );

        let ui_theme = crate::theme::WriterTheme::for_mode(dark);
        let bg_color = ui_theme.bg_editor;
        let text_color = ui_theme.fg_primary;
        let muted_color = ui_theme.fg_muted;
        let chip_bg = ui_theme.bg_button;

        // Seamless Continuous Group Stream: render neighboring sheets above and below the active sheet
        // as styled read-only sections separated by subtle hairlines, so scrolling through short daily
        // notes or snippets feels like browsing a single continuous document. Clicking any neighboring
        // section immediately activates it for full editing.
        let mut page_col = div()
            .w_full()
            .max_w(px(width_px))
            .flex()
            .flex_col()
            .gap(px(14.0))
            .when_some(effective_body_font.clone(), |el, fam| el.font_family(fam))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.0))
                    .text_xs()
                    .text_color(muted_color)
                    .when(self.stream_sheets.len() > 1, |el| {
                        el.child(
                            div()
                                .id("btn-continuous-mode")
                                .px(px(6.0))
                                .py(px(1.0))
                                .rounded(px(4.0))
                                .bg(if self.continuous_mode {
                                    ui_theme.bg_button
                                } else {
                                    bg_color
                                })
                                .cursor_pointer()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.continuous_mode = !this.continuous_mode;
                                        cx.notify();
                                    }),
                                )
                                .child(if self.continuous_mode {
                                    "Continuous: On"
                                } else {
                                    "Continuous"
                                }),
                        )
                    })
                    .child(
                        div()
                            .id("btn-focus-mode")
                            .px(px(6.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .bg(if self.focus_mode_dimming {
                                ui_theme.bg_button
                            } else {
                                bg_color
                            })
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.focus_mode_dimming = !this.focus_mode_dimming;
                                    cx.notify();
                                }),
                            )
                            .child(if self.focus_mode_dimming {
                                "Focus: On"
                            } else {
                                "Focus"
                            }),
                    )
                    .child(format!(
                        "{} words · {} chars",
                        stats.words, stats.chars_with_spaces
                    )),
            );

        if let Some(fb) = body_fallbacks {
            page_col.style().text.font_fallbacks = Some(fb);
        }

        let active_sheet_id = self.session.read(cx).snapshot.id.clone();
        let active_stream_pos = if self.continuous_mode && self.stream_sheets.len() > 1 {
            self.stream_sheets
                .iter()
                .position(|s| s.id == active_sheet_id)
        } else {
            None
        };

        let render_neighbor_section =
            |item: &ContinuousSheetItem,
             sec_idx: usize,
             is_above: bool,
             on_activate: Option<SheetActivateCallback>,
             font_px: f32,
             ui_theme: crate::theme::WriterTheme,
             palette: &XlPalette,
             code_font: gpui_kit::SharedString,
             code_bg: gpui_kit::Rgba,
             code_border: gpui_kit::Rgba,
             code_fg: gpui_kit::Rgba| {
                let target_id = item.id.clone();
                let mut body_col = div().flex().flex_col().gap(px(5.0)).w_full();
                let mut in_code_fence = false;
                let mut code_buf: Vec<String> = Vec::new();
                let mut code_lang = String::new();

                let flush_code = |body_col: gpui_kit::Div,
                                  lines: &mut Vec<String>,
                                  lang: &mut String|
                 -> gpui_kit::Div {
                    if lines.is_empty() {
                        return body_col;
                    }
                    let joined = lines.join("\n");
                    lines.clear();
                    let label = display_language_name(lang);
                    lang.clear();
                    body_col.child(
                        div()
                            .w_full()
                            .my(px(2.0))
                            .px(px(12.0))
                            .py(px(8.0))
                            .rounded(px(8.0))
                            .border_1()
                            .border_color(code_border)
                            .bg(code_bg)
                            .font_family(code_font.clone())
                            .text_size(px((font_px - 2.0).max(12.5)))
                            .text_color(code_fg)
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(div().text_xs().text_color(ui_theme.fg_muted).child(label))
                            .child(joined),
                    )
                };

                if item.source.trim().is_empty() {
                    body_col = body_col.child(
                        div()
                            .text_sm()
                            .text_color(ui_theme.fg_muted)
                            .child("Empty sheet — click to write"),
                    );
                } else {
                    for raw_line in item.source.lines() {
                        let trimmed = raw_line.trim_start();
                        if trimmed.starts_with("```") {
                            if in_code_fence {
                                body_col = flush_code(body_col, &mut code_buf, &mut code_lang);
                                in_code_fence = false;
                            } else {
                                in_code_fence = true;
                                code_lang = trimmed.trim_start_matches('`').trim().to_string();
                            }
                            continue;
                        }
                        if in_code_fence {
                            code_buf.push(raw_line.to_string());
                            continue;
                        }
                        if trimmed.is_empty() {
                            body_col = body_col.child(div().h(px(6.0)));
                            continue;
                        }
                        if let Some(rest) = trimmed.strip_prefix("# ") {
                            body_col = body_col.child(
                                div()
                                    .text_size(px(font_px * 1.48))
                                    .font_weight(gpui_kit::FontWeight::BOLD)
                                    .text_color(palette.heading)
                                    .child(rest.to_string()),
                            );
                        } else if let Some(rest) = trimmed.strip_prefix("## ") {
                            body_col = body_col.child(
                                div()
                                    .text_size(px(font_px * 1.26))
                                    .font_weight(gpui_kit::FontWeight::BOLD)
                                    .text_color(palette.heading)
                                    .child(rest.to_string()),
                            );
                        } else if let Some(rest) = trimmed.strip_prefix("### ") {
                            body_col = body_col.child(
                                div()
                                    .text_size(px(font_px * 1.12))
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .text_color(palette.heading)
                                    .child(rest.to_string()),
                            );
                        } else if let Some(rest) = trimmed.strip_prefix("> ") {
                            body_col = body_col.child(
                                div()
                                    .pl(px(12.0))
                                    .border_l_2()
                                    .border_color(ui_theme.hairline)
                                    .text_size(px(font_px))
                                    .text_color(palette.comment)
                                    .child(rest.to_string()),
                            );
                        } else if let Some(rest) = trimmed
                            .strip_prefix("- ")
                            .or_else(|| trimmed.strip_prefix("* "))
                        {
                            let indent = raw_line.len().saturating_sub(trimmed.len());
                            let depth = (indent / 2).min(6);
                            body_col = body_col.child(
                                div()
                                    .ml(px(depth as f32 * 16.0))
                                    .flex()
                                    .items_start()
                                    .gap(px(6.0))
                                    .text_size(px(font_px))
                                    .child(
                                        div()
                                            .text_color(palette.list_marker)
                                            .child(unordered_bullet_glyph(depth)),
                                    )
                                    .child(div().flex_1().child(rest.to_string())),
                            );
                        } else {
                            body_col = body_col.child(
                                div()
                                    .text_size(px(font_px))
                                    .text_color(ui_theme.fg_primary)
                                    .child(raw_line.to_string()),
                            );
                        }
                    }
                    if in_code_fence {
                        body_col = flush_code(body_col, &mut code_buf, &mut code_lang);
                    }
                }

                let mut section = div()
                    .id(ElementId::Name(
                        format!("stream-sheet-{sec_idx}-{}", target_id.0).into(),
                    ))
                    .w_full()
                    .py(px(10.0))
                    .px(px(6.0))
                    .rounded(px(6.0))
                    .opacity(0.84)
                    .hover(move |s| s.opacity(1.0).bg(ui_theme.bg_button_hover.opacity(0.25)))
                    .cursor_text()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        cx.stop_propagation();
                        if let Some(cb) = &on_activate {
                            cb(target_id.clone(), is_above, window, cx);
                        }
                    });

                if item.is_material {
                    section = section
                        .pl(px(12.0))
                        .border_l_2()
                        .border_color(ui_theme.material_band);
                }

                section = section.child(body_col);

                let divider = div()
                    .w_full()
                    .my(px(8.0))
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(div().flex_1().h(px(1.0)).bg(ui_theme.hairline))
                    .child(div().text_xs().text_color(ui_theme.fg_muted).child("· · ·"))
                    .child(div().flex_1().h(px(1.0)).bg(ui_theme.hairline));

                if is_above {
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .child(section)
                        .child(divider)
                } else {
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .child(divider)
                        .child(section)
                }
            };

        if let Some(active_pos) = active_stream_pos {
            // Render up to 12 preceding sheets above the active sheet
            let start_idx = active_pos.saturating_sub(12);
            for (offset, item) in self.stream_sheets[start_idx..active_pos].iter().enumerate() {
                page_col = page_col.child(render_neighbor_section(
                    item,
                    start_idx + offset,
                    true,
                    self.on_activate_sheet.clone(),
                    self.font_size_px,
                    ui_theme,
                    &palette,
                    code_font.clone(),
                    code_bg,
                    code_border,
                    code_fg,
                ));
            }
        }

        page_col = page_col.child(editor_elem);

        if let Some(active_pos) = active_stream_pos {
            // Render up to 24 following sheets below the active sheet
            let end_idx = (active_pos + 1 + 24).min(self.stream_sheets.len());
            for (offset, item) in self.stream_sheets[active_pos + 1..end_idx]
                .iter()
                .enumerate()
            {
                page_col = page_col.child(render_neighbor_section(
                    item,
                    active_pos + 1 + offset,
                    false,
                    self.on_activate_sheet.clone(),
                    self.font_size_px,
                    ui_theme,
                    &palette,
                    code_font.clone(),
                    code_bg,
                    code_border,
                    code_fg,
                ));
            }
        }

        let mut root = div()
            .id("writer-editor-root")
            .key_context(EDITOR_KEY_CONTEXT)
            .relative()
            .track_focus(&focus_handle)
            .on_action(cx.listener(|this, _: &EditorTab, _, cx| {
                this.handle_tab_action(false, cx);
            }))
            .on_action(cx.listener(|this, _: &EditorOutdent, _, cx| {
                this.handle_tab_action(true, cx);
            }))
            .on_key_down(cx.listener(Self::handle_key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::handle_mouse_down))
            .on_mouse_move(cx.listener(Self::handle_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::handle_mouse_up))
            .on_drag_move(
                cx.listener(|this, event: &DragMoveEvent<ExternalPaths>, _, cx| {
                    let pos = event.event.position;
                    let target = this.session.read(cx).drop_target_block_for_point(pos);
                    if this.drag_drop_target_block != Some(target) {
                        this.drag_drop_target_block = Some(target);
                        cx.notify();
                    }
                }),
            )
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                let target = this
                    .drag_drop_target_block
                    .take()
                    .unwrap_or_else(|| this.session.read(cx).projection().blocks.len());
                let focus = this.session.read(cx).focus_handle.clone();
                window.focus(&focus, cx);
                this.session.update(cx, |sess, cx| {
                    if sess.insert_images_at_block(target, paths.paths()) {
                        cx.notify();
                    }
                });
                cx.notify();
            }))
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .bg(bg_color)
            .text_color(text_color)
            .child(
                div()
                    .id("writer-editor-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .px(px(42.0))
                    .pt(px(20.0))
                    .pb(px(180.0))
                    .child(page_col)
                    .overflow_y_scrollbar(),
            );

        // Ulysses-style subtle bottom Markup Bar
        if self.show_markup_bar {
            root = root.child(
                div()
                    .h(px(30.0))
                    .px(px(16.0))
                    .border_t_1()
                    .border_color(if dark { rgb(0x30363d) } else { rgb(0xe5e3db) })
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(8.0))
                    .text_xs()
                    .child(
                        div()
                            .id("mb-h2")
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(chip_bg)
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.session.update(cx, |s, cx| {
                                        s.toggle_line_prefix("## ", "toggle heading");
                                        cx.notify();
                                    });
                                }),
                            )
                            .child("## Heading"),
                    )
                    .child(
                        div()
                            .id("mb-bold")
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(chip_bg)
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.session.update(cx, |s, cx| {
                                        s.toggle_inline_wrapper("**", "**", "toggle bold");
                                        cx.notify();
                                    });
                                }),
                            )
                            .child("**Strong**"),
                    )
                    .child(
                        div()
                            .id("mb-em")
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(chip_bg)
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.session.update(cx, |s, cx| {
                                        s.toggle_inline_wrapper("_", "_", "toggle emphasis");
                                        cx.notify();
                                    });
                                }),
                            )
                            .child("_Emphasis_"),
                    )
                    .child(
                        div()
                            .id("mb-link")
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(chip_bg)
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.session.update(cx, |s, cx| {
                                        s.toggle_inline_wrapper("[", "]", "toggle link");
                                        cx.notify();
                                    });
                                }),
                            )
                            .child("[Link]"),
                    )
                    .child(
                        div()
                            .id("mb-fn")
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(chip_bg)
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.session.update(cx, |s, cx| {
                                        s.insert_footnote();
                                        cx.notify();
                                    });
                                }),
                            )
                            .child("(fn) Footnote"),
                    ),
            );
        }

        // O01: Floating Footnote popover (no internal UUID exposed; Save/Cancel buttons + shortcuts)
        if let Some(pop) = footnote_popover {
            root = root.child(
                div()
                    .id("floating-footnote-popover")
                    .absolute()
                    .top(px(56.0))
                    .right(px(28.0))
                    .w(px(340.0))
                    .p(px(12.0))
                    .bg(ui_theme.bg_popover)
                    .text_color(text_color)
                    .border_1()
                    .border_color(ui_theme.border_popover)
                    .rounded(px(8.0))
                    .shadow_md()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .text_xs()
                            .text_color(muted_color)
                            .child("Footnote")
                            .child(
                                div()
                                    .flex()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .id("fn-pop-cancel")
                                            .px(px(6.0))
                                            .py(px(2.0))
                                            .rounded(px(4.0))
                                            .bg(chip_bg)
                                            .cursor_pointer()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.session.update(cx, |s, cx| {
                                                        s.close_footnote(false);
                                                        cx.notify();
                                                    });
                                                }),
                                            )
                                            .child("Cancel"),
                                    )
                                    .child(
                                        div()
                                            .id("fn-pop-save")
                                            .px(px(8.0))
                                            .py(px(2.0))
                                            .rounded(px(4.0))
                                            .bg(ui_theme.active_selection_bg)
                                            .text_color(ui_theme.active_selection_fg)
                                            .cursor_pointer()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.session.update(cx, |s, cx| {
                                                        s.close_footnote(true);
                                                        cx.notify();
                                                    });
                                                }),
                                            )
                                            .child("Save"),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .p(px(8.0))
                            .rounded(px(5.0))
                            .bg(bg_color)
                            .border_1()
                            .border_color(ui_theme.hairline)
                            .text_sm()
                            .child(if pop.draft_body.is_empty() {
                                "Type footnote text…|".to_string()
                            } else {
                                format!("{}|", pop.draft_body)
                            }),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted_color)
                            .child("Ctrl+Enter Save · Esc Cancel"),
                    ),
            );
        }

        // O04: Floating interactive Table editor popover
        if let Some(tbl) = table_popover {
            let mut grid = div().flex().flex_col().gap(px(4.0));
            for (r_idx, row) in tbl.rows.iter().enumerate() {
                let mut row_el = div().flex().gap(px(4.0));
                for (c_idx, cell) in row.iter().enumerate() {
                    let is_active = r_idx == tbl.active_row && c_idx == tbl.active_col;
                    let cell_text = if is_active {
                        format!("{}|", if cell.is_placeholder { "" } else { &cell.text })
                    } else {
                        cell.text.clone()
                    };
                    row_el = row_el.child(
                        div()
                            .id(ElementId::Name(format!("tbl-cell-{r_idx}-{c_idx}").into()))
                            .flex_1()
                            .min_w(px(72.0))
                            .px(px(6.0))
                            .py(px(4.0))
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(if is_active {
                                ui_theme.accent
                            } else {
                                ui_theme.hairline
                            })
                            .bg(bg_color)
                            .text_xs()
                            .text_color(if cell.is_placeholder && !is_active {
                                muted_color
                            } else {
                                text_color
                            })
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.session.update(cx, |s, cx| {
                                        if let Some(t) = &mut s.active_table {
                                            t.active_row = r_idx;
                                            t.active_col = c_idx;
                                        }
                                        cx.notify();
                                    });
                                }),
                            )
                            .child(cell_text),
                    );
                }
                grid = grid.child(row_el);
            }

            root = root.child(
                div()
                    .id("floating-table-popover")
                    .absolute()
                    .top(px(56.0))
                    .right(px(28.0))
                    .w(px(400.0))
                    .p(px(12.0))
                    .bg(ui_theme.bg_popover)
                    .text_color(text_color)
                    .border_1()
                    .border_color(ui_theme.border_popover)
                    .rounded(px(8.0))
                    .shadow_md()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .text_xs()
                            .child(div().text_color(muted_color).child("Table Editor"))
                            .child(
                                div()
                                    .flex()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .id("tbl-add-row")
                                            .px(px(6.0))
                                            .py(px(2.0))
                                            .rounded(px(4.0))
                                            .bg(chip_bg)
                                            .cursor_pointer()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.session.update(cx, |s, cx| {
                                                        s.table_add_row();
                                                        cx.notify();
                                                    });
                                                }),
                                            )
                                            .child("+ Row"),
                                    )
                                    .child(
                                        div()
                                            .id("tbl-add-col")
                                            .px(px(6.0))
                                            .py(px(2.0))
                                            .rounded(px(4.0))
                                            .bg(chip_bg)
                                            .cursor_pointer()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.session.update(cx, |s, cx| {
                                                        s.table_add_col();
                                                        cx.notify();
                                                    });
                                                }),
                                            )
                                            .child("+ Col"),
                                    )
                                    .child(
                                        div()
                                            .id("tbl-save")
                                            .px(px(8.0))
                                            .py(px(2.0))
                                            .rounded(px(4.0))
                                            .bg(ui_theme.active_selection_bg)
                                            .text_color(ui_theme.active_selection_fg)
                                            .cursor_pointer()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.session.update(cx, |s, cx| {
                                                        s.close_table(true);
                                                        cx.notify();
                                                    });
                                                }),
                                            )
                                            .child("Save"),
                                    ),
                            ),
                    )
                    .child(grid)
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted_color)
                            .child("Tab/Arrows move · Ctrl+Enter Save · Esc Cancel"),
                    ),
            );
        }

        // Floating `/` Slash Command Picker
        if let Some(menu) = slash_menu {
            let picker_bg = if dark { rgb(0x282d37) } else { rgb(0xffffff) };
            let picker_border = if dark { rgb(0x404857) } else { rgb(0xd0d7de) };
            let picker_active = if dark { rgb(0x2b3d59) } else { rgb(0xdbeafe) };
            let picker_hover = if dark { rgb(0x323946) } else { rgb(0xf1f5f9) };

            let mut list = div()
                .id("slash-command-picker")
                .w(px(236.0))
                .py(px(5.0))
                .rounded(px(8.0))
                .bg(picker_bg)
                .border_1()
                .border_color(picker_border)
                .shadow_md()
                .flex()
                .flex_col()
                .text_xs()
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .child(
                    div()
                        .px(px(10.0))
                        .py(px(4.0))
                        .text_color(muted_color)
                        .child("Insert Element (↑↓ · Enter · Esc)"),
                );

            for (i, kind) in SlashCommandKind::ALL.iter().copied().enumerate() {
                let is_sel = i == menu.selected_index;
                list = list.child(
                    div()
                        .id(ElementId::Name(format!("slash-item-{i}").into()))
                        .px(px(10.0))
                        .py(px(5.0))
                        .mx(px(4.0))
                        .rounded(px(5.0))
                        .bg(if is_sel { picker_active } else { picker_bg })
                        .hover(move |s| s.bg(if is_sel { picker_active } else { picker_hover }))
                        .flex()
                        .items_center()
                        .justify_between()
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.session.update(cx, |sess, cx| {
                                    sess.apply_slash_command(kind);
                                    cx.notify();
                                });
                            }),
                        )
                        .child(div().text_color(text_color).child(kind.label()))
                        .child(div().text_color(muted_color).child(kind.hint())),
                );
            }

            // Convert window-space caret anchor to editor-local coordinates if possible.
            let origin_offset = self
                .session
                .read(cx)
                .hit_map
                .leaves
                .values()
                .next()
                .map(|g| g.bounds().origin);
            let (left_px, top_px) = match (slash_anchor, origin_offset) {
                (Some(pt), Some(orig)) => (
                    (f32::from(pt.x) - f32::from(orig.x) + 42.0).clamp(24.0, 420.0),
                    (f32::from(pt.y) - f32::from(orig.y) + 48.0).clamp(48.0, 460.0),
                ),
                _ => (48.0, 64.0),
            };

            root = root.child(
                div()
                    .absolute()
                    .left(px(left_px))
                    .top(px(top_px))
                    .child(list),
            );
        }

        root
    }
}
