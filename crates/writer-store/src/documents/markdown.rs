//! A deterministic, single-note projection. Use the editor's XL parser for
//! delimiter ownership, including code and escapes. Do not run an export plan:
//! it can expand a glued chain, filter material, or select a revision style.
use std::fmt::Write;
use std::ops::Range;
use writer_core::{
    BlockKind, CodeLineRole, InlineObject, InlineSpanKind, ObjectKind, SubDocument, TableCell,
    parse_xl_str,
    xl::{SemanticSpan, parse_inline_spans},
};

pub(super) fn note_markdown(source: &str, objects: &[InlineObject]) -> String {
    let mut notes = Vec::new();
    let mut text = blocks(source, objects, &mut notes, 0);
    for (index, note) in notes.iter().enumerate() {
        let _ = write!(
            text,
            "\n\n[^{}]: {}",
            index + 1,
            note.replace('\n', "\n    ")
        );
    }
    text
}

fn blocks(source: &str, objects: &[InlineObject], notes: &mut Vec<String>, depth: u8) -> String {
    if depth > 48 {
        return "[嵌套过深，详见原笔记]".into();
    }
    let fence = || {
        let width = source.split(|c| c != '`').map(str::len).max().unwrap_or(0);
        "`".repeat((width + 1).max(3))
    };
    let mut replacement = None;
    let mut lines = Vec::new();
    for block in parse_xl_str(source, objects).blocks {
        let raw = &source[block.source_range.clone()];
        let text = match block.kind {
            BlockKind::LineComment => remark(notes, "评论", raw[2..].trim_start()),
            BlockKind::CodeBlock {
                role: CodeLineRole::SingleLine,
                ..
            } => {
                let code = raw[2..].strip_prefix(' ').unwrap_or(&raw[2..]);
                let fence = "`"
                    .repeat(3.max(code.split(|c| c != '`').map(str::len).max().unwrap_or(0) + 1));
                format!("{fence}\n{code}\n{fence}")
            }
            BlockKind::CodeBlock {
                role: CodeLineRole::Body,
                ..
            } => raw.to_owned(),
            BlockKind::CodeBlock {
                role: CodeLineRole::FenceOpen,
                ..
            } => {
                let start = block
                    .list
                    .map_or(0, |row| row.body - block.source_range.start);
                // XL apostrophe blocks can contain backtick fences. Choose a
                // longer fence and preserve the list prefix and info string.
                let fence_start = raw[start..].trim_start();
                if fence_start.starts_with("'''") {
                    let prefix = &raw[..raw.len() - fence_start.len()];
                    let ticks = replacement.insert(fence());
                    format!("{prefix}{ticks}{}", fence_start.trim_start_matches('\''))
                } else {
                    raw.to_owned()
                }
            }
            BlockKind::CodeBlock {
                role: CodeLineRole::FenceClose,
                ..
            } => {
                if let Some(ticks) = replacement.take() {
                    format!("{}{ticks}", raw.trim_end().trim_end_matches('\''))
                } else {
                    raw.to_owned()
                }
            }
            BlockKind::RawSourceBlock => raw[2..].to_owned(),
            _ => {
                let mut text = inline(
                    source,
                    block.source_range,
                    &block.spans,
                    objects,
                    notes,
                    depth,
                );
                if let BlockKind::Heading { level, .. } = block.kind
                    && text
                        .get(level as usize..)
                        .is_some_and(|s| !s.starts_with(' '))
                {
                    text.insert(level as usize, ' ');
                }
                text
            }
        };
        lines.push(text);
    }
    lines.join("\n")
}

fn remark(notes: &mut Vec<String>, label: &str, body: &str) -> String {
    notes.push(format!("**{label}**　{body}"));
    format!("[^{}]", notes.len())
}

fn reference(notes: &mut Vec<String>, body: &SubDocument, label: &str, depth: u8) -> String {
    let index = notes.len();
    notes.push(String::new());
    let body = blocks(&body.source, &body.objects, notes, depth + 1);
    notes[index] = format!("{label}{body}");
    format!("[^{}]", index + 1)
}

