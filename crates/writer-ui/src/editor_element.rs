use crate::editor_session::EditorSession;
use crate::projection::ProjectedSegment;
use gpui_kit::{
    AnyElement, App, Bounds, Context, Element, ElementId, ElementInputHandler, Entity,
    GlobalElementId, Hsla, InspectorElementId, KeyDownEvent, LayoutId, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Render, Window,
    base::text::editor_host::{
        BlockNode, FlowPosition, InlineNode, LeafGeometry, Paragraph, RenderContext, TextMark,
        collect_leaf_geometry,
    },
    div, fill,
    prelude::*,
    px, rgb, rgba, size,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use writer_core::{BlockKind, ByteOffset, InlineSpanKind, Selection, parse_xl};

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

        // Paint selection highlight per block (supporting wrapped multi-line blocks).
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
                        window.paint_quad(fill(Bounds::new(p0, size(w, lh)), rgba(0x3b82f644)));
                    } else {
                        // First wrapped line: p0.x -> right edge
                        let w_first = (lb.origin.x + lb.size.width - p0.x).max(px(6.0));
                        window
                            .paint_quad(fill(Bounds::new(p0, size(w_first, lh)), rgba(0x3b82f644)));
                        // Middle full lines (if any)
                        let mid_y = p0.y + lh;
                        if p1.y > mid_y + px(1.0) {
                            let mid_h = p1.y - mid_y;
                            window.paint_quad(fill(
                                Bounds::new(
                                    gpui_kit::point(lb.origin.x, mid_y),
                                    size(lb.size.width, mid_h),
                                ),
                                rgba(0x3b82f644),
                            ));
                        }
                        // Last wrapped line: left edge -> p1.x
                        let w_last = (p1.x - lb.origin.x).max(px(6.0));
                        window.paint_quad(fill(
                            Bounds::new(gpui_kit::point(lb.origin.x, p1.y), size(w_last, lh)),
                            rgba(0x3b82f644),
                        ));
                    }
                }
            }
        }

        inner.paint(window, cx);

        // Paint visible caret bar at selection head using the block's actual caret height.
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

/// Top-level GPUI view hosting an `EditorSession` with keyboard, drag-select, and Ulysses XL styling.
pub struct EditorView {
    pub session: Entity<EditorSession>,
    pub editor_width_px: f32,
    pub dark_theme: bool,
    dragging_selection: bool,
}

