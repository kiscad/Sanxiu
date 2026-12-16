use crate::code_highlight::{
    StyledCodeSpan, code_ligature_features, code_no_ligature_features, display_language_name,
    highlight_code_lines_styled, resolve_code_font_family, resolve_installed_font_family,
};
use crate::editor_session::{EditorSession, SlashCommandKind};
use crate::preview::{
    MathNode, parse_display_equation_line, parse_latex_preview, parse_markdown_image_line,
    resolve_image_path,
};
use crate::projection::{DocumentProjection, ProjectedSegment};
use gpui_kit::{
    AccessibleAction, AnyElement, App, Bounds, Context, DragMoveEvent, Element, ElementId,
    ElementInputHandler, Entity, ExternalPaths, GlobalElementId, Hsla, InspectorElementId,
    KeyBinding, KeyDownEvent, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ObjectFit, Pixels, Render, Role, Window, actions,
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

/// Keep mouse-down behavior for inline controls: the root should never
/// relocate the caret before applying a command. AccessKit dispatches the
/// same command directly, without synthesizing a pointer event.
trait EditorCommandElement {
    fn on_editor_action(self, listener: impl Fn(&(), &mut Window, &mut App) + 'static) -> Self;
}

impl EditorCommandElement for gpui_kit::Stateful<gpui_kit::Div> {
    fn on_editor_action(self, listener: impl Fn(&(), &mut Window, &mut App) + 'static) -> Self {
        let pointer = Rc::new(listener);
        let accessible = pointer.clone();
        self.on_mouse_down(MouseButton::Left, move |_, window, cx| {
            pointer(&(), window, cx)
        })
        .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
            accessible(&(), window, cx)
        })
    }
}

fn slash_title(kind: SlashCommandKind, chinese: bool) -> &'static str {
    if !chinese {
        return kind.label();
    }
    match kind {
        SlashCommandKind::Heading1 => "一级标题",
        SlashCommandKind::Heading2 => "二级标题",
        SlashCommandKind::CodeBlock => "代码块",
        SlashCommandKind::MathEquation => "数学公式",
        SlashCommandKind::Image => "图片",
        SlashCommandKind::Table => "表格",
        SlashCommandKind::Footnote => "脚注",
        SlashCommandKind::BlockQuote => "引用",
        SlashCommandKind::Divider => "分隔线",
        SlashCommandKind::Toc => "目录",
        SlashCommandKind::BulletList => "无序列表",
        SlashCommandKind::OrderedList => "有序列表",
        SlashCommandKind::Annotation => "批注",
        SlashCommandKind::Link => "链接",
    }
}

/// Custom GPUI Element wrapping `editor_host` blocks, collecting `LeafGeometry`,
/// painting multi-line selection highlight + caret, and registering `ElementInputHandler`.
pub struct EditorElement {
    session: Entity<EditorSession>,
    inner: Option<AnyElement>,
    captured_leaves: Rc<RefCell<HashMap<u64, LeafGeometry>>>,
    width_px: f32,
    passive: bool,
    child: bool,
    reveal: Option<(gpui_kit::ScrollHandle, Reveal)>,
}

