//! Render sanitized nodes into HTML5, EPUB XHTML, or RTF.
use crate::document::{Block, Inline, Line, Style, text};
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
            Inline::Math(s) => body.push_str(&crate::math::mathml(s)),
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

fn html_blocks(blocks: &[Block], epub_depth: Option<u8>, main: bool) -> (String, String) {
    let mut body = String::new();
    let mut nav = String::new();
    let mut idx = 0;
    let epub = epub_depth.is_some();
    let mut list: Option<&str> = None;
    for block in blocks {
        let next_list = match block {
            Block::Line(Line::List(prefix), _) => {
                Some(if prefix.contains('.') { "ol" } else { "ul" })
            }
            _ => None,
        };
        if list != next_list {
            if let Some(tag) = list {
                body.push_str(&format!("</{tag}>\n"));
            }
            if let Some(tag) = next_list {
                body.push_str(&format!("<{tag}>\n"));
            }
            list = next_list;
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
                    Line::Quote => {
                        body.push_str(&format!("<blockquote><p>{inner}</p></blockquote>\n"))
                    }
                    Line::Paragraph if !items.is_empty() => {
                        body.push_str(&format!("<p>{inner}</p>\n"))
                    }
                    Line::Paragraph => {}
                    Line::List(_) => body.push_str(&format!("<li>{inner}</li>\n")),
                }
            }
            Block::Divider => body.push_str("<hr/>\n"),
            Block::Code { language, text } => body.push_str(&format!(
                "<pre><code class=\"language-{}\">{}</code></pre>\n",
                escape_html(language),
                escape_html(text)
            )),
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
    if let Some(tag) = list {
        body.push_str(&format!("</{tag}>\n"));
    }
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
            Inline::Text(s) | Inline::Code(s) | Inline::Math(s) => rtf_text(out, s),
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
                if let Line::List(prefix) = kind {
                    rtf_text(out, prefix);
                }
                if let Line::Heading(level) = kind {
                    out.push_str(&format!("{{\\b\\fs{} ", 42 - 3 * level));
                }
                rtf_inlines(out, ir, items);
                if matches!(kind, Line::Heading(_)) {
                    out.push('}');
                }
            }
            Block::Code { text, .. } => rtf_text(out, text),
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
