//! Render sanitized nodes into HTML5, EPUB XHTML, or RTF.
use crate::document::{Block, Inline, Line, MathStyle, Style, text};
use crate::{ExportIr, styles::ExportStyleIr};
use writer_core::ObjectKind;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportOutputWithReport {
    pub content: String,
    pub warnings: Vec<String>,
}

pub fn render_html(ir: &ExportIr, full_document: bool, title: &str) -> ExportOutputWithReport {
    render_html_with_style(ir, full_document, title, &ExportStyleIr::manuscript())
}

pub fn render_html_with_style(
    ir: &ExportIr,
    full_document: bool,
    title: &str,
    style: &ExportStyleIr,
) -> ExportOutputWithReport {
    let (body, _) = html_body(ir, None);
    let content = if full_document {
        format!(
            "<!DOCTYPE html>\n<html><head><meta charset=\"utf-8\"/><title>{}</title><style>{}</style></head>\n<body>\n{body}</body></html>\n",
            escape_html(title),
            style.to_css()
        )
    } else {
        body
    };
    ExportOutputWithReport {
        content,
        warnings: ir.warnings.clone(),
    }
}

pub(super) fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn html_inlines(nodes: &[Inline], epub: bool) -> String {
    let mut body = String::new();
    for node in nodes {
        match node {
            Inline::Text(s) => body.push_str(&escape_html(s).replace('\n', "<br/>")),
            Inline::Code(s) => body.push_str(&format!("<code>{}</code>", escape_html(s))),
            Inline::Math { latex, style } => {
                if let MathStyle::Display(n) = style {
                    // Keep layout self-contained in exported HTML fragments too.
                    body.push_str(&format!(
                        r#"<span class="equation" style="display:grid;grid-template-columns:1fr minmax(0,auto) 1fr;align-items:center;text-indent:0"><span style="grid-column:2;overflow-x:auto">{}</span><span class="equation-number" style="text-align:right;font-size:.88em;font-variant-numeric:tabular-nums">({n})</span></span>"#,
                        crate::math::mathml(latex, true)
                    ));
                } else {
                    body.push_str(&crate::math::mathml(latex, false));
                }
            }
            Inline::Note(id) => {
                let kind = if epub {
                    r#"epub:type="noteref""#
                } else {
                    r#"role="doc-noteref""#
                };
                body.push_str(&format!(
                    "<sup><a {kind} id=\"ref-{id}\" href=\"#fn-{id}\">{id}</a></sup>"
                ));
            }
            Inline::Style(style, children) => {
                let inner = html_inlines(children, epub);
                let tag = match style {
                    Style::Strong => "strong",
                    Style::Emphasis => "em",
                    Style::Comment => "ins",
                    Style::Highlight => "mark",
                    Style::Deletion => "del",
                    Style::Link(Some(url)) => {
                        body.push_str(&format!("<a href=\"{}\">{inner}</a>", escape_html(url)));
                        continue;
                    }
                    Style::Link(None) => {
                        body.push_str(&inner);
                        continue;
                    }
                };
                body.push_str(&format!("<{tag}>{inner}</{tag}>"));
            }
        }
    }
    body
}

pub(super) fn html_body(ir: &ExportIr, epub_depth: Option<u8>) -> (String, String) {
    let (mut body, nav) = html_blocks(&ir.blocks, epub_depth, true);
    for (idx, note) in ir.notes.iter().enumerate() {
        let id = idx + 1;
        let kind = if epub_depth.is_some() {
            r#"epub:type="footnote""#
        } else {
            r#"role="doc-footnote""#
        };
        let (content, _) = html_blocks(note, epub_depth, false);
        body.push_str(&format!(
            "<aside {kind} id=\"fn-{id}\">{content}<a href=\"#ref-{id}\">↩ {id}</a></aside>\n"
        ));
    }
    (body, nav)
}

/// Like XL, a tab counts as two columns. Imported lists can jump several
/// columns at once, so use the actual indent instead of dividing it by two.
fn indent_columns(text: &str) -> usize {
    text.bytes()
        .take_while(|b| matches!(b, b' ' | b'\t'))
        .map(|b| if b == b'\t' { 2 } else { 1 })
        .sum()
}

struct OpenList {
    indent: usize,
    tag: &'static str,
    next_number: Option<u64>,
}

// Every open list keeps its final <li> open as well. A child list or a
// Shift+Enter line therefore stays inside its owner, including in EPUB.
#[derive(Default)]
struct HtmlLists(Vec<OpenList>);

