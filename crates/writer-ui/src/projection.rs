use std::ops::Range;
use writer_core::{ByteOffset, InlineObject, ObjectId, ObjectKind, ParsedDocument, SheetSnapshot};

/// One visual paragraph projected from a `SheetSnapshot`.
#[derive(Debug, Clone)]
pub struct DisplayBlock {
    /// Stable leaf key for `editor_host` (`Paragraph::with_leaf_key`).
    pub leaf_key: u64,
    /// Paragraph index (0-based).
    pub block_index: usize,
    /// Half-open source byte range of this paragraph (excluding trailing `\n`).
    pub source_range: Range<usize>,
    /// Visible UTF-8 string passed into `editor_host::Paragraph`.
    pub display_text: String,
    /// Segments mapping source bytes <-> display bytes inside this paragraph.
    pub segments: Vec<ProjectedSegment>,
    /// One-based ordinal in source order, including folded equations.
    pub(crate) equation_number: Option<usize>,
}

impl DisplayBlock {
    pub(crate) fn push_text(&mut self, range: Range<usize>, text: &str) {
        if range.is_empty() {
            return;
        }
        let start = self.display_text.len();
        self.display_text.push_str(text);
        self.segments.push(ProjectedSegment::Text {
            source_range: range,
            display_range: start..self.display_text.len(),
        });
    }

    pub(crate) fn equation_at(&self, byte: usize) -> Option<(ByteOffset, Option<ObjectId>)> {
        self.segments.iter().find_map(|s| match s {
            ProjectedSegment::Equation {
                display_range,
                edit,
                object_id,
                ..
            } if display_range.contains(&byte) => Some((*edit, object_id.clone())),
            _ => None,
        })
    }
}

#[derive(Debug, Clone)]
pub enum ProjectedSegment {
    /// Ordinary text (1:1 byte correspondence). Literal U+FFFC lives here and is NEVER treated as an object.
    Text {
        source_range: Range<usize>,
        display_range: Range<usize>,
    },
    /// A Markdown link delimiter or destination occupies no visual space.
    /// Its visible label remains ordinary text, including any inline formula.
    LinkMarkup {
        opening: bool,
        source_range: Range<usize>,
        display_range: Range<usize>,
    },
    /// Atomic inline object (e.g. `(fn)` -> `〔脚注〕`). Cursor cannot enter its interior.
    Object {
        object_id: ObjectId,
        is_link: bool,
        source_range: Range<usize>,
        display_range: Range<usize>,
    },
    /// A typeset formula occupies one GPUI atom, but its XL spelling stays
    /// intact in the UTF-16 input context and on the clipboard.
    Equation {
        source_range: Range<usize>,
        display_range: Range<usize>,
        edit: ByteOffset,
        object_id: Option<ObjectId>,
        latex: String,
    },
    /// Temporary IME preedit composition overlay (exists only in display, not in `SheetSnapshot`).
    Composition {
        source_anchor: usize,
        display_range: Range<usize>,
    },
}

impl ProjectedSegment {
    fn source_start(&self) -> usize {
        match self {
            ProjectedSegment::Text { source_range, .. }
            | ProjectedSegment::LinkMarkup { source_range, .. }
            | ProjectedSegment::Object { source_range, .. }
            | ProjectedSegment::Equation { source_range, .. } => source_range.start,
            ProjectedSegment::Composition { source_anchor, .. } => *source_anchor,
        }
    }
}

/// Optional active IME preedit composition rendered inline without mutating `SheetSnapshot`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreeditOverlay {
    /// Source byte range that will be replaced when composition commits.
    pub replace_source_range: Range<usize>,
    /// Current preedit text (e.g. "nihao").
    pub text: String,
    /// UTF-16 selection range relative to `text`.
    pub selected_utf16_in_preedit: Range<usize>,
}

/// Complete display projection of a `SheetSnapshot` (+ optional IME preedit).
#[derive(Debug, Clone)]
pub struct DocumentProjection {
    pub blocks: Vec<DisplayBlock>,
    pub(crate) outline: crate::outline::Outline,
    /// Total UTF-8 byte length of the source document.
    pub total_source_bytes: usize,
}