impl EditorElement {
    pub fn new(session: Entity<EditorSession>, inner: AnyElement, width_px: f32) -> Self {
        Self {
            session,
            inner: Some(inner),
            captured_leaves: Rc::new(RefCell::new(HashMap::new())),
            width_px,
            passive: false,
            child: false,
            reveal: None,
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
        let mut decorations = HashMap::new();
        if self.child {
            let (_, selection) = self.session.read(cx).child_display();
            if !selection.is_collapsed() {
                decorations.insert(
                    1,
                    vec![(selection.ordered_usize(), rgba(0x2563eb3a).into())],
                );
            }
        }
        if !self.child && !self.passive && !self.session.read(cx).find_ranges.is_empty() {
            let session = self.session.read(cx);
            let projection = session.projection();
            for range in &session.find_ranges {
                let (i, start) = projection.source_to_display(ByteOffset(range.start));
                let (j, end) = projection.source_to_display(ByteOffset(range.end));
                if i == j && start < end {
                    decorations
                        .entry(projection.blocks[i].leaf_key)
                        .or_default()
                        .push((start..end, rgba(0xffb40066).into()));
                }
            }
        }
        let (_, leaves) = collect_leaf_geometry(decorations, || inner.prepaint(window, cx));
        if self.child {
            self.session
                .update(cx, |s, _| s.child_geometry = leaves.get(&1).cloned());
            return;
        }
        self.captured_leaves.replace(leaves.clone());
        if self.passive {
            return;
        }
        if let Some((scroll, reveal)) = &self.reveal {
            let session = self.session.read(cx);
            let projection = session.projection();
            let (i, byte) = session.display_caret(&projection);
            if let Some(geometry) = leaves.get(&projection.blocks[i].leaf_key) {
                let caret = geometry.position_for_index(byte.min(geometry.len()));
                let view = scroll.bounds();
                let margin = px(20.0);
                let bottom = view.bottom() - geometry.line_height() - margin;
                let top = view.top() + margin;
                let target = match reveal {
                    Reveal::Preserve(y) => *y,
                    Reveal::Offset(offset) => {
                        (caret.y - *offset - scroll.offset().y).clamp(top, bottom.max(top))
                    }
                    Reveal::Activate => top + px(28.),
                    Reveal::EnsureVisible => caret.y.clamp(top, bottom.max(top)),
                };
                let mut offset = scroll.offset();
                let y = (offset.y + target - caret.y).clamp(-scroll.max_offset().y, px(0.));
                if (y - offset.y).abs() > px(0.5) {
                    offset.y = y;
                    scroll.set_offset(offset);
                    window.on_next_frame(|window, _| window.refresh());
                }
            }
        }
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
        if self.passive {
            inner.paint(window, cx);
            return;
        }
        if self.child {
            inner.paint(window, cx);
            let session = self.session.read(cx);
            let (_, selection) = session.child_display();
            if let Some(geometry) = &session.child_geometry
                && session.focus_handle.is_focused(window)
            {
                let point = geometry.position_for_index(selection.head.0.min(geometry.len()));
                window.paint_quad(fill(
                    Bounds::new(point, size(px(2.), geometry.caret_height())),
                    rgb(0x2563eb),
                ));
            }
            return;
        }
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

        let is_focused = focus_handle.is_focused(window) && !self.session.read(cx).child_active();
        // XIM freezes the preedit spot during composition. Publish the new
        // insertion rectangle *before* the first key, including when a child
        // takes over this same input handler. GPUI reads it on the next frame.
        if cx.compositor_name() == "X11" && window.is_window_active() {
            let session = self.session.read(cx);
            let spot = if !focus_handle.is_focused(window) {
                None
            } else if session.child_active() {
                let (_, selection) = session.child_display();
                session.child_geometry.as_ref().map(|g| {
                    Bounds::new(
                        g.position_for_index(selection.head.0.min(g.len())),
                        size(px(2.), g.line_height()),
                    )
                })
            } else {
                let (i, byte) = session.display_caret(&proj);
                proj.blocks
                    .get(i)
                    .and_then(|b| leaves.get(&b.leaf_key))
                    .map(|g| {
                        Bounds::new(
                            g.position_for_index(byte.min(g.len())),
                            size(px(2.), g.line_height()),
                        )
                    })
            };
            // FocusIn creates the XIM input context with the initial bounds.
            // Sending SetICValues before CreateICReply can break the connection.
            let old = session.ime_spot.replace(spot);
            if old.is_some() && old != spot && spot.is_some() {
                window.invalidate_character_coordinates();
            }
        }
        let sel_bg = if is_focused {
            rgba(0x2563eb3a)
        } else {
            rgba(0x9a9a9a30)
        };

        // Paint selection highlight per block (supporting wrapped multi-line blocks; muted when unfocused — E03/W03).
        if !sel.is_collapsed() && !has_ime {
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
            let (head_blk, head_idx) = self.session.read(cx).display_caret(&proj);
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

#[derive(Clone, Copy)]
enum Reveal {
    Activate,
    EnsureVisible,
    Preserve(Pixels),
    Offset(Pixels),
}

struct Neighbor {
    projection: DocumentProjection,
    parsed: ParsedDocument,
    version: Revision,
}

struct SheetLayout<'a> {
    parsed: &'a ParsedDocument,
    projection: &'a DocumentProjection,
    selection: Option<Range<usize>>,
}

fn heading_size(level: u8, body: f32) -> Pixels {
    px(body
        * match level {
            1 => 2.0,
            2 => 1.50,
            3 => 1.25,
            4 => 1.12,
            _ => 1.0,
        })
}

struct CachedRenderAnalysis {
    sheet_id: SheetId,
    rev: Revision,
    parsed: ParsedDocument,
    stats: TextStatistics,
    block_ids: Vec<u64>,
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
    pub hide_chrome: bool,
    pub show_markup_bar: bool,
    /// Render standalone `$$...$$` math and image previews when caret is outside the block.
    pub show_math_image_preview: bool,
    /// E08: Paragraph focus dimming mode (dims non-active blocks while writing).
    pub focus_mode_dimming: bool,
    /// Seamless Ulysses-style continuous sheet browsing within the active group.
    pub continuous_mode: bool,
    pub linked_stream: bool,
    pub stream_available: bool,
    pub chinese: bool,
    pub high_contrast: bool,
    /// Ordered list of sheets in the current group/view for continuous stream rendering.
    pub stream_sheets: Vec<ContinuousSheetItem>,
    neighbors: HashMap<SheetId, Neighbor>,
    scroll: gpui_kit::ScrollHandle,
    picker_scroll: gpui_kit::ScrollHandle,
    focus_subscription: Option<gpui_kit::Subscription>,
    last_position: Option<(SheetId, Revision, Selection)>,
    last_viewport: Option<gpui_kit::Size<Pixels>>,
    click_anchor: Rc<RefCell<Option<Pixels>>>,
    stream_changed: bool,
    restore_scroll: Option<Pixels>,
    clamped_restore: Option<Pixels>,
    /// Callback to activate a neighboring sheet when clicked or crossed via keyboard.
    pub on_activate_sheet: Option<SheetActivateCallback>,
    pub folded_headings: HashSet<usize>,
    /// Session-local IDs, independent of heading text or ordinal.
    folded_keys: HashSet<u64>,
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
            hide_chrome: false,
            show_markup_bar: true,
            show_math_image_preview: true,
            focus_mode_dimming: false,
            continuous_mode: true,
            linked_stream: false,
            stream_available: false,
            chinese: false,
            high_contrast: false,
            stream_sheets: Vec::new(),
            neighbors: HashMap::new(),
            scroll: gpui_kit::ScrollHandle::new(),
            picker_scroll: gpui_kit::ScrollHandle::new(),
            focus_subscription: None,
            last_position: None,
            last_viewport: None,
            click_anchor: Rc::default(),
            stream_changed: false,
            restore_scroll: None,
            clamped_restore: None,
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
        let snapshots = sheets
            .iter()
            .map(|s| {
                writer_core::SheetSnapshot::new(
                    s.id.clone(),
                    writer_core::GroupId(String::new()),
                    &s.source,
                )
            })
            .collect::<Vec<_>>();
        self.set_stream_snapshots(snapshots);
        self.stream_sheets = sheets;
    }

    /// Keep object ranges and block parsing identical on both sides of an
    /// activation. The workspace bounds the read-ahead window.
    pub fn set_stream_snapshots(&mut self, sheets: Vec<writer_core::SheetSnapshot>) {
        let mut previous = std::mem::take(&mut self.neighbors);
        let mut old = std::mem::take(&mut self.stream_sheets).into_iter();
        let mut changed = false;
        for sheet in sheets {
            let source = sheet.text_string();
            let before = old.next();
            let same = before
                .as_ref()
                .is_some_and(|prior| prior.id == sheet.id && prior.source == source);
            let neighbor = previous
                .remove(&sheet.id)
                .filter(|n| same && n.version == sheet.rev)
                .unwrap_or_else(|| {
                    changed = true;
                    Neighbor {
                        projection: DocumentProjection::build(&sheet, None),
                        parsed: parse_xl(&sheet),
                        version: sheet.rev,
                    }
                });
            let title = neighbor.parsed.derived_title(&source).to_string();
            self.neighbors.insert(sheet.id.clone(), neighbor);
            self.stream_sheets.push(ContinuousSheetItem {
                id: sheet.id,
                title,
                source,
                is_material: sheet.material,
            });
        }
        self.stream_changed |= changed || old.next().is_some();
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

    pub fn scroll_offset(&self) -> f32 {
        f32::from(-self.scroll.offset().y)
    }

    pub fn restore_scroll_offset(&mut self, offset: f32) {
        self.restore_scroll = Some(px(offset.max(0.)));
    }

    pub fn toggle_heading_fold(&mut self, block_index: usize) {
        let id = self
            .cached_analysis
            .as_ref()
            .and_then(|cache| cache.block_ids.get(block_index));
        if self.folded_headings.remove(&block_index) {
            if let Some(id) = id {
                self.folded_keys.remove(id);
            }
        } else {
            self.folded_headings.insert(block_index);
            if let Some(id) = id {
                self.folded_keys.insert(*id);
            }
        }
    }

    pub fn toggle_fold_with_key(&mut self, block_index: usize, _key: String) {
        self.toggle_heading_fold(block_index);
    }

    fn handle_tab_action(&mut self, outdent: bool, cx: &mut Context<Self>) {
        if self.session.read(cx).paste_options.is_some() {
            self.session
                .update(cx, |s, cx| s.paste_option_key("tab", outdent, cx));
            return;
        }
        if self.session.read(cx).child_active() {
            self.session.update(cx, |s, cx| {
                s.child_key("tab", false, outdent);
                cx.notify();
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

    fn request_navigation(
        &self,
        target: SheetId,
        at_end: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(callback) = self.on_activate_sheet.clone() else {
            return;
        };
        let session = self.session.clone();
        let current = session.read(cx);
        if current.ime_state.is_some() {
            return;
        }
        let origin = (
            current.snapshot.id.clone(),
            current.snapshot.rev,
            current.focus_generation,
        );
        window.defer(cx, move |window, cx| {
            let active = session.read(cx);
            if active.focus_handle.is_focused(window)
                && active.ime_state.is_none()
                && origin
                    == (
                        active.snapshot.id.clone(),
                        active.snapshot.rev,
                        active.focus_generation,
                    )
            {
                callback(target, at_end, window, cx);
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

        // Consume navigation and actions here, but leave printable keys to
        // the platform input handler (including composing IMEs and AltGr).
        if self.session.read(cx).child_active() {
            if ctrl && !alt
                || matches!(
                    key,
                    "escape"
                        | "enter"
                        | "up"
                        | "down"
                        | "left"
                        | "right"
                        | "home"
                        | "end"
                        | "delete"
                        | "backspace"
                        | "tab"
                )
            {
                cx.stop_propagation();
                self.session.update(cx, |s, cx| {
                    match key {
                        "c" | "x" if ctrl => {
                            s.copy_or_cut(key == "x", cx);
                        }
                        "v" if ctrl => {
                            s.paste(shift, cx);
                        }
                        _ => s.child_key(key, ctrl, shift),
                    }
                    cx.notify();
                });
            }
            return;
        }

        if self.session.read(cx).ime_state.is_some() {
            if key == "escape" {
                cx.stop_propagation();
                self.session.update(cx, |s, cx| {
                    s.cancel_ime_composition();
                    cx.notify();
                });
            }
            return;
        }

        if self.session.read(cx).paste_options.is_some() {
            cx.stop_propagation();
            self.session
                .update(cx, |s, cx| s.paste_option_key(key, shift, cx));
            return;
        }
        if ctrl && shift && !alt && key == "v" {
            cx.stop_propagation();
            self.session.update(cx, |s, cx| s.show_paste_options(cx));
            return;
        }

        // If `/` Slash Picker is open: Up/Down navigates, Enter/Tab confirms, Esc/Left/Right/Backspace dismisses.
        let slash_open = self.session.read(cx).slash_menu.is_some();
        if slash_open {
            if matches!(key, "enter" | "escape" | "up" | "down" | "tab") {
                cx.stop_propagation();
            }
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

        if ctrl && !alt && !shift && matches!(key, "c" | "x" | "v") {
            cx.stop_propagation();
            self.session.update(cx, |s, cx| {
                if key == "v" {
                    s.paste(false, cx);
                } else {
                    s.copy_or_cut(key == "x", cx);
                }
            });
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
                sess.insert_link();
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
        if !self.hide_chrome
            && (self.continuous_mode || self.linked_stream)
            && !ctrl
            && !shift
            && !alt
            && self.session.read(cx).ime_state.is_none()
        {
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
                    && self.on_activate_sheet.is_some()
                {
                    cx.stop_propagation();
                    self.request_navigation(pid, true, window, cx);
                    return;
                }
                if cross_next
                    && let Some(nid) = next_id
                    && self.on_activate_sheet.is_some()
                {
                    cx.stop_propagation();
                    self.request_navigation(nid, false, window, cx);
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
            "home" | "end" if ctrl => {
                let at = if key == "home" {
                    ByteOffset::ZERO
                } else {
                    ByteOffset(sess.snapshot.len_bytes())
                };
                sess.set_selection(if shift {
                    Selection::range(sess.selection.anchor, at)
                } else {
                    Selection::caret(at)
                });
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
        if !self.hide_chrome
            && (self.continuous_mode || self.linked_stream)
            && !ctrl
            && !shift
            && !alt
            && matches!(key, "up" | "down")
        {
            let after_head = self.session.read(cx).selection.head;
            if after_head == before_head {
                let (prev_id, next_id) = self.adjacent_stream_sheets(&active_id_before);
                if key == "up"
                    && let Some(pid) = prev_id
                    && self.on_activate_sheet.is_some()
                {
                    cx.stop_propagation();
                    self.request_navigation(pid, true, window, cx);
                } else if key == "down"
                    && let Some(nid) = next_id
                    && self.on_activate_sheet.is_some()
                {
                    cx.stop_propagation();
                    self.request_navigation(nid, false, window, cx);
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

        if self.session.read(cx).child_active() {
            return;
        }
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
                    if let Some(writer_core::ObjectKind::Link { url: Some(url), .. }) = hit_obj
                        .as_ref()
                        .and_then(|id| sess.snapshot.object_by_id(id))
                        .map(|o| o.kind.clone())
                        && let Some(query) = url.strip_prefix('#')
                        && sess.jump_to_internal_heading(query)
                    {
                        cx.notify();
                        return;
                    }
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

impl EditorView {
    fn tr(&self, en: &'static str, zh: &'static str) -> &'static str {
        if self.chinese { zh } else { en }
    }

    fn child_label(&self, session: &EditorSession) -> &'static str {
        if !self.chinese {
            return session.child_title();
        }
        match session
            .active_footnote
            .as_ref()
            .and_then(|n| session.snapshot.object_by_id(&n.object_id))
            .map(|o| &o.kind)
        {
            Some(writer_core::ObjectKind::Link { .. }) => "链接 · 网址或 #标题",
            Some(writer_core::ObjectKind::Image { .. }) => "图片说明",
            Some(writer_core::ObjectKind::Equation { .. }) => "公式 · LaTeX",
            Some(writer_core::ObjectKind::Video { .. }) => "视频网址",
            Some(writer_core::ObjectKind::Annotation { .. }) => "批注",
            _ => "脚注",
        }
    }

    /// Common text, typography, object projection and hit geometry. Passive
    /// sections never install an input handler or claim keyboard focus.
    fn render_sheet(
        &self,
        layout: SheetLayout<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let SheetLayout {
            parsed,
            projection: proj,
            selection,
        } = layout;
        let active = selection.is_some();
        let active_sel = selection.unwrap_or(usize::MAX..usize::MAX);
        let empty = HashSet::new();
        let folds = if active {
            &self.folded_headings
        } else {
            &empty
        };
        let (visible_blocks, hidden_counts) = compute_folded_visibility(&parsed.blocks, folds);
        let width_px = self.editor_width_px;
        let dark = self.dark_theme;
        let mut palette = XlPalette::for_theme(dark);
        if self.high_contrast {
            palette.marker_muted = if dark { rgb(0xeaeaea) } else { rgb(0x383838) }.into();
            palette.comment = palette.marker_muted;
            palette.list_marker = palette.marker_muted;
            palette.list_guide = palette.marker_muted;
            palette.link = if dark { rgb(0x93c5fd) } else { rgb(0x123e9b) }.into();
        }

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
        let body_px = self.font_size_px;
        let base_style = RenderContext::from_app(cx)
            .style()
            .clone()
            .with_heading(move |level| {
                gpui_kit::StyleRefinement::default().text_size(heading_size(level, body_px))
            })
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
                    let Some(full_d) = map_source_range_in_block(proj, idx, &span.full_range)
                    else {
                        continue;
                    };
                    let inner_d = map_source_range_in_block(proj, idx, &span.content_range)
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

            // A preedit or badge can have a different byte length than a
            // syntax token. GPUI requires every mark to end on UTF-8 boundaries.
            let valid = |r: &Range<usize>| {
                r.start < r.end
                    && block.display_text.is_char_boundary(r.start)
                    && block.display_text.is_char_boundary(r.end)
            };
            fg_ranges.retain(|(range, _)| valid(range));
            marks.retain(|(range, _)| valid(range));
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
            .gap(px(4.0))
            .text_size(px(self.font_size_px))
            .line_height(px((self.font_size_px * self.line_height).round()))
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
        let drop_target = self.drag_drop_target_block.filter(|_| active);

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
            if active
                && self.show_math_image_preview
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
                            .role(Role::Button)
                            .aria_label(self.tr("Edit equation", "编辑公式"))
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
                            .on_editor_action(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                let focus = this.session.read(cx).focus_handle.clone();
                                window.focus(&focus, cx);
                                this.session.update(cx, |sess, cx| {
                                    sess.set_selection(Selection::caret(edit_offset));
                                    cx.notify();
                                });
                            }))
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
                            .role(Role::Button)
                            .aria_label(self.tr("Edit image", "编辑图片"))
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
                            .on_editor_action(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                let focus = this.session.read(cx).focus_handle.clone();
                                window.focus(&focus, cx);
                                this.session.update(cx, |sess, cx| {
                                    sess.set_selection(Selection::caret(edit_offset));
                                    cx.notify();
                                });
                            }));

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
                                    .child(format!(
                                        "{} {}",
                                        self.tr("Image not found", "找不到图片"),
                                        parsed_img.src
                                    )),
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
                    let is_folded = folds.contains(&idx);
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
                                            .role(Role::Button)
                                            .aria_label(
                                                self.tr("Toggle nested items", "展开或折叠子列表"),
                                            )
                                            .aria_expanded(!is_folded)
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
                                            .on_editor_action(cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.toggle_fold_with_key(
                                                    idx,
                                                    list_fold_key.clone(),
                                                );
                                                cx.notify();
                                            }))
                                            .child(if is_folded { "▸" } else { "▾" }),
                                    )
                                }),
                        )
                        .child(item_wrap);

                    if can_fold && is_folded && hidden_n > 0 {
                        row = row.child(
                            div()
                                .id(ElementId::Name(format!("list-fold-pill-{idx}").into()))
                                .role(Role::Button)
                                .aria_label(self.tr("Show folded list items", "显示折叠列表项"))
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
                                .on_editor_action(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_fold_with_key(idx, list_fold_key_pill.clone());
                                    cx.notify();
                                }))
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
                let is_folded = folds.contains(&idx);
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
                let hash_count = match &parsed.blocks[idx].kind {
                    BlockKind::Heading { title_range, .. } => {
                        title_range.start - parsed.blocks[idx].source_range.start
                    }
                    _ => 0,
                };
                let prefix = proj.blocks[idx]
                    .display_text
                    .get(..hash_count)
                    .unwrap_or("");
                let mut style = window.text_style().clone();
                style.font_weight = gpui_kit::FontWeight::SEMIBOLD;
                if let Some(family) = effective_body_font.as_ref() {
                    style.font_family = family.clone();
                }
                let hash_outdent = f32::from(
                    window
                        .text_system()
                        .shape_line(
                            prefix.to_owned().into(),
                            heading_size(level, self.font_size_px),
                            &[style.to_run(prefix.len())],
                            None,
                        )
                        .width,
                )
                .min(42.0);

                // Pull row left by 28px + hash_outdent so the fold button stays outside the hashes
                // and inside the group's hover hitbox!
                let mut row = div()
                    .group(group_name.clone())
                    .mt(row_mt)
                    .ml(px(-28.0 - hash_outdent))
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
                                    .role(Role::Button)
                                    .aria_label(self.tr("Toggle section", "展开或折叠章节"))
                                    .aria_expanded(!is_folded)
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
                                    .on_editor_action(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.toggle_fold_with_key(idx, heading_fold_key.clone());
                                        cx.notify();
                                    }))
                                    .child(if is_folded { "▸" } else { "▾" }),
                            ),
                    )
                    .child(div().flex_1().min_w_0().child(elem));

                if is_folded && hidden_n > 0 {
                    row = row.child(
                        div()
                            .id(ElementId::Name(format!("fold-pill-{idx}").into()))
                            .role(Role::Button)
                            .aria_label(self.tr("Show folded paragraphs", "显示折叠段落"))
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
                            .on_editor_action(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.toggle_fold_with_key(idx, heading_fold_key_pill.clone());
                                cx.notify();
                            }))
                            .child(format!("··· {hidden_n}")),
                    );
                }

                content_col = content_col.child(row);
            } else {
                // E08: Paragraph focus dimming when enabled
                let is_active_block = proj.blocks.get(idx).is_some_and(|b| {
                    active_sel.start <= b.source_range.end && active_sel.end >= b.source_range.start
                });
                if active && self.focus_mode_dimming && !is_active_block {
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

        content_col
    }

    fn cell_name(&self, row: usize, col: usize) -> String {
        if self.chinese {
            format!("第 {} 行，第 {} 列", row + 1, col + 1)
        } else {
            format!("Row {}, column {}", row + 1, col + 1)
        }
    }

    fn render_child_text(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let session = self.session.read(cx);
        let read_only = session.read_only;
        let (text, _) = session.child_display();
        let label = if let Some(table) = &session.active_table {
            self.cell_name(table.active_row, table.active_col)
        } else {
            self.child_label(session).to_string()
        };
        let value = window.is_a11y_active().then(|| text.clone());
        let mut p = Paragraph::default().with_leaf_key(1);
        p.push(InlineNode::new(if text.is_empty() {
            " ".to_owned()
        } else {
            text
        }));
        let node = BlockNode::Paragraph(p);
        let inner = node.render_with_id(
            "object-draft",
            FlowPosition::at(&[&node], 0, true),
            &RenderContext::from_app(cx).with_body_font_size(px(14.)),
            window,
            cx,
        );
        let mut element = EditorElement::new(self.session.clone(), inner, 0.);
        element.child = true;
        div()
            .id("object-text")
            .role(Role::MultilineTextInput)
            .aria_label(label)
            .aria_active_descendant()
            .when_some(value, |d, value| d.aria_value(value))
            .when(read_only, |d| {
                d.a11y_synthetic_children(|tree| tree.parent_node().set_read_only())
            })
            .w_full()
            .cursor_text()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    window.focus(&this.session.read(cx).focus_handle.clone(), cx);
                    this.session.update(cx, |s, cx| {
                        s.child_hit(event.position, event.modifiers.shift);
                        cx.notify();
                    });
                }),
            )
            .child(element)
            .into_any_element()
    }

