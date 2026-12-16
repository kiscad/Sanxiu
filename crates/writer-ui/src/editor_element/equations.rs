//! The input context keeps the original XL bytes. Only the shaped paragraph
//! sees a GPUI atom, so line wrapping, selection and hit testing agree.
use super::*;
use crate::projection::DisplayBlock;
use gpui_kit::{
    Image, ImageFormat,
    base::text::{
        InlineElement, InlineRenderContext, MarkdownExtensions, MarkdownNode, MarkdownParseContext,
        MarkdownPlugin, markdown_ast,
    },
};
use latex_rust::{Color, Dim, MathFont, MathStyle, SvgOptions};
use std::sync::{Arc, LazyLock};
use writer_core::{ObjectId, ObjectKind, SheetSnapshot, xl::equation_spans};

/// Computed once per revision, before filtering folded lines.
pub(super) struct Formula {
    pub(super) block: usize,
    pub(super) range: Range<usize>,
    edit: ByteOffset,
    latex: String,
    object: Option<ObjectId>,
    number: Option<usize>,
}

pub(super) fn collect(sheet: &SheetSnapshot, parsed: &ParsedDocument) -> Vec<Formula> {
    let src = sheet.text_string();
    let mut result = Vec::new();
    let mut ordinal = 0;
    let mut objects = sheet
        .objects
        .iter()
        .filter_map(|obj| match &obj.kind {
            ObjectKind::Equation { latex, is_block } => Some((obj, latex, *is_block)),
            _ => None,
        })
        .collect::<Vec<_>>();
    objects.sort_by_key(|(o, ..)| o.start);
    let mut objects = objects.into_iter().peekable();
    if !src.contains('$') && objects.peek().is_none() {
        return result;
    }
    for block in &parsed.blocks {
        let base = block.source_range.start;
        let end = block.source_range.end;
        let line = &src[base..end];
        let first = result.len();
        let body = &src[block.list.map_or(base, |r| r.body)..end];
        let display = matches!(
            block.kind,
            BlockKind::Paragraph | BlockKind::UnorderedList { .. } | BlockKind::OrderedList { .. }
        );
        let mut add = |range: Range<usize>, edit, latex: &str, object, double: bool| {
            let number = (display && double && body.trim() == &src[range.clone()]).then(|| {
                ordinal += 1;
                ordinal
            });
            result.push(Formula {
                block: block.block_index,
                range,
                edit,
                latex: latex.to_owned(),
                object,
                number,
            });
        };
        let mut anchored = Vec::new();
        while let Some((obj, latex, is_block)) = objects.next_if(|(o, ..)| o.start.0 <= end) {
            if matches!(
                block.kind,
                BlockKind::CodeBlock { .. } | BlockKind::RawSourceBlock | BlockKind::LineComment
            ) || obj.start.0 < base
                || obj.end.0 > end
                || obj.start >= obj.end
                || block.spans.iter().any(|s| {
                    matches!(
                        s.kind,
                        InlineSpanKind::InlineCode | InlineSpanKind::RawSourceInline
                    ) && s.full_range.contains(&obj.start.0)
                })
            {
                continue;
            }
            anchored.push(obj.byte_range());
            add(
                obj.byte_range(),
                obj.start,
                latex,
                Some(obj.id.clone()),
                is_block || src[obj.byte_range()].starts_with("$$"),
            );
        }
        if !matches!(block.kind, BlockKind::RawSourceBlock) {
            for span in equation_spans(line, base, &block.spans) {
                if anchored
                    .iter()
                    .any(|r| r.start < span.full_range.end && span.full_range.start < r.end)
                {
                    continue;
                }
                let double = span.content_range.start - span.full_range.start == 2;
                add(
                    span.full_range,
                    ByteOffset(span.content_range.start),
                    &src[span.content_range],
                    None,
                    double,
                );
            }
        }
        if !anchored.is_empty() {
            result[first..].sort_by_key(|f| f.range.start);
        }
    }
    result
}

