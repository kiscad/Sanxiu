//! GPUI's editor_host shapes a paragraph internally and exposes only the
//! finished geometry. Add the advance before shaping, including for wrapping,
//! and translate its private byte offsets at the boundary of that API.
//! DocumentProjection, the IME and accessibility always use unmodified text.
use super::equations::Formula;
use crate::projection::{DisplayBlock, ProjectedSegment};
use gpui_kit::{
    App, Bounds, FontFallbacks, Global, Pixels, Point, TextRun, Window,
    base::text::editor_host::LeafGeometry, px,
};
use std::{cell::RefCell, collections::HashMap, ops::Range, rc::Rc};
use writer_core::{BlockKind, InlineSpanKind, ParsedBlock};

// Our auxiliary face supplies one private blank advance, 40/1000 em.
// GPUI's Linux font loader requires an 'm' metric to register an explicit
// fallback. Its ASCII fast path always uses the primary font for a real 'm'.
// Without this metric, each gap would trigger a system-wide font search.
const GAP: char = '\u{10fffd}';
const FONT: &str = "Sanxiu Tracking";
struct Installed(bool);
impl Global for Installed {}

type FallbacksCacheKey = (String, Vec<String>, u32);

thread_local! {
    /// Small cache of verified tracking fallback chains keyed by
    /// `(primary_family, incoming_fallbacks, scale_factor_bits)` to avoid
    /// re-resolving fonts and shaping `GAP` on every `render_sheet()` call.
    static FALLBACKS_CACHE: RefCell<HashMap<FallbacksCacheKey, FontFallbacks>> =
        RefCell::new(HashMap::new());
}

pub(super) fn fallbacks(
    window: &Window,
    cx: &mut App,
    mut font: gpui_kit::Font,
) -> Option<FontFallbacks> {
    if cx.try_global::<Installed>().is_none() {
        let bytes = include_bytes!("SanxiuTracking.ttf").as_slice();
        let fonts = cx.text_system();
        let installed = fonts.add_fonts(vec![bytes.into()]).is_ok()
            && fonts
                .get_font_for_id(fonts.resolve_font(&gpui_kit::font(FONT)))
                .is_some_and(|f| f.family == FONT);
        cx.set_global(Installed(installed));
    }
    if !cx.global::<Installed>().0 {
        return None;
    }

    let existing_fallbacks = font
        .fallbacks
        .as_ref()
        .map_or_else(Vec::new, |f| f.fallback_list().to_vec());
    let cache_key = (
        font.family.to_string(),
        existing_fallbacks.clone(),
        window.scale_factor().to_bits(),
    );
    if let Some(cached) = FALLBACKS_CACHE.with(|c| c.borrow().get(&cache_key).cloned()) {
        return Some(cached);
    }

    let mut families = existing_fallbacks;
    families.push(FONT.into());
    let fallbacks = FontFallbacks::from_fonts(families);
    font.fallbacks = Some(fallbacks.clone());

    // A missing primary font can discard the whole fallback chain until
    // user-installed fonts have finished loading in the background.
    let fonts = cx.text_system();
    if fonts
        .get_font_for_id(fonts.resolve_font(&font))
        .is_none_or(|face| face.fallbacks != font.fallbacks)
    {
        return None;
    }

    // Some text backends ignore fallback lists, or a primary face might
    // already map this private character. Never show tofu or a wide space.
    let probe = window.text_system().shape_line(
        GAP.to_string().into(),
        px(100.),
        &[TextRun {
            len: GAP.len_utf8(),
            font,
            ..Default::default()
        }],
        None,
    );
    let verified = ((probe.width() - px(4.)).abs() < px(0.05)).then_some(fallbacks);
    if let Some(ref resolved) = verified {
        FALLBACKS_CACHE.with(|c| {
            let mut map = c.borrow_mut();
            if map.len() >= 16 {
                map.clear();
            }
            map.insert(cache_key, resolved.clone());
        });
    }
    verified
}

fn han(c: char) -> bool {
    matches!(c as u32, 0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xf900..=0xfaff
        | 0x20000..=0x2ee5f | 0x2f800..=0x2fa1f | 0x30000..=0x3347f)
}

struct Gap {
    display: usize,
    shaped: usize,
}

#[derive(Clone, Default)]
pub(super) struct Tracking(Rc<[Gap]>);

