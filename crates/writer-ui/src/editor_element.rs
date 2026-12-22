use crate::code_highlight::{
    StyledCodeSpan, code_ligature_features, code_no_ligature_features, display_language_name,
    highlight_code_lines_styled, resolve_code_font_family, resolve_installed_font_family,
};
use crate::editor_session::{DraftResolved, EditorSession, SlashCommandKind};
use crate::preview::{
    image_dimensions, is_dotlottie_path, parse_markdown_image_line, resolve_asset_path,
    resolve_image_path,
};
use crate::projection::{DocumentProjection, ProjectedSegment};
use gpui_kit::{
    AccessibleAction, AnyElement, App, Bounds, Context, DragMoveEvent, Element, ElementId,
    ElementInputHandler, Entity, ExternalPaths, FocusHandle, GlobalElementId, Hsla,
    InspectorElementId, KeyBinding, KeyDownEvent, LayoutId, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ObjectFit, Pixels, Render, Role, Window, actions, anchored,
    base::text::editor_host::{
        BlockNode, FlowPosition, InlineNode, Paragraph, RenderContext, TextMark,
        collect_leaf_geometry,
    },
    component::scroll::{ScrollableElement, Scrollbar, ScrollbarMode},
    deferred, div, fill, img, point,
    prelude::*,
    px, rgb, rgba, size,
};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use writer_core::{
    BlockKind, ByteOffset, CodeLineRole, InlineSpanKind, ParsedDocument, Revision, Selection,
    SheetId, TextStatistics, xl::parse_for_display,
};

mod decoration;
mod dotlottie;
mod equations;
mod mermaid;
mod outline;
mod table;
pub(crate) mod tracking;
use tracking::{TextGeometry, Tracking};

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
        SlashCommandKind::InlineEquation => "行内公式",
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
    colors: crate::theme::WriterTheme,
    session: Entity<EditorSession>,
    inner: Option<AnyElement>,
    inline_layout: Option<crate::editor_session::InlineLayout>,
    captured_leaves: Rc<RefCell<HashMap<u64, TextGeometry>>>,
    tracking: HashMap<u64, Tracking>,
    width_px: f32,
    passive: bool,
    child: bool,
    reveal: Option<(gpui_kit::ScrollHandle, Reveal)>,
}

impl EditorElement {
    fn projection(&self, session: &EditorSession) -> Rc<DocumentProjection> {
        self.inline_layout
            .as_ref()
            .map(|layout| layout.projection.clone())
            .unwrap_or_else(|| Rc::new(session.source_projection()))
    }

    pub fn new(session: Entity<EditorSession>, inner: AnyElement, width_px: f32) -> Self {
        Self {
            session,
            inner: Some(inner),
            colors: crate::theme::WriterTheme::for_mode(false),
            inline_layout: None,
            captured_leaves: Rc::new(RefCell::new(HashMap::new())),
            tracking: HashMap::new(),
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
                    vec![(
                        selection.ordered_usize(),
                        self.colors.editor_selection_focused,
                    )],
                );
            }
        }
        if !self.child && !self.passive && !self.session.read(cx).find_ranges.is_empty() {
            let session = self.session.read(cx);
            let projection = self.projection(session);
            for range in &session.find_ranges {
                let (i, start) = projection.source_to_display(ByteOffset(range.start));
                let (j, end) = projection.source_to_display(ByteOffset(range.end));
                if i == j && start < end {
                    let key = projection.blocks[i].leaf_key;
                    let mut range = start..end;
                    if let Some(tracking) = self.tracking.get(&key) {
                        tracking.adjust(&mut range);
                    }
                    decorations
                        .entry(key)
                        .or_default()
                        .push((range, rgba(0xffb40066).into()));
                }
            }
        }
        let (_, leaves) = collect_leaf_geometry(decorations, || inner.prepaint(window, cx));
        if self.child {
            self.session
                .update(cx, |s, _| s.child_geometry = leaves.get(&1).cloned());
            return;
        }
        let leaves: HashMap<_, _> = leaves
            .into_iter()
            .map(|(key, leaf)| {
                let tracking = self.tracking.get(&key).cloned();
                (key, TextGeometry::new(leaf, tracking))
            })
            .collect();
        self.captured_leaves.replace(leaves.clone());
        if self.passive {
            return;
        }
        if let Some((scroll, reveal)) = &self.reveal {
            let session = self.session.read(cx);
            let projection = self.projection(session);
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
            // Publish the projection together with the geometry it describes.
            sess.inline_layout = self.inline_layout.clone();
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
                let point = EditorSession::child_caret_position(geometry, selection);
                window.paint_quad(fill(
                    Bounds::new(point, size(px(2.), geometry.caret_height())),
                    self.colors.caret_color,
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
            (
                self.projection(sess),
                sess.selection,
                sess.ime_state.is_some(),
            )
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
                        EditorSession::child_caret_position(g, selection),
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
            self.colors.editor_selection_focused
        } else {
            self.colors.editor_selection_unfocused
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
                    if let Some(row) = proj.outline.row(blk_idx)
                        && (row.code.is_none()
                            || proj
                                .outline
                                .row(row.owner)
                                .is_some_and(|owner| ordered.start.0 <= owner.start))
                        && ordered.start.0 <= row.start
                        && ordered.end.0 >= row.end
                    {
                        // Whole items use one continuous full-width selection background.
                        continue;
                    }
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
                    self.colors.warning
                } else {
                    self.colors.caret_color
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
}

/// Callback invoked when the user clicks a neighboring sheet section or crosses a top/bottom
/// boundary with the keyboard (`Up`/`Down`/`Left`/`Right`) in Continuous Group Stream mode.
/// `caret_at_end`: `true` places caret at the end of the target sheet (when moving upward);
/// `false` places caret at the start (when moving downward or clicking).
pub type NoteLinkCallback = Rc<dyn Fn(String, &mut Window, &mut App)>;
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
    formulas: Vec<equations::Formula>,
    tables: Vec<writer_core::InlineObject>,
    version: Revision,
}

struct SheetLayout<'a> {
    parsed: &'a ParsedDocument,
    formulas: &'a [equations::Formula],
    projection: &'a DocumentProjection,
    selection: Option<Range<usize>>,
    neighbor: Option<(&'a SheetId, &'a Neighbor, bool)>,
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
    formulas: Vec<equations::Formula>,
    stats: TextStatistics,
    block_ids: Vec<u64>,
}

#[derive(Clone, Copy)]
struct DotLottiePlayerState {
    playing: bool,
    frame: usize,
    last_tick: Option<std::time::Instant>,
}

impl Default for DotLottiePlayerState {
    fn default() -> Self {
        Self {
            playing: true,
            frame: 0,
            last_tick: None,
        }
    }
}

