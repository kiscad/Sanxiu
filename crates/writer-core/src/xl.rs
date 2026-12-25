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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list: Option<ListLine>,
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
    parse_blocks(source, objects, false)
}

/// Keep link destinations out of the styled spans of the surrounding prose.
pub fn parse_for_display(snapshot: &SheetSnapshot) -> ParsedDocument {
    parse_blocks(&snapshot.text_string(), &snapshot.objects, true)
}

fn parse_blocks(source: &str, objects: &[InlineObject], display: bool) -> ParsedDocument {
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

    let mut scanner = BlockScanner::default();

    for (block_index, range) in line_ranges.into_iter().enumerate() {
        let line = &source[range.clone()];
        let (kind, list) = scanner.scan(line, range.start, objects);

        let spans = match &kind {
            BlockKind::CodeBlock { .. }
            | BlockKind::RawSourceBlock
            | BlockKind::LineComment
            | BlockKind::Divider => Vec::new(),
            _ if display => display_spans(line, range.start, objects),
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
            list,
            spans,
        });
    }

    ParsedDocument { blocks, headings }
}

/// The physical line's place in a list, independent of its content type. A
/// fenced listing can start a new item or continue a preceding one. All of
/// its lines share one owner, even if code looks like XL syntax.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListLine {
    pub start: usize,
    pub end: usize,
    /// Logical indentation of the item, in columns.
    pub indent: usize,
    /// Structural indentation in source bytes, excluding code indentation.
    pub leading: usize,
    /// Absolute offset of the visible text (after any marker and task).
    pub body: usize,
    pub depth: usize,
    pub number: Option<u32>,
    pub task: Option<Task>,
    pub owner: usize,
    pub continued: bool,
    pub code: Option<CodeLineRole>,
}

impl ListLine {
    pub fn marker_end(self) -> usize {
        self.body
            - if self.task.is_some() {
                Task::PREFIX_LEN
            } else {
                0
            }
    }

    /// Width of the continuation prefix in columns. Task syntax belongs to
    /// the content, unlike the list marker itself.
    pub fn content_column(self) -> usize {
        self.indent + self.marker_end() - self.start - self.leading
    }

    fn continuation(self, start: usize, len: usize, leading: usize) -> Self {
        Self {
            start,
            end: start + len,
            leading,
            body: start + leading,
            task: None,
            number: None,
            continued: true,
            code: None,
            ..self
        }
    }
}

struct Fence {
    ch: char,
    len: usize,
    lang: String,
    /// Number of structural columns before the first code character.
    prefix: usize,
    first_body: bool,
}

/// Stateful classifier shared by the parser and the editor. The projection
/// only needs the list metadata, not a second pass over inline spans.
#[derive(Default)]
pub struct BlockScanner {
    active_fence: Option<Fence>,
    stack: Vec<ListLine>,
    index: usize,
    markdown_quote_depth: usize,
}

impl BlockScanner {
    pub fn classify(&mut self, line: &str, base: usize) -> BlockKind {
        self.scan(line, base, &[]).0
    }

    /// For Markdown resource discovery, treat tilde fences and indented
    /// examples as code without changing the XL editor's raw-source syntax.
    pub fn classify_markdown(&mut self, line: &str, base: usize) -> BlockKind {
        let mut body = line;
        let mut depth = 0;
        while (self.active_fence.is_none() || depth < self.markdown_quote_depth)
            && markdown_indent(body) < 4
            && let Some(inner) = body.trim_start_matches(' ').strip_prefix('>')
        {
            depth += 1;
            body = inner.strip_prefix([' ', '\t']).unwrap_or(inner);
        }
        if depth != self.markdown_quote_depth {
            self.markdown_quote_depth = depth;
            self.active_fence = None;
            self.stack.clear();
        }
        self.scan_line(body, base + line.len() - body.len(), &[], true)
            .0
    }

    pub fn scan(
        &mut self,
        line: &str,
        base: usize,
        objects: &[InlineObject],
    ) -> (BlockKind, Option<ListLine>) {
        self.scan_line(line, base, objects, false)
    }