fn inline(
    source: &str,
    range: Range<usize>,
    spans: &[SemanticSpan],
    objects: &[InlineObject],
    notes: &mut Vec<String>,
    depth: u8,
) -> String {
    if depth > 48 {
        return "[嵌套过深，详见原笔记]".into();
    }
    let mut text = String::new();
    let mut cursor = range.start;
    for span in spans {
        let full = span.full_range.clone();
        if full.start < cursor {
            continue;
        }
        if matches!(span.kind, InlineSpanKind::Link { .. })
            && full.start > cursor
            && source.as_bytes()[full.start - 1] == b'!'
            && let Some(ObjectKind::Image { caption, .. }) = objects
                .iter()
                .find(|o| o.byte_range() == (full.start - 1..full.end))
                .map(|o| &o.kind)
        {
            literal(
                &mut text,
                source,
                cursor..full.start - 1,
                objects,
                notes,
                depth,
            );
            let _ = write!(text, "〔图片〕{}", blocks(caption, &[], notes, depth + 1));
            cursor = full.end;
            continue;
        }
        literal(&mut text, source, cursor..full.start, objects, notes, depth);
        cursor = full.end;
        let inner = &source[span.content_range.clone()];
        let object = objects
            .iter()
            .find(|o| o.byte_range() == full)
            .map(|o| &o.kind);
        match (&span.kind, object) {
            (InlineSpanKind::InlineComment, _) => text.push_str(&remark(notes, "评论", inner)),
            (InlineSpanKind::Deletion, _) => text.push_str(&remark(notes, "已删除", inner)),
            (InlineSpanKind::InlineCode, _) => text.push_str(&source[full]),
            (InlineSpanKind::RawSourceInline, _) => text.push_str(inner),
            (InlineSpanKind::EquationInline, Some(ObjectKind::Equation { latex, is_block })) => {
                math(
                    &mut text,
                    latex,
                    *is_block || source[full].starts_with("$$"),
                );
            }
            (InlineSpanKind::EquationInline, _) => text.push_str(&source[full]),
            (InlineSpanKind::FootnoteRef { .. }, Some(ObjectKind::Footnote { body })) => {
                text.push_str(&reference(notes, body, "", depth));
            }
            (InlineSpanKind::TableRef, Some(ObjectKind::Table { caption, rows })) => {
                table(&mut text, rows, caption, notes, depth + 1);
            }
            (InlineSpanKind::FootnoteRef { .. } | InlineSpanKind::TableRef, _) => {
                text.push_str(&source[full])
            }
            (kind, _) => {
                let nested = parse_inline_spans(inner, span.content_range.start, objects);
                let body = inline(
                    source,
                    span.content_range.clone(),
                    &nested,
                    objects,
                    notes,
                    depth + 1,
                );
                match kind {
                    InlineSpanKind::Bold => {
                        let _ = write!(text, "**{body}**");
                    }
                    InlineSpanKind::Emphasis => {
                        let _ = write!(text, "_{body}_");
                    }
                    InlineSpanKind::Highlight => {
                        let _ = write!(text, "=={body}==");
                    }
                    InlineSpanKind::Annotation => {
                        text.push_str(&body);
                        if let Some(ObjectKind::Annotation { note }) = object {
                            text.push_str(&reference(notes, note, "**批注**　", depth));
                        }
                    }
                    InlineSpanKind::Link { .. } => {
                        let _ = write!(text, "[{body}]");
                        if let Some(ObjectKind::Link { url: Some(url), .. }) = object
                            && !source[cursor..range.end].starts_with('(')
                            && safe_url(url)
                        {
                            let _ = write!(text, "({url})");
                        }
                    }
                    _ => text.push_str(&body),
                }
            }
        }
    }
    literal(&mut text, source, cursor..range.end, objects, notes, depth);
    text
}

// Payload edits do not necessarily rewrite the old token. Resolve media and
// formula objects only in intervals not owned by code, styles, or comments.
fn literal(
    text: &mut String,
    source: &str,
    range: Range<usize>,
    objects: &[InlineObject],
    notes: &mut Vec<String>,
    depth: u8,
) {
    let mut cursor = range.start;
    for object in objects {
        let r = object.byte_range();
        if r.start < cursor || r.end > range.end || r.is_empty() || source.get(r.clone()).is_none()
        {
            continue;
        }
        match &object.kind {
            ObjectKind::Equation { latex, is_block } => {
                text.push_str(&source[cursor..r.start]);
                math(text, latex, *is_block);
            }
            ObjectKind::Image { caption, .. } => {
                text.push_str(&source[cursor..r.start]);
                let _ = write!(text, "〔图片〕{}", blocks(caption, &[], notes, depth + 1));
            }
            ObjectKind::Video { url, caption } => {
                text.push_str(&source[cursor..r.start]);
                text.push_str(&blocks(caption, &[], notes, depth + 1));
                if safe_url(url) {
                    let _ = write!(text, " <{url}>");
                }
            }
            _ => continue,
        }
        cursor = r.end;
    }
    text.push_str(&source[cursor..range.end]);
}

fn safe_url(url: &str) -> bool {
    ["https://", "http://", "#"]
        .iter()
        .any(|p| url.starts_with(p))
        && !url.contains(['<', '>', '(', ')'])
        && !url.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn math(text: &mut String, latex: &str, block: bool) {
    let marker = if block { "$$" } else { "$" };
    let _ = write!(text, "{marker}{latex}{marker}");
}

fn table(
    text: &mut String,
    rows: &[Vec<TableCell>],
    caption: &str,
    notes: &mut Vec<String>,
    depth: u8,
) {
    let Some(last) = rows
        .iter()
        .rposition(|r| r.iter().any(|c| !c.is_placeholder))
    else {
        return;
    };
    let rows = &rows[..=last];
    let width = rows.iter().map(Vec::len).max().unwrap_or(0);
    if !text.is_empty() {
        text.push_str("\n\n");
    }
    for (i, row) in rows.iter().enumerate() {
        text.push('|');
        for col in 0..width {
            if let Some(cell) = row.get(col).filter(|c| !c.is_placeholder) {
                let value = blocks(&cell.text, &[], notes, depth)
                    .replace('|', "\\|")
                    .replace('\n', "<br>");
                let _ = write!(text, " {value} |");
            } else {
                text.push_str("  |");
            }
        }
        text.push('\n');
        if i == 0 {
            text.push('|');
            text.push_str(&" --- |".repeat(width));
            text.push('\n');
        }
    }
    if !caption.is_empty() {
        text.push('\n');
        text.push_str(&blocks(caption, &[], notes, depth));
        text.push('\n');
    }
}