/// Convert a sampled cache index back to the source animation frame number.
/// The renderer stores at most 24 images, while the source can contain hundreds
/// of frames. Keeping this conversion in one place avoids showing `2/24` for a
/// `150`-frame animation.
fn dotlottie_source_frame(current: usize, sampled_count: usize, total_frames: u32) -> u32 {
    let total = total_frames.max(1) as u64;
    if sampled_count <= 1 || total <= 1 {
        return 1;
    }
    let last_sample = (sampled_count - 1) as u64;
    let sample = (current as u64).min(last_sample);
    ((sample.saturating_mul(total - 1) / last_sample) + 1).min(total) as u32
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
    /// Show live equation, image and Mermaid previews outside the edit range.
    pub show_math_image_preview: bool,
    /// Seamless Ulysses-style continuous sheet browsing within the active group.
    pub continuous_mode: bool,
    pub linked_stream: bool,
    pub stream_available: bool,
    pub chinese: bool,
    pub high_contrast: bool,
    /// Vault asset root used to resolve `asset://<sha256>.lottie` references.
    pub asset_root: Option<std::path::PathBuf>,
    /// Ordered list of sheets in the current group/view for continuous stream rendering.
    pub stream_sheets: Vec<ContinuousSheetItem>,
    neighbors: HashMap<SheetId, Neighbor>,
    scroll: gpui_kit::ScrollHandle,
    picker_scroll: gpui_kit::ScrollHandle,
    table_grid: table::GridScroll,
    focus_subscription: Option<gpui_kit::Subscription>,
    last_position: Option<(SheetId, Revision, Selection)>,
    last_viewport: Option<gpui_kit::Size<Pixels>>,
    click_anchor: Rc<RefCell<Option<Pixels>>>,
    stream_changed: bool,
    restore_scroll: Option<Pixels>,
    clamped_restore: Option<Pixels>,
    /// Callback to activate a neighboring sheet when clicked or crossed via keyboard.
    pub on_activate_sheet: Option<SheetActivateCallback>,
    pub on_note_link: Option<NoteLinkCallback>,
    pub folded_headings: HashSet<usize>,
    /// Session-local IDs, independent of heading text or ordinal.
    folded_keys: HashSet<u64>,
    /// Folds introduced by clicking an ancestor rail, keyed by child and parent line IDs.
    rail_folds: HashMap<u64, u64>,
    folded_sheet_id: Option<SheetId>,
    dragging_selection: bool,
    outline_drag: Option<outline::OutlineDrag>,
    /// Block index (`0..=blocks.len()`) where an externally dragged image will be inserted.
    drag_drop_target_block: Option<usize>,
    cached_analysis: Option<CachedRenderAnalysis>,
    math_cache: RefCell<equations::Cache>,
    diagrams: RefCell<mermaid::Cache>,
    dotlottie_cache: RefCell<dotlottie::Cache>,
    dotlottie_players: RefCell<HashMap<std::path::PathBuf, DotLottiePlayerState>>,
    dotlottie_viewer: Option<std::path::PathBuf>,
    dotlottie_viewer_previous: Option<FocusHandle>,
    dotlottie_viewer_focus: Option<FocusHandle>,
    /// Full-window viewer for raster/SVG images inserted in a note.
    image_viewer: Option<std::path::PathBuf>,
    image_viewer_previous: Option<FocusHandle>,
    image_viewer_focus: Option<FocusHandle>,
    image_viewer_scroll: gpui_kit::ScrollHandle,
    image_viewer_zoom: Option<f32>,
    image_viewer_drag: Option<(gpui_kit::Point<Pixels>, gpui_kit::Point<Pixels>)>,
    image_dimensions_cache: RefCell<HashMap<std::path::PathBuf, Option<(u32, u32)>>>,
    viewer: Option<mermaid::Viewer>,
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
            show_math_image_preview: true,
            continuous_mode: true,
            linked_stream: false,
            stream_available: false,
            chinese: false,
            high_contrast: false,
            asset_root: None,
            stream_sheets: Vec::new(),
            neighbors: HashMap::new(),
            scroll: gpui_kit::ScrollHandle::new(),
            picker_scroll: gpui_kit::ScrollHandle::new(),
            table_grid: Default::default(),
            focus_subscription: None,
            last_position: None,
            last_viewport: None,
            click_anchor: Rc::default(),
            stream_changed: false,
            restore_scroll: None,
            clamped_restore: None,
            on_activate_sheet: None,
            on_note_link: None,
            folded_headings: HashSet::new(),
            folded_keys: HashSet::new(),
            rail_folds: HashMap::new(),
            folded_sheet_id: None,
            dragging_selection: false,
            outline_drag: None,
            drag_drop_target_block: None,
            cached_analysis: None,
            math_cache: RefCell::default(),
            diagrams: RefCell::default(),
            dotlottie_cache: RefCell::default(),
            dotlottie_players: RefCell::default(),
            dotlottie_viewer: None,
            dotlottie_viewer_previous: None,
            dotlottie_viewer_focus: None,
            image_viewer: None,
            image_viewer_previous: None,
            image_viewer_focus: None,
            image_viewer_scroll: gpui_kit::ScrollHandle::new(),
            image_viewer_zoom: None,
            image_viewer_drag: None,
            image_dimensions_cache: RefCell::default(),
            viewer: None,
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
        for mut sheet in sheets {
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
                    let parsed = parse_for_display(&sheet);
                    let mut projection = DocumentProjection::build(&sheet, None);
                    projection.project_links(&parsed, None, &[]);
                    Neighbor {
                        formulas: equations::collect(&sheet, &parsed),
                        projection,
                        parsed,
                        tables: std::mem::take(&mut sheet.objects)
                            .into_iter()
                            .filter(|o| matches!(o.kind, writer_core::ObjectKind::Table { .. }))
                            .collect(),
                        version: sheet.rev,
                    }
                });
            let title = neighbor.parsed.derived_title(&source).to_string();
            self.neighbors.insert(sheet.id.clone(), neighbor);
            self.stream_sheets.push(ContinuousSheetItem {
                id: sheet.id,
                title,
                source,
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
        // An incoming version can arrive before the next frame has consumed
        // the restore request. Preserve the requested position in that case.
        f32::from(
            self.restore_scroll
                .unwrap_or_else(|| -self.scroll.offset().y),
        )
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
                self.rail_folds.remove(id);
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

    // Native menu clicks must preserve the focused editor’s IME, table, child
    // document, paste and read-only handling exactly as a keyboard event does.
    fn native_edit(&mut self, chord: &'static str, w: &mut Window, cx: &mut Context<Self>) {
        if self.session.read(cx).focus_handle.is_focused(w) {
            self.handle_key_down(
                &KeyDownEvent {
                    keystroke: gpui_kit::Keystroke::parse(chord).expect("fixed native command"),
                    is_held: false,
                    prefer_character_input: false,
                },
                w,
                cx,
            );
        }
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.prefer_character_input {
            return;
        }
        let key = event.keystroke.key.as_str();
        let ctrl = crate::shortcuts::primary(event.keystroke.modifiers, cx);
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
        if key == "f2" && !ctrl && !alt && !shift && self.open_table_at_caret(cx) {
            cx.stop_propagation();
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

        if cx.platform_info().is_mac()
            && crate::shortcuts::mac_text_motion(event, &self.session, cx)
        {
            cx.stop_propagation();
            return;
        }
        // Never turn an OS shortcut into an editor action or a plain Delete.
        if event.keystroke.modifiers.platform && !ctrl {
            return;
        }

        if self.outline_key(event, cx) {
            cx.stop_propagation();
            return;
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

        if let Some(command) = crate::shortcuts::command(event, cx)
            && command.is_editor()
        {
            cx.stop_propagation();
            self.session.update(cx, |session, cx| {
                crate::shortcuts::apply_editor(command, session);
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
                let cross_prev = matches!(key, "left" | "up")
                    && (head_byte == 0
                        || self
                            .session
                            .read(cx)
                            .projection()
                            .source_to_display(ByteOffset(head_byte))
                            == (0, 0));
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

        // Explicit document navigation must also scroll when manual scrolling
        // has left an unchanged caret offscreen. Do not jump past neighbors in
        // continuous reading: Home/End still refer to the current note.
        if ctrl && matches!(key, "home" | "end") {
            let (prev, next) = if !self.hide_chrome && (self.continuous_mode || self.linked_stream)
            {
                self.adjacent_stream_sheets(&active_id_before)
            } else {
                (None, None)
            };
            if key == "home" && prev.is_none() {
                self.scroll.set_offset(Default::default());
            } else if key == "end" && next.is_none() {
                self.scroll.scroll_to_bottom();
            } else {
                self.last_position = None;
            }
        }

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
                // This handler inserts the complete structural line break.
                // Do not also deliver the key's text to EntityInputHandler.
                cx.stop_propagation();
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
        let ctrl = crate::shortcuts::primary(event.modifiers, cx);
        let click_count = event.click_count;
        let pos = event.position;
        let mut started_drag = false;
        if (ctrl || event.modifiers.platform)
            && !shift
            && let Some(callback) = self.on_note_link.clone()
        {
            let s = self.session.read(cx);
            if let Some((offset, hit)) = s.hit_test(s.hit_map.generation, pos)
                && let Some(url) = s.note_link_at(offset, hit.as_ref())
            {
                let session = self.session.clone();
                let snapshot = (
                    s.snapshot.id.clone(),
                    s.snapshot.rev,
                    s.snapshot.content_id(),
                );
                window.defer(cx, move |w, cx| {
                    let s = session.read(cx);
                    if s.focus_handle.is_focused(w)
                        && snapshot
                            == (
                                s.snapshot.id.clone(),
                                s.snapshot.rev,
                                s.snapshot.content_id(),
                            )
                    {
                        callback(url, w, cx);
                    }
                });
                cx.stop_propagation();
                return;
            }
        }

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
                    let parsed = parse_for_display(&sess.snapshot);
                    let src = sess.snapshot.text_string();
                    for blk in &parsed.blocks {
                        for span in &blk.spans {
                            if matches!(span.kind, InlineSpanKind::Link { .. })
                                && offset.0 >= span.full_range.start
                                && offset.0 <= span.full_range.end
                            {
                                let target = if span.has_link_destination() {
                                    let destination =
                                        &src[span.content_range.end + 2..span.full_range.end - 1];
                                    let Some(heading) = destination.trim().strip_prefix('#') else {
                                        continue;
                                    };
                                    heading
                                } else {
                                    src[span.content_range.clone()].trim()
                                };
                                if sess.jump_to_internal_heading(target) {
                                    cx.notify();
                                    return;
                                }
                            }
                        }
                    }
                }
                if click_count == 2
                    || (click_count == 1
                        && !shift
                        && !ctrl
                        && hit_obj.as_ref().is_some_and(|id| sess.is_equation(id)))
                {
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
        if self.track_outline_drag(event, cx) || !self.dragging_selection {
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
        cx: &mut Context<Self>,
    ) {
        self.finish_outline_drag(cx);
        self.dragging_selection = false;
    }
}

/// Ink tones for headings and distinct semantic marks in the reading pane.
struct XlPalette {
    marker_muted: Hsla,
    headings: [Hsla; 6],
    strong: Hsla,
    emphasis: Hsla,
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
                marker_muted: rgb(0x96ada2).into(),
                headings: [0xd4efe2, 0x95dabe, 0x9ccdc7, 0xb1c7da, 0xe1bead, 0xe2cc98]
                    .map(|c| rgb(c).into()),
                strong: rgb(0xf1b293).into(),
                emphasis: rgb(0xcbbce6).into(),
                list_marker: rgb(0xa3b6ab).into(),
                list_guide: rgb(0x394e46).into(),
                comment: rgb(0xadc0b6).into(),
                link: rgb(0x8bd9c1).into(),
                code: rgb(0xe5c07b).into(),
                highlight_bg: rgb(0x594713).into(),
                object_badge: rgb(0xc4b4ec).into(),
                equation: rgb(0x34d399).into(),
                preedit: rgb(0xf59e0b).into(),
            }
        } else {
            Self {
                marker_muted: rgb(0x60726a).into(),
                headings: [0x163f39, 0x176355, 0x32605d, 0x425871, 0x685149, 0x705728]
                    .map(|c| rgb(c).into()),
                strong: rgb(0x8b3f23).into(),
                emphasis: rgb(0x61517e).into(),
                list_marker: rgb(0x53675e).into(),
                list_guide: rgb(0xdbe1da).into(),
                comment: rgb(0x55665f).into(),
                link: rgb(0x145e55).into(),
                code: rgb(0x834024).into(),
                highlight_bg: rgba(0xf3dfacdf).into(),
                object_badge: rgb(0x6c51a5).into(),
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
    let Some(root) = blocks
        .get(idx)
        .and_then(|b| b.list)
        .filter(|r| !r.continued)
    else {
        return false;
    };
    blocks[idx + 1..]
        .iter()
        .find(|b| !b.list.is_some_and(|row| row.owner == idx && row.continued))
        .and_then(|b| b.list)
        .is_some_and(|next| next.indent > root.indent)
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
    visibility(blocks, folded_blocks, None)
}

fn visibility(
    blocks: &[writer_core::ParsedBlock],
    folded_blocks: &HashSet<usize>,
    outline: Option<&crate::outline::Outline>,
) -> (Vec<bool>, HashMap<usize, usize>) {
    let mut visible = vec![true; blocks.len()];
    let mut hidden_counts: HashMap<usize, usize> = HashMap::new();
    let mut active_fold: Option<ActiveFold> = None;

    for (idx, pb) in blocks.iter().enumerate() {
        let heading_level = match pb.kind {
            BlockKind::Heading { level, .. } => Some(level),
            _ => None,
        };
        let row = outline.and_then(|tree| tree.row(idx)).or(pb.list);
        let list_indent = row.map(|r| r.indent).or_else(|| list_item_indent(&pb.kind));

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
                    // Shift+Enter belongs to the parent and remains visible above its children.
                    if row.is_some_and(|r| r.owner == fold_idx && r.continued) {
                        continue;
                    }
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
            && outline.map_or_else(|| has_sublist(blocks, idx), |o| o.has_children(idx))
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
        self.object_label(
            session
                .active_footnote
                .as_ref()
                .and_then(|n| session.snapshot.object_by_id(&n.object_id))
                .map(|o| &o.kind),
        )
    }

    fn object_label(&self, kind: Option<&writer_core::ObjectKind>) -> &'static str {
        use writer_core::ObjectKind;
        match kind {
            Some(ObjectKind::Link { .. }) => {
                self.tr("Link · URL or #heading", "链接 · 网址或 #标题")
            }
            Some(ObjectKind::Image { .. }) => self.tr("Image caption", "图片说明"),
            Some(ObjectKind::Equation { .. }) => self.tr("Equation · LaTeX", "公式 · LaTeX"),
            Some(ObjectKind::Video { .. }) => self.tr("Video URL", "视频网址"),
            Some(ObjectKind::Annotation { .. }) => self.tr("Annotation", "批注"),
            Some(ObjectKind::Table { .. }) => self.tr("Table", "表格"),
            _ => self.tr("Footnote", "脚注"),
        }
    }

    fn body_text_style(&self, window: &Window) -> gpui_kit::TextStyle {
        crate::code_highlight::body_text_style(
            window.text_style(),
            self.font_latin.as_deref(),
            self.font_cjk.as_deref(),
        )
    }

    /// Common text, typography, object projection and hit geometry. Passive
    /// sections never install an input handler or claim keyboard focus.
    fn render_sheet(
        &self,
        layout: SheetLayout<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (gpui_kit::Div, HashMap<u64, Tracking>) {
        let cue = decoration::EditingCue::new(self, &layout, window, cx);
        let SheetLayout {
            parsed,
            formulas,
            projection: proj,
            selection,
            neighbor,
        } = layout;
        let active = selection.is_some();
        let active_sel = selection.unwrap_or(usize::MAX..usize::MAX);
        let selected = |range: Range<usize>| {
            !active_sel.is_empty() && active_sel.start < range.end && active_sel.end > range.start
        };
        let empty = HashSet::new();
        let folds = if active {
            &self.folded_headings
        } else {
            &empty
        };
        let (visible_blocks, hidden_counts) =
            visibility(&parsed.blocks, folds, Some(&proj.outline));
        let width_px = self.editor_width_px;
        let dark = self.dark_theme;
        let mut palette = XlPalette::for_theme(dark);
        if self.high_contrast {
            palette.marker_muted = if dark { rgb(0xeaeaea) } else { rgb(0x383838) }.into();
            palette.comment = palette.marker_muted;
            for tint in palette
                .headings
                .iter_mut()
                .chain([&mut palette.strong, &mut palette.emphasis])
            {
                tint.l = if dark {
                    tint.l.max(0.83)
                } else {
                    tint.l.min(0.28)
                };
            }
            palette.list_marker = palette.marker_muted;
            palette.list_guide = palette.marker_muted;
            palette.link = if dark { rgb(0xb8f5dd) } else { rgb(0x073b33) }.into();
        }

        let code_font: gpui_kit::SharedString = self
            .font_code
            .as_deref()
            .and_then(resolve_installed_font_family)
            .unwrap_or_else(|| resolve_code_font_family().to_string())
            .into();
        let mut body_style = self.body_text_style(window);
        let spaced_fallbacks = tracking::fallbacks(window, cx, body_style.font());
        let mut tracking = HashMap::new();
        let code_ligatures = if self.code_ligatures {
            code_ligature_features()
        } else {
            code_no_ligature_features()
        };
        let mut inline_code_refinement = gpui_kit::StyleRefinement::default();
        inline_code_refinement.text.font_family = Some(code_font.clone());
        inline_code_refinement.text.font_features = Some(code_ligatures.clone());
        let body_px = self.font_size_px;
        let surface = crate::theme::WriterTheme::for_mode(dark).with_contrast(self.high_contrast);
        let inline_bg = if dark { rgb(0x30403c) } else { rgb(0xedefe8) };
        let base_style = RenderContext::from_app(cx)
            .style()
            .clone()
            .with_heading(move |level| {
                gpui_kit::StyleRefinement::default().text_size(heading_size(level, body_px))
            })
            .with_dark(dark)
            .with_muted_foreground(palette.comment)
            .with_border(if dark { rgb(0x789989) } else { rgb(0xa5bdb0) }.into())
            .with_inline_code_style(inline_code_refinement.bg(inline_bg).rounded(px(3.)));
        let mut render_ctx = RenderContext::from_app(cx)
            .with_markdown_extensions(equations::extensions())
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

        // Use the editor pane width for both the outline and its inline
        // equations. The window also includes sidebars and other panes.
        let pane = f32::from(self.scroll.bounds().size.width);
        let available = if pane > 0. {
            pane
        } else {
            f32::from(window.viewport_size().width)
        };
        let max_width = width_px.min(available - 84.);
        let indent_room = (max_width - 130.).max(30.);
        let list_layouts = outline::ListLayout::measure(
            &proj.outline,
            indent_room,
            self.font_size_px,
            &body_style,
            window,
        );
        let indent_at = |idx| {
            proj.outline.row(idx).map_or(0., |r| {
                let task = proj
                    .outline
                    .row(r.owner)
                    .is_some_and(|row| row.task.is_some());
                list_layouts[idx].text_inset(r, task)
            })
        };
        for (idx, block) in proj.blocks.iter().enumerate() {
            let parsed_block = parsed.blocks.get(idx);
            let mut marks: Vec<(Range<usize>, TextMark)> = Vec::new();
            let mut fg_ranges: Vec<(Range<usize>, Hsla)> = Vec::new();
            let d_len = block.display_text.len();

            if let Some(pb) = parsed_block {
                // Block-level styling (headings, comments, code, blockquote)
                match &pb.kind {
                    BlockKind::Heading { level, title_range } => {
                        let hash_end = title_range
                            .start
                            .saturating_sub(pb.source_range.start)
                            .min(d_len);
                        if hash_end > 0 {
                            // GPUI lays the hashes out in the hanging margin. Hide
                            // the inactive prefix without changing any source offsets.
                            let marker = if cue.is_current(idx)
                                || selected(pb.source_range.start..title_range.start)
                            {
                                palette.marker_muted
                            } else {
                                // Transparent runs are composited over the parent text
                                // color by GPUI. Match the opaque writing surface.
                                surface.bg_editor
                            };
                            fg_ranges.push((0..hash_end, marker));
                        }
                        if hash_end < d_len {
                            fg_ranges.push((
                                hash_end..d_len,
                                palette.headings[usize::from((*level).clamp(1, 6) - 1)],
                            ));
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
                                                if let Some(mut color) = tok.color {
                                                    // Both code surfaces use the same quiet
                                                    // palette, including when a block is moved.
                                                    color.s = color.s.min(0.50);
                                                    color.l = match (dark, self.high_contrast) {
                                                        (true, true) => color.l.max(0.83),
                                                        (false, true) => color.l.min(0.28),
                                                        (true, false) => color.l.max(0.68),
                                                        (false, false) => color.l.min(0.37),
                                                    };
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
                            fg_ranges.push((0..d_len, surface.fg_secondary));
                            marks.push((0..d_len, TextMark::default().italic()));
                        }
                    }
                    BlockKind::UnorderedList { .. }
                    | BlockKind::OrderedList { .. }
                    | BlockKind::Paragraph => {
                        if d_len > 0
                            && proj
                                .outline
                                .row(idx)
                                .and_then(|r| proj.outline.row(r.owner))
                                .is_some_and(|r| r.task == Some(crate::outline::Task::Done))
                        {
                            fg_ranges.push((0..d_len, palette.comment));
                            marks.push((0..d_len, TextMark::default().strikethrough()));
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
                            fg_ranges.push((inner_d.clone(), palette.strong));
                            marks.push((inner_d, TextMark::default().bold()));
                        }
                        InlineSpanKind::Emphasis => {
                            fg_ranges.push((inner_d.clone(), palette.emphasis));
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
                        InlineSpanKind::FootnoteRef { .. } | InlineSpanKind::TableRef => {
                            fg_ranges.push((inner_d, palette.object_badge));
                        }
                    }
                }
            }

            // Style projected object badges (e.g. 〔脚注〕) and active IME preedit underline
            for seg in &block.segments {
                match seg {
                    ProjectedSegment::Object {
                        display_range,
                        is_link: true,
                        ..
                    } => {
                        fg_ranges.push((display_range.clone(), palette.link));
                        marks.push((display_range.clone(), TextMark::default().underline()));
                    }
                    ProjectedSegment::Object { display_range, .. } => {
                        fg_ranges.push((display_range.clone(), palette.object_badge));
                        marks.push((display_range.clone(), TextMark::default().bold()));
                    }
                    ProjectedSegment::Composition { display_range, .. } => {
                        fg_ranges.push((display_range.clone(), palette.preedit));
                        marks.push((display_range.clone(), TextMark::default().underline()));
                    }
                    ProjectedSegment::Text { .. }
                    | ProjectedSegment::LinkMarkup { .. }
                    | ProjectedSegment::Equation { .. } => {}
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
            let spacing = match (spaced_fallbacks.is_some(), parsed_block) {
                (true, Some(parsed)) => Tracking::for_block(block, parsed, formulas),
                _ => Tracking::default(),
            };
            if !spacing.is_empty() {
                for (range, _) in &mut fg_ranges {
                    spacing.adjust(range);
                }
                for (range, _) in &mut marks {
                    spacing.adjust(range);
                }
            }
            if !fg_ranges.is_empty() {
                render_ctx = render_ctx.with_foreground_ranges(block.leaf_key, fg_ranges);
            }

            let indent = indent_at(idx);
            let side = if block.equation_number.is_some() {
                90.
            } else {
                8.
            };
            let p =
                self.math_paragraph(block, &spacing, marks, (max_width - indent - side).max(42.));
            if !spacing.is_empty() {
                tracking.insert(block.leaf_key, spacing);
            }
            let node = match parsed_block.map(|b| &b.kind) {
                Some(BlockKind::Heading { level, .. }) => BlockNode::Heading {
                    level: *level,
                    children: p,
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
            .font_family(body_style.font_family.clone());
        if !tracking.is_empty()
            && let Some(fb) = spaced_fallbacks
        {
            body_style.font_fallbacks = Some(fb);
        }
        content_col.style().text.font_fallbacks = body_style.font_fallbacks.clone();

        let fold_btn_color = surface.fg_muted;
        let fold_btn_bg = surface.bg_button;
        let fold_btn_hover_bg = surface.bg_button_hover;
        let fold_btn_border = surface.border_popover;
        let fold_pill_bg = surface.bg_button;

        let code_bg = surface.bg_code;
        let code_gutter_fg = surface.fg_muted;
        let code_badge_bg = surface.bg_button;
        let code_fg = surface.fg_primary;
        let code_font_px = (self.font_size_px - 2.).max(12.5);
        // All row children inherit the same line box, including the gutter
        // and language chip. Prose spacing should not stretch code listings.
        let code_line_height = px((code_font_px * 1.35).round());
        let code_aux_px = (code_font_px * 0.82).round().max(11.);
        let preview_bg = surface.bg_toolbar;
        let preview_border = surface.border_popover;
        let preview_muted = surface.fg_muted;
        let drop_line_color = surface.accent;
        let drop_target = self.drag_drop_target_block.filter(|_| active);

        let render_drop_indicator = || {
            div()
                .w_full()
                .h(px(2.0))
                .rounded(px(1.0))
                .bg(drop_line_color)
                .my(px(2.0))
        };

        // Keep code as real editor leaves. In a list the entire card occupies
        // one outline row, including its guides, drag handle and descendants.
        let code_card = |start: usize, window: &mut Window, cx: &mut Context<Self>| {
            let first = parsed.blocks.get(start)?;
            let BlockKind::CodeBlock { fence_lang, role } = &first.kind else {
                return None;
            };
            let fenced = match role {
                CodeLineRole::FenceOpen => true,
                CodeLineRole::SingleLine => false,
                _ => return None,
            };
            // XL single-line code has a source prefix on each physical
            // line. Consecutive lines share the card but have no fence tag.
            let body = start + usize::from(fenced);
            let body_role = if fenced {
                CodeLineRole::Body
            } else {
                CodeLineRole::SingleLine
            };
            let mut end = body;
            while matches!(
                parsed.blocks.get(end).map(|b| &b.kind),
                Some(BlockKind::CodeBlock { role, .. }) if *role == body_role
            ) {
                end += 1;
            }
            let closed = fenced
                && matches!(
                    parsed.blocks.get(end).map(|b| &b.kind),
                    Some(BlockKind::CodeBlock {
                        role: CodeLineRole::FenceClose,
                        ..
                    })
                );
            let next = end + usize::from(closed);
            let last = parsed.blocks[next - 1].source_range.end;
            let editing = active_sel.start <= last && active_sel.end >= first.source_range.start;
            let selected = first
                .list
                .and_then(|row| proj.outline.row(row.owner))
                .is_some_and(|owner| active_sel.start <= owner.start && active_sel.end >= last);
            let editable = active && !self.session.read(cx).read_only;
            let compact = closed && end > body && (!editable || !editing || selected);
            let line = |idx: usize, window: &mut Window, cx: &mut Context<Self>| {
                block_nodes[idx].render_with_id(
                    ElementId::Name(format!("para-{idx}").into()),
                    FlowPosition::at(&refs, idx, true).first(true),
                    &render_ctx,
                    window,
                    cx,
                )
            };
            let mermaid = self.show_math_image_preview
                && closed
                && end > body
                && fence_lang.eq_ignore_ascii_case("mermaid");
            let mut failure = None;
            let mut expand = None;
            if mermaid && let Some(result) = self.diagram(proj, body..end, cx) {
                let s = self.session.read(cx);
                // A sheet can consist entirely of a diagram. Keep the source
                // accessible from either end without needing a blank paragraph.
                let before = start == 0 && active_sel.start == first.list.map_or(0, |r| r.body);
                let after = next == parsed.blocks.len() && active_sel.start == last;
                let edge =
                    editing && active_sel.is_empty() && (before || after) && s.ime_state.is_none();
                let searching = active
                    && s.find_ranges
                        .iter()
                        .any(|r| r.start < last && r.end > first.source_range.start);
                match result {
                    Ok(diagram) if (!editing || edge) && !searching => {
                        let (sheet, rev) = neighbor
                            .map_or((&s.snapshot.id, s.snapshot.rev), |(id, n, _)| {
                                (id, n.version)
                            });
                        let target = mermaid::Fence {
                            start,
                            sheet: sheet.clone(),
                            rev,
                            above: neighbor.map(|(_, _, above)| above),
                            at: proj.display_to_source(body, 0),
                            available: (max_width - indent_at(start) - 16.).max(32.),
                        };
                        // Retain real text geometry for caret painting and Up/Down.
                        let mut anchor = div()
                            .absolute()
                            .inset_0()
                            .opacity(0.)
                            .child(line(body, window, cx));
                        if edge {
                            anchor = anchor.child(
                                div()
                                    .absolute()
                                    .left_0()
                                    .w_full()
                                    .when(before, |d| d.top_0())
                                    .when(after, |d| d.bottom_0())
                                    .child(line(if before { start } else { end }, window, cx)),
                            );
                        }
                        return Some((
                            self.diagram_card(target, diagram, anchor, window, cx),
                            next,
                        ));
                    }
                    Ok(diagram) => expand = Some(self.diagram_button(start, diagram, cx)),
                    Err(reason) if !editing || edge => failure = Some(reason),
                    Err(_) => {}
                }
            }
            let mut label = fenced.then(|| {
                let lang_label = if fence_lang.is_empty() {
                    self.tr("Plain Text", "纯文本").to_owned()
                } else {
                    display_language_name(fence_lang)
                };
                let mut chip = div()
                    .id(("code-language", start))
                    .debug_selector(|| format!("code-language-{start}"))
                    .flex_shrink_0()
                    .max_w(px((code_aux_px * 7.2).ceil()))
                    .truncate()
                    .px(px(5.))
                    .rounded(px(4.))
                    .text_size(px(code_aux_px))
                    .text_color(code_gutter_fg)
                    .child(lang_label);
                if editable {
                    let at = ByteOffset(first.source_range.end);
                    chip = chip
                        .role(Role::Button)
                        .aria_label(self.tr("Edit code fence", "编辑代码围栏"))
                        .cursor_pointer()
                        .hover(move |d| d.bg(code_badge_bg))
                        .on_editor_action(cx.listener(move |this, _, w, cx| {
                            cx.stop_propagation();
                            if this.session.read(cx).ime_state.is_some()
                                || this.session.read(cx).child_active()
                            {
                                return;
                            }
                            w.focus(&this.session.read(cx).focus_handle.clone(), cx);
                            this.session.update(cx, |s, cx| {
                                s.set_selection(Selection::caret(at));
                                cx.notify();
                            });
                        }));
                }
                chip
            });
            let mut card = div()
                .debug_selector(|| format!("code-card-{start}"))
                .w_full()
                .min_w_0()
                .font_family(code_font.clone())
                .font_features(code_ligatures.clone())
                .text_size(px(code_font_px))
                .line_height(code_line_height)
                .text_color(code_fg)
                .flex()
                .flex_col()
                .rounded(px(5.))
                // The editor paints text selections behind the children.
                .when(!selected, |d| {
                    d.bg(if editing && !active_sel.is_empty() {
                        code_bg.opacity(0.35)
                    } else {
                        code_bg
                    })
                })
                .py(px(3.))
                .px(px(6.));
            if let Some(reason) = failure {
                card = card.child(
                    div()
                        .debug_selector(|| format!("mermaid-error-{start}"))
                        .text_size(px(code_aux_px))
                        .text_color(surface.warning)
                        .child(reason.message(self.chinese)),
                );
            }
            if fenced && !compact {
                card = card.child(
                    div()
                        .flex()
                        .items_center()
                        .child(div().flex_1().min_w_0().child(line(start, window, cx)))
                        .children(expand)
                        .children(label.take().map(|l| l.bg(code_badge_bg))),
                );
            }
            // Reserve the widest number on every row, so line 100 cannot
            // move the first code column relative to the preceding lines.
            let digits = (end - body).max(1).ilog10() + 1;
            let gutter = px((digits.max(2) as f32 * code_aux_px * 0.65 + 2.).ceil());
            for idx in body..end {
                card = card.child(
                    div()
                        .flex()
                        .items_start()
                        .gap(px(7.))
                        .child(
                            div()
                                .w(gutter)
                                .flex_shrink_0()
                                .text_right()
                                .text_size(px(code_aux_px))
                                .text_color(code_gutter_fg)
                                .child((idx - body + 1).to_string()),
                        )
                        .child(div().flex_1().min_w_0().child(line(idx, window, cx)))
                        .children(label.take()),
                );
            }
            if closed && !compact {
                card = card.child(line(end, window, cx));
            }
            Some((card, next))
        };

        let mut tables =
            self.table_previews(proj, &visible_blocks, neighbor, window, &body_style, cx);
        let mut idx = 0usize;
        while idx < block_nodes.len() {
            if !visible_blocks.get(idx).copied().unwrap_or(true) {
                idx += 1;
                continue;
            }
            if drop_target == Some(idx) {
                content_col = content_col.child(render_drop_indicator());
            }

            // Keep a leaf per source paragraph for IME and hit testing, but
            // give the entire quote a single rail and a single focus region.
            if matches!(
                parsed.blocks.get(idx).map(|b| &b.kind),
                Some(BlockKind::BlockQuote)
            ) {
                let first = idx;
                idx += 1;
                while idx < block_nodes.len()
                    && visible_blocks.get(idx).copied().unwrap_or(true)
                    && !tables.contains_key(&(idx - 1))
                    && matches!(
                        parsed.blocks.get(idx).map(|b| &b.kind),
                        Some(BlockKind::BlockQuote)
                    )
                    && drop_target != Some(idx)
                {
                    idx += 1;
                }
                let quote = BlockNode::Blockquote {
                    children: block_nodes[first..idx].to_vec(),
                    span: None,
                };
                let elem = quote.render_with_id(
                    ElementId::Name(format!("para-{first}").into()),
                    FlowPosition::at(&refs, first, true),
                    &render_ctx,
                    window,
                    cx,
                );
                content_col = content_col.child(cue.group(first..idx, elem));
                // A grid belongs directly after its anchor, even when the
                // next paragraph is part of the same multi-paragraph quote.
                if let Some(grids) = tables.remove(&(idx - 1)) {
                    content_col = content_col.child(div().w_full().pl(px(14.)).children(grids));
                }
                continue;
            }

            // Preview mode for standalone images (`![alt](src)`)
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
                    && let Some(parsed_img) =
                        parse_markdown_image_line(&proj.blocks[idx].display_text)
                {
                    let edit_offset = ByteOffset(blk_range.start);
                    // Imported notes are untrusted. Opening a managed vault
                    // cannot authorize fetching an external image or probing
                    // arbitrary host paths mentioned in its Markdown.
                    let resolved_path = match self.asset_root.as_deref() {
                        Some(root) => parsed_img
                            .src
                            .strip_prefix("asset://")
                            .and_then(|uri| uri.split_once('.'))
                            .filter(|(hash, _)| {
                                self.session.read(cx).snapshot.bound_assets.contains(*hash)
                            })
                            .and_then(|_| resolve_asset_path(&parsed_img.src, Some(root))),
                        None => resolve_image_path(&parsed_img.src),
                    };
                    let is_dotlottie = is_dotlottie_path(std::path::Path::new(&parsed_img.src));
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
                        if is_dotlottie {
                            // Keep the `RefMut` alive only for the metadata lookup. A `match`
                            // scrutinee extends temporaries through its arm, so calling
                            // `borrow_mut` again below would otherwise panic when a preview
                            // needs its generated fallback image.
                            let metadata_state = {
                                let mut cache = self.dotlottie_cache.borrow_mut();
                                cache.lookup_metadata(&path, cx.entity(), cx)
                            };
                            match metadata_state {
                                dotlottie::MetadataState::Ready(animation) => {
                                    let mut players = self.dotlottie_players.borrow_mut();
                                    let player = players.entry(path.clone()).or_default();
                                    let frame_count = animation.frame_paths.len();
                                    if frame_count > 0 && player.playing {
                                        let now = std::time::Instant::now();
                                        let frame_interval = std::time::Duration::from_secs_f32(
                                            (animation.total_frames.max(1) as f32
                                                / frame_count as f32)
                                                / animation.fps.max(1) as f32,
                                        );
                                        if player.last_tick.is_none_or(|last| {
                                            now.duration_since(last) >= frame_interval
                                        }) {
                                            player.frame = (player.frame + 1) % frame_count;
                                            player.last_tick = Some(now);
                                        }
                                        window.request_animation_frame();
                                    }
                                    if frame_count > 0 {
                                        player.frame %= frame_count;
                                    } else {
                                        player.frame = 0;
                                    }
                                    let current_frame = player.frame;
                                    let playing = player.playing;
                                    drop(players);

                                    let generating_path = animation.frame_paths.is_empty();
                                    let generated_preview = if generating_path {
                                        self.dotlottie_cache.borrow_mut().lookup(
                                            &path,
                                            cx.entity(),
                                            cx,
                                        )
                                    } else {
                                        None
                                    };
                                    let generation_failed = generating_path
                                        && self.dotlottie_cache.borrow().failed(&path);
                                    // Keep the image box deterministic. Without an explicit
                                    // height GPUI first lays out the intrinsic poster/GIF size,
                                    // then relays out again for every decoded frame, which makes
                                    // the whole editor visibly jump while a cache is warming.
                                    let frame_width = (max_width - 22.0).max(1.0);
                                    let frame_height = frame_width * animation.height.max(1) as f32
                                        / animation.width.max(1) as f32;
                                    // The GIF is decoded and animated as one stable resource.
                                    // Switching the `img` source for every sampled PNG causes a
                                    // decode flash on each frame. Use sampled PNGs only when
                                    // paused or stepping, while playback uses the GIF cache.
                                    let preview = if playing {
                                        generated_preview
                                            .or_else(|| animation.animated_preview.clone())
                                            .or_else(|| animation.poster.clone())
                                            .or_else(|| {
                                                writer_io::dotlottie::dotlottie_poster_path(&path)
                                            })
                                    } else {
                                        animation
                                            .frame_paths
                                            .get(current_frame)
                                            .cloned()
                                            .or(generated_preview)
                                            .or_else(|| animation.poster.clone())
                                            .or_else(|| {
                                                writer_io::dotlottie::dotlottie_poster_path(&path)
                                            })
                                    };
                                    if let Some(preview) = preview {
                                        card = card.child(
                                            div()
                                                .w_full()
                                                .h(px(frame_height))
                                                .flex_shrink_0()
                                                .flex()
                                                .justify_center()
                                                .child(
                                                    img(preview)
                                                        .id(ElementId::Name(
                                                            format!(
                                                                "dotlottie-preview-image-{idx}"
                                                            )
                                                            .into(),
                                                        ))
                                                        .w_full()
                                                        .h(px(frame_height))
                                                        .object_fit(ObjectFit::Contain)
                                                        .rounded(px(4.0)),
                                                ),
                                        );
                                    } else {
                                        card = card.child(
                                            div()
                                                .px(px(12.0))
                                                .py(px(18.0))
                                                .text_xs()
                                                .text_color(preview_muted)
                                                .child(if generation_failed {
                                                    self.tr(
                                                        "dotLottie preview unavailable",
                                                        "dotLottie 预览不可用",
                                                    )
                                                } else {
                                                    self.tr(
                                                        "Generating dotLottie preview…",
                                                        "正在生成 dotLottie 预览…",
                                                    )
                                                }),
                                        );
                                    }

                                    let player_path = path.clone();
                                    let play_label = if playing { "Pause" } else { "Play" };
                                    let play_label_zh = if playing { "暂停" } else { "播放" };
                                    let frame_status = if animation.frame_paths.is_empty() {
                                        if generation_failed {
                                            self.tr("Frames unavailable", "帧不可用").to_owned()
                                        } else {
                                            self.tr("Preparing frames…", "正在准备帧…").to_owned()
                                        }
                                    } else {
                                        // The cache stores at most 24 sampled images. Report
                                        // the corresponding source frame so the counter remains
                                        // meaningful for a 150-frame animation.
                                        let source_frame = dotlottie_source_frame(
                                            current_frame,
                                            animation.frame_paths.len(),
                                            animation.total_frames,
                                        );
                                        format!(
                                            "Frame {source_frame}/{}",
                                            animation.total_frames.max(1)
                                        )
                                    };
                                    let mut controls = div()
                                        .id(ElementId::Name(
                                            format!("dotlottie-controls-{idx}").into(),
                                        ))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .gap(px(6.0))
                                        .text_xs()
                                        .child(div().text_color(preview_muted).child(frame_status));
                                    for (label, label_zh, delta) in [
                                        ("◀", "上一帧", -1isize),
                                        (play_label, play_label_zh, 0isize),
                                        ("▶", "下一帧", 1isize),
                                    ] {
                                        let key = player_path.clone();
                                        let available = !animation.frame_paths.is_empty();
                                        controls = controls.child(
                                            div()
                                                .id(ElementId::Name(
                                                    format!("dotlottie-control-{idx}-{label}")
                                                        .into(),
                                                ))
                                                .role(Role::Button)
                                                .aria_label(self.tr(label, label_zh))
                                                .px(px(8.0))
                                                .py(px(3.0))
                                                .rounded(px(4.0))
                                                .bg(preview_border)
                                                .opacity(if delta == 0 || available {
                                                    1.0
                                                } else {
                                                    0.45
                                                })
                                                .cursor_pointer()
                                                .on_editor_action(cx.listener(
                                                    move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        let mut players =
                                                            this.dotlottie_players.borrow_mut();
                                                        let state =
                                                            players.entry(key.clone()).or_default();
                                                        if delta == 0 {
                                                            state.playing = !state.playing;
                                                            state.last_tick =
                                                                Some(std::time::Instant::now());
                                                        } else {
                                                            let len = writer_io::dotlottie::dotlottie_frame_paths(
                                                                &key,
                                                            )
                                                            .len();
                                                            if len > 0 {
                                                                state.frame = if delta < 0 {
                                                                    state.frame.saturating_sub(1)
                                                                } else {
                                                                    (state.frame + 1).min(len - 1)
                                                                };
                                                                state.playing = false;
                                                            }
                                                        }
                                                        cx.notify();
                                                    },
                                                ))
                                                .child(self.tr(label, label_zh)),
                                        );
                                    }
                                    let key = player_path.clone();
                                    controls = controls.child(
                                        div()
                                            .id(ElementId::Name(
                                                format!("dotlottie-expand-{idx}").into(),
                                            ))
                                            .role(Role::Button)
                                            .aria_label(self.tr("Maximize", "最大化"))
                                            .px(px(8.0))
                                            .py(px(3.0))
                                            .rounded(px(4.0))
                                            .bg(preview_border)
                                            .cursor_pointer()
                                            .on_editor_action(cx.listener(
                                                move |this, _, window, cx| {
                                                    cx.stop_propagation();
                                                    this.dotlottie_viewer = Some(key.clone());
                                                    this.dotlottie_viewer_previous =
                                                        Some(cx.focus_handle());
                                                    let focus = cx.focus_handle();
                                                    window.focus(&focus, cx);
                                                    this.dotlottie_viewer_focus = Some(focus);
                                                    cx.notify();
                                                },
                                            ))
                                            .child(self.tr("Open", "打开")),
                                    );
                                    card = card.child(controls);
                                }
                                dotlottie::MetadataState::Pending => {
                                    card = card.child(
                                        div()
                                            .px(px(12.0))
                                            .py(px(18.0))
                                            .text_xs()
                                            .text_color(preview_muted)
                                            .child(self.tr(
                                                "Preparing dotLottie metadata…",
                                                "正在准备 dotLottie 元数据…",
                                            )),
                                    );
                                }
                                dotlottie::MetadataState::Failed => {
                                    card = card.child(
                                        div()
                                            .px(px(12.0))
                                            .py(px(18.0))
                                            .text_xs()
                                            .text_color(preview_muted)
                                            .child(self.tr(
                                                "Invalid dotLottie v2 asset",
                                                "dotLottie v2 资源无效",
                                            )),
                                    );
                                }
                            }
                        } else if let Some((natural_width, natural_height)) =
                            self.cached_image_dimensions(&path)
                        {
                            let image_width = natural_width.max(1) as f32;
                            let image_height = natural_height.max(1) as f32;
                            let available_width = (max_width - 22.0).max(1.0);
                            let rendered_width = image_width.min(available_width);
                            let rendered_height = rendered_width * image_height / image_width;
                            card = card.child(
                                div()
                                    .w_full()
                                    .h(px(rendered_height))
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        img(path.clone())
                                            .id(ElementId::Name(
                                                format!("image-preview-image-{idx}").into(),
                                            ))
                                            .w(px(rendered_width))
                                            .h(px(rendered_height))
                                            .object_fit(ObjectFit::Fill)
                                            .rounded(px(4.0)),
                                    ),
                            );

                            // Native-size images are already fully visible in the note. The
                            // full-window viewer is useful for oversized images where details
                            // are necessarily reduced by the page-width fit.
                            if image_width > available_width {
                                let expand_path = path.clone();
                                let image_focus = cx.focus_handle();
                                card = card.child(
                                    div()
                                        .id(ElementId::Name(format!("image-controls-{idx}").into()))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .gap(px(6.0))
                                        .text_xs()
                                        .child(
                                            div()
                                                .id(ElementId::Name(
                                                    format!("image-expand-{idx}").into(),
                                                ))
                                                .role(Role::Button)
                                                .aria_label(self.tr("Open image", "展开图片"))
                                                .px(px(8.0))
                                                .py(px(3.0))
                                                .rounded(px(4.0))
                                                .bg(preview_border)
                                                .cursor_pointer()
                                                .on_editor_action(cx.listener(
                                                    move |this, _, window, cx| {
                                                        cx.stop_propagation();
                                                        this.image_viewer =
                                                            Some(expand_path.clone());
                                                        this.image_viewer_previous =
                                                            Some(image_focus.clone());
                                                        let focus = cx.focus_handle();
                                                        window.focus(&focus, cx);
                                                        this.image_viewer_focus = Some(focus);
                                                        this.image_viewer_zoom = None;
                                                        this.image_viewer_scroll
                                                            .set_offset(Default::default());
                                                        cx.notify();
                                                    },
                                                ))
                                                .child(self.tr("Expand", "展开")),
                                        ),
                                );
                            }
                        } else {
                            // Keep a useful fallback for a remote or partially-written asset.
                            // Once the decoder can inspect its header, the branch above takes
                            // over and gives the image an aspect-ratio-stable frame.
                            card = card.child(
                                img(path)
                                    .max_w_full()
                                    .max_h(px(360.0))
                                    .object_fit(ObjectFit::Contain)
                                    .rounded(px(4.0)),
                            );
                        }
                    } else if is_remote && self.asset_root.is_none() {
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
                                    if self.asset_root.is_some()
                                        && !parsed_img.src.starts_with("asset://")
                                    {
                                        self.tr("External image not loaded", "未加载外部图片")
                                    } else {
                                        self.tr("Image not found", "找不到图片")
                                    },
                                    parsed_img.src
                                )),
                        );
                    }

                    content_col = content_col.child(card);
                    idx += 1;
                    continue;
                }
            }

            if proj.outline.row(idx).is_none()
                && let Some((card, next)) = code_card(idx, window, cx)
            {
                content_col = content_col.child(card);
                idx = next;
                continue;
            }

            let block = &block_nodes[idx];
            let heading_level = match parsed.blocks.get(idx).map(|b| &b.kind) {
                Some(BlockKind::Heading { level, .. }) => Some(*level),
                _ => None,
            };
            if proj.outline.row(idx).is_some() {
                let mut list_col = outline::ListColumn::default();
                let layout = list_layouts[idx];
                while idx < layout.end {
                    if !visible_blocks[idx] {
                        idx += 1;
                        continue;
                    }
                    let item = proj.outline.row(idx).unwrap();
                    let (item_elem, next_idx) =
                        if let Some((card, next)) = code_card(idx, window, cx) {
                            (card.into_any_element(), next)
                        } else {
                            (
                                block_nodes[idx].render_with_id(
                                    ElementId::Name(format!("para-{idx}").into()),
                                    FlowPosition::at(&refs, idx, true).first(true),
                                    &render_ctx,
                                    window,
                                    cx,
                                ),
                                idx + 1,
                            )
                        };
                    let item_elem = self.number_equation(&proj.blocks[idx], item_elem);
                    let style = outline::OutlineStyle {
                        active,
                        tint: cue.list_tint(item.owner),
                        last_line: proj
                            .outline
                            .row(next_idx)
                            .is_none_or(|r| r.owner != item.owner),
                        selected: active_sel.start <= item.start
                            && parsed.blocks[next_idx - 1].source_range.end <= active_sel.end,
                        task_continuation: item.continued
                            && proj
                                .outline
                                .row(item.owner)
                                .is_some_and(|r| r.task.is_some()),
                        folded: folds.contains(&idx),
                        can_fold: proj.outline.has_children(idx),
                        bullet: if item.number.is_some() || self.high_contrast {
                            palette.list_marker
                        } else if dark {
                            rgb(0x969ca4).into()
                        } else {
                            rgb(0xbcc1c7).into()
                        },
                        layout,
                    };
                    // Keep the grid inside the item's text column so nested
                    // guides and checkboxes stay aligned across the table.
                    let item_elem = if let Some(grids) = tables.remove(&idx) {
                        div()
                            .w_full()
                            .child(item_elem)
                            .children(grids)
                            .into_any_element()
                    } else {
                        item_elem
                    };
                    let row = self.render_outline_row(item, item_elem, &style, cx);
                    list_col.push(item, row, &style);
                    idx = next_idx;
                }
                content_col = content_col.child(list_col.finish(
                    self,
                    active,
                    layout,
                    palette.list_guide,
                    cx,
                ));
                continue;
            }

            // Pass `.first(true)` on headings so `editor_host` does NOT inject asymmetric top spacing
            // inside the heading element; we apply heading top margin on the outer `row` instead,
            // guaranteeing the fold button always centers on the exact visual midline of H1..H6.
            let flow = if heading_level.is_some() || proj.blocks[idx].equation_number.is_some() {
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

            let elem = self.number_equation(&proj.blocks[idx], elem);
            let pb = &parsed.blocks[idx];
            let editing = cue.is_current(idx) || selected(pb.source_range.clone());
            let elem = match pb.kind {
                BlockKind::Divider => self.divider(idx, elem, editing),
                BlockKind::Paragraph
                    if !editing && proj.blocks[idx].display_text.trim() == "(toc)" =>
                {
                    self.contents_placeholder(idx, parsed.headings.len(), elem)
                }
                BlockKind::Paragraph | BlockKind::RawSourceBlock | BlockKind::LineComment => {
                    cue.paragraph(idx, elem)
                }
                _ => elem,
            };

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
                let mut style = body_style.clone();
                style.font_weight = gpui_kit::FontWeight::SEMIBOLD;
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
                .min(68.0);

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
                                        rgba(0x00000000).into()
                                    })
                                    .bg(if is_folded {
                                        fold_btn_bg
                                    } else {
                                        rgba(0x00000000).into()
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
                content_col = content_col.child(elem);
            }
            if let Some(grids) = tables.remove(&idx) {
                content_col = content_col.children(grids);
            }
            idx += 1;
        }
        if drop_target.is_some_and(|t| t >= block_nodes.len()) {
            content_col = content_col.child(render_drop_indicator());
        }

        (content_col, tracking)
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
        element.colors =
            crate::theme::WriterTheme::for_mode(self.dark_theme).with_contrast(self.high_contrast);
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
        let projected = if self.show_math_image_preview && !neighbor.formulas.is_empty() {
            let mut p = neighbor.projection.clone();
            self.project_math(&mut p, &neighbor.formulas, None);
            Some(p)
        } else {
            None
        };
        let (body, tracking) = self.render_sheet(
            SheetLayout {
                parsed: &neighbor.parsed,
                formulas: &neighbor.formulas,
                projection: projected.as_ref().unwrap_or(&neighbor.projection),
                selection: None,
                neighbor: Some((&item.id, neighbor, above)),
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
        elem.tracking = tracking;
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
                    let proj = projected.as_ref().unwrap_or(&neighbor.projection);
                    let Some((offset, hit)) =
                        EditorSession::hit_in_projection(proj, &leaves.borrow(), event.position)
                    else {
                        return;
                    };
                    let (i, byte) = proj.source_to_display(offset);
                    let y = leaves
                        .borrow()
                        .get(&proj.blocks[i].leaf_key)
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
                            if let Some(obj) = hit
                                && (double || s.is_equation(&obj))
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
            .child(div().text_xs().text_color(theme.fg_muted).child("· · ·"))
            .child(div().flex_1().h(px(1.)).bg(theme.hairline));
        let wrap = div().w_full().flex().flex_col();
        if above {
            wrap.child(section).child(divider)
        } else {
            wrap.child(divider).child(section)
        }
    }

    fn dotlottie_viewer_element(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let path = self.dotlottie_viewer.clone()?;
        let preview = self.dotlottie_cache.borrow().ready(&path)?;
        let frames = preview.frame_paths.clone();
        let frame_count = frames.len();
        let player = self
            .dotlottie_players
            .get_mut()
            .entry(path.clone())
            .or_default();
        if frame_count > 0 {
            player.frame %= frame_count;
            if player.playing {
                let now = std::time::Instant::now();
                let interval = std::time::Duration::from_secs_f32(
                    (preview.total_frames.max(1) as f32 / frame_count as f32)
                        / preview.fps.max(1) as f32,
                );
                if player
                    .last_tick
                    .is_none_or(|last| now.duration_since(last) >= interval)
                {
                    player.frame = (player.frame + 1) % frame_count;
                    player.last_tick = Some(now);
                }
                window.request_animation_frame();
            }
        }
        let current = player.frame;
        let playing = player.playing;
        // Keep playback on the single animated GIF resource. Replacing an image
        // source with a newly decoded PNG on every tick causes visible flashing.
        let source = if playing {
            preview
                .animated_preview
                .clone()
                .or_else(|| frames.get(current).cloned())
                .or(preview.poster.clone())
                .or_else(|| writer_io::dotlottie::dotlottie_poster_path(&path))
        } else {
            frames
                .get(current)
                .cloned()
                .or(preview.poster.clone())
                .or_else(|| writer_io::dotlottie::dotlottie_poster_path(&path))
        };
        let focus = self.dotlottie_viewer_focus.clone()?;
        let theme =
            crate::theme::WriterTheme::for_mode(self.dark_theme).with_contrast(self.high_contrast);
        let viewport = window.viewport_size();
        let close = |this: &mut EditorView, w: &mut Window, cx: &mut Context<EditorView>| {
            this.dotlottie_viewer = None;
            this.dotlottie_viewer_focus = None;
            if let Some(previous) = this.dotlottie_viewer_previous.take() {
                w.focus(&previous, cx);
            }
            cx.notify();
        };
        let button = |id: &'static str, label: &'static str, action: &'static str| {
            let key = path.clone();
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(label)
                .px(px(10.))
                .py(px(5.))
                .rounded(px(5.))
                .cursor_pointer()
                .hover(|d| d.bg(theme.bg_button_hover))
                .on_editor_action(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    let mut players = this.dotlottie_players.borrow_mut();
                    let state = players.entry(key.clone()).or_default();
                    let len = writer_io::dotlottie::dotlottie_frame_paths(&key).len();
                    match action {
                        "first" if len > 0 => {
                            state.frame = 0;
                            state.playing = false;
                        }
                        "previous" if len > 0 => {
                            state.frame = state.frame.saturating_sub(1);
                            state.playing = false;
                        }
                        "next" if len > 0 => {
                            state.frame = (state.frame + 1) % len;
                            state.playing = false;
                        }
                        "last" if len > 0 => {
                            state.frame = len - 1;
                            state.playing = false;
                        }
                        "play" => {
                            state.playing = !state.playing;
                            state.last_tick = Some(std::time::Instant::now());
                        }
                        _ => {}
                    }
                    cx.notify();
                }))
                .child(label)
        };
        let close_path = path.clone();
        let toolbar = div()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .h(px(48.))
            .flex_shrink_0()
            .border_b_1()
            .border_color(theme.hairline)
            .child(button("dotlottie-viewer-first", "首帧", "first"))
            .child(button("dotlottie-viewer-prev", "上一帧", "previous"))
            .child(button(
                "dotlottie-viewer-play",
                if playing { "暂停" } else { "播放" },
                "play",
            ))
            .child(button("dotlottie-viewer-next", "下一帧", "next"))
            .child(button("dotlottie-viewer-last", "末帧", "last"))
            .child(div().text_xs().text_color(theme.fg_muted).child(format!(
                "Frame {}/{}",
                dotlottie_source_frame(current, frame_count, preview.total_frames),
                preview.total_frames.max(1)
            )))
            .child(
                div()
                    .id("dotlottie-viewer-close")
                    .role(Role::Button)
                    .aria_label(self.tr("Close", "关闭"))
                    .px(px(10.))
                    .py(px(5.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .hover(|d| d.bg(theme.bg_button_hover))
                    .on_editor_action(cx.listener(move |this, _, w, cx| {
                        cx.stop_propagation();
                        if this.dotlottie_viewer.as_ref() == Some(&close_path) {
                            close(this, w, cx);
                        }
                    }))
                    .child(self.tr("Close", "关闭")),
            );
        let image = source.map(|source| {
            img(source)
                .max_w_full()
                .max_h_full()
                .object_fit(ObjectFit::Contain)
                .rounded(px(4.))
        });
        let content: AnyElement = match image {
            Some(image) => image.into_any_element(),
            None => div()
                .text_sm()
                .text_color(theme.fg_muted)
                .child(self.tr("Preparing frames…", "正在准备帧…"))
                .into_any_element(),
        };
        let panel = div()
            .id("dotlottie-viewer")
            .role(Role::Dialog)
            .aria_label(self.tr("dotLottie animation", "dotLottie 动画"))
            .absolute()
            .top_0()
            .left_0()
            .w(viewport.width)
            .h(viewport.height)
            .track_focus(&focus)
            .bg(theme.bg_editor)
            .text_color(theme.fg_primary)
            .flex()
            .flex_col()
            .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, w, cx| {
                cx.stop_propagation();
                match event.keystroke.key.as_str() {
                    "escape" => close(this, w, cx),
                    "left" | "arrowleft" => {
                        let mut players = this.dotlottie_players.borrow_mut();
                        let state = players.entry(path.clone()).or_default();
                        state.frame = state.frame.saturating_sub(1);
                        state.playing = false;
                        cx.notify();
                    }
                    "home" => {
                        let len = writer_io::dotlottie::dotlottie_frame_paths(&path).len();
                        if len > 0 {
                            let mut players = this.dotlottie_players.borrow_mut();
                            let state = players.entry(path.clone()).or_default();
                            state.frame = 0;
                            state.playing = false;
                            cx.notify();
                        }
                    }
                    "right" | "arrowright" => {
                        let len = writer_io::dotlottie::dotlottie_frame_paths(&path).len();
                        if len > 0 {
                            let mut players = this.dotlottie_players.borrow_mut();
                            let state = players.entry(path.clone()).or_default();
                            state.frame = (state.frame + 1) % len;
                            state.playing = false;
                            cx.notify();
                        }
                    }
                    "end" => {
                        let len = writer_io::dotlottie::dotlottie_frame_paths(&path).len();
                        if len > 0 {
                            let mut players = this.dotlottie_players.borrow_mut();
                            let state = players.entry(path.clone()).or_default();
                            state.frame = len - 1;
                            state.playing = false;
                            cx.notify();
                        }
                    }
                    "space" => {
                        let mut players = this.dotlottie_players.borrow_mut();
                        let state = players.entry(path.clone()).or_default();
                        state.playing = !state.playing;
                        state.last_tick = Some(std::time::Instant::now());
                        cx.notify();
                    }
                    _ => {}
                }
            }))
            .child(toolbar)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(px(20.))
                    .child(content),
            );
        Some(
            deferred(anchored().position(point(px(0.), px(0.))).child(panel))
                .with_priority(20)
                .into_any_element(),
        )
    }
    fn image_viewer_action(
        &mut self,
        key: &str,
        scale: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.image_viewer.is_none() {
            return;
        }
        match key {
            "escape" => {
                if let Some(previous) = self.image_viewer_previous.take() {
                    window.focus(&previous, cx);
                }
                self.image_viewer = None;
                self.image_viewer_focus = None;
                self.image_viewer_zoom = None;
                self.image_viewer_drag = None;
                self.image_viewer_scroll.set_offset(Default::default());
            }
            "0" => {
                self.image_viewer_zoom = None;
                self.image_viewer_scroll.set_offset(Default::default());
            }
            "=" | "+" | "-" => {
                self.image_viewer_zoom =
                    Some((scale * if key == "-" { 0.8 } else { 1.25 }).clamp(0.05, 8.));
            }
            _ => return,
        }
        cx.notify();
    }

    fn cached_image_dimensions(&self, path: &std::path::Path) -> Option<(u32, u32)> {
        if let Some(size) = self.image_dimensions_cache.borrow().get(path) {
            return *size;
        }
        let size = image_dimensions(path);
        self.image_dimensions_cache
            .borrow_mut()
            .insert(path.to_path_buf(), size);
        size
    }

    fn image_viewer_element(
        &mut self,
        window: &Window,
        cx: &mut Context<EditorView>,
    ) -> Option<AnyElement> {
        let path = self.image_viewer.clone()?;
        let focus = self.image_viewer_focus.clone()?;
        let theme =
            crate::theme::WriterTheme::for_mode(self.dark_theme).with_contrast(self.high_contrast);
        let viewport = window.viewport_size();
        let viewport_width = f32::from(viewport.width);
        let viewport_height = f32::from(viewport.height);
        let (natural_width, natural_height) = self.cached_image_dimensions(&path).unwrap_or((
            viewport_width.max(1.) as u32,
            viewport_height.max(1.) as u32,
        ));
        let available_width = (viewport_width - 40.).max(1.);
        let available_height = (viewport_height - 84.).max(1.);
        let fit = (available_width / natural_width.max(1) as f32)
            .min(available_height / natural_height.max(1) as f32)
            .clamp(0.05, 1.0);
        let scale = self.image_viewer_zoom.unwrap_or(fit);
        let width = natural_width.max(1) as f32 * scale;
        let height = natural_height.max(1) as f32 * scale;
        let button = |id: &'static str, label: &'static str, action: &'static str| {
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(label)
                .px(px(10.))
                .py(px(4.))
                .text_sm()
                .rounded(px(5.))
                .cursor_pointer()
                .hover(|d| d.bg(theme.bg_button_hover))
                .on_editor_action(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.image_viewer_action(action, scale, window, cx);
                }))
                .child(label)
        };
        let close_path = path.clone();
        let toolbar = div()
            .flex()
            .items_center()
            .justify_center()
            .h(px(44.))
            .gap(px(6.))
            .flex_shrink_0()
            .border_b_1()
            .border_color(theme.hairline)
            .child(button("image-viewer-minus", "−", "-"))
            .child(
                div()
                    .w(px(54.))
                    .text_center()
                    .text_sm()
                    .child(format!("{:.0}%", scale * 100.)),
            )
            .child(button("image-viewer-plus", "+", "+"))
            .child(button("image-viewer-fit", self.tr("Fit", "适应窗口"), "0"))
            .child(
                div()
                    .id("image-viewer-close")
                    .role(Role::Button)
                    .aria_label(self.tr("Close", "关闭"))
                    .px(px(10.))
                    .py(px(4.))
                    .text_sm()
                    .rounded(px(5.))
                    .cursor_pointer()
                    .hover(|d| d.bg(theme.bg_button_hover))
                    .on_editor_action(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        if this.image_viewer.as_ref() == Some(&close_path) {
                            this.image_viewer_action("escape", scale, window, cx);
                        }
                    }))
                    .child(self.tr("Close", "关闭")),
            );
        let scroll = self.image_viewer_scroll.clone();
        let scroll_move = scroll.clone();
        let scroll_down = scroll.clone();
        let image = img(path)
            .id("image-viewer-image")
            .w(px(width))
            .h(px(height))
            .object_fit(ObjectFit::Fill)
            .flex_shrink_0();
        let scroll_area = div()
            .id("image-viewer-scroll")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_scroll()
            .track_scroll(&scroll)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.image_viewer_drag = Some((event.position, scroll_down.offset()));
                }),
            )
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                if let Some((start, offset)) = this.image_viewer_drag
                    && event.pressed_button == Some(MouseButton::Left)
                {
                    let delta = event.position - start;
                    scroll_move.set_offset(point(offset.x - delta.x, offset.y - delta.y));
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.image_viewer_drag = None;
                }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .w(px((width + available_width).max(available_width) + 40.))
                    .h(px((height + available_height).max(available_height) + 40.))
                    .child(image),
            );
        let panel = div()
            .id("image-viewer")
            .role(Role::Dialog)
            .aria_label(self.tr("Image", "图片"))
            .absolute()
            .top_0()
            .left_0()
            .w(viewport.width)
            .h(viewport.height)
            .track_focus(&focus)
            .occlude()
            .bg(theme.bg_editor)
            .text_color(theme.fg_primary)
            .flex()
            .flex_col()
            .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                cx.stop_propagation();
                this.image_viewer_action(&event.keystroke.key, scale, window, cx);
            }))
            .child(toolbar)
            .child(scroll_area);
        Some(
            deferred(anchored().position(point(px(0.), px(0.))).child(panel))
                .with_priority(21)
                .into_any_element(),
        )
    }
}

