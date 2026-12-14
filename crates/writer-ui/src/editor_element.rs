use crate::editor_session::EditorSession;
use gpui_kit::{
    AnyElement, App, Bounds, Context, Element, ElementId, ElementInputHandler, Entity,
    GlobalElementId, InspectorElementId, KeyDownEvent, LayoutId, MouseButton, MouseDownEvent,
    Pixels, Render, Window,
    base::text::editor_host::{
        BlockNode, FlowPosition, InlineNode, LeafGeometry, Paragraph, RenderContext,
        collect_leaf_geometry,
    },
    div, fill,
    prelude::*,
    px, rgb, rgba, size,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use writer_core::Selection;

/// Custom GPUI Element wrapping `editor_host` blocks, collecting `LeafGeometry`,
/// painting caret / IME indicator, and registering `ElementInputHandler`.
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

        // Paint selection highlight & caret overlay using collected LeafGeometry.
        let (proj, sel, has_ime) = {
            let sess = self.session.read(cx);
            (sess.projection(), sess.selection, sess.ime_state.is_some())
        };
        let leaves = self.captured_leaves.borrow();

        if !sel.is_collapsed() {
            let ordered = sel.ordered_range();
            let (s_blk, s_idx) = proj.source_to_display(ordered.start);
            let (e_blk, e_idx) = proj.source_to_display(ordered.end);
            for blk_idx in s_blk..=e_blk {
                if let Some(block) = proj.blocks.get(blk_idx)
                    && let Some(geom) = leaves.get(&block.leaf_key)
                {
                    let from = if blk_idx == s_blk { s_idx } else { 0 };
                    let to = if blk_idx == e_blk {
                        e_idx
                    } else {
                        block.display_text.len()
                    };
                    let p0 = geom.position_for_index(from.min(geom.len()));
                    let p1 = geom.position_for_index(to.min(geom.len()));
                    let w = (p1.x - p0.x).max(px(6.0));
                    let rect = Bounds::new(p0, size(w, px(22.0)));
                    window.paint_quad(fill(rect, rgba(0x3b82f644)));
                }
            }
        }

        inner.paint(window, cx);

        // Paint visible caret bar at selection head.
        let (head_blk, head_idx) = proj.source_to_display(sel.head);
        if let Some(block) = proj.blocks.get(head_blk)
            && let Some(geom) = leaves.get(&block.leaf_key)
        {
            let pt = geom.position_for_index(head_idx.min(geom.len()));
            let caret_color = if has_ime {
                rgb(0xd97706)
            } else {
                rgb(0x2563eb)
            };
            let caret_rect = Bounds::new(pt, size(px(2.0), px(22.0)));
            window.paint_quad(fill(caret_rect, caret_color));
        }
    }
}

/// Top-level GPUI view hosting an `EditorSession` with keyboard & mouse wiring.
pub struct EditorView {
    pub session: Entity<EditorSession>,
    pub editor_width_px: f32,
}

impl EditorView {
    pub fn new(session: Entity<EditorSession>, editor_width_px: f32) -> Self {
        Self {
            session,
            editor_width_px,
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
            // If footnote popover is open, Esc closes & restores focus; Ctrl+Enter commits.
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
                cx.notify();
            }
        });
    }
}

impl Render for EditorView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let session_ref = self.session.read(cx);
        let focus_handle = session_ref.focus_handle.clone();
        let proj = session_ref.projection();
        let status_rev = session_ref.snapshot.rev.0;
        let status_sel = session_ref.selection;
        let ime_active = session_ref
            .ime_state
            .as_ref()
            .map(|s| s.overlay.text.clone());
        let footnote_popover = session_ref.active_footnote.clone();
        let width_px = self.editor_width_px;

        let render_ctx = RenderContext::from_app(cx);
        let mut block_nodes: Vec<BlockNode> = Vec::with_capacity(proj.blocks.len());
        for block in &proj.blocks {
            let mut p = Paragraph::default().with_leaf_key(block.leaf_key);
            if block.display_text.is_empty() {
                p.push(InlineNode::new(" "));
            } else {
                p.push(InlineNode::new(block.display_text.clone()));
            }
            block_nodes.push(BlockNode::Paragraph(p));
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

        let mut root = div()
            .id("writer-editor-root")
            .track_focus(&focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::handle_mouse_down))
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(0xfaf9f5))
            .text_color(rgb(0x1f2328))
            .p(px(28.0))
            .gap(px(16.0))
            .child(div().text_sm().text_color(rgb(0x57606a)).child(format!(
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
