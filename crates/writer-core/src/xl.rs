//! Lossless Markdown XL v1 parser (M03 subset: X01-X15, X18, X23-X26, X30).
//! Preserves exact byte ranges, delimiters, escapes, and code isolation without destructive regexes.

use crate::model::{InlineObject, ObjectId, ObjectKind, SheetSnapshot};
use serde::{Deserialize, Serialize};
use std::ops::Range;

/// Role of a line inside a code block (single-line XL `''` or fenced multi-line ```` ``` ```` / `'''`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CodeLineRole {
    /// Opening fence line, e.g. ```` ```rust ```` or `'''python`.
    FenceOpen,
    /// Closing fence line, e.g. ```` ``` ```` or `'''`.
    FenceClose,
    /// Body line inside a fenced code block.
    Body,
    /// Single-line Ulysses XL code paragraph (`'' code` or ``` `` code ```).
    SingleLine,
}

/// Semantic block kind for a logical line / paragraph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BlockKind {
    Paragraph,
    Heading {
        level: u8,
        title_range: Range<usize>,
    },
    Divider,
    BlockQuote,
    UnorderedList {
        indent: usize,
    },
    OrderedList {
        indent: usize,
        number: u32,
    },
    CodeBlock {
        fence_lang: String,
        role: CodeLineRole,
    },
    RawSourceBlock,
    LineComment,
}

/// Inline semantic span referencing exact UTF-8 byte ranges in the sheet source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum InlineSpanKind {
    Bold,
    Emphasis,
    Highlight,
    Deletion,
    InlineComment,
    InlineCode,
    RawSourceInline,
    Annotation,
    EquationInline,
    TableRef,
    Link { label_range: Range<usize> },
    FootnoteRef { object_id: Option<ObjectId> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticSpan {
    /// Full source range including delimiters.
    pub full_range: Range<usize>,
    /// Inner content range excluding delimiters.
    pub content_range: Range<usize>,
    pub kind: InlineSpanKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedBlock {
    pub block_index: usize,
    /// Half-open byte range of this line/paragraph (excluding trailing `\n`).
    pub source_range: Range<usize>,
    pub kind: BlockKind,
    pub spans: Vec<SemanticSpan>,
}

/// Heading extracted from a sheet for outline, TOC, and internal link resolution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedHeading {
    pub level: u8,
    pub title: String,
    pub byte_range: Range<usize>,
}

/// Complete lossless syntax parse of a `SheetSnapshot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedDocument {
    pub blocks: Vec<ParsedBlock>,
    pub headings: Vec<ExtractedHeading>,
}

impl ParsedDocument {
    /// Derive the display title for a sheet (first non-empty heading or first non-empty line, never forced).
    pub fn derived_title<'a>(&self, source: &'a str) -> &'a str {
        if let Some(h) = self.headings.first() {
            let trimmed = source[h.byte_range.clone()].trim();
            if !trimmed.is_empty() {
                return trimmed;
            }
        }
        for block in &self.blocks {
            let trimmed = source[block.source_range.clone()].trim();
            if !trimmed.is_empty() {
                return trimmed;
            }
        }
        "无标题"
    }
}

/// Parse a `SheetSnapshot` into a lossless `ParsedDocument`.
pub fn parse_xl(snapshot: &SheetSnapshot) -> ParsedDocument {
    let source = snapshot.text_string();
    parse_xl_str(&source, &snapshot.objects)
}

/// Parse raw XL source text + attached inline objects.
pub fn parse_xl_str(source: &str, objects: &[InlineObject]) -> ParsedDocument {
    let mut blocks = Vec::new();
    let mut headings = Vec::new();

    let mut start = 0usize;
    let mut line_ranges = Vec::new();
    for (idx, ch) in source.char_indices() {
        if ch == '\n' {
            line_ranges.push(start..idx);
            start = idx + 1;
        }
    }
    line_ranges.push(start..source.len());

    let mut active_fence: Option<(char, usize, String)> = None;

    for (block_index, range) in line_ranges.into_iter().enumerate() {
        let line = &source[range.clone()];
        let kind = if let Some((fence_ch, fence_len, ref lang)) = active_fence {
            let trimmed = line.trim();
            let is_closing =
                trimmed.len() >= fence_len && trimmed.bytes().all(|b| b == fence_ch as u8);
            if is_closing {
                let closing_lang = lang.clone();
                active_fence = None;
                BlockKind::CodeBlock {
                    fence_lang: closing_lang,
                    role: CodeLineRole::FenceClose,
                }
            } else {
                BlockKind::CodeBlock {
                    fence_lang: lang.clone(),
                    role: CodeLineRole::Body,
                }
            }
        } else if let Some((fence_ch, fence_len, lang)) = parse_fence_open(line) {
            active_fence = Some((fence_ch, fence_len, lang.clone()));
            BlockKind::CodeBlock {
                fence_lang: lang,
                role: CodeLineRole::FenceOpen,
            }
        } else {
            classify_block(line, range.start)
        };

        let spans = match &kind {
            BlockKind::CodeBlock { .. } | BlockKind::LineComment | BlockKind::Divider => Vec::new(),
            _ => parse_inline_spans(line, range.start, objects),
        };

        if let BlockKind::Heading { level, title_range } = &kind {
            headings.push(ExtractedHeading {
                level: *level,
                title: source[title_range.clone()].trim().to_string(),
                byte_range: title_range.clone(),
            });
        }

        blocks.push(ParsedBlock {
            block_index,
            source_range: range,
            kind,
            spans,
        });
    }

    ParsedDocument { blocks, headings }
}

