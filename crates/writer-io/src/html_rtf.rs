//! E02 Rich Text (RTF) and HTML export (snippet or full document with explicit loss reporting).

use crate::ExportIr;
use writer_core::ObjectKind;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportOutputWithReport {
    pub content: String,
    pub warnings: Vec<String>,
}

/// E02: Render HTML (fragment or standalone HTML5 document) from `ExportIr`.
/// Escapes HTML special characters and never executes scripts in preview.
pub fn render_html(ir: &ExportIr, full_document: bool, title: &str) -> ExportOutputWithReport {
    let mut body = String::new();
    for line in ir.markdown.lines() {
        if let Some(rest) = line.strip_prefix("### ") {
            body.push_str(&format!("<h3>{}</h3>\n", escape_html(rest)));
        } else if let Some(rest) = line.strip_prefix("## ") {
            body.push_str(&format!("<h2>{}</h2>\n", escape_html(rest)));
        } else if let Some(rest) = line.strip_prefix("# ") {
            body.push_str(&format!("<h1>{}</h1>\n", escape_html(rest)));
        } else if !line.trim().is_empty() {
            body.push_str(&format!("<p>{}</p>\n", escape_html(line)));
        }
    }

    let content = if full_document {
        format!(
            "<!DOCTYPE html>\n<html lang=\"en\">\n<head><meta charset=\"utf-8\"><title>{}</title></head>\n<body>\n{}</body>\n</html>\n",
            escape_html(title),
            body
        )
    } else {
        body
    };

    ExportOutputWithReport {
        content,
        warnings: Vec::new(),
    }
}

/// E02: Render RTF with Unicode `\uN?` escaping for CJK / non-BMP characters,
/// explicitly reporting table degradation warnings per Section 8.1 / 10.2.
pub fn render_rtf(ir: &ExportIr, sheets: &[writer_core::SheetSnapshot]) -> ExportOutputWithReport {
    let mut warnings = Vec::new();
    for sid in &ir.plan.included_ids {
        if let Some(sheet) = sheets.iter().find(|s| &s.id == sid)
            && sheet
                .objects
                .iter()
                .any(|o| matches!(o.kind, ObjectKind::Table { .. }))
        {
            warnings.push(format!(
                "sheet {}: RTF table fidelity is degraded to plain paragraphs",
                sid.0
            ));
        }
    }

    let mut out = String::from("{\\rtf1\\ansi\\ansicpg65001\\deff0{\\fonttbl{\\f0 Sans;}}\n");
    for line in ir.plain_text.lines() {
        for ch in line.chars() {
            match ch {
                '\\' => out.push_str("\\\\"),
                '{' => out.push_str("\\{"),
                '}' => out.push_str("\\}"),
                c if c.is_ascii() => out.push(c),
                c => {
                    let mut buf = [0u16; 2];
                    for unit in c.encode_utf16(&mut buf) {
                        let signed = *unit as i16;
                        out.push_str(&format!("\\u{signed}?"));
                    }
                }
            }
        }
        out.push_str("\\par\n");
    }
    out.push('}');

    ExportOutputWithReport {
        content: out,
        warnings,
    }
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