impl DocumentProjection {
    pub fn build(snapshot: &SheetSnapshot, preedit: Option<&PreeditOverlay>) -> Self {
        let source = snapshot.text_string();
        let total_source_bytes = source.len();
        let outline = crate::outline::Outline::new(&source, &snapshot.objects);

        // Split source into logical paragraphs separated by '\n'.
        let mut para_ranges: Vec<Range<usize>> = Vec::new();
        let mut start = 0usize;
        for (idx, ch) in source.char_indices() {
            if ch == '\n' {
                para_ranges.push(start..idx);
                start = idx + 1;
            }
        }
        para_ranges.push(start..source.len());

        let mut blocks = Vec::with_capacity(para_ranges.len());

        let mut objects = snapshot.objects.iter().collect::<Vec<&InlineObject>>();
        objects.sort_by_key(|o| o.start);
        let mut objects = objects.into_iter().peekable();
        for (block_index, para_range) in para_ranges.iter().enumerate() {
            let mut display_text = String::new();
            let mut segments = Vec::new();

            // Markers live in the gutter, not in the shaped text. Keep their
            // bytes in the IME document and all edit/clipboard coordinates.
            let mut cursor = para_range.start;
            if let Some(row) = outline.row(block_index)
                && !preedit.is_some_and(|p| {
                    p.replace_source_range.start < row.body
                        && p.replace_source_range.end >= row.start
                })
                && !objects.peek().is_some_and(|o| o.start.0 < row.body)
            {
                cursor = row.body;
            }

            // Helper to emit plain text while splicing preedit if it falls inside `[from, to)`.
            let emit_plain = |from: usize,
                              to: usize,
                              display_text: &mut String,
                              segments: &mut Vec<ProjectedSegment>| {
                if let Some(comp) = preedit {
                    let cs = comp.replace_source_range.start;
                    let ce = comp.replace_source_range.end;
                    if cs < from && ce > from {
                        let start = ce.min(to);
                        if start < to {
                            let d_start = display_text.len();
                            display_text.push_str(&source[start..to]);
                            segments.push(ProjectedSegment::Text {
                                source_range: start..to,
                                display_range: d_start..display_text.len(),
                            });
                        }
                        return;
                    }
                    if cs >= from && cs <= to {
                        if cs > from {
                            let d_start = display_text.len();
                            let slice = &source[from..cs];
                            display_text.push_str(slice);
                            segments.push(ProjectedSegment::Text {
                                source_range: from..cs,
                                display_range: d_start..display_text.len(),
                            });
                        }
                        let d_start = display_text.len();
                        display_text.push_str(&comp.text);
                        segments.push(ProjectedSegment::Composition {
                            source_anchor: cs,
                            display_range: d_start..display_text.len(),
                        });
                        if ce < to {
                            let d_start2 = display_text.len();
                            let slice = &source[ce..to];
                            display_text.push_str(slice);
                            segments.push(ProjectedSegment::Text {
                                source_range: ce..to,
                                display_range: d_start2..display_text.len(),
                            });
                        }
                        return;
                    }
                }
                if to > from {
                    let d_start = display_text.len();
                    let slice = &source[from..to];
                    display_text.push_str(slice);
                    segments.push(ProjectedSegment::Text {
                        source_range: from..to,
                        display_range: d_start..display_text.len(),
                    });
                }
            };

            while let Some(obj) = objects.next_if(|o| o.start.0 <= para_range.end) {
                if obj.start.0 < cursor || obj.end.0 > para_range.end {
                    continue;
                }
                if let Some(state) = preedit
                    && state.replace_source_range.start < obj.end.0
                    && state.replace_source_range.end > obj.start.0
                {
                    continue;
                }
                if obj.start.0 >= cursor {
                    emit_plain(cursor, obj.start.0, &mut display_text, &mut segments);
                }
                let d_start = display_text.len();
                let badge = match &obj.kind {
                    ObjectKind::Link { fallback_label, .. }
                        if !fallback_label.trim().is_empty() =>
                    {
                        fallback_label
                    }
                    _ => obj.display_badge(),
                };
                display_text.push_str(badge);
                segments.push(ProjectedSegment::Object {
                    object_id: obj.id.clone(),
                    is_link: matches!(obj.kind, ObjectKind::Link { .. }),
                    source_range: obj.start.0..obj.end.0,
                    display_range: d_start..display_text.len(),
                });
                cursor = obj.end.0;
            }

            if cursor <= para_range.end {
                emit_plain(cursor, para_range.end, &mut display_text, &mut segments);
            }

            blocks.push(DisplayBlock {
                leaf_key: 1000 + block_index as u64,
                block_index,
                source_range: para_range.clone(),
                display_text,
                segments,
                equation_number: None,
            });
        }

        Self {
            blocks,
            outline,
            total_source_bytes,
        }
    }