/// Detect a multi-line code fence opener: 3+ backticks (```` ```lang ````) or 3+ single quotes (`'''lang`).
fn parse_fence_open(line: &str) -> Option<(char, usize, String)> {
    let trimmed = line.trim_start();
    let first = trimmed.chars().next()?;
    if first != '`' && first != '\'' {
        return None;
    }
    let count = trimmed.bytes().take_while(|&b| b == first as u8).count();
    if count < 3 {
        return None;
    }
    let rest = &trimmed[count..];
    // Standard CommonMark rule: backtick info string cannot contain backticks
    if first == '`' && rest.contains('`') {
        return None;
    }
    let lang = rest.split_whitespace().next().unwrap_or("").to_string();
    Some((first, count, lang))
}

fn classify_block(line: &str, base: usize) -> BlockKind {
    // X26: Single-line Ulysses XL code block starting with `` or ''
    if let Some(rest) = line.strip_prefix("``") {
        return BlockKind::CodeBlock {
            fence_lang: rest.trim().to_string(),
            role: CodeLineRole::SingleLine,
        };
    }
    if let Some(rest) = line.strip_prefix("''") {
        return BlockKind::CodeBlock {
            fence_lang: rest.trim().to_string(),
            role: CodeLineRole::SingleLine,
        };
    }

    // X28: Raw source block starting with ~~
    if line.starts_with("~~") {
        return BlockKind::RawSourceBlock;
    }

    // X24: Line comment starting with %%
    if line.starts_with("%%") {
        return BlockKind::LineComment;
    }

    // X07: Divider ----
    let trimmed = line.trim();
    if trimmed.len() >= 4 && trimmed.bytes().all(|b| b == b'-') {
        return BlockKind::Divider;
    }

    // X01-X06: Headings # .. ###### (7+ hashes stay Paragraph)
    let hash_count = line.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hash_count) {
        let after = &line[hash_count..];
        // Allow `# 标题` or `#标题` (immediately adjacent CJK as required by X01-X06)
        if after.is_empty() || after.starts_with(' ') || !after.starts_with('#') {
            let content_offset = hash_count + usize::from(after.starts_with(' '));
            return BlockKind::Heading {
                level: hash_count as u8,
                title_range: (base + content_offset)..(base + line.len()),
            };
        }
    }

    // X14: Blockquote >
    if line.starts_with("> ") || line == ">" {
        return BlockKind::BlockQuote;
    }

    // X12-X13: Unordered / Ordered list
    let indent = line
        .bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .count();
    let indent_cols: usize = line[..indent]
        .bytes()
        .map(|b| if b == b'\t' { 2 } else { 1 })
        .sum();
    let rest = &line[indent..];
    if rest.starts_with("- ") || rest.starts_with("* ") {
        return BlockKind::UnorderedList {
            indent: indent_cols,
        };
    }
    let digits_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits_len > 0
        && rest[digits_len..].starts_with(". ")
        && let Ok(num) = rest[..digits_len].parse::<u32>()
    {
        return BlockKind::OrderedList {
            indent: indent_cols,
            number: num,
        };
    }

    BlockKind::Paragraph
}

