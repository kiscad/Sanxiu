//! Editing cues only change paint. Keep GPUI's original leaf, including
//! all XL bytes, for selection, IME, navigation and the accessibility tree.
use super::*;

pub(super) struct EditingCue {
    block: Option<usize>,
    owner: Option<usize>,
    tint: Hsla,
}

impl EditingCue {
    pub(super) fn new(view: &EditorView, layout: &SheetLayout, window: &Window, cx: &App) -> Self {
        let session = view.session.read(cx);
        let block = layout
            .selection
            .as_ref()
            .filter(|_| !session.child_active() && session.focus_handle.is_focused(window))
            .map(|_| session.display_caret(layout.projection).0);
        let owner = block.and_then(|i| layout.projection.outline.row(i).map(|row| row.owner));
        let tint = match (view.dark_theme, view.high_contrast) {
            (false, false) => rgba(0x26775a10),
            (true, false) => rgba(0x84dab916),
            (false, true) => rgba(0x16594c21),
            (true, true) => rgba(0x99efce28),
        }
        .into();
        Self { block, owner, tint }
    }

    pub(super) fn is_current(&self, i: usize) -> bool {
        self.block == Some(i)
    }

    pub(super) fn list_tint(&self, owner: usize) -> Option<Hsla> {
        (self.owner == Some(owner)).then_some(self.tint)
    }

    pub(super) fn paragraph(&self, idx: usize, element: AnyElement) -> AnyElement {
        self.group(idx..idx + 1, element)
    }

    pub(super) fn group(&self, range: Range<usize>, element: AnyElement) -> AnyElement {
        if !self.block.is_some_and(|idx| range.contains(&idx)) {
            return element;
        }
        div()
            .relative()
            .w_full()
            .child(backdrop(self.tint, -7., 0., true, true))
            .child(element)
            .into_any_element()
    }
}

/// Absolutely positioned so that focusing the first character cannot
/// change the wrapping width or the vertical position of subsequent rows.
pub(super) fn backdrop(
    tint: Hsla,
    inset: f32,
    bottom: f32,
    first: bool,
    last: bool,
) -> gpui_kit::Div {
    div()
        .absolute()
        .left(px(inset))
        .right(px(-6.))
        .top_0()
        .bottom(px(bottom))
        .bg(tint)
        .when(first, |d| d.rounded_t(px(5.)))
        .when(last, |d| d.rounded_b(px(5.)))
}

impl EditorView {
    pub(super) fn divider(&self, idx: usize, source: AnyElement, editing: bool) -> AnyElement {
        let color = match (self.dark_theme, self.high_contrast) {
            (false, false) => 0xbccfc4,
            (true, false) => 0x465c53,
            (false, true) => 0x636d79,
            (true, true) => 0xc4ceda,
        };
        // Keep a rule even while editing, with the editable delimiter just
        // above it. No cursor jump, no replacement character in the document.
        div()
            .id(("divider", idx))
            .role(Role::Splitter)
            .debug_selector(|| format!("divider-{idx}"))
            .aria_label(self.tr("Divider", "分隔线"))
            .relative()
            .w_full()
            .child(
                div()
                    .w_full()
                    .when(!editing, |d| d.opacity(0.))
                    .child(source),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .when(editing, |d| d.bottom_0())
                    .when(!editing, |d| d.top(gpui_kit::relative(0.5)))
                    .h(px(if self.high_contrast { 2. } else { 1. }))
                    .bg(rgb(color)),
            )
            .into_any_element()
    }

    pub(super) fn contents_placeholder(
        &self,
        idx: usize,
        count: usize,
        source: AnyElement,
    ) -> AnyElement {
        let label = match (self.chinese, count) {
            (true, _) => format!("目录   ·   {count} 个标题"),
            (false, 1) => "Contents   ·   1 heading".to_string(),
            (false, _) => format!("Contents   ·   {count} headings"),
        };
        let color = crate::theme::WriterTheme::for_mode(self.dark_theme)
            .with_contrast(self.high_contrast)
            .fg_secondary;
        div()
            .id(("toc", idx))
            .debug_selector(|| format!("toc-{idx}"))
            .relative()
            .w_full()
            .role(Role::Note)
            .aria_label(label.clone())
            .child(div().opacity(0.).child(source))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .text_color(color)
                    .text_size(px((self.font_size_px - 2.).max(12.)))
                    .child(label)
                    .child(div().flex_1().h(px(1.)).bg(color).opacity(0.28)),
            )
            .into_any_element()
    }
}