impl EditorView {
    /// Replace only whole spans inside one plain-text segment (or one explicitly
    /// anchored equation). Preedit and unrelated objects are never consumed.
    pub(super) fn project_math(
        &self,
        proj: &mut DocumentProjection,
        mut formulas: &[Formula],
        selection: Option<Range<usize>>,
    ) {
        while let Some(first) = formulas.first() {
            let n = formulas.partition_point(|f| f.block == first.block);
            let (line, rest) = formulas.split_at(n);
            formulas = rest;
            let block = &mut proj.blocks[first.block];
            block.equation_number = first.number;
            let text = std::mem::take(&mut block.display_text);
            let mut remaining = line
                .iter()
                .filter(|f| {
                    f.object.is_some()
                        || !selection
                            .as_ref()
                            .is_some_and(|s| s.start < f.range.end && s.end > f.range.start)
                })
                // Unsupported or excessive TeX stays selectable, wrappable
                // source. A real object keeps its ordinary editable badge.
                .filter(|f| {
                    self.math_cache
                        .borrow_mut()
                        .lookup(
                            &f.latex,
                            f.number.is_some(),
                            self.dark_theme,
                            self.high_contrast,
                        )
                        .is_some()
                })
                .peekable();
            for mut seg in std::mem::take(&mut block.segments) {
                let start = block.display_text.len();
                let display = match &mut seg {
                    ProjectedSegment::Text {
                        source_range,
                        display_range,
                    } => {
                        let mut cursor = source_range.start;
                        let mut d = display_range.start;
                        while let Some(f) = remaining.next_if(|f| f.range.start < source_range.end)
                        {
                            if f.range.start < cursor
                                || f.range.end > source_range.end
                                || f.object.is_some()
                            {
                                continue;
                            }
                            let before = d + f.range.start - cursor;
                            push_text(block, cursor..f.range.start, &text[d..before]);
                            push_equation(block, f);
                            d = before + f.range.len();
                            cursor = f.range.end;
                        }
                        push_text(block, cursor..source_range.end, &text[d..display_range.end]);
                        continue;
                    }
                    ProjectedSegment::Object {
                        object_id,
                        display_range,
                        source_range,
                    } => {
                        while remaining
                            .next_if(|f| f.range.start < source_range.start)
                            .is_some()
                        {}
                        if let Some(f) = remaining.next_if(|f| {
                            f.range == *source_range && f.object.as_ref() == Some(object_id)
                        }) {
                            push_equation(block, f);
                            continue;
                        }
                        display_range
                    }
                    ProjectedSegment::Composition { display_range, .. } => display_range,
                    ProjectedSegment::Equation { .. } => {
                        unreachable!("project a source frame only")
                    }
                };
                block.display_text.push_str(&text[display.clone()]);
                *display = start..block.display_text.len();
                block.segments.push(seg);
            }
        }
    }
}

fn push_text(block: &mut DisplayBlock, range: Range<usize>, text: &str) {
    if range.is_empty() {
        return;
    }
    let start = block.display_text.len();
    block.display_text.push_str(text);
    block.segments.push(ProjectedSegment::Text {
        source_range: range,
        display_range: start..block.display_text.len(),
    });
}

fn push_equation(block: &mut DisplayBlock, f: &Formula) {
    let start = block.display_text.len();
    block.display_text.push('\u{fffc}');
    block.segments.push(ProjectedSegment::Equation {
        source_range: f.range.clone(),
        display_range: start..block.display_text.len(),
        latex: f.latex.clone(),
        edit: f.edit,
        object_id: f.object.clone(),
    });
}

#[derive(Clone)]
struct Typeset {
    svg: Arc<Image>,
    width_em: f32,
    height_em: f32,
    baseline_em: f32,
}

fn typeset(src: &str, display: bool, dark: bool, contrast: bool) -> Option<Typeset> {
    static FONT: LazyLock<Option<MathFont>> = LazyLock::new(|| MathFont::stix_two_math().ok());
    let font = FONT.as_ref()?;
    if src.is_empty() || src.len() > 4096 {
        return None;
    }
    let tree = latex_rust::parse(src).ok()?;
    let style = if display {
        MathStyle::Display
    } else {
        MathStyle::Text
    };
    let layout = latex_rust::layout(&tree, font, style).ok()?;
    let opt = SvgOptions {
        display,
        // GPUI decodes the SVG at 2x. Reuse it across font sizes.
        font_size_pt: Dim::from_i64(24),
        color: match (dark, contrast) {
            (true, true) => Color::rgb(255, 255, 255),
            (false, true) => Color::rgb(0, 0, 0),
            (true, false) => Color::rgb(220, 231, 246),
            (false, false) => Color::rgb(30, 49, 76),
        },
    };
    let artwork = latex_rust::render_svg_with_metrics(&layout, font, &opt).ok()?;
    let em = |d: &Dim| f32::from_bits(d.to_ieee32_bits()) / 24.;
    let w = em(&artwork.width_pt);
    let h = em(&artwork.height_pt);
    let baseline = em(&artwork.baseline_pt);
    // Bound decoded image memory, even for extremely large TeX dimensions.
    if !(w > 0. && w <= 60. && h > 0. && h <= 24. && w * h <= 180. && baseline.is_finite()) {
        return None;
    }
    Some(Typeset {
        svg: Arc::new(Image::from_bytes(
            ImageFormat::Svg,
            artwork.svg.into_bytes(),
        )),
        width_em: w,
        height_em: h,
        baseline_em: baseline.clamp(0., h),
    })
}