impl HtmlLists {
    fn close(&mut self, body: &mut String) {
        let level = self.0.pop().unwrap();
        body.push_str(&format!("</li>\n</{}>\n", level.tag));
    }

    fn finish(&mut self, body: &mut String) {
        while !self.0.is_empty() {
            self.close(body);
        }
    }

    fn item(&mut self, body: &mut String, prefix: &str, content: &str) {
        let indent = indent_columns(prefix);
        let (marker, task) = prefix.trim_start().split_once(' ').unwrap_or((prefix, ""));
        let number = marker
            .strip_suffix('.')
            .and_then(|n| n.parse::<u32>().ok())
            .map(u64::from);
        let tag = if number.is_some() { "ol" } else { "ul" };
        while self
            .0
            .last()
            .is_some_and(|open| open.indent > indent || (open.indent == indent && open.tag != tag))
        {
            self.close(body);
        }
        let next_number = number.map(|n| n + 1);
        if let Some(open) = self.0.last_mut().filter(|open| open.indent == indent) {
            body.push_str("</li>\n");
            if let Some(n) = number
                && open.next_number != number
            {
                body.push_str(&format!("<li value=\"{n}\">"));
            } else {
                body.push_str("<li>");
            }
            open.next_number = next_number;
        } else {
            if let Some(n) = number
                && n != 1
            {
                body.push_str(&format!("<ol start=\"{n}\">\n<li>"));
            } else {
                body.push_str(&format!("<{tag}>\n<li>"));
            }
            self.0.push(OpenList {
                indent,
                tag,
                next_number,
            });
        }
        body.push_str(&escape_html(task));
        body.push_str(content);
    }
}

fn html_blocks(blocks: &[Block], epub_depth: Option<u8>, main: bool) -> (String, String) {
    let mut body = String::new();
    let mut nav = String::new();
    let mut idx = 0;
    let epub = epub_depth.is_some();
    let mut lists = HtmlLists::default();
    for block in blocks {
        if let Block::Line(Line::Paragraph, items) = block
            && let Some(open) = lists.0.last()
            && let Some(Inline::Text(first)) = items.first()
            && indent_columns(first) >= open.indent + 2
        {
            body.push_str("<br/>");
            body.push_str(html_inlines(items, epub).trim_start_matches([' ', '\t']));
            continue;
        }
        if !matches!(block, Block::Line(Line::List(_), _))
            && !matches!(block, Block::Code { prefix, .. } if !prefix.is_empty())
        {
            lists.finish(&mut body);
        }
        match block {
            Block::Line(line, items) => {
                let inner = html_inlines(items, epub);
                match line {
                    Line::Heading(level) => {
                        idx += 1;
                        let id = if epub && main {
                            format!(" id=\"h-{idx}\"")
                        } else {
                            String::new()
                        };
                        body.push_str(&format!("<h{level}{id}>{inner}</h{level}>\n"));
                        if main && epub_depth.is_some_and(|max| *level <= max) {
                            nav.push_str(&format!(
                                "<li><a href=\"chapter1.xhtml#h-{idx}\">{}</a></li>\n",
                                escape_html(&text(items, false))
                            ));
                        }
                    }
                    Line::Paragraph if !items.is_empty() => {
                        body.push_str(&format!("<p>{inner}</p>\n"))
                    }
                    Line::Paragraph => {}
                    Line::List(prefix) => lists.item(&mut body, prefix, &inner),
                }
            }
            Block::Quote(paragraphs) => {
                body.push_str("<blockquote>");
                for paragraph in paragraphs {
                    body.push_str(&format!("<p>{}</p>", html_inlines(paragraph, epub)));
                }
                body.push_str("</blockquote>\n");
            }
            Block::Divider => body.push_str("<hr/>\n"),
            Block::Code {
                prefix,
                language,
                text,
            } => {
                let code = format!(
                    "<pre><code class=\"language-{}\">{}</code></pre>\n",
                    escape_html(language),
                    escape_html(text)
                );
                if prefix.trim().is_empty() {
                    body.push_str(&code);
                } else {
                    lists.item(&mut body, prefix, &code);
                }
            }
            Block::Contents(titles) => {
                body.push_str("<ol>");
                for title in titles {
                    body.push_str(&format!("<li>{}</li>", escape_html(title)));
                }
                body.push_str("</ol>\n");
            }
            Block::Table(rows) => {
                body.push_str("<table>");
                for (r, row) in rows.iter().enumerate() {
                    let tag = if r == 0 { "th" } else { "td" };
                    body.push_str("<tr>");
                    for cell in row {
                        body.push_str(&format!("<{tag}>{}</{tag}>", html_inlines(cell, epub)));
                    }
                    body.push_str("</tr>");
                }
                body.push_str("</table>\n");
            }
        }
    }
    lists.finish(&mut body);
    (body, nav)
}