    fn scan_line(
        &mut self,
        line: &str,
        base: usize,
        objects: &[InlineObject],
        markdown: bool,
    ) -> (BlockKind, Option<ListLine>) {
        let index = self.index;
        self.index += 1;
        if let Some(fence) = &mut self.active_fence {
            let trimmed = line.trim();
            let closing = trimmed.len() >= fence.len
                && trimmed.bytes().all(|b| b == fence.ch as u8)
                && (!markdown || markdown_indent(line) < fence.prefix + 4);
            let role = if closing {
                CodeLineRole::FenceClose
            } else {
                CodeLineRole::Body
            };
            // Pasted Logseq snippets can be flush left. Determine their
            // base indentation once, so leading spaces on later lines keep
            // their meaning (e.g. a Python function body).
            if fence.first_body && !trimmed.is_empty() {
                fence.first_body = false;
                let leading = line.len() - line.trim_start_matches([' ', '\t']).len();
                fence.prefix = fence.prefix.min(indent_columns(&line[..leading]));
            }
            let list = self.stack.last().map(|parent| {
                let mut row =
                    parent.continuation(base, line.len(), indent_bytes(line, fence.prefix));
                row.code = Some(role);
                row
            });
            let fence_lang = fence.lang.clone();
            if closing {
                self.active_fence = None;
            }
            return (BlockKind::CodeBlock { fence_lang, role }, list);
        }

        if markdown
            && markdown_indent(line) >= 4 + self.stack.last().map_or(0, |p| p.content_column())
        {
            return (
                BlockKind::CodeBlock {
                    fence_lang: String::new(),
                    role: CodeLineRole::SingleLine,
                },
                None,
            );
        }
        let kind = classify_block(line, base);
        let mut list = match kind {
            BlockKind::UnorderedList { indent } | BlockKind::OrderedList { indent, .. } => {
                while self.stack.last().is_some_and(|p| p.indent >= indent) {
                    self.stack.pop();
                }
                let prefix = list_prefix(line, base, objects);
                let row = ListLine {
                    start: base,
                    end: base + line.len(),
                    leading: prefix.leading,
                    indent,
                    task: prefix.task,
                    body: base + prefix.len_bytes,
                    depth: self.stack.len(),
                    number: match kind {
                        BlockKind::OrderedList { number, .. } => Some(number),
                        _ => None,
                    },
                    owner: index,
                    continued: false,
                    code: None,
                };
                self.stack.push(row);
                Some(row)
            }
            BlockKind::Paragraph if !self.stack.is_empty() && line.starts_with([' ', '\t']) => {
                let leading = line.len() - line.trim_start_matches([' ', '\t']).len();
                let cols = indent_columns(&line[..leading]);
                self.stack
                    .last()
                    .filter(|row| cols >= row.indent + 2)
                    .map(|parent| parent.continuation(base, line.len(), leading))
            }
            _ => None,
        };
        if list.is_none() {
            self.stack.clear();
        }
        let body = list.map_or(line, |r| &line[r.body - base..]);
        if let Some((ch, len, lang)) = parse_fence_open(body, markdown) {
            let prefix = list.as_mut().map_or(0, |row| {
                row.code = Some(CodeLineRole::FenceOpen);
                if row.continued {
                    indent_columns(&line[..row.leading])
                } else {
                    row.content_column()
                }
            });
            self.active_fence = Some(Fence {
                ch,
                len,
                lang: lang.clone(),
                prefix,
                first_body: true,
            });
            (
                BlockKind::CodeBlock {
                    fence_lang: lang,
                    role: CodeLineRole::FenceOpen,
                },
                list,
            )
        } else {
            (kind, list)
        }
    }
}

fn markdown_indent(line: &str) -> usize {
    let mut columns = 0;
    for byte in line.bytes() {
        match byte {
            b' ' => columns += 1,
            b'\t' => columns += 4 - columns % 4,
            _ => break,
        }
    }
    columns
}

fn indent_columns(whitespace: &str) -> usize {
    whitespace
        .bytes()
        .map(|b| if b == b'\t' { 2 } else { 1 })
        .sum()
}

/// Hide only list padding. Leave the code's own indentation visible and
/// never trim a partially indented line from a pasted, flush-left snippet.
fn indent_bytes(line: &str, columns: usize) -> usize {
    let mut remaining = columns;
    for (i, byte) in line.bytes().enumerate() {
        if remaining == 0 {
            return i;
        }
        let width = match byte {
            b' ' => 1,
            b'\t' => 2,
            _ => return 0,
        };
        if width > remaining {
            return 0;
        }
        remaining -= width;
    }
    line.len()
}