struct MathPlugin;
const PLUGIN: &str = "writer-equation";

pub(super) fn extensions() -> Arc<MarkdownExtensions> {
    static EXTENSIONS: LazyLock<Arc<MarkdownExtensions>> =
        LazyLock::new(|| Arc::new(MarkdownExtensions::default().plugin(MathPlugin)));
    EXTENSIONS.clone()
}

struct Artwork {
    typeset: Typeset,
    display: bool,
    id: usize,
    max_width: f32,
}

impl MarkdownPlugin for MathPlugin {
    fn name(&self) -> &str {
        PLUGIN
    }
    fn parse(&self, _: &markdown_ast::Node, _: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
        None // XL already supplied the exact source range.
    }
    fn render_inline(
        &self,
        node: &MarkdownNode,
        context: &InlineRenderContext,
        _: &mut Window,
        _: &mut App,
    ) -> Option<InlineElement> {
        let art = node.data::<Artwork>()?;
        let t = &art.typeset;
        let size = f32::from(context.font_size()) * if art.display { 1.4 } else { 1.12 };
        let em = size.min(art.max_width / t.width_em);
        // GPUI rounds measured heights to physical pixels. A formula
        // with no descenders (e.g. b=4) can otherwise end up with its
        // fractional baseline just below the box and lose the SVG.
        let height = px((em * t.height_em).ceil());
        let baseline = px((em * t.baseline_em).min(f32::from(height) - 0.5).max(0.));
        let width = px(em * t.width_em);
        let elem = div()
            .id(("equation", art.id))
            .debug_selector(|| format!("equation-{}", art.id))
            .cursor_pointer()
            .px(px(2.))
            .h(height)
            .child(img(t.svg.clone()).w(width).h(height));
        Some(InlineElement::new(elem).with_baseline(baseline))
    }
}

type FormulaMap = HashMap<(bool, bool, bool), HashMap<String, Option<Typeset>>>;

/// Keep the current frame and reuse matching entries from the preceding
/// frame. GPUI keys decoded images by content, including across split panes.
#[derive(Default)]
pub(super) struct Cache {
    items: FormulaMap,
    previous: FormulaMap,
    assets: HashMap<u64, Arc<Image>>,
    bytes: usize,
    count: usize,
}

impl Cache {
    pub(super) fn begin(&mut self) {
        self.previous = std::mem::take(&mut self.items);
        self.bytes = 0;
        self.count = 0;
    }

    pub(super) fn finish(&mut self, cx: &mut App) {
        self.previous.clear();
        let mut old = std::mem::take(&mut self.assets);
        for t in self.items.values().flat_map(|v| v.values()).flatten() {
            let id = t.svg.id();
            self.assets.entry(id).or_insert_with(|| {
                old.remove(&id).unwrap_or_else(|| {
                    t.svg.claim_asset(cx);
                    t.svg.clone()
                })
            });
        }
        for image in old.into_values() {
            image.release_asset(cx);
        }
    }

    fn lookup(&mut self, latex: &str, display: bool, dark: bool, high: bool) -> Option<Typeset> {
        if latex.len() > 4096 {
            return None;
        }
        let key = (display, dark, high);
        if let Some(t) = self.items.get(&key).and_then(|items| items.get(latex)) {
            return t.clone();
        }
        // Never evict an atom between projection and paint. Extremely
        // large sheets keep editable source for any excess expressions.
        if self.count >= 4096 || self.bytes >= 32 * 1024 * 1024 {
            return None;
        }
        let t = self
            .previous
            .get_mut(&key)
            .and_then(|v| v.remove(latex))
            .unwrap_or_else(|| typeset(latex, display, dark, high));
        self.bytes += t.as_ref().map_or(0, |t| t.svg.bytes.len()) + latex.len();
        self.count += 1;
        self.items
            .entry(key)
            .or_default()
            .insert(latex.into(), t.clone());
        t
    }
}