pub fn parse_inline_spans(line: &str, base: usize, objects: &[InlineObject]) -> Vec<SemanticSpan> {
    let mut spans = Vec::new();
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        // Backslash escape: skip next UTF-8 char literally.
        if bytes[i] == b'\\' && i + 1 < len {
            let next_char_len = line[i + 1..].chars().next().map_or(1, char::len_utf8);
            i += 1 + next_char_len;
            continue;
        }

        // X25: Inline code `...` isolates XL markers inside it.
        if bytes[i] == b'`'
            && let Some(close_rel) = line[i + 1..].find('`')
        {
            let end = i + 1 + close_rel + 1;
            spans.push(SemanticSpan {
                full_range: (base + i)..(base + end),
                content_range: (base + i + 1)..(base + end - 1),
                kind: InlineSpanKind::InlineCode,
            });
            i = end;
            continue;
        }

        // X18: (fn) footnote marker, X20: (tbl) table marker (only outside code/escapes).
        if line[i..].starts_with("(fn)") {
            let abs_start = base + i;
            let abs_end = abs_start + 4;
            let obj_id = objects
                .iter()
                .find(|o| {
                    o.start.0 == abs_start
                        && o.end.0 == abs_end
                        && matches!(o.kind, ObjectKind::Footnote { .. })
                })
                .map(|o| o.id.clone());
            spans.push(SemanticSpan {
                full_range: abs_start..abs_end,
                content_range: abs_start..abs_end,
                kind: InlineSpanKind::FootnoteRef { object_id: obj_id },
            });
            i += 4;
            continue;
        }
        if line[i..].starts_with("(tbl)") {
            let abs_start = base + i;
            let abs_end = abs_start + 5;
            spans.push(SemanticSpan {
                full_range: abs_start..abs_end,
                content_range: abs_start..abs_end,
                kind: InlineSpanKind::TableRef,
            });
            i += 5;
            continue;
        }

        // X19: $$latex$$ equation
        if line[i..].starts_with("$$")
            && let Some(close_rel) = find_unescaped(&line[i + 2..], "$$")
            && close_rel > 0
        {
            let content_start = base + i + 2;
            let content_end = base + i + 2 + close_rel;
            let full_end = content_end + 2;
            spans.push(SemanticSpan {
                full_range: (base + i)..full_end,
                content_range: content_start..content_end,
                kind: InlineSpanKind::EquationInline,
            });
            i += 2 + close_rel + 2;
            continue;
        }

        // X22: {annotated text}
        if bytes[i] == b'{'
            && let Some(close_rel) = find_unescaped(&line[i + 1..], "}")
            && close_rel > 0
        {
            let content_start = base + i + 1;
            let content_end = base + i + 1 + close_rel;
            let full_end = content_end + 1;
            spans.push(SemanticSpan {
                full_range: (base + i)..full_end,
                content_range: content_start..content_end,
                kind: InlineSpanKind::Annotation,
            });
            i += 1 + close_rel + 1;
            continue;
        }

        // X27: ~raw inline~
        if bytes[i] == b'~'
            && !line[i..].starts_with("~~")
            && let Some(close_rel) = find_unescaped(&line[i + 1..], "~")
            && close_rel > 0
        {
            let content_start = base + i + 1;
            let content_end = base + i + 1 + close_rel;
            let full_end = content_end + 1;
            spans.push(SemanticSpan {
                full_range: (base + i)..full_end,
                content_range: content_start..content_end,
                kind: InlineSpanKind::RawSourceInline,
            });
            i += 1 + close_rel + 1;
            continue;
        }

        // Paired two-char markers: **, ::, ||, ++
        let two_char_pair = if line[i..].starts_with("**") {
            Some(("**", InlineSpanKind::Bold))
        } else if line[i..].starts_with("::") {
            Some(("::", InlineSpanKind::Highlight))
        } else if line[i..].starts_with("||") {
            Some(("||", InlineSpanKind::Deletion))
        } else if line[i..].starts_with("++") {
            Some(("++", InlineSpanKind::InlineComment))
        } else {
            None
        };

        if let Some((delim, kind)) = two_char_pair
            && let Some(close_rel) = find_unescaped(&line[i + 2..], delim)
            && close_rel > 0
        {
            let content_start = base + i + 2;
            let content_end = base + i + 2 + close_rel;
            let full_end = content_end + 2;
            spans.push(SemanticSpan {
                full_range: (base + i)..full_end,
                content_range: content_start..content_end,
                kind,
            });
            i += 2 + close_rel + 2;
            continue;
        }

        // X09: _emphasis_
        if bytes[i] == b'_'
            && let Some(close_rel) = find_unescaped(&line[i + 1..], "_")
            && close_rel > 0
        {
            let content_start = base + i + 1;
            let content_end = base + i + 1 + close_rel;
            let full_end = content_end + 1;
            spans.push(SemanticSpan {
                full_range: (base + i)..full_end,
                content_range: content_start..content_end,
                kind: InlineSpanKind::Emphasis,
            });
            i += 1 + close_rel + 1;
            continue;
        }

        // X15: [link label]
        if bytes[i] == b'['
            && let Some(close_rel) = find_unescaped(&line[i + 1..], "]")
            && close_rel > 0
        {
            let content_start = base + i + 1;
            let content_end = base + i + 1 + close_rel;
            let full_end = content_end + 1;
            spans.push(SemanticSpan {
                full_range: (base + i)..full_end,
                content_range: content_start..content_end,
                kind: InlineSpanKind::Link {
                    label_range: content_start..content_end,
                },
            });
            i += 1 + close_rel + 1;
            continue;
        }

        let ch_len = line[i..].chars().next().map_or(1, char::len_utf8);
        i += ch_len;
    }

    spans
}