impl Tracking {
    pub(super) fn for_block(
        block: &DisplayBlock,
        parsed: &ParsedBlock,
        formulas: &[Formula],
    ) -> Self {
        if block.display_text.is_ascii()
            || matches!(
                parsed.kind,
                BlockKind::CodeBlock { .. }
                    | BlockKind::RawSourceBlock
                    | BlockKind::Divider
                    | BlockKind::LineComment
            )
        {
            return Self::default();
        }
        // Use the cached source formula ranges, including active formulas
        // and nested math when previews are turned off.
        let first = formulas.partition_point(|f| f.block < block.block_index);
        let mut excluded = formulas[first..]
            .iter()
            .take_while(|f| f.block == block.block_index)
            .map(|f| &f.range)
            .chain(
                parsed
                    .spans
                    .iter()
                    .filter(|s| {
                        matches!(
                            s.kind,
                            InlineSpanKind::InlineCode | InlineSpanKind::RawSourceInline
                        )
                    })
                    .map(|s| &s.full_range),
            )
            .collect::<Vec<_>>();
        excluded.sort_unstable_by_key(|r| r.start);
        let mut excluded = excluded.into_iter().peekable();
        let mut gaps = Vec::new();
        for segment in &block.segments {
            let ProjectedSegment::Text {
                source_range,
                display_range,
            } = segment
            else {
                continue;
            };
            let mut previous_han = false;
            for (index, c) in block.display_text[display_range.clone()].char_indices() {
                let source = source_range.start + index;
                while excluded.next_if(|r| r.end <= source).is_some() {}
                let current_han = han(c) && excluded.peek().is_none_or(|r| !r.contains(&source));
                // Only adjacent ideographs. Never insert next to punctuation,
                // Latin text, combining marks, object badges or preedit text.
                if current_han && previous_han {
                    let display = display_range.start + index;
                    gaps.push(Gap {
                        display,
                        shaped: display + gaps.len() * GAP.len_utf8(),
                    });
                }
                previous_han = current_han;
            }
        }
        Self(gaps.into())
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn shape(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.len() + self.0.len() * GAP.len_utf8());
        let mut start = 0;
        for gap in self.0.iter() {
            out.push_str(&text[start..gap.display]);
            out.push(GAP);
            start = gap.display;
        }
        out.push_str(&text[start..]);
        out
    }

    fn to_shaped(&self, byte: usize) -> usize {
        byte + self.0.partition_point(|g| g.display <= byte) * GAP.len_utf8()
    }

    fn to_display(&self, byte: usize) -> usize {
        let n = self
            .0
            .partition_point(|g| g.shaped + GAP.len_utf8() <= byte);
        if let Some(gap) = self.0.get(n)
            && byte >= gap.shaped
        {
            return gap.display;
        }
        byte - n * GAP.len_utf8()
    }

    pub(super) fn adjust(&self, range: &mut Range<usize>) {
        *range = self.to_shaped(range.start)..self.to_shaped(range.end);
    }
}

/// GPUI leaf geometry indexed by the same UTF-8 bytes as DisplayBlock.
#[derive(Clone)]
pub struct TextGeometry {
    inner: LeafGeometry,
    tracking: Tracking,
}

impl TextGeometry {
    pub(super) fn new(inner: LeafGeometry, tracking: Option<Tracking>) -> Self {
        Self {
            inner,
            tracking: tracking.unwrap_or_default(),
        }
    }

    pub fn len(&self) -> usize {
        self.tracking.to_display(self.inner.len())
    }

    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    pub fn bounds(&self) -> Bounds<Pixels> {
        self.inner.bounds()
    }

    pub fn line_height(&self) -> Pixels {
        self.inner.line_height()
    }

    pub fn caret_height(&self) -> Pixels {
        self.inner.caret_height()
    }

    pub fn position_for_index(&self, index: usize) -> Point<Pixels> {
        self.inner
            .position_for_index(self.tracking.to_shaped(index.min(self.len())))
    }

    pub fn index_for_position(&self, at: Point<Pixels>) -> usize {
        self.tracking.to_display(self.inner.index_for_position(at))
    }

    pub fn atom_at(&self, at: Point<Pixels>) -> Option<Range<usize>> {
        let r = self.inner.atom_at(at)?;
        Some(self.tracking.to_display(r.start)..self.tracking.to_display(r.end))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projection::{DocumentProjection, PreeditOverlay};
    use writer_core::{GroupId, SheetId, SheetSnapshot, parse_xl};

    #[test]
    fn only_prose_pairs_receive_an_advance_and_both_sides_share_one_caret() {
        let source = "汉字，𠀀学。ABC 甲（乙）丙\u{e0100}丁 **思考** `代码` ~原文~ $变量$ **$公式$**\n~~~原文\n```\n代码\n```\n输入测试";
        let snap = SheetSnapshot::new(SheetId("gap".into()), GroupId("g".into()), source);
        let parsed = parse_xl(&snap);
        let formulas = super::super::equations::collect(&snap, &parsed);
        let insert = source.find("测试").unwrap();
        let projection = DocumentProjection::build(
            &snap,
            Some(&PreeditOverlay {
                replace_source_range: insert..insert,
                text: "拼音".into(),
                selected_utf16_in_preedit: 2..2,
            }),
        );
        for (block, parsed) in projection.blocks.iter().zip(&parsed.blocks) {
            let map = Tracking::for_block(block, parsed, &formulas);
            let displayed = &block.display_text;
            let shaped = map.shape(displayed);
            let expected = match block.block_index {
                0 => format!(
                    "汉{GAP}字，𠀀{GAP}学。ABC 甲（乙）丙\u{e0100}丁 **思{GAP}考** `代码` ~原文~ $变量$ **$公式$**"
                ),
                5 => format!("输{GAP}入拼音测{GAP}试"),
                _ => displayed.clone(),
            };
            assert_eq!(shaped, expected);
            for i in displayed
                .char_indices()
                .map(|(i, _)| i)
                .chain([displayed.len()])
            {
                let position = map.to_shaped(i);
                assert!(shaped.is_char_boundary(position));
                assert_eq!(map.to_display(position), i);
            }
            for gap in map.0.iter() {
                for byte in gap.shaped..=gap.shaped + GAP.len_utf8() {
                    assert_eq!(map.to_display(byte), gap.display);
                }
            }
        }
        assert_eq!(snap.text_string(), source);
        assert!(!projection.ime_text(source).contains(GAP));
    }
}
