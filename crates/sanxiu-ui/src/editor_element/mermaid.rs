//! A preview is a view of a closed XL fence, never an object in the sheet.
use super::*;
use crate::theme::WriterTheme;
use gpui_kit::{
    FocusHandle, ScrollHandle, anchored, component::scroll::ScrollbarAxis, deferred, point,
};
use std::sync::Arc;

mod render;
use render::{Diagram, Failure};

const MAX_DIAGRAMS: usize = 32;
const MAX_TEXTURE_BYTES: usize = 48 * 1024 * 1024;
const MAX_WORKERS: usize = 2;

impl Failure {
    pub(super) fn message(self, chinese: bool) -> &'static str {
        match (self, chinese) {
            (Self::Invalid, true) => "Mermaid · 请检查语法或图表类型",
            (Self::Invalid, false) => "Mermaid · Check the syntax or diagram type",
            (Self::TooLarge, true) => "Mermaid · 超出预览限制，显示源码",
            (Self::TooLarge, false) => "Mermaid · Preview limit reached, showing source",
        }
    }
}

#[derive(Clone, Eq, PartialEq, Hash)]
struct Key {
    source: Arc<str>,
    dark: bool,
    high: bool,
}

#[derive(Default)]
struct Entry {
    used: bool,
    pending: bool,
    result: Option<Result<Diagram, Failure>>,
}

#[derive(Default)]
pub(super) struct Cache {
    entries: HashMap<Key, Entry>,
    running: usize,
}

impl Cache {
    pub(super) fn finish(&mut self, cx: &mut App) {
        self.entries.retain(|_, entry| {
            if std::mem::take(&mut entry.used) {
                return true;
            }
            if let Some(Ok(diagram)) = entry.result.take() {
                cx.drop_image(diagram.image, None);
            }
            false
        });
    }