fn find_unescaped(haystack: &str, needle: &str) -> Option<usize> {
    let mut i = 0usize;
    let bytes = haystack.as_bytes();
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let next_len = haystack[i + 1..].chars().next().map_or(1, char::len_utf8);
            i += 1 + next_len;
            continue;
        }
        if haystack[i..].starts_with(needle) {
            return Some(i);
        }
        let ch_len = haystack[i..].chars().next().map_or(1, char::len_utf8);
        i += ch_len;
    }
    None
}

/// Apply or toggle an inline XL wrapper (e.g. `**` for bold, `_` for emphasis) on `[start, end)`.
pub fn wrap_selection_text(selected: &str, prefix: &str, suffix: &str) -> String {
    if selected.starts_with(prefix)
        && selected.ends_with(suffix)
        && selected.len() >= prefix.len() + suffix.len()
    {
        selected[prefix.len()..selected.len() - suffix.len()].to_string()
    } else {
        format!("{prefix}{selected}{suffix}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coords::ByteOffset;
    use crate::model::{GroupId, SheetId, SubDocument};

    #[test]
    fn parses_headings_inline_styles_and_code_isolation() {
        let src = "# 卷首\n##潮汐\n####### 不是标题\n**粗体** _斜体_ ||删节|| ++评论++ `(fn)` (fn) [内链]\n----\n%% 整段注释";
        let fn_pos = src.rfind("(fn)").unwrap();
        let mut snap = SheetSnapshot::new(SheetId("s1".into()), GroupId("g1".into()), src);
        snap.objects.push(InlineObject {
            id: ObjectId("fn1".into()),
            start: ByteOffset(fn_pos),
            end: ByteOffset(fn_pos + 4),
            kind: ObjectKind::Footnote {
                body: SubDocument::new("海图"),
            },
        });

        let parsed = parse_xl(&snap);
        assert_eq!(parsed.headings.len(), 2);
        assert_eq!(parsed.headings[0].level, 1);
        assert_eq!(parsed.headings[0].title, "卷首");
        assert_eq!(parsed.headings[1].level, 2);
        assert_eq!(parsed.headings[1].title, "潮汐");
        assert_eq!(parsed.blocks[2].kind, BlockKind::Paragraph);
        assert_eq!(parsed.blocks[4].kind, BlockKind::Divider);
        assert_eq!(parsed.blocks[5].kind, BlockKind::LineComment);

        // Line 3 spans: Bold, Emphasis, Deletion, InlineComment, InlineCode (`(fn)`), FootnoteRef, Link
        let spans = &parsed.blocks[3].spans;
        assert!(spans.iter().any(|s| matches!(s.kind, InlineSpanKind::Bold)));
        assert!(
            spans
                .iter()
                .any(|s| matches!(s.kind, InlineSpanKind::Emphasis))
        );
        assert!(
            spans
                .iter()
                .any(|s| matches!(s.kind, InlineSpanKind::Deletion))
        );
        assert!(
            spans
                .iter()
                .any(|s| matches!(s.kind, InlineSpanKind::InlineComment))
        );
        assert!(
            spans
                .iter()
                .any(|s| matches!(s.kind, InlineSpanKind::InlineCode))
        );
        // Only the second (fn) outside backticks is recognized as FootnoteRef
        let fn_refs: Vec<_> = spans
            .iter()
            .filter(|s| matches!(s.kind, InlineSpanKind::FootnoteRef { .. }))
            .collect();
        assert_eq!(fn_refs.len(), 1);
        assert_eq!(
            fn_refs[0].kind,
            InlineSpanKind::FootnoteRef {
                object_id: Some(ObjectId("fn1".into()))
            }
        );
    }
}