    /// Reconstruct the concatenated IME projection text (paragraphs joined by `\n`,
    /// objects as single U+FFFC, preedit inline) on demand without allocating per frame.
    pub fn ime_text(&self, source: &str) -> String {
        let mut out = String::with_capacity(self.total_source_bytes);
        for (idx, block) in self.blocks.iter().enumerate() {
            if let Some(row) = self.outline.row(block.block_index)
                && block
                    .segments
                    .first()
                    .is_none_or(|s| s.source_start() >= row.body)
            {
                out.push_str(&source[row.start..row.body]);
            }
            for seg in &block.segments {
                match seg {
                    ProjectedSegment::Text { source_range, .. }
                    | ProjectedSegment::LinkMarkup { source_range, .. }
                    | ProjectedSegment::Equation { source_range, .. } => {
                        out.push_str(&source[source_range.clone()]);
                    }
                    ProjectedSegment::Object { .. } => {
                        out.push('\u{FFFC}');
                    }
                    ProjectedSegment::Composition { display_range, .. } => {
                        out.push_str(&block.display_text[display_range.clone()]);
                    }
                }
            }
            if idx + 1 < self.blocks.len() {
                out.push('\n');
            }
        }
        out
    }

    /// Fold only complete links within a single uninterrupted text run. The
    /// input context, offsets and source text are never rewritten. A partial
    /// selection, caret or search inside a destination exposes just that link.
    pub(crate) fn project_links(
        &mut self,
        parsed: &ParsedDocument,
        selection: Option<&Range<usize>>,
        matches: &[Range<usize>],
    ) -> bool {
        let mut projected = false;
        for (block, parsed) in self.blocks.iter_mut().zip(&parsed.blocks) {
            let mut links = parsed
                .spans
                .iter()
                .filter(|s| {
                    let r = &s.full_range;
                    let inside = |i| r.start < i && i < r.end;
                    s.has_link_destination()
                        && !selection.is_some_and(|sel| inside(sel.start) || inside(sel.end))
                        && !matches
                            .iter()
                            .any(|m| m.start < r.end && m.end > s.content_range.end)
                })
                .peekable();
            if links.peek().is_none() {
                continue;
            }
            projected = true;
            let text = std::mem::take(&mut block.display_text);
            for mut seg in std::mem::take(&mut block.segments) {
                let display = match &mut seg {
                    ProjectedSegment::Text {
                        source_range,
                        display_range,
                    } => {
                        let mut cursor = source_range.start;
                        let slice = |i| display_range.start + (i - source_range.start);
                        while let Some(link) =
                            links.next_if(|s| s.full_range.start < source_range.end)
                        {
                            let r = &link.full_range;
                            let label = &link.content_range;
                            if r.start < cursor || r.end > source_range.end {
                                continue;
                            }
                            for (before, hidden) in [
                                (cursor..r.start, r.start..label.start),
                                (label.clone(), label.end..r.end),
                            ] {
                                block.push_text(
                                    before.clone(),
                                    &text[slice(before.start)..slice(before.end)],
                                );
                                let at = block.display_text.len();
                                block.segments.push(ProjectedSegment::LinkMarkup {
                                    opening: hidden.start == r.start,
                                    source_range: hidden,
                                    display_range: at..at,
                                });
                            }
                            cursor = r.end;
                        }
                        block.push_text(
                            cursor..source_range.end,
                            &text[slice(cursor)..display_range.end],
                        );
                        continue;
                    }
                    ProjectedSegment::Object { display_range, .. }
                    | ProjectedSegment::Composition { display_range, .. } => display_range,
                    _ => unreachable!("project links before typesetting"),
                };
                let start = block.display_text.len();
                block.display_text.push_str(&text[display.clone()]);
                *display = start..block.display_text.len();
                block.segments.push(seg);
            }
        }
        projected
    }

    /// Byte in the visible composition. Used by both caret and IME candidate
    /// positioning, including insertions at the exact end of a text segment.
    pub fn composition_position(&self, byte: usize) -> Option<(usize, usize)> {
        for block in &self.blocks {
            for segment in &block.segments {
                if let ProjectedSegment::Composition { display_range, .. } = segment {
                    return Some((
                        block.block_index,
                        (display_range.start + byte).min(display_range.end),
                    ));
                }
            }
        }
        None
    }

    /// Map a source byte offset to `(block_index, display_byte_offset)`.
    pub fn source_to_display(&self, source_offset: ByteOffset) -> (usize, usize) {
        let pos = source_offset.0.min(self.total_source_bytes);
        let i = self.blocks.partition_point(|b| b.source_range.end < pos);
        if let Some(block) = self.blocks.get(i) {
            if let Some(row) = self.outline.row(block.block_index)
                && pos < row.body
            {
                return (block.block_index, 0);
            }
            for seg in &block.segments {
                match seg {
                    ProjectedSegment::Text {
                        source_range,
                        display_range,
                    } => {
                        if pos >= source_range.start && pos <= source_range.end {
                            return (
                                block.block_index,
                                display_range.start + (pos - source_range.start),
                            );
                        }
                    }
                    ProjectedSegment::LinkMarkup {
                        source_range,
                        display_range,
                        ..
                    }
                    | ProjectedSegment::Equation {
                        source_range,
                        display_range,
                        ..
                    }
                    | ProjectedSegment::Object {
                        source_range,
                        display_range,
                        ..
                    } => {
                        if pos <= source_range.start {
                            return (block.block_index, display_range.start);
                        }
                        if pos < source_range.end {
                            return (block.block_index, display_range.start);
                        }
                        if pos == source_range.end {
                            return (block.block_index, display_range.end);
                        }
                    }
                    ProjectedSegment::Composition {
                        source_anchor,
                        display_range,
                    } => {
                        if pos == *source_anchor {
                            return (block.block_index, display_range.end);
                        }
                    }
                }
            }
            return (block.block_index, block.display_text.len());
        }
        let last = self.blocks.len().saturating_sub(1);
        (last, self.blocks[last].display_text.len())
    }