pub fn render_rtf(ir: &ExportIr, sheets: &[writer_core::SheetSnapshot]) -> ExportOutputWithReport {
    let mut warnings = ir.warnings.clone();
    for s in sheets {
        if ir.plan.included_ids.contains(&s.id)
            && s.objects
                .iter()
                .any(|o| matches!(o.kind, ObjectKind::Table { .. }))
        {
            warnings.push(format!(
                "sheet {}: RTF table fidelity is degraded to plain paragraphs",
                s.id.0
            ));
        }
    }
    let mut content = String::from("{\\rtf1\\ansi\\deff0\\uc1{\\fonttbl{\\f0 Sans;}}\n");
    rtf_blocks(&mut content, ir, &ir.blocks);
    content.push('}');
    ExportOutputWithReport { content, warnings }
}

fn rtf_text(out: &mut String, text: &str) {
    for unit in text.encode_utf16() {
        match unit {
            0x5c | 0x7b | 0x7d => {
                out.push('\\');
                out.push(unit as u8 as char);
            }
            9 => out.push_str("\\tab "),
            10 => out.push_str("\\line "),
            32..=126 => out.push(unit as u8 as char),
            _ => out.push_str(&format!("\\u{}?", unit as i16)),
        }
    }
}
fn rtf_inlines(out: &mut String, ir: &ExportIr, items: &[Inline]) {
    for node in items {
        match node {
            Inline::Text(s) | Inline::Code(s) => rtf_text(out, s),
            Inline::Math { latex, style } => {
                if let MathStyle::Display(n) = style {
                    rtf_text(out, &format!("\t{latex}\t({n})"));
                } else {
                    rtf_text(out, latex);
                }
            }
            Inline::Note(n) => {
                out.push_str("{\\super\\chftn}{\\footnote\\pard\\plain {\\super\\chftn} ");
                rtf_blocks(out, ir, &ir.notes[*n - 1]);
                out.push('}');
            }
            Inline::Style(style, children) => {
                out.push_str(match style {
                    Style::Strong => "{\\b ",
                    Style::Emphasis => "{\\i ",
                    Style::Deletion => "{\\strike ",
                    Style::Highlight | Style::Comment | Style::Link(_) => "{\\ul ",
                });
                rtf_inlines(out, ir, children);
                out.push('}');
            }
        }
    }
}

fn rtf_blocks(out: &mut String, ir: &ExportIr, blocks: &[Block]) {
    for block in blocks {
        match block {
            Block::Line(kind, items) => {
                let equation = items.iter().any(|item| item.equation_number().is_some());
                if equation {
                    // RTF's default text area is six inches wide (8,640 twips).
                    out.push_str("{\\pard\\tqc\\tx4320\\tqr\\tx8640 ");
                }
                if let Line::List(prefix) = kind {
                    rtf_text(out, prefix);
                }
                if let Line::Heading(level) = kind {
                    out.push_str(&format!("{{\\b\\fs{} ", 42 - 3 * level));
                }
                rtf_inlines(out, ir, items);
                if equation {
                    out.push_str("\\par}\n");
                    continue;
                }
                if matches!(kind, Line::Heading(_)) {
                    out.push('}');
                }
            }
            Block::Quote(paragraphs) => {
                out.push_str("{\\li360\\ri360 ");
                for paragraph in paragraphs {
                    rtf_inlines(out, ir, paragraph);
                    out.push_str("\\par\n");
                }
                out.push('}');
                continue;
            }
            Block::Code { text, prefix, .. } => {
                rtf_text(out, &crate::document::code_with_prefix(prefix, text))
            }
            Block::Divider => out.push_str("\\page "),
            Block::Contents(titles) => rtf_text(out, &titles.join("\n")),
            Block::Table(rows) => {
                for (i, row) in rows.iter().enumerate() {
                    if i > 0 {
                        out.push_str("\\par ");
                    }
                    for (j, cell) in row.iter().enumerate() {
                        if j > 0 {
                            out.push_str("\\tab ");
                        }
                        rtf_inlines(out, ir, cell);
                    }
                }
            }
        }
        out.push_str("\\par\n");
    }
}