impl Render for EditorView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.math_cache.get_mut().begin();
        if self.focus_subscription.is_none() {
            cx.on_release(|this, cx| {
                let cache = this.math_cache.get_mut();
                cache.begin();
                cache.finish(cx);
                this.diagrams.get_mut().finish(cx);
            })
            .detach();
            let focus = self.session.read(cx).focus_handle.clone();
            cx.on_focus(&focus, window, |_, _, cx| cx.notify()).detach();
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
            self.outline_drag = None;
            self.folded_headings.clear();
            self.folded_keys.clear();
            self.rail_folds.clear();
            self.viewer = None;
            self.dotlottie_viewer = None;
            self.dotlottie_viewer_previous = None;
            self.image_viewer = None;
            self.image_viewer_previous = None;
            self.image_viewer_focus = None;
            self.image_viewer_drag = None;
            self.image_viewer_zoom = None;
            self.image_viewer_scroll.set_offset(Default::default());
            self.image_dimensions_cache.borrow_mut().clear();
            self.folded_sheet_id = Some(current_sheet_id);
        }

        let session_ref = self.session.read(cx);
        let focus_handle = session_ref.focus_handle.clone();
        let active_sel = session_ref.selection.ordered_usize();
        let mut proj = session_ref.source_projection();
        let snap_id = session_ref.snapshot.id.clone();
        let snap_rev = session_ref.snapshot.rev;

        // Reuse parsed AST and word/char statistics across frames when the sheet revision
        // has not changed (e.g. cursor moves, mouse hovers, selection drags).
        let needs_reparse = self
            .cached_analysis
            .as_ref()
            .is_none_or(|c| c.sheet_id != snap_id || c.rev != snap_rev);
        if needs_reparse {
            let parsed = parse_for_display(&session_ref.snapshot);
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
                formulas: equations::collect(&session_ref.snapshot, &parsed),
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
            let first = proj.source_to_display(ByteOffset(active_sel.start)).0;
            let last = proj.source_to_display(ByteOffset(active_sel.end)).0;
            loop {
                let cache = self.cached_analysis.as_ref().unwrap();
                let (visible, hidden) = visibility(
                    &cache.parsed.blocks,
                    &self.folded_headings,
                    Some(&proj.outline),
                );
                // Reveal all selected lines, including a drag across an entire folded
                // subtree. A second pass may expose a nested fold.
                let mut changed = false;
                for (idx, count) in hidden {
                    let start = proj.outline.after_text(idx);
                    if start <= last && first < start + count && visible.get(start) == Some(&false)
                    {
                        self.toggle_heading_fold(idx);
                        changed = true;
                    }
                }
                if !changed {
                    break;
                }
            }
        }
        let cached = self.cached_analysis.as_ref().unwrap();
        let parsed = &cached.parsed;
        let stats = &cached.stats;
        let footnote_popover = session_ref.active_footnote.clone();
        let slash_menu = session_ref.slash_menu.clone();
        let slash_anchor = session_ref.slash_menu_anchor_point();
        let width_px = self.editor_width_px;
        let dark = self.dark_theme;
        let announce_body = !session_ref.child_active()
            && slash_menu.is_none()
            && session_ref.paste_options.is_none();
        let read_only = session_ref.read_only;
        let child_label = self.child_label(session_ref);
        let links = proj.project_links(
            parsed,
            (!read_only).then_some(&active_sel),
            &session_ref.find_ranges,
        );
        let preview = self.show_math_image_preview && !cached.formulas.is_empty();
        if preview {
            self.project_math(
                &mut proj,
                &cached.formulas,
                (!read_only).then(|| active_sel.clone()),
            );
        }
        let proj = Rc::new(proj);
        let inline_layout = (preview || links).then(|| crate::editor_session::InlineLayout {
            revision: session_ref.snapshot.rev,
            selection: session_ref.selection,
            preedit: session_ref.preedit().cloned(),
            projection: proj.clone(),
        });
        let (content_col, tracking) = self.render_sheet(
            SheetLayout {
                parsed,
                formulas: &cached.formulas,
                projection: &proj,
                selection: Some(active_sel),
                neighbor: None,
            },
            window,
            cx,
        );
        let mut editor_elem = EditorElement::new(
            self.session.clone(),
            content_col.into_any_element(),
            width_px,
        );
        let ui_theme = crate::theme::WriterTheme::for_mode(dark).with_contrast(self.high_contrast);
        editor_elem.colors = ui_theme;
        editor_elem.inline_layout = inline_layout;
        editor_elem.tracking = tracking;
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
        let bg_color = ui_theme.bg_editor;
        let text_color = ui_theme.fg_primary;
        let muted_color = ui_theme.fg_muted;
        let chip_bg = ui_theme.bg_toolbar;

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
                        .child(if self.chinese {
                            format!("{} 字词 · {} 字符", stats.words, stats.chars_with_spaces)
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

        self.math_cache.get_mut().finish(cx);
        self.diagrams.get_mut().finish(cx);
        let mut root = div()
            .id("writer-editor-root")
            .role(Role::Region)
            .aria_label(self.tr("Note editor", "笔记编辑器"))
            .key_context(EDITOR_KEY_CONTEXT)
            .relative()
            .track_focus(&focus_handle)
            .on_action(cx.listener(|this, _: &EditorTab, _, cx| {
                this.handle_tab_action(false, cx);
            }))
            .on_action(cx.listener(|this, _: &EditorOutdent, _, cx| {
                this.handle_tab_action(true, cx);
            }))
            .when(cx.platform_info().is_mac(), |el| {
                use gpui_kit::component::input;
                el.on_action(cx.listener(|s, _: &input::Cut, w, cx| s.native_edit("cmd-x", w, cx)))
                    .on_action(
                        cx.listener(|s, _: &input::Copy, w, cx| s.native_edit("cmd-c", w, cx)),
                    )
                    .on_action(
                        cx.listener(|s, _: &input::Paste, w, cx| s.native_edit("cmd-v", w, cx)),
                    )
                    .on_action(
                        cx.listener(|s, _: &input::SelectAll, w, cx| s.native_edit("cmd-a", w, cx)),
                    )
            })
            .on_key_down(cx.listener(Self::handle_key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::handle_mouse_down))
            .on_mouse_move(cx.listener(Self::handle_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::handle_mouse_up))
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.dragging_selection = false;
                    if this.outline_drag.take().is_some() {
                        cx.notify();
                    }
                }),
            )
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
                let managed = this.asset_root.is_some();
                let dropped = paths.paths().to_vec();
                this.session.update(cx, |sess, cx| {
                    if managed {
                        cx.emit(crate::editor_session::DroppedFiles {
                            paths: dropped,
                            block: target,
                        });
                    } else if sess.insert_images_at_block(target, &dropped) {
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
                    .aria_label(self.tr("Note text", "笔记正文"))
                    .when(announce_body, |d| d.aria_active_descendant())
                    .when(read_only, |d| {
                        d.a11y_synthetic_children(|tree| tree.parent_node().set_read_only())
                    })
                    .when(window.is_a11y_active(), |d| {
                        d.aria_value(
                            self.session
                                .read(cx)
                                .source_projection()
                                .blocks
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
                    .pt(px(if self.hide_chrome { 20.0 } else { 15.0 }))
                    .pb(px(20.0))
                    .child(page_col)
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll),
            )
            // A child of the padded scroller would count towards its content
            // height and move out of view with the text. As a sibling the bar
            // uses the handle's viewport, excluding the markup toolbar.
            .child(
                Scrollbar::vertical(&self.scroll)
                    .id("writer-editor-scrollbar")
                    .mode(if self.hide_chrome {
                        ScrollbarMode::Hover
                    } else {
                        ScrollbarMode::Always
                    })
                    .styles(|styles| {
                        styles
                            .track(|track| track.width(px(14.)))
                            .thumb(|thumb| {
                                thumb
                                    .width(px(5.))
                                    .inset(px(4.))
                                    .radius(px(4.))
                                    .min_length(px(36.))
                                    .bg(ui_theme.fg_muted.opacity(if self.high_contrast {
                                        0.9
                                    } else {
                                        0.45
                                    }))
                            })
                            .thumb_hover(|thumb| thumb.width(px(8.)).bg(ui_theme.fg_muted))
                            .thumb_active(|thumb| thumb.width(px(8.)).bg(ui_theme.accent))
                    }),
            );

        let session = self.session.read(cx);
        if let Some(draft) = &session.interrupted_draft {
            let label = self.tr("Unsaved draft", "未保存的草稿");
            let kind = self.object_label(Some(draft));
            let draft_count = session.interrupted_count();
            let recoverable = session.can_restore_interrupted();
            root = root.child(
                div()
                    .id("draft-interrupted")
                    .role(Role::Alert)
                    .aria_label(label)
                    .absolute()
                    .bottom(px(50.))
                    .right(px(20.))
                    .max_w(gpui_kit::relative(0.95))
                    .occlude()
                    .bg(ui_theme.bg_popover)
                    .text_color(text_color)
                    .text_sm()
                    .rounded(px(8.))
                    .p(px(12.))
                    .shadow_md()
                    .flex()
                    .flex_wrap()
                    .gap(px(12.))
                    .child(format!("{label} · {kind} ({draft_count})"))
                    .when(recoverable, |alert| {
                        alert.child(
                            div()
                                .id("restore-draft")
                                .debug_selector(|| "restore-draft".into())
                                .role(Role::Button)
                                .aria_label(self.tr("Insert at caret", "在光标处插入"))
                                .text_color(ui_theme.accent)
                                .cursor_pointer()
                                .child(self.tr("Insert at caret", "在光标处插入"))
                                .on_editor_action(cx.listener(|this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.session.update(cx, |s, cx| {
                                        if s.restore_interrupted() {
                                            window.focus(&s.focus_handle, cx);
                                            cx.emit(DraftResolved::Inserted);
                                        }
                                        cx.notify();
                                    });
                                })),
                        )
                    })
                    .child(
                        div()
                            .id("copy-draft")
                            .debug_selector(|| "copy-draft".into())
                            .role(Role::Button)
                            .aria_label(self.tr("Copy text", "复制文字"))
                            .text_color(ui_theme.accent)
                            .cursor_pointer()
                            .child(self.tr("Copy text", "复制文字"))
                            .on_editor_action(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.session.update(cx, |s, cx| s.copy_interrupted(cx));
                            })),
                    )
                    .child(
                        div()
                            .id("discard-draft")
                            .debug_selector(|| "discard-draft".into())
                            .role(Role::Button)
                            .aria_label(self.tr("Discard draft", "舍弃草稿"))
                            .cursor_pointer()
                            .child(self.tr("Discard draft", "舍弃草稿"))
                            .on_editor_action(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.session.update(cx, |s, cx| {
                                    s.discard_interrupted();
                                    cx.emit(DraftResolved::Discarded);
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

        if self.session.read(cx).active_table.is_some() {
            root = root.child(self.table_popover(window, cx));
        } else {
            self.table_grid.reset();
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
            let picker_bg = ui_theme.bg_popover;
            let picker_border = ui_theme.border_popover;
            let picker_active = ui_theme.inactive_sheet_bg;
            let picker_hover = ui_theme.bg_button_hover;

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

        root.children(self.diagram_viewer(window, cx))
            .children(self.dotlottie_viewer_element(window, cx))
            .children(self.image_viewer_element(window, cx))
    }
}

#[cfg(test)]
mod dotlottie_tests {
    use super::dotlottie_source_frame;

    #[test]
    fn sampled_frame_maps_to_source_endpoints() {
        assert_eq!(dotlottie_source_frame(0, 24, 150), 1);
        assert_eq!(dotlottie_source_frame(1, 24, 150), 7);
        assert_eq!(dotlottie_source_frame(23, 24, 150), 150);
        assert_eq!(dotlottie_source_frame(99, 24, 150), 150);
        assert_eq!(dotlottie_source_frame(0, 0, 150), 1);
        assert_eq!(dotlottie_source_frame(0, 1, 1), 1);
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
                tree.contains("Note text")
                    && tree.contains("sample text")
                    && !tree.contains("Bold"),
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
                tree.contains("脚注") && !tree.contains("标记工具栏") && tree.contains("保存修改"),
                "{tree}"
            );
        });
    }
}

#[cfg(test)]
mod image_tests {
    use super::*;
    use gpui_kit::{AppContext, TestAppContext};
    use writer_core::{GroupId, SheetSnapshot};

    #[gpui_kit::test]
    fn titled_image_previews_only_the_managed_file(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = std::env::temp_dir().join(SheetId::generate().0);
        let hash = "a".repeat(64);
        let blob = dir.join("aa").join(&hash);
        std::fs::create_dir_all(blob.parent().unwrap()).unwrap();
        let external = dir.join("outside.png");
        let png = resvg::tiny_skia::Pixmap::new(8, 4)
            .unwrap()
            .encode_png()
            .unwrap();
        std::fs::write(&blob, &png).unwrap();
        std::fs::write(&external, &png).unwrap();
        let text = format!(
            "正文\n![图](<asset://{hash}.png> \"说明\")\n![外部](<{}> '本机')",
            external.display()
        );
        let snapshot = SheetSnapshot::new(SheetId::generate(), GroupId("g".into()), &text);
        let session = cx.new(|c| EditorSession::new(snapshot, c));
        let (editor, v) = cx.add_window_view(|_, c| {
            let mut view = EditorView::new_observing(session.clone(), 480., c);
            view.asset_root = Some(dir.clone());
            view
        });
        v.run_until_parked();
        v.update(|w, c| {
            w.draw(c).clear(c);
            assert!(
                !editor
                    .read(c)
                    .image_dimensions_cache
                    .borrow()
                    .contains_key(&blob)
            );
            session.update(c, |s, cx| {
                s.snapshot.bound_assets = std::collections::BTreeSet::from([hash.clone()]).into();
                cx.notify();
            });
        });
        v.run_until_parked();
        v.update(|w, c| {
            w.draw(c).clear(c);
            let cache = editor.read(c).image_dimensions_cache.borrow();
            assert_eq!(cache.get(&blob), Some(&Some((8, 4))));
            assert!(!cache.contains_key(&external));
            assert_eq!(session.read(c).snapshot.text_string(), text);
        });
        std::fs::remove_dir_all(dir).unwrap();
    }
}
