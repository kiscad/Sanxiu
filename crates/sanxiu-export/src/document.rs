//! Shared export tree. Source ranges refer to the owning sheet or
//! subdocument even when formatting spans recursively contain objects.

use crate::{ExportIr, ExportMode};
use std::collections::HashMap;
use sanxiu_core::{
    BlockKind, CodeLineRole, ExportPlan, InlineObject, InlineSpanKind, ObjectKind, SheetSnapshot,
    parse_xl_str,
    xl::{list_prefix, parse_inline_spans},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    Line(Line, Vec<Inline>),
    /// Consecutive XL quote lines, each a separate paragraph.
    Quote(Vec<Vec<Inline>>),
    Table(Vec<Vec<Vec<Inline>>>),
    Code {
        /// Empty for standalone code. Pure indentation continues the last item.
        prefix: String,
        language: String,
        text: String,
    },
    Divider,
    Contents(Vec<String>),
}

/// Add list indentation outside literal code, including the closing fence.
/// A task checkbox is content and contributes no continuation padding.
pub fn code_with_prefix(prefix: &str, code: &str) -> String {
    if prefix.is_empty() {
        return code.to_owned();
    }
    let marker = prefix.trim_start_matches([' ', '\t']);
    let leading = &prefix[..prefix.len() - marker.len()];
    let padding = " ".repeat(marker.find(' ').map_or(0, |n| n + 1));
    let indented = code.replace('\n', &format!("\n{leading}{padding}"));
    format!("{prefix}{indented}")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line {
    Paragraph,
    Heading(u8),
    /// Source indentation, bullet or ordinal, and optional task state.
    List(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inline {
    Text(String),
    Code(String),
    Math { latex: String, style: MathStyle },
    Style(Style, Vec<Inline>),
    Note(usize),
}

/// A double-dollar pair can occur inside prose as well as on a line of
/// its own. Preserve the delimiter for Markdown and freeze the sheet-local
/// equation number here so preview and all publishing backends agree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MathStyle {
    Single,
    Double,
    Display(usize),
}

impl Inline {
    pub fn equation_number(&self) -> Option<usize> {
        match self {
            Self::Math {
                style: MathStyle::Display(n),
                ..
            } => Some(*n),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Style {
    Strong,
    Emphasis,
    Highlight,
    Deletion,
    Comment,
    Link(Option<String>),
}

struct Builder {
    mode: ExportMode,
    notes: Vec<Vec<Block>>,
    warnings: Vec<String>,
}

pub(super) fn build(plan: ExportPlan, sheets: &[SheetSnapshot], mode: ExportMode) -> ExportIr {
    let mut builder = Builder {
        mode,
        notes: vec![],
        warnings: vec![],
    };
    let snapshots: HashMap<_, _> = sheets.iter().map(|s| (&s.id, s)).collect();
    let mut blocks = Vec::new();
    for id in &plan.included_ids {
        let Some(sheet) = snapshots.get(id) else {
            builder.warn("Missing sheet in export snapshot");
            continue;
        };
        if !blocks.is_empty() {
            blocks.push(Block::Line(Line::Paragraph, vec![]));
        }
        blocks.extend(builder.blocks(&sheet.text_string(), &sheet.objects, 0));
    }
    // The TOC uses sanitized headings so internal comments cannot leak through metadata.
    let mut toc_titles = vec![];
    if let Some(pos) = blocks.iter().position(|b| matches!(b, Block::Contents(_))) {
        toc_titles = blocks[pos + 1..]
            .iter()
            .filter_map(|b| {
                if let Block::Line(Line::Heading(1 | 2), body) = b {
                    let title = text(body, false);
                    if !title.trim().is_empty() {
                        return Some(title);
                    }
                }
                None
            })
            .collect();
        blocks[pos] = Block::Contents(toc_titles.clone());
    }
    let mut plain_text = lines(&blocks, false);
    let mut markdown = lines(&blocks, true);
    let mut footnotes = Vec::new();
    for (idx, note) in builder.notes.iter().enumerate() {
        let num = idx + 1;
        let label = lines(note, false);
        let md = lines(note, true);
        if idx == 0 {
            plain_text.push_str("\n\n");
            markdown.push_str("\n\n");
        }
        plain_text.push_str(&format!("[{num}] {label}\n"));
        markdown.push_str(&format!("[^{num}]: {}\n", md.replace('\n', "\n    ")));
        footnotes.push((num, label));
    }

    ExportIr {
        plan,
        toc_titles,
        footnotes,
        plain_text,
        markdown,
        warnings: builder.warnings,
        blocks,
        notes: builder.notes,
    }
}

impl Builder {
    fn warn(&mut self, message: &str) {
        if !self.warnings.iter().any(|s| s == message) {
            self.warnings.push(message.to_string());
        }
    }

    fn blocks(&mut self, src: &str, objects: &[InlineObject], depth: usize) -> Vec<Block> {
        let mut blocks = Vec::new();
        let mut equation_number = 0;
        let mut fence = None;
        for block in parse_xl_str(src, objects).blocks {
            let start = block.source_range.start;
            let end = block.source_range.end;
            let raw = &src[start..end];
            let quoting = matches!(block.kind, BlockKind::BlockQuote);
            let (kind, content) = match block.kind {
                BlockKind::LineComment if self.mode == ExportMode::Final => continue,
                BlockKind::LineComment => {
                    blocks.push(Block::Line(
                        Line::Paragraph,
                        vec![Inline::Style(
                            Style::Comment,
                            vec![Inline::Text(raw[2..].into())],
                        )],
                    ));
                    continue;
                }
                BlockKind::CodeBlock { fence_lang, role } => {
                    match role {
                        CodeLineRole::FenceOpen => {
                            let prefix = block.list.map_or("", |row| &src[start..row.body]);
                            fence = Some((prefix.to_owned(), fence_lang, Vec::new()));
                        }
                        CodeLineRole::Body => {
                            if let Some((_, _, lines)) = &mut fence {
                                lines.push(block.list.map_or(raw, |row| &src[row.body..end]));
                            }
                        }
                        CodeLineRole::FenceClose => {
                            if let Some((prefix, language, lines)) = fence.take() {
                                blocks.push(Block::Code {
                                    prefix,
                                    language,
                                    text: lines.join("\n"),
                                });
                            }
                        }
                        CodeLineRole::SingleLine => blocks.push(Block::Code {
                            prefix: String::new(),
                            language: String::new(),
                            text: raw[2..].strip_prefix(' ').unwrap_or(&raw[2..]).into(),
                        }),
                    }
                    continue;
                }
                BlockKind::Divider => {
                    blocks.push(Block::Divider);
                    continue;
                }
                BlockKind::Paragraph if depth == 0 && raw.trim() == "(toc)" => {
                    blocks.push(Block::Contents(vec![]));
                    continue;
                }
                BlockKind::Heading { level, title_range } => {
                    (Line::Heading(level), title_range.start)
                }
                BlockKind::BlockQuote => (Line::Paragraph, start + raw.len().min(2)),
                BlockKind::UnorderedList { .. } | BlockKind::OrderedList { .. } => {
                    let prefix = list_prefix(raw, start, objects).len_bytes;
                    (Line::List(raw[..prefix].to_owned()), start + prefix)
                }
                BlockKind::RawSourceBlock => {
                    blocks.push(Block::Line(
                        Line::Paragraph,
                        vec![Inline::Text(raw[2..].to_string())],
                    ));
                    continue;
                }
                BlockKind::Paragraph => (Line::Paragraph, start),
            };
            let mut cursor = content;
            for span in block
                .spans
                .iter()
                .filter(|s| matches!(s.kind, InlineSpanKind::TableRef))
            {
                // Only a semantic table reference starts a block. A literal
                // marker in code, escaped or under a hidden span is inert.
                let Some(ObjectKind::Table { rows, caption }) = objects
                    .iter()
                    .find(|obj| obj.byte_range() == span.full_range)
                    .map(|o| &o.kind)
                else {
                    continue;
                };
                if cursor < span.full_range.start {
                    push_paragraph(
                        &mut blocks,
                        quoting,
                        kind.clone(),
                        self.inline(src, cursor, span.full_range.start, objects, depth),
                    );
                }
                let mut rows: Vec<_> = rows.iter().collect();
                while rows
                    .last()
                    .is_some_and(|row| row.iter().all(|c| c.is_placeholder))
                {
                    rows.pop();
                }
                let width = rows.iter().map(|r| r.len()).max().unwrap_or_default();
                if width != 0 {
                    let rows = rows
                        .into_iter()
                        .map(|row| {
                            (0..width)
                                .map(|i| {
                                    if let Some(cell) = row.get(i).filter(|c| !c.is_placeholder) {
                                        self.cell(&cell.text, depth + 1)
                                    } else {
                                        vec![]
                                    }
                                })
                                .collect()
                        })
                        .collect();
                    blocks.push(Block::Table(rows));
                    if !caption.trim().is_empty() {
                        blocks.push(Block::Line(Line::Paragraph, self.cell(caption, depth + 1)));
                    }
                }
                cursor = span.full_range.end;
            }
            if cursor == content || cursor < end {
                let mut items = self.inline(src, cursor, end, objects, depth);
                // Use the exact source interval: stripping comments can make
                // an inline equation appear to occupy the entire paragraph.
                if depth == 0
                    && cursor == content
                    && !quoting
                    && !matches!(kind, Line::Heading(_))
                    && let Some(Inline::Math { style, .. }) =
                        items.iter_mut().find(|i| matches!(i, Inline::Math { .. }))
                    && *style == MathStyle::Double
                {
                    let body = &src[content..end];
                    let first = end - body.trim_start().len();
                    let full = first..first + body.trim().len();
                    // A block object may use a placeholder or a single-dollar
                    // token. Its payload and presentation override that token.
                    if block.spans.iter().any(|span| {
                        span.kind == InlineSpanKind::EquationInline && span.full_range == full
                    }) || objects.iter().any(|object| {
                        object.byte_range() == full
                            && matches!(object.kind, ObjectKind::Equation { .. })
                    }) {
                        equation_number += 1;
                        *style = MathStyle::Display(equation_number);
                    }
                }
                push_paragraph(&mut blocks, quoting, kind, items);
            }
        }
        if let Some((prefix, language, lines)) = fence {
            blocks.push(Block::Code {
                prefix,
                language,
                text: lines.join("\n"),
            });
        }
        blocks
    }

    fn cell(&mut self, src: &str, depth: usize) -> Vec<Inline> {
        let mut content = vec![];
        for line in src.split('\n') {
            if self.mode == ExportMode::Final && line.starts_with("%%") {
                continue;
            }
            if !content.is_empty() {
                content.push(Inline::Text("\n".into()));
            }
            content.extend(self.inline(line, 0, line.len(), &[], depth));
        }
        content
    }

    fn inline(
        &mut self,
        src: &str,
        start: usize,
        end: usize,
        objects: &[InlineObject],
        depth: usize,
    ) -> Vec<Inline> {
        if depth > 48 {
            self.warn("Nested content exceeds 48 levels. Deepest span omitted.");
            return vec![];
        }
        let mut out = vec![];
        let mut cursor = start;
        let spans = parse_inline_spans(&src[start..end], start, objects);
        let mut parts = Vec::with_capacity(spans.len());
        // Object edits can update the payload without changing the original
        // source token. Isolated code ranges and enclosing styles own their
        // contents; recursive formatting handles nested anchors separately.
        for obj in objects.iter().filter(|o| {
            matches!(
                o.kind,
                ObjectKind::Image { .. } | ObjectKind::Video { .. } | ObjectKind::Equation { .. }
            ) && o.start.0 >= start
                && o.end.0 <= end
                && o.end > o.start
        }) {
            let range = obj.byte_range();
            if src.get(range.clone()).is_none() {
                self.warn("Unresolved object anchor retained as source.");
                continue;
            }
            if spans
                .iter()
                .any(|s| s.full_range.start <= range.start && s.full_range.end >= range.end)
            {
                continue;
            }
            parts.push((range, None));
        }
        let media_added = !parts.is_empty();
        parts.extend(
            spans
                .into_iter()
                .map(|span| (span.full_range.clone(), Some(span))),
        );
        if media_added {
            parts.sort_by_key(|(range, _)| (range.start, std::cmp::Reverse(range.end)));
        }
        for (range, span) in parts {
            if range.start < cursor {
                continue;
            }
            if cursor < range.start {
                out.push(Inline::Text(src[cursor..range.start].into()));
            }
            cursor = range.end;
            let object = || {
                objects
                    .iter()
                    .find(|o| o.byte_range() == range)
                    .map(|o| &o.kind)
            };
            if !matches!(
                span.as_ref().map(|s| &s.kind),
                Some(
                    InlineSpanKind::InlineCode
                        | InlineSpanKind::RawSourceInline
                        | InlineSpanKind::InlineComment
                        | InlineSpanKind::Deletion
                )
            ) {
                match object() {
                    Some(ObjectKind::Image { caption, .. }) => {
                        self.warn("Image assets are not embedded. Captions are exported as text.");
                        let caption = self.cell(caption, depth + 1);
                        if caption.is_empty() {
                            out.push(Inline::Text("[Image]".into()));
                        } else {
                            out.extend(caption);
                        }
                        continue;
                    }
                    Some(ObjectKind::Video { caption, url }) => {
                        self.warn("Video assets are not embedded. Safe video links are retained.");
                        let mut label = self.cell(caption, depth + 1);
                        if label.is_empty() {
                            label.push(Inline::Text("Video".into()));
                        }
                        out.push(Inline::Style(
                            Style::Link(safe_link(url).then(|| url.to_owned())),
                            label,
                        ));
                        continue;
                    }
                    Some(ObjectKind::Equation { latex, is_block }) => {
                        let double = *is_block || src[range].starts_with("$$");
                        out.push(self.equation(latex, double));
                        continue;
                    }
                    _ => {}
                }
            }
            let Some(span) = span else {
                self.warn("Unresolved object anchor retained as source.");
                out.push(Inline::Text(src[range].to_owned()));
                continue;
            };
            let inner = &src[span.content_range.clone()];
            let node = match span.kind {
                InlineSpanKind::InlineComment | InlineSpanKind::Deletion
                    if self.mode == ExportMode::Final =>
                {
                    continue;
                }
                InlineSpanKind::InlineCode => Inline::Code(inner.into()),
                InlineSpanKind::RawSourceInline => Inline::Text(inner.into()),
                InlineSpanKind::EquationInline => {
                    self.equation(inner, span.content_range.start - span.full_range.start == 2)
                }
                InlineSpanKind::FootnoteRef { .. } => {
                    if let Some(ObjectKind::Footnote { body }) = object() {
                        let idx = self.notes.len();
                        self.notes.push(vec![]);
                        let note = self.blocks(&body.source, &body.objects, depth + 1);
                        self.notes[idx] = note;
                        Inline::Note(idx + 1)
                    } else {
                        self.warn("Unlinked footnote or table marker retained as literal text.");
                        Inline::Text(src[span.full_range].into())
                    }
                }
                InlineSpanKind::TableRef => {
                    if let Some(ObjectKind::Table { rows, .. }) = object() {
                        self.warn("Inline table inside formatting exported as text.");
                        let rows: Vec<String> = rows
                            .iter()
                            .filter(|r| r.iter().any(|c| !c.is_placeholder))
                            .map(|r| {
                                r.iter()
                                    .map(|cell| {
                                        if cell.is_placeholder {
                                            String::new()
                                        } else {
                                            text(&self.cell(&cell.text, depth + 1), false)
                                        }
                                    })
                                    .collect::<Vec<_>>()
                                    .join("\t")
                            })
                            .collect();
                        Inline::Text(rows.join("\n"))
                    } else {
                        self.warn("Unlinked footnote or table marker retained as literal text.");
                        Inline::Text(src[span.full_range].into())
                    }
                }
                k => {
                    let children = self.inline(
                        src,
                        span.content_range.start,
                        span.content_range.end,
                        objects,
                        depth + 1,
                    );
                    let style = match k {
                        InlineSpanKind::Bold => Style::Strong,
                        InlineSpanKind::Emphasis => Style::Emphasis,
                        InlineSpanKind::Highlight => Style::Highlight,
                        InlineSpanKind::Deletion => Style::Deletion,
                        InlineSpanKind::InlineComment => Style::Comment,
                        InlineSpanKind::Annotation => {
                            out.extend(children);
                            if self.mode == ExportMode::Revision
                                && let Some(ObjectKind::Annotation { note }) = object()
                            {
                                out.push(Inline::Style(
                                    Style::Comment,
                                    self.cell(&note.source, depth + 1),
                                ));
                            }
                            continue;
                        }
                        InlineSpanKind::Link { .. } => {
                            if src[..span.full_range.start].ends_with('!') {
                                self.warn("Markdown images retain references, not embedded files. Check paths before sharing.");
                            }
                            let mut url = if let Some(ObjectKind::Link { url, .. }) = object() {
                                url.clone()
                            } else {
                                None
                            };
                            if let Some(len) =
                                sanxiu_core::xl::local_citation_suffix(&src[cursor..end])
                            {
                                cursor += len;
                                url = None;
                            } else if let Some(tail) = src[cursor..end].strip_prefix('(')
                                && let Some((target, _)) = tail.split_once(')')
                                && safe_link(target)
                            {
                                url = Some(target.to_string());
                                cursor += target.len() + 2;
                            }
                            if url.as_deref().is_some_and(|s| !safe_link(s)) {
                                self.warn("Link destination omitted. Only HTTP(S), mail and anchors are linked.");
                                url = None;
                            }
                            Style::Link(url)
                        }
                        _ => unreachable!(),
                    };
                    if children.is_empty() {
                        continue;
                    }
                    Inline::Style(style, children)
                }
            };
            out.push(node);
        }
        if cursor < end {
            out.push(Inline::Text(src[cursor..end].into()));
        }
        out
    }

    fn equation(&mut self, latex: &str, double: bool) -> Inline {
        if !crate::math::supported(latex) {
            self.warn("Complex LaTeX is kept as readable source in HTML and EPUB.");
        }
        Inline::Math {
            latex: latex.into(),
            style: if double {
                MathStyle::Double
            } else {
                MathStyle::Single
            },
        }
    }
}

fn push_paragraph(blocks: &mut Vec<Block>, quoting: bool, kind: Line, body: Vec<Inline>) {
    if !quoting {
        blocks.push(Block::Line(kind, body));
    } else if let Some(Block::Quote(paragraphs)) = blocks.last_mut() {
        paragraphs.push(body);
    } else {
        blocks.push(Block::Quote(vec![body]));
    }
}

fn safe_link(url: &str) -> bool {
    ["https://", "http://", "mailto:", "#"]
        .iter()
        .any(|s| url.starts_with(s))
        && !url.contains(['<', '>', '"', ' ', '\n', '\r', '(', ')'])
}

pub(super) fn text(inlines: &[Inline], markdown: bool) -> String {
    let mut out = String::new();
    for item in inlines {
        match item {
            Inline::Text(s) => out.push_str(s),
            Inline::Code(s) if markdown => {
                let longest = s.split(|c| c != '`').map(str::len).max().unwrap_or(0);
                let fence = "`".repeat(longest + 1);
                out.push_str(&fence);
                out.push_str(s);
                out.push_str(&fence);
            }
            Inline::Math { latex, style } if markdown => {
                let marker = if *style == MathStyle::Single {
                    "$"
                } else {
                    "$$"
                };
                out.push_str(marker);
                out.push_str(latex);
                out.push_str(marker);
            }
            Inline::Code(s) | Inline::Math { latex: s, .. } => out.push_str(s),
            Inline::Note(n) => out.push_str(&format!("[{}{n}]", if markdown { "^" } else { "" })),
            Inline::Style(style, children) => {
                let inner = text(children, markdown);
                if !markdown {
                    out.push_str(&inner);
                    continue;
                }
                match style {
                    Style::Strong => out.push_str(&format!("**{inner}**")),
                    Style::Emphasis => out.push_str(&format!("*{inner}*")),
                    Style::Deletion => out.push_str(&format!("~~{inner}~~")),
                    Style::Highlight => out.push_str(&inner),
                    Style::Comment => {
                        out.push_str(&format!("<!-- {} -->", inner.replace("--", "–")))
                    }
                    Style::Link(url) => {
                        out.push_str(&format!("[{inner}]"));
                        if let Some(url) = url {
                            out.push_str(&format!("({url})"));
                        }
                    }
                }
            }
        }
    }
    out
}

fn lines(blocks: &[Block], markdown: bool) -> String {
    let mut lines = vec![];
    for (index, block) in blocks.iter().enumerate() {
        match block {
            Block::Line(kind, items) => {
                let prefix = match kind {
                    Line::Heading(level) if markdown => format!("{} ", "#".repeat(*level as usize)),
                    Line::List(prefix) => prefix.clone(),
                    _ => String::new(),
                };
                lines.push(prefix + &text(items, markdown));
            }
            Block::Quote(paragraphs) => {
                for (i, paragraph) in paragraphs.iter().enumerate() {
                    if markdown && i > 0 {
                        // An explicitly quoted blank line separates paragraphs
                        // without starting another Markdown blockquote.
                        lines.push(">".into());
                    }
                    lines.push(format!("> {}", text(paragraph, markdown)));
                }
                // Otherwise Markdown would treat the following prose as a
                // lazy continuation of the final quoted paragraph.
                if markdown
                    && let Some(Block::Line(Line::Paragraph, items)) = blocks.get(index + 1)
                    && !items.is_empty()
                {
                    lines.push(String::new());
                }
            }
            Block::Divider => lines.push("----".into()),
            Block::Contents(titles) => lines.extend(titles.iter().map(|t| format!("- {t}"))),
            Block::Code {
                prefix,
                language,
                text,
            } => {
                if markdown {
                    let fence = "`".repeat(
                        text.split(|c| c != '`')
                            .map(str::len)
                            .max()
                            .unwrap_or(0)
                            .max(2)
                            + 1,
                    );
                    let code = format!("{fence}{language}\n{text}\n{fence}");
                    lines.push(code_with_prefix(prefix, &code));
                } else {
                    lines.push(code_with_prefix(prefix, text));
                }
            }
            Block::Table(rows) => {
                if markdown && !lines.is_empty() && !lines.last().unwrap().is_empty() {
                    lines.push(String::new());
                }
                for (i, row) in rows.iter().enumerate() {
                    let cells: Vec<_> = row
                        .iter()
                        .map(|cell| {
                            let content = text(cell, markdown);
                            if markdown {
                                content.replace('|', "\\|").replace('\n', "<br/>")
                            } else {
                                content
                            }
                        })
                        .collect();
                    if markdown {
                        lines.push(format!("| {} |", cells.join(" | ")));
                        if i == 0 {
                            lines.push(format!("| {} |", vec!["---"; cells.len()].join(" | ")));
                        }
                    } else {
                        lines.push(cells.join("\t"));
                    }
                }
                if markdown {
                    lines.push(String::new());
                }
            }
        }
    }
    lines.join("\n")
}

impl ExportIr {
    /// The same immutable, sanitized blocks used by every renderer.
    pub fn body(&self) -> &[Block] {
        &self.blocks
    }

    /// Footnote references are one-based in each document.
    pub fn note_bodies(&self) -> &[Vec<Block>] {
        &self.notes
    }
}