    fn render_neighbor(
        &self,
        item: &ContinuousSheetItem,
        above: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let Some(neighbor) = self.neighbors.get(&item.id) else {
            return div();
        };
        let body = self.render_sheet(
            SheetLayout {
                parsed: &neighbor.parsed,
                projection: &neighbor.projection,
                selection: None,
            },
            window,
            cx,
        );
        let mut elem = EditorElement::new(
            self.session.clone(),
            body.into_any_element(),
            self.editor_width_px,
        );
        elem.passive = true;
        let leaves = elem.captured_leaves.clone();
        let theme =
            crate::theme::WriterTheme::for_mode(self.dark_theme).with_contrast(self.high_contrast);
        let id = item.id.clone();
        let section = div()
            .id(ElementId::Name(format!("neighbor-{}", id.0).into()))
            .role(Role::Region)
            .aria_label(item.title.clone())
            .w_full()
            .cursor_text()
            .child(elem)
            .capture_any_mouse_down(cx.listener(
                move |this, event: &MouseDownEvent, window, cx| {
                    if event.button != MouseButton::Left || this.session.read(cx).child_active() {
                        return;
                    }
                    cx.stop_propagation();
                    let Some(neighbor) = this.neighbors.get(&id) else {
                        return;
                    };
                    let Some((offset, hit)) = EditorSession::hit_in_projection(
                        &neighbor.projection,
                        &leaves.borrow(),
                        event.position,
                    ) else {
                        return;
                    };
                    let (i, byte) = neighbor.projection.source_to_display(offset);
                    let y = leaves
                        .borrow()
                        .get(&neighbor.projection.blocks[i].leaf_key)
                        .map(|g| g.position_for_index(byte.min(g.len())).y);
                    let Some(callback) = this.on_activate_sheet.clone() else {
                        return;
                    };
                    let target = id.clone();
                    let session = this.session.clone();
                    let anchor = this.click_anchor.clone();
                    let expected = neighbor.version;
                    let generation = session.read(cx).focus_generation;
                    let double = event.click_count == 2;
                    window.defer(cx, move |window, cx| {
                        if session.read(cx).focus_generation != generation {
                            return;
                        }
                        callback(target.clone(), above, window, cx);
                        session.update(cx, |s, cx| {
                            if s.snapshot.id != target || s.snapshot.rev != expected {
                                return;
                            }
                            s.set_selection(Selection::caret(offset));
                            if double
                                && let Some(obj) = hit
                                && !s.open_footnote(&obj)
                            {
                                s.open_table(&obj);
                            }
                            anchor.replace(y);
                            cx.notify();
                        });
                    });
                },
            ));
        let divider = div()
            .w_full()
            .my(px(8.))
            .flex()
            .items_center()
            .gap(px(10.))
            .child(div().flex_1().h(px(1.)).bg(theme.hairline))
            .child(
                div()
                    .text_xs()
                    .text_color(theme.fg_muted)
                    .child(if item.is_material {
                        self.tr("Material", "素材")
                    } else {
                        "· · ·"
                    }),
            )
            .child(div().flex_1().h(px(1.)).bg(theme.hairline));
        let wrap = div().w_full().flex().flex_col();
        if above {
            wrap.child(section).child(divider)
        } else {
            wrap.child(divider).child(section)
        }
    }
}