    /// Map a `(block_index, display_byte_offset)` back to a source `ByteOffset`.
    /// Clicking the left half of an object snaps to `source_range.start`; right half snaps to `source_range.end`.
    pub fn display_to_source(&self, block_index: usize, display_byte: usize) -> ByteOffset {
        let Some(block) = self.blocks.get(block_index) else {
            return ByteOffset(self.total_source_bytes);
        };
        let clamped = writer_core::clamp_to_grapheme_boundary(&block.display_text, display_byte);
        // The edges of the label are the outer edges of the complete link.
        // In particular a click after the last character must not put the
        // caret before the closing bracket or into the hidden destination.
        for seg in &block.segments {
            if let ProjectedSegment::LinkMarkup {
                opening,
                source_range,
                display_range,
            } = seg
                && clamped == display_range.start
            {
                return ByteOffset(if *opening {
                    source_range.start
                } else {
                    source_range.end
                });
            }
        }
        for seg in &block.segments {
            match seg {
                ProjectedSegment::LinkMarkup { .. } => {}
                ProjectedSegment::Text {
                    source_range,
                    display_range,
                } => {
                    if clamped >= display_range.start && clamped <= display_range.end {
                        return ByteOffset(source_range.start + (clamped - display_range.start));
                    }
                }
                ProjectedSegment::Equation {
                    source_range,
                    display_range,
                    ..
                }
                | ProjectedSegment::Object {
                    source_range,
                    display_range,
                    ..
                } => {
                    if clamped >= display_range.start && clamped <= display_range.end {
                        let mid =
                            display_range.start + (display_range.end - display_range.start) / 2;
                        return if clamped <= mid {
                            ByteOffset(source_range.start)
                        } else {
                            ByteOffset(source_range.end)
                        };
                    }
                }
                ProjectedSegment::Composition {
                    source_anchor,
                    display_range,
                } => {
                    if clamped >= display_range.start && clamped <= display_range.end {
                        return ByteOffset(*source_anchor);
                    }
                }
            }
        }
        ByteOffset(block.source_range.end)
    }

    /// Check whether `(block_index, display_byte)` hits inside an inline object badge.
    pub fn object_at_display(&self, block_index: usize, display_byte: usize) -> Option<ObjectId> {
        let block = self.blocks.get(block_index)?;
        for seg in &block.segments {
            if let ProjectedSegment::Object {
                object_id,
                display_range,
                ..
            } = seg
                && display_byte >= display_range.start
                && display_byte < display_range.end
            {
                return Some(object_id.clone());
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use writer_core::{GroupId, InlineObject, ObjectKind, SheetId, SubDocument};

    #[test]
    fn footnote_projection_and_literal_fffc_distinction() {
        let mut snap = SheetSnapshot::new(
            SheetId("s1".into()),
            GroupId("g1".into()),
            "雨(fn)停\n前\u{FFFC}后",
        );
        snap.objects.push(InlineObject {
            id: ObjectId("f1".into()),
            start: ByteOffset(3),
            end: ByteOffset(7),
            kind: ObjectKind::Footnote {
                body: SubDocument::new("清晨"),
            },
        });

        let proj = DocumentProjection::build(&snap, None);
        assert_eq!(proj.blocks.len(), 2);
        assert_eq!(proj.blocks[0].display_text, "雨〔脚注〕停");
        // Left half of 〔脚注〕 snaps to source byte 3, right half to 7
        assert_eq!(proj.display_to_source(0, 4), ByteOffset(3));
        assert_eq!(proj.display_to_source(0, 14), ByteOffset(7));
        assert_eq!(proj.object_at_display(0, 5), Some(ObjectId("f1".into())));

        // Paragraph 1 has literal U+FFFC, NOT an object
        assert_eq!(proj.blocks[1].display_text, "前\u{FFFC}后");
        assert_eq!(proj.object_at_display(1, 3), None);
        assert_eq!(proj.display_to_source(1, 3), ByteOffset(14));
        assert_eq!(proj.display_to_source(1, 6), ByteOffset(17));
    }
}