    fn lookup(
        &mut self,
        key: Key,
        cx: &mut Context<EditorView>,
    ) -> Option<Result<Diagram, Failure>> {
        if self.entries.len() >= MAX_DIAGRAMS && !self.entries.contains_key(&key) {
            return Some(Err(Failure::TooLarge));
        }
        let entry = self.entries.entry(key.clone()).or_default();
        entry.used = true;
        if entry.result.is_none() && !entry.pending && self.running < MAX_WORKERS {
            entry.pending = true;
            self.running += 1;
            let work = key.clone();
            let task = cx
                .background_spawn(async move { render::draw(&work.source, work.dark, work.high) });
            cx.spawn(async move |view, cx| {
                let result = task.await;
                let _ = view.update(cx, |view, cx| {
                    let cache = view.diagrams.get_mut();
                    cache.running -= 1;
                    let bytes = cache
                        .entries
                        .values()
                        .filter_map(|v| v.result.as_ref()?.as_ref().ok())
                        .chain(result.as_ref().ok())
                        .map(|d| d.image.as_bytes(0).map_or(0, <[u8]>::len))
                        .sum::<usize>();
                    if let Some(entry) = cache.entries.get_mut(&key)
                        && entry.pending
                    {
                        entry.pending = false;
                        entry.result = Some(if bytes > MAX_TEXTURE_BYTES {
                            Err(Failure::TooLarge)
                        } else {
                            result
                        });
                        // Keep the line being edited in place when the image above it arrives.
                        if !view.dragging_selection {
                            let s = view.session.read(cx);
                            let proj = s.projection();
                            let (i, byte) = s.display_caret(&proj);
                            if let Some(leaf) = s.hit_map.leaves.get(&proj.blocks[i].leaf_key) {
                                let y = leaf.position_for_index(byte.min(leaf.len())).y;
                                let bounds = view.scroll.bounds();
                                if y >= bounds.top() && y < bounds.bottom() {
                                    view.click_anchor.borrow_mut().get_or_insert(y);
                                    view.stream_changed = true;
                                }
                            }
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        entry.result.clone()
    }
}

pub(super) struct Viewer {
    diagram: Diagram,
    focus: FocusHandle,
    previous: Option<FocusHandle>,
    scroll: ScrollHandle,
    zoom: Option<f32>,
}

#[derive(Clone)]
pub(super) struct Fence {
    pub start: usize,
    pub at: ByteOffset,
    pub sheet: SheetId,
    pub rev: Revision,
    pub above: Option<bool>,
    pub available: f32,
}

impl Fence {
    fn edit(&self, session: &Entity<EditorSession>, window: &mut Window, cx: &mut App) {
        session.update(cx, |s, cx| {
            if s.snapshot.id != self.sheet
                || s.snapshot.rev != self.rev
                || s.child_active()
                || s.ime_state.is_some()
            {
                return;
            }
            window.focus(&s.focus_handle.clone(), cx);
            s.set_selection(Selection::caret(self.at));
            cx.notify();
        });
    }
}

impl EditorView {
    pub(super) fn diagram(
        &self,
        proj: &DocumentProjection,
        body: Range<usize>,
        cx: &mut Context<Self>,
    ) -> Option<Result<Diagram, Failure>> {
        let lines = &proj.blocks[body];
        if lines.len() > render::MAX_LINES
            || lines
                .iter()
                .map(|b| b.display_text.len() + 1)
                .sum::<usize>()
                > render::MAX_BYTES
        {
            return Some(Err(Failure::TooLarge));
        }
        let source = lines
            .iter()
            .map(|b| b.display_text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        self.diagrams.borrow_mut().lookup(
            Key {
                source: source.into(),
                dark: self.dark_theme,
                high: self.high_contrast,
            },
            cx,
        )
    }

    pub(super) fn diagram_button(
        &self,
        start: usize,
        diagram: Diagram,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = WriterTheme::for_mode(self.dark_theme).with_contrast(self.high_contrast);
        let label = self.tr("Expand", "放大");
        div()
            .id(("mermaid-expand", start))
            .debug_selector(|| format!("mermaid-expand-{start}"))
            .role(Role::Button)
            .aria_label(self.tr("Expand Mermaid diagram", "放大查看 Mermaid 图表"))
            .block_mouse_except_scroll()
            .cursor_pointer()
            .flex_shrink_0()
            .rounded(px(4.))
            .px(px(6.))
            .text_size(px(12.))
            .line_height(px(21.))
            .text_color(theme.accent)
            .hover(move |d| d.bg(theme.bg_button_hover))
            .on_editor_action(cx.listener(move |this, _, w, cx| {
                cx.stop_propagation();
                let session = this.session.read(cx);
                if session.ime_state.is_some() || session.child_active() {
                    return;
                }
                let focus = cx.focus_handle();
                let previous = w.focused(cx);
                w.focus(&focus, cx);
                this.viewer = Some(Viewer {
                    diagram: diagram.clone(),
                    focus,
                    previous,
                    scroll: ScrollHandle::new(),
                    zoom: None,
                });
                cx.notify();
            }))
            .child(format!("{label} ↗"))
    }

    pub(super) fn diagram_card(
        &self,
        target: Fence,
        diagram: Diagram,
        anchor: impl IntoElement,
        window: &Window,
        cx: &Context<Self>,
    ) -> gpui_kit::Div {
        let theme = WriterTheme::for_mode(self.dark_theme).with_contrast(self.high_contrast);
        let viewport = self.scroll.bounds().size.height;
        let viewport = if viewport > px(0.) {
            viewport
        } else {
            window.viewport_size().height
        };
        let limit = f32::from(viewport);
        let height = (limit * 0.70).min(limit - 180.).clamp(48., 620.);
        let pane = self.scroll.bounds().size.width;
        let start = target.start;
        let ratio = diagram.width / diagram.height;
        let width = (diagram.width * (self.font_size_px / 16.5).clamp(0.9, 1.25))
            .min(height * ratio)
            .min(target.available);
        let button = self.diagram_button(start, diagram.clone(), cx);
        let edit = self.tr("Edit Mermaid source", "编辑 Mermaid 源码");
        let preview = div()
            .id(("mermaid", start))
            .debug_selector(|| format!("mermaid-{start}"))
            .role(Role::Button)
            .aria_label(edit)
            .cursor_pointer()
            .block_mouse_except_scroll()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .items_center()
            .relative()
            .on_editor_action(cx.listener(move |this, _, w, cx| {
                cx.stop_propagation();
                let session = this.session.clone();
                let s = session.read(cx);
                if s.child_active() || s.ime_state.is_some() {
                    return;
                }
                if let Some(above) = target.above {
                    let Some(activate) = this.on_activate_sheet.clone() else {
                        return;
                    };
                    let generation = s.focus_generation;
                    let target = target.clone();
                    w.defer(cx, move |w, cx| {
                        if session.read(cx).focus_generation == generation {
                            activate(target.sheet.clone(), above, w, cx);
                            target.edit(&session, w, cx);
                        }
                    });
                } else {
                    target.edit(&session, w, cx);
                }
            }))
            .child(anchor)
            .child(
                img(diagram.image)
                    .w(px(width))
                    .max_w_full()
                    .h(px((width / ratio).round().max(1.)))
                    .object_fit(ObjectFit::Contain),
            );
        div()
            .debug_selector(|| format!("mermaid-card-{start}"))
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .rounded(px(7.))
            .border_1()
            .border_color(theme.hairline)
            .bg(theme.bg_editor)
            .px(px(7.))
            .pb(px(5.))
            .pt(px(3.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .w_full()
                    .child(
                        div()
                            .text_size(px(11.))
                            .line_height(px(21.))
                            .text_color(theme.fg_muted)
                            .truncate()
                            .child("Mermaid"),
                    )
                    .child(button),
            )
            .child(preview)
            .on_children_prepainted({
                let scroll = self.scroll.clone();
                move |_, w, _| {
                    let size = scroll.bounds().size;
                    if size.height != viewport || size.width != pane {
                        w.on_next_frame(|w, _| w.refresh());
                    }
                }
            })
    }

    fn viewer_action(&mut self, key: &str, scale: f32, w: &mut Window, cx: &mut Context<Self>) {
        let Some(viewer) = &mut self.viewer else {
            return;
        };
        match key {
            "escape" => {
                if let Some(focus) = viewer.previous.clone() {
                    w.focus(&focus, cx);
                }
                self.viewer = None;
            }
            "0" => {
                viewer.zoom = None;
                viewer.scroll.set_offset(Default::default());
            }
            "=" | "+" | "-" => {
                let zoom = (scale * if key == "-" { 0.8 } else { 1.25 }).clamp(0.05, 4.);
                viewer.zoom = Some(zoom);
                let half = viewer.scroll.bounds().size.map(|p| p * 0.5);
                let old = viewer.scroll.offset();
                let axis = |offset: Pixels, center: Pixels, natural: f32| {
                    let start = (center - px(natural * scale / 2.)).max(px(0.));
                    (center - (center - start - offset) * (zoom / scale)).min(px(0.))
                };
                viewer.scroll.set_offset(point(
                    axis(old.x, half.width, viewer.diagram.width),
                    axis(old.y, half.height, viewer.diagram.height),
                ));
            }
            _ => return,
        }
        cx.notify();
    }

    pub(super) fn diagram_viewer(&self, w: &Window, cx: &Context<Self>) -> Option<AnyElement> {
        let viewer = self.viewer.as_ref()?;
        let theme = WriterTheme::for_mode(self.dark_theme).with_contrast(self.high_contrast);
        let viewport = w.viewport_size();
        let diagram = &viewer.diagram;
        let width = (f32::from(viewport.width) - 40.).max(1.);
        let height = (f32::from(viewport.height) - 84.).max(1.);
        let fit = (width / diagram.width).min(height / diagram.height).min(2.);
        let scale = viewer.zoom.unwrap_or(fit);
        let button = |key: &'static str, text: &'static str, label: &'static str| {
            div()
                .id(key)
                .role(Role::Button)
                .aria_label(label)
                .px(px(10.))
                .py(px(4.))
                .text_sm()
                .rounded(px(5.))
                .cursor_pointer()
                .hover(move |d| d.bg(theme.bg_button_hover))
                .on_editor_action(cx.listener(move |this, _, w, cx| {
                    cx.stop_propagation();
                    this.viewer_action(key, scale, w, cx);
                }))
                .child(text)
        };
        let toolbar = div()
            .flex()
            .items_center()
            .justify_center()
            .h(px(44.))
            .gap(px(6.))
            .flex_shrink_0()
            .border_b_1()
            .border_color(theme.hairline)
            .child(button("-", "−", self.tr("Zoom out", "缩小")))
            .child(
                div()
                    .w(px(54.))
                    .text_center()
                    .text_sm()
                    .child(format!("{:.0}%", scale * 100.)),
            )
            .child(button("+", "+", self.tr("Zoom in", "放大")))
            .child(button(
                "0",
                self.tr("Fit", "适应窗口"),
                self.tr("Fit diagram", "适应窗口"),
            ))
            .child(button(
                "escape",
                self.tr("Close", "关闭"),
                self.tr("Close diagram", "关闭图表"),
            ));
        let scroll = div()
            .id("mermaid-scroll")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_scroll()
            .track_scroll(&viewer.scroll)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .w(px((diagram.width * scale).max(width) + 40.))
                    .h(px((diagram.height * scale).max(height) + 40.))
                    .child(
                        img(diagram.image.clone())
                            .debug_selector(|| "mermaid-zoomed".into())
                            .w(px(diagram.width * scale))
                            .h(px(diagram.height * scale))
                            .flex_shrink_0(),
                    ),
            );
        let panel = div()
            .id("mermaid-viewer")
            .debug_selector(|| "mermaid-viewer".into())
            .role(Role::Dialog)
            .aria_label(self.tr("Mermaid diagram", "Mermaid 图表"))
            .absolute()
            .top_0()
            .left_0()
            .w(viewport.width)
            .h(viewport.height)
            .track_focus(&viewer.focus)
            .occlude()
            .bg(theme.bg_editor)
            .text_color(theme.fg_primary)
            .flex()
            .flex_col()
            .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
            .on_key_down(cx.listener(move |this, ev: &KeyDownEvent, w, cx| {
                cx.stop_propagation();
                this.viewer_action(&ev.keystroke.key, scale, w, cx);
            }))
            .child(toolbar)
            .child(scroll.scrollbar(&viewer.scroll, ScrollbarAxis::Both));
        Some(
            deferred(anchored().position(point(px(0.), px(0.))).child(panel))
                .with_priority(10)
                .into_any_element(),
        )
    }
}