/// Detect a multi-line code fence opener: 3+ backticks (```` ```lang ````) or 3+ single quotes (`'''lang`).
fn parse_fence_open(line: &str, markdown: bool) -> Option<(char, usize, String)> {
    let trimmed = line.trim_start();
    let first = trimmed.chars().next()?;
    if first != '`' && first != '\'' && !(markdown && first == '~') {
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

    // X07: XL horizontal rules and the common three-hyphen Markdown form.
    let trimmed = line.trim();
    if trimmed.len() >= 3 && trimmed.bytes().all(|b| b == b'-') {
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
    let indent_cols = indent_columns(&line[..indent]);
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Task {
    Todo,
    Doing,
    Done,
}

impl Task {
    pub const PREFIX_LEN: usize = 4;
}

/// Byte lengths relative to the start of a classified XL list item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListPrefix {
    /// Indentation only. A tab occupies a single source byte.
    pub leading: usize,
    /// Indentation, bullet or ordinal, and optional task state.
    pub len_bytes: usize,
    pub task: Option<Task>,
}

/// For lines classified as `UnorderedList` or `OrderedList` by `BlockScanner`.
/// `start` is the absolute byte offset of the line, before indentation.
pub fn list_prefix(line: &str, start: usize, objects: &[InlineObject]) -> ListPrefix {
    let trimmed = line.trim_start_matches([' ', '\t']);
    let leading = line.len() - trimmed.len();
    let marker_end = leading + trimmed.find(' ').map_or(0, |i| i + 1);
    let task = list_task(&line[marker_end..], start + marker_end, objects);
    ListPrefix {
        leading,
        len_bytes: marker_end + task.map_or(0, |_| Task::PREFIX_LEN),
        task,
    }
}

/// Read the first four bytes after the list marker. A real link such as
/// `[x]` and other anchored objects take precedence over task syntax.
/// `body_start` and the object ranges are absolute source byte offsets.
pub fn list_task(body: &str, body_start: usize, objects: &[InlineObject]) -> Option<Task> {
    let task = match body.as_bytes().get(..Task::PREFIX_LEN)? {
        b"[ ] " => Task::Todo,
        b"[-] " => Task::Doing,
        b"[x] " | b"[X] " => Task::Done,
        _ => return None,
    };
    let end = body_start.checked_add(Task::PREFIX_LEN)?;
    if objects
        .iter()
        .any(|obj| obj.start.0 < end && obj.end.0 > body_start)
    {
        return None;
    }
    Some(task)
}

/// X19. Single-dollar math uses tight delimiters. In particular, the second
/// dollar in "$5 to $10" cannot be a closing delimiter. A doubled delimiter
/// may enclose spaces. Neither form can consume a code span or another opener.
fn equation_range(src: &str, width: usize) -> Option<Range<usize>> {
    if width > 2 {
        return None;
    }
    let inner = &src[width..];
    if width == 1 && inner.starts_with(char::is_whitespace) {
        return None;
    }
    let mut chars = inner.char_indices();
    while let Some((i, ch)) = chars.next() {
        match ch {
            '\\' => {
                chars.next();
            }
            '`' | '\n' | '\r' => return None,
            '$' => {
                let count = inner[i..].bytes().take_while(|&c| c == b'$').count();
                if count != width || inner[..i].trim().is_empty() {
                    return None;
                }
                if width == 1
                    && (inner[..i].ends_with(char::is_whitespace)
                        || inner.as_bytes().get(i + 1).is_some_and(u8::is_ascii_digit))
                {
                    return None;
                }
                return Some(width..width + i);
            }
            _ => {}
        }
    }
    None
}

pub fn parse_inline_spans(line: &str, base: usize, objects: &[InlineObject]) -> Vec<SemanticSpan> {
    scan_inline_spans(line, base, objects, false)
}

impl SemanticSpan {
    /// Only complete, labelled Markdown links have a destination to hide.
    pub fn has_link_destination(&self) -> bool {
        matches!(self.kind, InlineSpanKind::Link { .. })
            && self.full_range.end > self.content_range.end + 1
    }
}

/// Preserve the original XL boundaries for editing and export. For display,
/// include destinations and discover links inside surrounding formatting.
fn display_spans(line: &str, base: usize, objects: &[InlineObject]) -> Vec<SemanticSpan> {
    fn nested(
        line: &str,
        base: usize,
        parent: &SemanticSpan,
        depth: u8,
        out: &mut Vec<SemanticSpan>,
    ) {
        if depth >= 48
            || !matches!(
                parent.kind,
                InlineSpanKind::Bold
                    | InlineSpanKind::Emphasis
                    | InlineSpanKind::Annotation
                    | InlineSpanKind::Highlight
                    | InlineSpanKind::Deletion
                    | InlineSpanKind::InlineComment
            )
        {
            return;
        }
        let r = &parent.content_range;
        let inner = &line[r.start - base..r.end - base];
        if inner.contains("](") {
            for child in scan_inline_spans(inner, r.start, &[], true) {
                if child.has_link_destination() {
                    out.push(child);
                } else {
                    nested(inner, r.start, &child, depth + 1, out);
                }
            }
        }
    }
    let mut spans = scan_inline_spans(line, base, objects, true);
    if line.contains("](") {
        let mut extra = Vec::new();
        for span in &spans {
            nested(line, base, span, 0, &mut extra);
        }
        if !extra.is_empty() {
            spans.extend(extra);
            spans.sort_by_key(|s| s.full_range.start);
        }
    }
    spans
}

/// Ranges of complete Markdown links in a plain text field such as a table cell.
pub fn display_links(text: &str) -> Vec<SemanticSpan> {
    if !text.contains("](") {
        return Vec::new();
    }
    let mut base = 0;
    let mut links = Vec::new();
    for line in text.split('\n') {
        if line.contains("](") {
            links.extend(
                display_spans(line, base, &[])
                    .into_iter()
                    .filter(SemanticSpan::has_link_destination),
            );
        }
        base += line.len() + 1;
    }
    links
}

// Include balanced parentheses in paths, escaped delimiters, angle-bracket
// destinations and an optional quoted title. Never cross a physical line.
fn link_suffix(tail: &str) -> Option<(usize, &str)> {
    let inner = tail.strip_prefix('(')?;
    let mut depth = 0;
    let mut closing = None;
    let mut title = None;
    let mut escaped = false;
    for (i, c) in inner.char_indices() {
        if matches!(c, '\n' | '\r') {
            return None;
        }
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if let Some(end) = closing {
            if c == end {
                closing = None;
            }
        } else {
            match c {
                '<' if inner[..i].trim().is_empty() => closing = Some('>'),
                '"' | '\'' if depth == 0 && inner[..i].ends_with(char::is_whitespace) => {
                    closing = Some(c);
                    title = Some(i);
                }
                '(' => depth += 1,
                ')' if depth == 0 => {
                    let raw = inner[..i].trim_end();
                    let target = match title {
                        Some(start) if raw.ends_with(['"', '\'']) => &inner[..start],
                        _ => raw,
                    };
                    return Some((i + 2, target.trim()));
                }
                ')' => depth -= 1,
                _ => {}
            }
        }
    }
    None
}

/// Exporters parse the label and the parenthesized destination separately.
/// Keep the label but consume the entire local-only citation destination.
pub fn local_citation_suffix(tail: &str) -> Option<usize> {
    let (len, target) = link_suffix(tail)?;
    target
        .trim_start_matches('<')
        .starts_with("writer-local://citation/")
        .then_some(len)
}

fn link_suffix_len(tail: &str) -> Option<usize> {
    link_suffix(tail).map(|(len, _)| len)
}

/// Return just the destination from a complete parenthesized Markdown
/// suffix. Keep a subslice so migration can replace only those UTF-8 bytes.
pub fn markdown_link_target(suffix: &str) -> Option<&str> {
    let (len, mut url) = link_suffix(suffix)?;
    if len != suffix.len() {
        return None;
    }
    if let Some(body) = url.strip_prefix('<').and_then(|s| s.strip_suffix('>')) {
        url = body;
    }
    (!url.is_empty()).then_some(url)
}

// An inline code closer must use the same number of backticks. This also
// isolates single backticks and Markdown examples inside a longer span.
fn code_content(tail: &str, width: usize) -> Option<Range<usize>> {
    let mut offset = width;
    while let Some(next) = tail[offset..].find('`') {
        let pos = offset + next;
        let count = tail[pos..].bytes().take_while(|&b| b == b'`').count();
        if count == width {
            return Some(width..pos);
        }
        offset = pos + count;
    }
    None
}

fn scan_inline_spans(
    line: &str,
    base: usize,
    objects: &[InlineObject],
    display: bool,
) -> Vec<SemanticSpan> {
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
        if bytes[i] == b'`' {
            let width = line[i..].bytes().take_while(|&b| b == b'`').count();
            if let Some(inner) = code_content(&line[i..], width) {
                let start = base + i;
                spans.push(SemanticSpan {
                    full_range: start..start + inner.end + width,
                    content_range: start + inner.start..start + inner.end,
                    kind: InlineSpanKind::InlineCode,
                });
                i += inner.end + width;
            } else {
                i += width;
            }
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

        if bytes[i] == b'$' {
            let width = line[i..].bytes().take_while(|&c| c == b'$').count();
            if let Some(inner) = equation_range(&line[i..], width) {
                let start = base + i;
                spans.push(SemanticSpan {
                    full_range: start..start + inner.end + width,
                    content_range: start + inner.start..start + inner.end,
                    kind: InlineSpanKind::EquationInline,
                });
                i += inner.end + width;
            } else {
                // Never reinterpret the second half of an unmatched $$ as $.
                i += width;
            }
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
            && (close_rel > 0 || line[..i].ends_with('!'))
        {
            let content_start = base + i + 1;
            let content_end = base + i + 1 + close_rel;
            let label_end = content_end + 1;
            let suffix = &line[label_end - base..];
            let anchored = (suffix.starts_with("(fn)") || suffix.starts_with("(tbl)"))
                && objects.iter().any(|o| o.start.0 == label_end);
            let suffix_len = if anchored {
                0
            } else {
                link_suffix_len(suffix).unwrap_or(0)
            };
            // XL object offsets include only the label. Even when that is
            // the emitted span, do not reparse URL punctuation as a style
            // that could swallow the start of a following private comment.
            if close_rel == 0 {
                i = label_end - base + suffix_len;
                continue;
            }
            let full_end = if display && !line[..i].ends_with('!') {
                label_end + suffix_len
            } else {
                label_end
            };
            spans.push(SemanticSpan {
                full_range: (base + i)..full_end,
                content_range: content_start..content_end,
                kind: InlineSpanKind::Link {
                    label_range: content_start..content_end,
                },
            });
            i = label_end - base + suffix_len;
            continue;
        }

        let ch_len = line[i..].chars().next().map_or(1, char::len_utf8);
        i += ch_len;
    }

    spans
}

/// Collect the disjoint math spans used by the editor, including equations
/// inside styled text. Keep the ordinary span tree flat for lossless editing
/// and statistics. `line` and `base` match the inputs to `parse_inline_spans`.
pub fn equation_spans(line: &str, base: usize, spans: &[SemanticSpan]) -> Vec<SemanticSpan> {
    fn collect(
        line: &str,
        base: usize,
        spans: &[SemanticSpan],
        out: &mut Vec<SemanticSpan>,
        depth: usize,
    ) {
        if depth > 48 || !line.contains('$') {
            return;
        }
        // Display spans can also include links nested in these styles.
        // Walk each parent once so that a formula in a label appears once.
        let mut covered = base;
        for span in spans {
            if span.full_range.start < covered {
                continue;
            }
            covered = span.full_range.end;
            match span.kind {
                InlineSpanKind::EquationInline => out.push(span.clone()),
                InlineSpanKind::Bold
                | InlineSpanKind::Emphasis
                | InlineSpanKind::Highlight
                | InlineSpanKind::Annotation
                | InlineSpanKind::Link { .. } => {
                    let start = span.content_range.start;
                    if start >= base
                        && span.content_range.end >= start
                        && let Some(inner) = line.get(start - base..span.content_range.end - base)
                        && inner.contains('$')
                    {
                        let nested = scan_inline_spans(inner, start, &[], true);
                        collect(inner, start, &nested, out, depth + 1);
                    }
                }
                _ => {}
            }
        }
    }

    let mut out = vec![];
    collect(line, base, spans, &mut out, 0);
    out
}

fn find_unescaped(haystack: &str, needle: &str) -> Option<usize> {
    let mut i = 0usize;
    let bytes = haystack.as_bytes();
    // Never let an unclosed formula change the boundaries of hidden
    // comments, deletions or literal source in final exports.
    let can_contain_math = !matches!(needle, "++" | "||" | "~");
    let nested = !matches!(needle, "]" | "~");
    let mut open_label = false;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let next_len = haystack[i + 1..].chars().next().map_or(1, char::len_utf8);
            i += 1 + next_len;
            continue;
        }
        if haystack[i..].starts_with(needle) {
            return Some(i);
        }
        if bytes[i] == b'`' && needle != "~" {
            let width = haystack[i..].bytes().take_while(|&b| b == b'`').count();
            i += code_content(&haystack[i..], width).map_or(width, |r| r.end + width);
            continue;
        }
        if nested && bytes[i] == b'[' {
            open_label = true;
        } else if open_label && bytes[i] == b']' {
            open_label = false;
            if let Some(len) = link_suffix_len(&haystack[i + 1..]) {
                i += 1 + len;
                continue;
            }
        }
        if can_contain_math && matches!(bytes[i], b'+' | b'|') {
            let delimiter = if bytes[i] == b'+' { "++" } else { "||" };
            if haystack[i..].starts_with(delimiter)
                && let Some(end) = find_unescaped(&haystack[i + 2..], delimiter)
                && end > 0
            {
                i += end + 4;
                continue;
            }
        }
        if can_contain_math && bytes[i] == b'$' {
            let width = haystack[i..].bytes().take_while(|&c| c == b'$').count();
            i += equation_range(&haystack[i..], width).map_or(width, |r| r.end + width);
            continue;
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

/// Source byte ranges of Markdown link and image destinations. Preserve
/// angle brackets and quoted titles when replacing a destination. Use the
/// editor's scanner so code samples and escaped labels stay inert.
pub fn markdown_destinations(source: &str) -> Vec<Range<usize>> {
    let mut blocks = BlockScanner::default();
    let mut base = 0;
    let mut ranges = Vec::new();
    for line in source.split('\n') {
        let kind = blocks.classify_markdown(line, base);
        if line.contains("](")
            && !matches!(
                kind,
                BlockKind::CodeBlock { .. } | BlockKind::RawSourceBlock
            )
        {
            // Display parsing intentionally excludes images. Turn just their
            // prefixes into ordinary labels without moving any byte offsets.
            let normalized = line.replace("![](", "[_](").replace("![", " [");
            for span in display_links(&normalized) {
                let suffix = &line[span.content_range.end + 1..span.full_range.end];
                if let Some(url) = markdown_link_target(suffix) {
                    let start = base + (url.as_ptr() as usize - line.as_ptr() as usize);
                    ranges.push(start..start + url.len());
                }
            }
        }
        base += line.len() + 1;
    }
    ranges
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coords::ByteOffset;
    use crate::model::{GroupId, SheetId, SubDocument};

    #[test]
    fn display_links_preserve_xl_boundaries_and_isolate_destinations() {
        let source = concat!(
            r#"[文档](../note_one(1).md "附)注") [网页](https://example.org/a_b)"#,
            "\n",
            r"_内含 [公式 $x_i$](<目录/文件_02(版本.md>)_ 和 [转义](a\)b.md)",
            "\n",
            r"\[忽略](url) `[代码](path)` ![图片](image.png) [未完成](foo [单独] ~[原文](path)~",
        );
        let links = display_links(source);
        let labels = links
            .iter()
            .map(|s| &source[s.content_range.clone()])
            .collect::<Vec<_>>();
        assert_eq!(labels, ["文档", "网页", "公式 $x_i$", "转义"]);
        assert_eq!(
            &source[links[0].full_range.clone()],
            r#"[文档](../note_one(1).md "附)注")"#
        );
        assert_eq!(&source[links[3].full_range.clone()], r"[转义](a\)b.md)");
        let xl = parse_xl_str(source, &[]);
        assert_eq!(&source[xl.blocks[0].spans[0].full_range.clone()], "[文档]");
        let line = "**图示 [计算 $x_i$](file_$y$.md)**";
        let math = equation_spans(line, 0, &display_spans(line, 0, &[]));
        assert_eq!(math.len(), 1);
        assert_eq!(&line[math[0].content_range.clone()], "x_i");
    }

    #[test]
    fn math_spans_isolate_xl_tokens_and_keep_absolute_utf8_ranges() {
        let src = "前言\n  2. 令$x_1^{2}+x_2$，或 $$ \\sigma^\\theta $$；$a\\$b$ _强调_";
        let parsed = parse_xl_str(src, &[]);
        let spans = &parsed.blocks[1].spans;
        assert_eq!(spans.len(), 4);
        for (span, expected, width) in [
            (&spans[0], "x_1^{2}+x_2", 1),
            (&spans[1], r" \sigma^\theta ", 2),
            (&spans[2], r"a\$b", 1),
        ] {
            assert_eq!(span.kind, InlineSpanKind::EquationInline);
            assert_eq!(&src[span.content_range.clone()], expected);
            let marker = "$".repeat(width);
            assert_eq!(
                &src[span.full_range.clone()],
                format!("{marker}{expected}{marker}")
            );
        }
        assert_eq!(spans[3].kind, InlineSpanKind::Emphasis);
    }

    #[test]
    fn nested_equations_protect_outer_styles_without_duplicating_top_level_spans() {
        let src =
            "中文\n_斜体 $x_1$ 和 **$y^2$**_ $z$ [公式 $\\sqrt[3]{a}$] ++$hidden$++ ~ $raw$ ~";
        let doc = parse_xl_str(src, &[]);
        let block = &doc.blocks[1];
        assert_eq!(
            &src[block.spans[0].full_range.clone()],
            "_斜体 $x_1$ 和 **$y^2$**_"
        );
        let math = equation_spans(
            &src[block.source_range.clone()],
            block.source_range.start,
            &block.spans,
        );
        let bodies = math
            .iter()
            .map(|eq| &src[eq.content_range.clone()])
            .collect::<Vec<_>>();
        assert_eq!(bodies, ["x_1", "y^2", "z", r"\sqrt[3]{a}"]);
        let spans = parse_inline_spans("snake_case 与 $x_1$", 0, &[]);
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].kind, InlineSpanKind::EquationInline);
    }

    #[test]
    fn equations_do_not_steal_money_code_escapes_or_incomplete_delimiters() {
        for src in [
            r"\$x\$ 费用 $5 to $10，$12.99",
            r"`$x$` 和 `$$y$$`",
            r"~~$x$",
            "$x$2",
            "$ x$",
            "$x $",
            "$$$$",
            "$$   $$",
            "$$x$",
            "$x$$",
            "$$x\n+ y$$",
            "```txt\n$x$ $$z$$\n```",
        ] {
            assert!(
                !parse_xl_str(src, &[])
                    .blocks
                    .iter()
                    .flat_map(|b| &b.spans)
                    .any(|s| s.kind == InlineSpanKind::EquationInline),
                "{src:?}"
            );
        }
        let line = "$5 and $10 + $x$ and `$code$`";
        let spans = parse_inline_spans(line, 0, &[]);
        assert_eq!(spans.len(), 2);
        assert_eq!(&line[spans[0].content_range.clone()], "x");
        assert_eq!(spans[1].kind, InlineSpanKind::InlineCode);
    }

    #[test]
    fn list_code_suppresses_fake_headings_math_and_tasks_and_restores_the_outline() {
        let src = concat!(
            "- Root\n",
            "\t3. [-] ````md\n",
            "\t   # Literal\n",
            "\t   - [x] $$a^2$$\n",
            "\t   ```\n",
            "\n",
            "\t   ````\n",
            "\t  - Child\n",
            "\t4. Next\n",
            "# Title",
        );
        let parsed = parse_xl_str(src, &[]);
        assert_eq!(parsed.headings.len(), 1);
        assert_eq!(parsed.headings[0].title, "Title");
        let root = parsed.blocks[1].list.unwrap();
        assert!(!root.continued);
        assert_eq!(root.number, Some(3));
        assert_eq!(root.task, Some(Task::Doing));
        assert_eq!(root.depth, 1);
        assert_eq!(root.code, Some(CodeLineRole::FenceOpen));
        for block in &parsed.blocks[2..=6] {
            let row = block.list.unwrap();
            assert_eq!(row.owner, 1);
            assert!(row.continued);
            assert_eq!(row.task, None);
            assert!(block.spans.is_empty());
            assert_eq!(
                row.code,
                Some(if block.block_index == 6 {
                    CodeLineRole::FenceClose
                } else {
                    CodeLineRole::Body
                })
            );
        }
        let row = parsed.blocks[3].list.unwrap();
        assert_eq!(&src[row.body..row.end], "- [x] $$a^2$$");
        assert_eq!(parsed.blocks[7].list.unwrap().depth, 2);
        assert_eq!(parsed.blocks[8].list.unwrap().depth, 1);
        assert!(parsed.blocks[9].list.is_none());
    }

    #[test]
    fn pasted_flush_left_code_keeps_its_own_leading_spaces_and_empty_lines() {
        let src = "- Root\n  - '''python\nif n:\n    print(n)\n\n'''\n  - Next";
        let parsed = parse_xl_str(src, &[]);
        for (block, expected) in
            parsed.blocks[2..=5]
                .iter()
                .zip(["if n:", "    print(n)", "", "'''"])
        {
            let row = block.list.unwrap();
            assert_eq!(&src[row.body..row.end], expected);
            assert_eq!(row.owner, 1);
        }
        assert_eq!(parsed.blocks[6].list.unwrap().owner, 6);
    }

    #[test]
    fn list_prefix_tracks_source_bytes_for_indented_tasks_and_ordinals() {
        for (line, leading, prefix, task) in [
            ("- 写作", 0, "- ", None),
            ("\t  * [ ] 校对", 3, "\t  * [ ] ", Some(Task::Todo)),
            ("   123. [-] 草稿", 3, "   123. [-] ", Some(Task::Doing)),
            ("\t1. [X] ", 1, "\t1. [X] ", Some(Task::Done)),
            ("- [x](https://example.org)", 0, "- ", None),
        ] {
            let parsed = list_prefix(line, 9, &[]);
            assert_eq!(&line[..parsed.len_bytes], prefix);
            assert_eq!(parsed.leading, leading);
            assert_eq!(parsed.task, task);
        }
    }

    #[test]
    fn task_prefixes_respect_the_absolute_boundaries_of_anchored_objects() {
        assert_eq!(list_task("[ ] 计划", 9, &[]), Some(Task::Todo));
        assert_eq!(list_task("[-] 起草", 9, &[]), Some(Task::Doing));
        assert_eq!(list_task("[x] 完成", 9, &[]), Some(Task::Done));
        assert_eq!(list_task("[X] ", 9, &[]), Some(Task::Done));
        assert_eq!(list_task("[x](https://example.org)", 9, &[]), None);
        let object = |start, end| InlineObject {
            id: ObjectId("note".into()),
            start: ByteOffset(start),
            end: ByteOffset(end),
            kind: ObjectKind::Annotation {
                note: SubDocument::new("注"),
            },
        };
        for (start, end) in [(6, 10), (9, 12), (12, 15), (6, 15)] {
            assert_eq!(list_task("[x] 完成", 9, &[object(start, end)]), None);
        }
        assert_eq!(
            list_task("[x] 完成", 9, &[object(4, 9), object(13, 16)]),
            Some(Task::Done)
        );
    }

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

    #[test]
    fn destinations_do_not_modify_code_labels_or_titles() {
        let source = "中文 [x](<a b> \"Title\") **[bold](a(b).txt)** ![](img.png) ![alt](other.png) `[x](no)`\n```\n[x](no)\n```";
        let found = markdown_destinations(source)
            .into_iter()
            .map(|r| &source[r])
            .collect::<Vec<_>>();
        assert_eq!(found, ["a b", "a(b).txt", "img.png", "other.png"]);
    }

    #[test]
    fn markdown_resource_ranges_skip_tilde_and_indented_code() {
        let source = concat!(
            "> ~~~markdown\n> [example](skip.txt)\n> ~~~\n>     [skip](skip.txt)\n",
            "Sample ``[code](skip.txt) and `literal``` here`` [body](body.txt)\n",
            "~~~markdown\n> [example](skip.txt)\n    ~~~\n[still code](skip.txt)\n~~~~\n",
            "\n    ![](skip.png)\n\t[example](skip.txt)\n\n",
            "- ~~~~md\n  ~~~\n  [example](skip.txt)\n  ~~~~\n",
            "  [real](<a b.png> \"title\")\n",
            "~~~\n[unclosed](skip.txt)",
        );
        let found = markdown_destinations(source)
            .into_iter()
            .map(|r| &source[r])
            .collect::<Vec<_>>();
        assert_eq!(found, ["body.txt", "a b.png"]);
    }

    #[test]
    fn image_target_and_migration_share_complete_suffix_boundaries() {
        for (suffix, target) in [
            (r#"(<a b.png> "title )")"#, "a b.png"),
            (r#"(<a b.png> "title \"with\" escapes")"#, "a b.png"),
            ("(image(1).png 'title')", "image(1).png"),
            ("(folder/图 1.png)", "folder/图 1.png"),
        ] {
            assert_eq!(markdown_link_target(suffix), Some(target));
            let line = format!("前缀 ![插图]{suffix}");
            assert_eq!(&line[markdown_destinations(&line)[0].clone()], target);
        }
        for invalid in ["()", "(<>)", "(a.png) trailing", "(a.png", "(a\nb)"] {
            assert_eq!(markdown_link_target(invalid), None);
        }
    }
}