impl Render for EditorView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.focus_subscription.is_none() {
            let focus = self.session.read(cx).focus_handle.clone();
            self.focus_subscription = Some(cx.on_blur(&focus, window, |this, _, cx| {
                this.session.update(cx, |s, cx| {
                    s.cancel_ime_composition();
                    s.paste_options = None;
                    s.dismiss_slash_menu();
                    s.focus_generation += 1;
                    cx.notify();
                });
            }));
        }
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
            let block_ids = session_ref.block_ids.clone();
            self.folded_headings = block_ids
                .iter()
                .enumerate()
                .filter_map(|(i, id)| self.folded_keys.contains(id).then_some(i))
                .collect();
            self.cached_analysis = Some(CachedRenderAnalysis {
                sheet_id: snap_id,
                rev: snap_rev,
                parsed,
                stats,
                block_ids,
            });
        }
        // Reveal external jumps (outline, search, history) without disturbing
        // unrelated folded branches, including nested folds.
        if !self.folded_headings.is_empty()
            && self
                .last_position
                .as_ref()
                .is_none_or(|last| last.2 != session_ref.selection)
        {
            let target = proj.source_to_display(session_ref.selection.head).0;
            loop {
                let cache = self.cached_analysis.as_ref().unwrap();
                let (_, hidden) =
                    compute_folded_visibility(&cache.parsed.blocks, &self.folded_headings);
                let Some((&idx, _)) = hidden
                    .iter()
                    .find(|(idx, count)| **idx < target && target <= **idx + **count)
                else {
                    break;
                };
                self.toggle_heading_fold(idx);
            }
        }
        let cached = self.cached_analysis.as_ref().unwrap();
        let parsed = &cached.parsed;
        let stats = &cached.stats;
        let footnote_popover = session_ref.active_footnote.clone();
        let table_popover = session_ref.active_table.clone();
        let slash_menu = session_ref.slash_menu.clone();
        let slash_anchor = session_ref.slash_menu_anchor_point();
        let width_px = self.editor_width_px;
        let dark = self.dark_theme;
        let announce_body = !session_ref.child_active()
            && slash_menu.is_none()
            && session_ref.paste_options.is_none();
        let read_only = session_ref.read_only;
        let child_label = self.child_label(session_ref);
        let content_col = self.render_sheet(
            SheetLayout {
                parsed,
                projection: &proj,
                selection: Some(active_sel),
            },
            window,
            cx,
        );
        let mut editor_elem = EditorElement::new(
            self.session.clone(),
            content_col.into_any_element(),
            width_px,
        );
        let session = self.session.read(cx);
        let position = (
            session.snapshot.id.clone(),
            session.snapshot.rev,
            session.selection,
        );
        let activated = self
            .last_position
            .as_ref()
            .is_none_or(|last| last.0 != position.0);
        let moved = self.last_position.as_ref() != Some(&position);
        // A compositor can resize a freshly restored window after the first
        // layout. Its caret may now be pages away despite an unchanged offset.
        let viewport = window.viewport_size();
        let resized = self.last_viewport.replace(viewport) != Some(viewport);
        // A provisional large window can clamp the saved offset to its
        // scroll limit. Retain the original request only while pinned there.
        // A new selection, edit or scroll away from the edge takes precedence.
        if moved || self.scroll.max_offset().y + self.scroll.offset().y > px(0.5) {
            self.clamped_restore = None;
        }
        if activated
            || resized
            || moved
            || self.stream_changed
            || self.restore_scroll.is_some()
            || session.ime_state.is_some()
        {
            let mode = if let Some(offset) = self.restore_scroll.take() {
                self.clamped_restore = Some(offset);
                Reveal::Offset(offset)
            } else if resized && let Some(offset) = self.clamped_restore {
                Reveal::Offset(offset)
            } else if let Some(y) = self.click_anchor.borrow_mut().take() {
                Reveal::Preserve(y)
            } else if activated {
                Reveal::Activate
            } else {
                Reveal::EnsureVisible
            };
            editor_elem.reveal = Some((self.scroll.clone(), mode));
        }
        self.last_position = Some(position);
        self.stream_changed = false;
        let ui_theme = crate::theme::WriterTheme::for_mode(dark).with_contrast(self.high_contrast);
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
            .flex_shrink_0()
            .when(!self.hide_chrome, |page| {
                page.child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(8.0))
                        .text_xs()
                        .text_color(muted_color)
                        .when(
                            self.stream_available || self.stream_sheets.len() > 1,
                            |el| {
                                el.child(
                                    div()
                                        .id("btn-continuous-mode")
                                        .role(Role::Switch)
                                        .aria_label(self.tr("Continuous reading", "连续阅读"))
                                        .aria_toggled(self.continuous_mode.into())
                                        .px(px(6.0))
                                        .py(px(1.0))
                                        .rounded(px(4.0))
                                        .bg(if self.continuous_mode {
                                            ui_theme.bg_button
                                        } else {
                                            bg_color
                                        })
                                        .cursor_pointer()
                                        .on_editor_action(cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.continuous_mode = !this.continuous_mode;
                                            cx.notify();
                                        }))
                                        .child(if self.continuous_mode {
                                            if self.chinese {
                                                "连续阅读 · 开"
                                            } else {
                                                "Continuous: On"
                                            }
                                        } else {
                                            if self.chinese {
                                                "连续阅读"
                                            } else {
                                                "Continuous"
                                            }
                                        }),
                                )
                            },
                        )
                        .child(
                            div()
                                .id("btn-focus-mode")
                                .role(Role::Switch)
                                .aria_label(self.tr("Dim inactive paragraphs", "淡化其他段落"))
                                .aria_toggled(self.focus_mode_dimming.into())
                                .px(px(6.0))
                                .py(px(1.0))
                                .rounded(px(4.0))
                                .bg(if self.focus_mode_dimming {
                                    ui_theme.bg_button
                                } else {
                                    bg_color
                                })
                                .cursor_pointer()
                                .on_editor_action(cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.focus_mode_dimming = !this.focus_mode_dimming;
                                    cx.notify();
                                }))
                                .child(if self.focus_mode_dimming {
                                    if self.chinese {
                                        "专注 · 开"
                                    } else {
                                        "Focus: On"
                                    }
                                } else {
                                    if self.chinese { "专注" } else { "Focus" }
                                }),
                        )
                        .child(if self.chinese {
                            format!("{} 词 · {} 字符", stats.words, stats.chars_with_spaces)
                        } else {
                            format!("{} words · {} chars", stats.words, stats.chars_with_spaces)
                        }),
                )
            });

        let active_sheet_id = self.session.read(cx).snapshot.id.clone();
        let active_stream_pos = if !self.hide_chrome
            && (self.continuous_mode || self.linked_stream)
            && self.stream_sheets.len() > 1
        {
            self.stream_sheets
                .iter()
                .position(|s| s.id == active_sheet_id)
        } else {
            None
        };

        if let Some(pos) = active_stream_pos {
            for item in &self.stream_sheets[pos.saturating_sub(4)..pos] {
                page_col = page_col.child(self.render_neighbor(item, true, window, cx));
            }
        }
        page_col = page_col.child(editor_elem);
        if let Some(pos) = active_stream_pos {
            let end = (pos + 6).min(self.stream_sheets.len());
            for item in &self.stream_sheets[pos + 1..end] {
                page_col = page_col.child(self.render_neighbor(item, false, window, cx));
            }
        }

        let mut root = div()
            .id("writer-editor-root")
            .role(Role::Region)
            .aria_label(self.tr("Writing pane", "写作窗格"))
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
                    .role(Role::MultilineTextInput)
                    .aria_label(self.tr("Sheet text", "稿件正文"))
                    .when(announce_body, |d| d.aria_active_descendant())
                    .when(read_only, |d| {
                        d.a11y_synthetic_children(|tree| tree.parent_node().set_read_only())
                    })
                    .when(window.is_a11y_active(), |d| {
                        d.aria_value(
                            proj.blocks
                                .iter()
                                .map(|b| b.display_text.as_str())
                                .collect::<Vec<_>>()
                                .join("\n"),
                        )
                    })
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
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .vertical_scrollbar(&self.scroll),
            );

        // Ulysses-style subtle bottom Markup Bar
        if !self.hide_chrome && self.show_markup_bar {
            root = root.child(
                div()
                    .id("markup-tools")
                    .role(Role::Toolbar)
                    .aria_label(self.tr("Markup", "标记工具栏"))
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
                            .role(Role::Button)
                            .aria_label(self.tr("Toggle heading level 2", "切换二级标题"))
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(chip_bg)
                            .cursor_pointer()
                            .on_editor_action(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.session.update(cx, |s, cx| {
                                    s.toggle_line_prefix("## ", "toggle heading");
                                    cx.notify();
                                });
                            }))
                            .child(if self.chinese {
                                "## 标题"
                            } else {
                                "## Heading"
                            }),
                    )
                    .child(
                        div()
                            .id("mb-bold")
                            .role(Role::Button)
                            .aria_label(self.tr("Bold", "加粗"))
                            .aria_keyshortcuts("Ctrl+B")
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(chip_bg)
                            .cursor_pointer()
                            .on_editor_action(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.session.update(cx, |s, cx| {
                                    s.toggle_inline_wrapper("**", "**", "toggle bold");
                                    cx.notify();
                                });
                            }))
                            .child(if self.chinese {
                                "**加粗**"
                            } else {
                                "**Strong**"
                            }),
                    )
                    .child(
                        div()
                            .id("mb-em")
                            .role(Role::Button)
                            .aria_label(self.tr("Emphasis", "强调"))
                            .aria_keyshortcuts("Ctrl+I")
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(chip_bg)
                            .cursor_pointer()
                            .on_editor_action(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.session.update(cx, |s, cx| {
                                    s.toggle_inline_wrapper("_", "_", "toggle emphasis");
                                    cx.notify();
                                });
                            }))
                            .child(if self.chinese {
                                "_强调_"
                            } else {
                                "_Emphasis_"
                            }),
                    )
                    .child(
                        div()
                            .id("mb-link")
                            .role(Role::Button)
                            .aria_label(self.tr("Insert link", "插入链接"))
                            .aria_keyshortcuts("Ctrl+K")
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(chip_bg)
                            .cursor_pointer()
                            .on_editor_action(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.session.update(cx, |s, cx| {
                                    s.insert_link();
                                    cx.notify();
                                });
                            }))
                            .child(if self.chinese { "[链接]" } else { "[Link]" }),
                    )
                    .child(
                        div()
                            .id("mb-fn")
                            .role(Role::Button)
                            .aria_label(self.tr("Insert footnote", "插入脚注"))
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(chip_bg)
                            .cursor_pointer()
                            .on_editor_action(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.session.update(cx, |s, cx| {
                                    s.insert_footnote();
                                    cx.notify();
                                });
                            }))
                            .child(if self.chinese {
                                "(fn) 脚注"
                            } else {
                                "(fn) Footnote"
                            }),
                    ),
            );
        }

        if self.session.read(cx).interrupted_draft.is_some() {
            root = root.child(
                div()
                    .id("draft-interrupted")
                    .role(Role::Alert)
                    .aria_label(self.tr("Object changed in other pane", "另一窗格更改了此对象"))
                    .absolute()
                    .bottom(px(50.))
                    .right(px(20.))
                    .bg(ui_theme.bg_popover)
                    .text_sm()
                    .rounded(px(8.))
                    .p(px(12.))
                    .shadow_md()
                    .flex()
                    .gap(px(12.))
                    .child(self.tr("Object changed in other pane", "另一窗格更改了此对象"))
                    .child(
                        div()
                            .id("copy-draft")
                            .role(Role::Button)
                            .aria_label(self.tr("Copy draft", "复制草稿"))
                            .text_color(ui_theme.accent)
                            .cursor_pointer()
                            .child(self.tr("Copy draft", "复制草稿"))
                            .on_editor_action(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.session.update(cx, |s, cx| s.copy_interrupted(cx));
                            })),
                    )
                    .child(
                        div()
                            .id("discard-draft")
                            .role(Role::Button)
                            .aria_label(self.tr("Dismiss", "关闭提示"))
                            .cursor_pointer()
                            .child(self.tr("Dismiss", "关闭提示"))
                            .on_editor_action(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.session.update(cx, |s, cx| {
                                    s.interrupted_draft = None;
                                    cx.notify();
                                });
                            })),
                    ),
            );
        }

        // O01: Floating Footnote popover (no internal UUID exposed; Save/Cancel buttons + shortcuts)
        if footnote_popover.is_some() {
            root = root.child(
                div()
                    .id("floating-footnote-popover")
                    .role(Role::Dialog)
                    .aria_label(child_label)
                    .absolute()
                    .top(px(if self.session.read(cx).find_ranges.is_empty() {
                        56.
                    } else {
                        208.
                    }))
                    .right(px(14.0))
                    .w(px(340.0))
                    .max_w(gpui_kit::relative(0.95))
                    .max_h(gpui_kit::relative(0.6))
                    .overflow_y_scroll()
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
                            .child(child_label)
                            .child(
                                div()
                                    .flex()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .id("fn-pop-cancel")
                                            .role(Role::Button)
                                            .aria_label(self.tr("Cancel changes", "取消修改"))
                                            .aria_keyshortcuts("Esc")
                                            .px(px(6.0))
                                            .py(px(2.0))
                                            .rounded(px(4.0))
                                            .bg(chip_bg)
                                            .cursor_pointer()
                                            .on_editor_action(cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.session.update(cx, |s, cx| {
                                                    s.close_footnote(false);
                                                    cx.notify();
                                                });
                                            }))
                                            .child(self.tr("Cancel", "取消")),
                                    )
                                    .child(
                                        div()
                                            .id("fn-pop-save")
                                            .role(Role::Button)
                                            .aria_label(self.tr("Save changes", "保存修改"))
                                            .aria_keyshortcuts("Ctrl+Enter")
                                            .px(px(8.0))
                                            .py(px(2.0))
                                            .rounded(px(4.0))
                                            .bg(ui_theme.active_selection_bg)
                                            .text_color(ui_theme.active_selection_fg)
                                            .cursor_pointer()
                                            .on_editor_action(cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.session.update(cx, |s, cx| {
                                                    s.close_footnote(true);
                                                    cx.notify();
                                                });
                                            }))
                                            .child(self.tr("Save", "保存")),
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
                            .child(self.render_child_text(window, cx)),
                    )
                    .child(div().text_xs().text_color(muted_color).child(
                        self.tr("Ctrl+Enter Save · Esc Cancel", "Ctrl+Enter 保存 · Esc 取消"),
                    )),
            );
        }

        // O04: Floating interactive Table editor popover
        if let Some(tbl) = table_popover {
            let mut grid = div()
                .id("table-grid")
                .role(Role::Grid)
                .aria_label(self.tr("Table cells", "表格单元格"))
                .aria_row_count(tbl.rows.len())
                .aria_column_count(tbl.rows.first().map_or(0, Vec::len))
                .flex()
                .flex_col()
                .gap(px(4.0));
            for (r_idx, row) in tbl.rows.iter().enumerate() {
                let mut row_el = div()
                    .id(("table-row", r_idx))
                    .role(Role::Row)
                    .aria_row_index(r_idx)
                    .flex()
                    .gap(px(4.0));
                for (c_idx, cell) in row.iter().enumerate() {
                    let is_active = r_idx == tbl.active_row && c_idx == tbl.active_col;
                    let cell_text = if is_active {
                        self.render_child_text(window, cx)
                    } else {
                        div().child(cell.text.clone()).into_any_element()
                    };
                    row_el = row_el.child(
                        div()
                            .id(ElementId::Name(format!("tbl-cell-{r_idx}-{c_idx}").into()))
                            .role(Role::GridCell)
                            .aria_label(self.cell_name(r_idx, c_idx))
                            .aria_row_index(r_idx)
                            .aria_column_index(c_idx)
                            .aria_selected(is_active)
                            .when(!is_active && !cell.is_placeholder, |d| {
                                d.aria_value(cell.text.clone())
                            })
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
                            .on_editor_action(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.session.update(cx, |s, cx| {
                                    s.select_table_cell(r_idx, c_idx);
                                    cx.notify();
                                });
                            }))
                            .child(cell_text),
                    );
                }
                grid = grid.child(row_el);
            }

            root = root.child(
                div()
                    .id("floating-table-popover")
                    .role(Role::Dialog)
                    .aria_label(self.tr("Table editor", "编辑表格"))
                    .absolute()
                    .top(px(56.0))
                    .right(px(28.0))
                    .w(px(400.0))
                    .max_w(gpui_kit::relative(0.95))
                    .max_h(gpui_kit::relative(0.8))
                    .overflow_scroll()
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
                            .child(
                                div()
                                    .text_color(muted_color)
                                    .child(self.tr("Table Editor", "编辑表格")),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .id("tbl-add-row")
                                            .role(Role::Button)
                                            .aria_label(self.tr("Add row", "添加一行"))
                                            .px(px(6.0))
                                            .py(px(2.0))
                                            .rounded(px(4.0))
                                            .bg(chip_bg)
                                            .cursor_pointer()
                                            .on_editor_action(cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.session.update(cx, |s, cx| {
                                                    s.table_add_row();
                                                    cx.notify();
                                                });
                                            }))
                                            .child(self.tr("+ Row", "+ 行")),
                                    )
                                    .child(
                                        div()
                                            .id("tbl-add-col")
                                            .role(Role::Button)
                                            .aria_label(self.tr("Add column", "添加一列"))
                                            .px(px(6.0))
                                            .py(px(2.0))
                                            .rounded(px(4.0))
                                            .bg(chip_bg)
                                            .cursor_pointer()
                                            .on_editor_action(cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.session.update(cx, |s, cx| {
                                                    s.table_add_col();
                                                    cx.notify();
                                                });
                                            }))
                                            .child(self.tr("+ Col", "+ 列")),
                                    )
                                    .child(
                                        div()
                                            .id("tbl-save")
                                            .role(Role::Button)
                                            .aria_label(self.tr("Save table", "保存表格"))
                                            .aria_keyshortcuts("Ctrl+Enter")
                                            .px(px(8.0))
                                            .py(px(2.0))
                                            .rounded(px(4.0))
                                            .bg(ui_theme.active_selection_bg)
                                            .text_color(ui_theme.active_selection_fg)
                                            .cursor_pointer()
                                            .on_editor_action(cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.session.update(cx, |s, cx| {
                                                    s.close_table(true);
                                                    cx.notify();
                                                });
                                            }))
                                            .child(self.tr("Save", "保存")),
                                    ),
                            ),
                    )
                    .child(grid)
                    .child(div().text_xs().text_color(muted_color).child(self.tr(
                        "Tab/Arrows move · Ctrl+Enter Save · Esc Cancel",
                        "Tab 或方向键移动 · Ctrl+Enter 保存 · Esc 取消",
                    ))),
            );
        }

        if let Some((_, selected)) = self.session.read(cx).paste_options.as_ref() {
            let mut list = div()
                .id("paste-options")
                .role(Role::ListBox)
                .aria_label(self.tr("Paste as", "选择粘贴格式"))
                .absolute()
                .top(px(56.))
                .right(px(24.))
                .p(px(8.))
                .rounded(px(8.))
                .bg(ui_theme.bg_popover)
                .text_color(text_color)
                .shadow_md()
                .flex()
                .flex_col()
                .text_sm()
                .child(
                    div()
                        .text_xs()
                        .text_color(muted_color)
                        .child(self.tr("Paste as  ·  ↑↓  ↵  Esc", "粘贴格式  ·  ↑↓  ↵  Esc")),
                );
            let modes = if self.chinese {
                ["原始格式 · 保留对象", "纯文本", "引用", "代码块"]
            } else {
                EditorSession::PASTE_MODES
            };
            for (i, label) in modes.iter().enumerate() {
                list = list.child(
                    div()
                        .id(("paste-mode", i))
                        .role(Role::ListBoxOption)
                        .aria_label(*label)
                        .aria_selected(i == *selected)
                        .when(i == *selected, |d| d.aria_active_descendant())
                        .px(px(10.))
                        .py(px(6.))
                        .rounded(px(4.))
                        .when(i == *selected, |d| {
                            d.bg(ui_theme.active_selection_bg)
                                .text_color(ui_theme.active_selection_fg)
                        })
                        .cursor_pointer()
                        .on_editor_action(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.session.update(cx, |s, cx| {
                                if let Some((_, index)) = &mut s.paste_options {
                                    *index = i;
                                    s.paste_option_key("enter", false, cx);
                                }
                            });
                        }))
                        .child(*label),
                );
            }
            root = root.child(list);
        }

        // Floating `/` Slash Command Picker
        if let Some(menu) = slash_menu {
            let picker_bg = if dark { rgb(0x282d37) } else { rgb(0xffffff) };
            let picker_border = if dark { rgb(0x404857) } else { rgb(0xd0d7de) };
            let picker_active = if dark { rgb(0x2b3d59) } else { rgb(0xdbeafe) };
            let picker_hover = if dark { rgb(0x323946) } else { rgb(0xf1f5f9) };

            let viewport = self.scroll.bounds();
            let max_h = (f32::from(viewport.size.height) - 20.).clamp(60., 454.);
            self.picker_scroll.scroll_to_item(menu.selected_index + 1);
            let mut list = div()
                .id("slash-command-picker")
                .role(Role::ListBox)
                .aria_label(self.tr("Insert element", "插入元素"))
                .occlude()
                .track_scroll(&self.picker_scroll)
                .max_h(px(max_h))
                .overflow_y_scroll()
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
                        .child(self.tr(
                            "Insert Element (↑↓ · Enter · Esc)",
                            "插入元素（↑↓ · Enter · Esc）",
                        )),
                );

            for (i, kind) in SlashCommandKind::ALL.iter().copied().enumerate() {
                let is_sel = i == menu.selected_index;
                list = list.child(
                    div()
                        .id(ElementId::Name(format!("slash-item-{i}").into()))
                        .role(Role::ListBoxOption)
                        .aria_label(slash_title(kind, self.chinese))
                        .aria_selected(is_sel)
                        .when(is_sel, |d| d.aria_active_descendant())
                        .flex_shrink_0()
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
                        .on_editor_action(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.session.update(cx, |sess, cx| {
                                sess.apply_slash_command(kind);
                                cx.notify();
                            });
                        }))
                        .child(
                            div()
                                .text_color(text_color)
                                .child(slash_title(kind, self.chinese)),
                        )
                        .child(div().text_color(muted_color).child(kind.hint())),
                );
            }

            // A leaf map has no ordering. Anchor relative to the actual
            // scroll viewport, including after moving to the last paragraph.
            let (left_px, top_px) = if let Some(point) = slash_anchor {
                let x = f32::from(point.x - viewport.left());
                let y = f32::from(point.y - viewport.top());
                let h = f32::from(viewport.size.height);
                let top = if y + max_h <= h { y } else { y - max_h - 34. };
                (
                    x.clamp(6., (f32::from(viewport.size.width) - 242.).max(6.)),
                    top.clamp(6., (h - max_h - 6.).max(6.)),
                )
            } else {
                (16., 16.)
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

#[cfg(test)]
mod accessibility {
    use super::*;
    use gpui_kit::{AppContext, TestAppContext};
    use writer_core::{GroupId, SheetSnapshot};

    #[gpui_kit::test]
    fn assistive_tree_tracks_language_and_object_focus(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let session = cx.new(|c| {
            EditorSession::new(
                SheetSnapshot::new(SheetId("note".into()), GroupId("g".into()), "sample text"),
                c,
            )
        });
        let (editor, view) =
            cx.add_window_view(|_, c| EditorView::new_observing(session.clone(), 480., c));
        view.update(|w, c| w.focus(&session.read(c).focus_handle.clone(), c));
        view.simulate_accessibility_activation();
        view.run_until_parked();
        view.update(|w, c| {
            w.draw(c).clear(c);
            let tree = w.debug_a11y_tree_json().unwrap();
            assert!(
                tree.contains("Sheet text")
                    && tree.contains("sample text")
                    && tree.contains("Bold"),
                "{tree}"
            );
            editor.update(c, |v, c| {
                v.chinese = true;
                c.notify();
            });
            session.update(c, |s, c| {
                assert!(s.insert_footnote());
                c.notify();
            });
        });
        view.run_until_parked();
        view.update(|w, c| {
            w.draw(c).clear(c);
            let tree = w.debug_a11y_tree_json().unwrap();
            assert!(
                tree.contains("脚注") && tree.contains("标记工具栏") && tree.contains("保存修改"),
                "{tree}"
            );
        });
    }
}