impl EditorView {
    pub(super) fn math_paragraph(
        &self,
        block: &DisplayBlock,
        spacing: &super::Tracking,
        marks: Vec<(Range<usize>, TextMark)>,
        width: f32,
    ) -> Paragraph {
        let mut p = Paragraph::default().with_leaf_key(block.leaf_key);
        if block.display_text.is_empty() {
            p.push(InlineNode::new(" "));
            return p;
        }
        let text = spacing.shape(&block.display_text);
        if !block
            .segments
            .iter()
            .any(|s| matches!(s, ProjectedSegment::Equation { .. }))
        {
            p.push(InlineNode::new(text).marks(marks));
            return p;
        }
        let mut cursor = 0;
        let push = |p: &mut Paragraph, range: Range<usize>| {
            if range.is_empty() {
                return;
            }
            let local = marks
                .iter()
                .filter_map(|(r, m)| {
                    let a = r.start.max(range.start);
                    let b = r.end.min(range.end);
                    (a < b).then(|| ((a - range.start)..(b - range.start), m.clone()))
                })
                .collect();
            p.push(InlineNode::new(text[range].to_owned()).marks(local));
        };
        let display = block.equation_number.is_some();
        for seg in &block.segments {
            let ProjectedSegment::Equation {
                latex,
                display_range,
                source_range,
                edit,
                ..
            } = seg
            else {
                continue;
            };
            let mut display_range = display_range.clone();
            spacing.adjust(&mut display_range);
            push(&mut p, cursor..display_range.start);
            cursor = display_range.end;
            let t = self.math_cache.borrow_mut().lookup(
                latex,
                display,
                self.dark_theme,
                self.high_contrast,
            );
            let data = t.map(|typeset| Artwork {
                typeset,
                display,
                id: source_range.start,
                max_width: width,
            });
            let delim = "$".repeat(edit.0 - source_range.start);
            let fallback = format!("{delim}{latex}{delim}");
            let node = match data {
                Some(art) => MarkdownNode::new(PLUGIN, art),
                None => MarkdownNode::new(PLUGIN, ()),
            };
            p.push(InlineNode::custom(
                node.text(fallback).accessibility_label(latex.clone()),
            ));
        }
        push(&mut p, cursor..text.len());
        p
    }

    /// Equal side margins center the equation. A list's text column already
    /// has a left indent, but its right edge is the same as prose.
    pub(super) fn number_equation(&self, block: &DisplayBlock, elem: AnyElement) -> AnyElement {
        let Some(n) = block.equation_number else {
            return elem;
        };
        let idx = block.block_index;
        let gutter = px(26. + n.to_string().len() as f32 * 8.);
        let preview = block
            .segments
            .iter()
            .any(|s| matches!(s, ProjectedSegment::Equation { .. }));
        let ink = match (self.dark_theme, self.high_contrast) {
            (true, true) => 0xeaeaea,
            (false, true) => 0x383838,
            (true, false) => 0xa8b6ca,
            (false, false) => 0x64748b,
        };
        div()
            .id(("equation-row", idx))
            .w_full()
            .flex()
            .items_center()
            .py(px(3.))
            .when(preview, |el| el.pl(gutter))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .when(preview, |el| el.text_center())
                    .child(elem),
            )
            .child(
                div()
                    .id(("equation-number", n))
                    .debug_selector(|| format!("equation-number-{n}"))
                    .w(gutter)
                    .flex_shrink_0()
                    .text_right()
                    .text_size(px((self.font_size_px * 0.84).max(12.)))
                    .text_color(rgb(ink))
                    .child(format!("({n})")),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use writer_core::{GroupId, SheetId};

    #[test]
    fn greek_scripts_have_their_own_glyphs_above_the_base() {
        let base = typeset(r"\sigma", true, false, false).unwrap();
        let script = typeset(r"\sigma^\theta", true, false, false).unwrap();
        assert!(script.width_em > base.width_em);
        assert!(script.baseline_em > base.baseline_em);
        assert!(String::from_utf8_lossy(&script.svg.bytes).contains("<path"));
        assert_eq!(crate::preview::render_latex_unicode(r"\sigma^\theta"), "σᶿ");
    }

    #[test]
    fn inline_equations_separated_by_chinese_punctuation() {
        let src = "    - 代入 $a=3$、$b=4$，得到 **答案** $c=5$。";
        let sheet = SheetSnapshot::new(SheetId("s".into()), GroupId("g".into()), src);
        let formulas = collect(&sheet, &parse_xl(&sheet));
        assert_eq!(
            formulas
                .iter()
                .map(|f| f.latex.as_str())
                .collect::<Vec<_>>(),
            ["a=3", "b=4", "c=5"]
        );
        for f in formulas {
            assert!(
                typeset(&f.latex, false, false, false).is_some(),
                "{}",
                f.latex
            );
        }
    }
}