impl EditorView {
    pub fn new(session: Entity<EditorSession>, editor_width_px: f32) -> Self {
        Self {
            session,
            editor_width_px,
            dark_theme: false,
            dragging_selection: false,
        }
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let ctrl = event.keystroke.modifiers.control;
        let shift = event.keystroke.modifiers.shift;

        self.session.update(cx, |sess, cx| {
            if sess.active_footnote.is_some() {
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
                return;
            }

            if ctrl && key == "z" {
                if shift {
                    sess.redo();
                } else {
                    sess.undo();
                }
                cx.notify();
                return;
            }

            if ctrl && key == "a" {
                let len = sess.snapshot.len_bytes();
                sess.set_selection(Selection::range(ByteOffset(0), ByteOffset(len)));
                cx.notify();
                return;
            }

            if ctrl && key == "b" {
                sess.toggle_inline_wrapper("**", "**", "toggle bold");
                cx.notify();
                return;
            }
            if ctrl && key == "i" {
                sess.toggle_inline_wrapper("_", "_", "toggle emphasis");
                cx.notify();
                return;
            }

            match key {
                "left" => {
                    sess.move_left(shift);
                    cx.notify();
                }
                "right" => {
                    sess.move_right(shift);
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
                "enter" => {
                    sess.insert_newline();
                    cx.notify();
                }
                "backspace" => {
                    sess.backspace();
                    cx.notify();
                }
                "escape" => {
                    sess.cancel_ime_composition();
                    cx.notify();
                }
                _ => {}
            }
        });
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
        let click_count = event.click_count;
        let pos = event.position;
        let mut started_drag = false;

        self.session.update(cx, |sess, cx| {
            let gen_id = sess.hit_map.generation;
            if let Some((offset, hit_obj)) = sess.hit_test(gen_id, pos) {
                if click_count >= 2
                    && let Some(obj_id) = hit_obj
                {
                    sess.open_footnote(&obj_id);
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
                marker_muted: rgb(0x6b7280).into(),
                heading: rgb(0x60a5fa).into(),
                comment: rgb(0x6e7681).into(),
                link: rgb(0x38bdf8).into(),
                code: rgb(0xfbbf24).into(),
                highlight_bg: rgba(0xfbbf2444).into(),
                object_badge: rgb(0xa78bfa).into(),
                equation: rgb(0x34d399).into(),
                preedit: rgb(0xf59e0b).into(),
            }
        } else {
            Self {
                marker_muted: rgb(0xa0a8b0).into(),
                heading: rgb(0x1d4ed8).into(),
                comment: rgb(0x8c959f).into(),
                link: rgb(0x0969da).into(),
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

impl Render for EditorView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let session_ref = self.session.read(cx);
        let focus_handle = session_ref.focus_handle.clone();
        let proj = session_ref.projection();
        let parsed = parse_xl(&session_ref.snapshot);
        let status_rev = session_ref.snapshot.rev.0;
        let status_sel = session_ref.selection;
        let ime_active = session_ref
            .ime_state
            .as_ref()
            .map(|s| s.overlay.text.clone());
        let footnote_popover = session_ref.active_footnote.clone();
        let width_px = self.editor_width_px;
        let dark = self.dark_theme;
        let palette = XlPalette::for_theme(dark);

        let mut render_ctx = RenderContext::from_app(cx).with_body_font_size(px(16.0));
        let mut block_nodes: Vec<BlockNode> = Vec::with_capacity(proj.blocks.len());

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
                    BlockKind::CodeBlock { .. } | BlockKind::RawSourceBlock => {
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
        let mut content_col = div().flex().flex_col().gap(px(10.0)).w(px(width_px));

        for (idx, block) in block_nodes.iter().enumerate() {
            let elem = block.render_with_id(
                ElementId::Name(format!("para-{idx}").into()),
                FlowPosition::at(&refs, idx, true),
                &render_ctx,
                window,
                cx,
            );
            content_col = content_col.child(elem);
        }

        let editor_elem = EditorElement::new(
            self.session.clone(),
            content_col.into_any_element(),
            width_px,
        );

        let bg_color = if dark { rgb(0x1e222a) } else { rgb(0xfaf9f5) };
        let text_color = if dark { rgb(0xe6edf3) } else { rgb(0x1f2328) };
        let muted_color = if dark { rgb(0x9ca3af) } else { rgb(0x57606a) };

        let mut root = div()
            .id("writer-editor-root")
            .track_focus(&focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::handle_mouse_down))
            .on_mouse_move(cx.listener(Self::handle_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::handle_mouse_up))
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .overflow_y_scroll()
            .bg(bg_color)
            .text_color(text_color)
            .px(px(28.0))
            .pt(px(24.0))
            .pb(px(160.0))
            .gap(px(16.0))
            .child(div().text_sm().text_color(muted_color).child(format!(
                "Editor | rev={} | sel={}..{} | IME={}",
                status_rev,
                status_sel.anchor.0,
                status_sel.head.0,
                ime_active.as_deref().unwrap_or("idle"),
            )))
            .child(editor_elem);

        if let Some(pop) = footnote_popover {
            root = root.child(
                div()
                    .p(px(12.0))
                    .bg(rgb(0xfff8c5))
                    .text_color(rgb(0x1f2328))
                    .border_1()
                    .border_color(rgb(0xd4a72c))
                    .rounded(px(6.0))
                    .child(format!(
                        "Footnote [{}] (Ctrl+Enter Save / Esc Cancel): {}",
                        pop.object_id.0, pop.draft_body
                    )),
            );
        }

        root
    }
}
