//! E08 Export Style System: versioned Style IR, 3 built-in styles (Manuscript, Book, Revision),
//! and a lossless ULSS-compatible parser that preserves unknown properties with warnings.

use crate::ExportMode;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PageSize {
    A4,
    Letter,
    Trade6x9,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PreviewPageLayout {
    Auto,
    SinglePage,
    TwoPageSpread,
}

/// Versioned export style IR completely decoupled from editor visual themes (T11).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExportStyleIr {
    pub schema_version: u32,
    pub id: String,
    pub name: String,
    pub mode: ExportModeKind,
    pub page_size: PageSize,
    pub font_family: String,
    pub font_size_pt: f32,
    pub line_height: f32,
    pub first_line_indent_em: f32,
    pub toc_depth: u8,
    pub show_comments: bool,
    pub show_deletions: bool,
    pub baseline_grid_pdf_only: bool,
    pub header_text: String,
    pub footer_page_number: bool,
    pub unknown_properties: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExportModeKind {
    Final,
    Revision,
}

impl From<ExportModeKind> for ExportMode {
    fn from(v: ExportModeKind) -> Self {
        match v {
            ExportModeKind::Final => ExportMode::Final,
            ExportModeKind::Revision => ExportMode::Revision,
        }
    }
}

impl ExportStyleIr {
    pub fn manuscript() -> Self {
        Self {
            schema_version: 1,
            id: "manuscript".into(),
            name: "Manuscript".into(),
            mode: ExportModeKind::Final,
            page_size: PageSize::A4,
            font_family: "Noto Serif CJK SC, Georgia, serif".into(),
            font_size_pt: 12.0,
            line_height: 1.65,
            first_line_indent_em: 2.0,
            toc_depth: 2,
            show_comments: false,
            show_deletions: false,
            baseline_grid_pdf_only: false,
            header_text: String::new(),
            footer_page_number: true,
            unknown_properties: BTreeMap::new(),
        }
    }

    pub fn book() -> Self {
        Self {
            schema_version: 1,
            id: "book".into(),
            name: "Book".into(),
            mode: ExportModeKind::Final,
            page_size: PageSize::Trade6x9,
            font_family: "Noto Serif CJK SC, Palatino, serif".into(),
            font_size_pt: 10.5,
            line_height: 1.5,
            first_line_indent_em: 1.5,
            toc_depth: 2,
            show_comments: false,
            show_deletions: false,
            baseline_grid_pdf_only: true,
            header_text: "{{title}}".into(),
            footer_page_number: true,
            unknown_properties: BTreeMap::new(),
        }
    }

    pub fn revision() -> Self {
        Self {
            schema_version: 1,
            id: "revision".into(),
            name: "Revision".into(),
            mode: ExportModeKind::Revision,
            page_size: PageSize::A4,
            font_family: "Noto Sans CJK SC, sans-serif".into(),
            font_size_pt: 11.0,
            line_height: 1.6,
            first_line_indent_em: 0.0,
            toc_depth: 3,
            show_comments: true,
            show_deletions: true,
            baseline_grid_pdf_only: false,
            header_text: "REVISION DRAFT".into(),
            footer_page_number: true,
            unknown_properties: BTreeMap::new(),
        }
    }

    pub fn builtins() -> Vec<Self> {
        vec![Self::manuscript(), Self::book(), Self::revision()]
    }

    /// Render a CSS stylesheet block derived from this style IR (for HTML & EPUB).
    pub fn to_css(&self) -> String {
        format!(
            "body {{ font-family: {}; font-size: {}pt; line-height: {}; max-width: 42em; margin: 2em auto; padding: 0 1.5em; }}\n\
             p {{ text-indent: {}em; margin: 0.5em 0; white-space: pre-wrap; }} table {{ border-collapse: collapse; }} td, th {{ padding: .3em .5em; border: 1px solid #aaa; }} pre {{ white-space: pre-wrap; }}\n",
            self.font_family
                .replace(['<', '>', ';', '{', '}', '\\'], ""),
            self.font_size_pt,
            self.line_height,
            self.first_line_indent_em
        )
    }
}

/// Result of parsing a ULSS-compatible style text.
#[derive(Debug, Clone)]
pub struct UlssParseResult {
    pub style: ExportStyleIr,
    pub warnings: Vec<String>,
}

/// Compatible reader for public ULSS syntax (`selector { key: value; }`).
/// Known properties map into `ExportStyleIr`; unknown properties are preserved with warnings.
pub fn parse_ulss(id: &str, name: &str, source: &str) -> UlssParseResult {
    let mut style = ExportStyleIr::manuscript();
    style.id = id.to_owned();
    style.name = name.to_owned();
    let mut warnings = Vec::new();
    let mut selector = "";
    let mut start = 0;
    let mut quote = None;
    let mut comment = false;
    let mut escaped = false;
    let mut line = 1;
    let mut col = 1;
    let mut origin = None;
    // Declarations can be separated by newlines or semicolons. Braces,
    // semicolons and comment markers in quoted values are literal.
    for (i, c) in source
        .char_indices()
        .chain(std::iter::once((source.len(), '\n')))
    {
        if c == '\n' {
            line += 1;
            col = 0;
        }
        if comment {
            if c == '\n' {
                comment = false;
                start = i + 1;
                origin = None;
            }
        } else if escaped {
            escaped = false;
        } else if let Some(q) = quote {
            if c == q {
                quote = None;
            } else if c == '\\' {
                escaped = true;
            }
        } else if matches!(c, '"' | '\'') {
            quote = Some(c);
        } else if matches!(c, ';' | '{' | '}' | '\n') || source[i..].starts_with("//") {
            let raw = source[start..i].trim();
            let (row, column) = origin.unwrap_or((line, col));
            if c == '{' {
                if !selector.is_empty() || raw.is_empty() {
                    warnings.push(format!("{row}:{column} · invalid selector"));
                }
                selector = raw;
            } else {
                if !raw.is_empty()
                    && let Err(warning) = apply(&mut style, selector, raw)
                {
                    warnings.push(format!("{row}:{column} · {warning}"));
                }
                if c == '}' {
                    if selector.is_empty() {
                        warnings.push(format!("{row}:{column} · unmatched closing brace"));
                    }
                    selector = "";
                }
                if c == '/' {
                    comment = true;
                }
            }
            start = i + 1;
            origin = None;
        } else if !c.is_whitespace() && origin.is_none() {
            origin = Some((line, col));
        }
        col += 1;
    }
    if quote.is_some() {
        warnings.push(format!("{line}:1 · unterminated string"));
    }
    if !selector.is_empty() {
        warnings.push(format!("{line}:1 · unclosed {selector}"));
    }
    UlssParseResult { style, warnings }
}

fn apply(style: &mut ExportStyleIr, selector: &str, raw: &str) -> Result<(), String> {
    let (key, val) = raw.split_once(':').ok_or("expected key and value")?;
    let key = key.trim();
    let val = val.trim().trim_matches(['"', '\'']);
    let bad = || format!("invalid {key} value");
    let number = |suffix: &str, range: std::ops::RangeInclusive<f32>| {
        val.strip_suffix(suffix)
            .unwrap_or(val)
            .trim()
            .parse::<f32>()
            .ok()
            .filter(|v| range.contains(v))
            .ok_or_else(bad)
    };
    let flag = || match val {
        "yes" | "true" => Ok(true),
        "no" | "false" => Ok(false),
        _ => Err(bad()),
    };
    match (selector, key) {
        ("defaults" | "document-settings" | "paragraph" | "", "font-family") => {
            if val.is_empty() || val.contains([';', '{', '}', '<', '>', '\\', '(', ')']) {
                return Err(bad());
            }
            style.font_family = val.to_owned();
        }
        ("defaults" | "paragraph" | "", "font-size") => {
            style.font_size_pt = number("pt", 1.0..=200.)?
        }
        ("defaults" | "paragraph" | "", "line-height") => {
            style.line_height = number("", 0.5..=10.)?
        }
        ("defaults" | "paragraph" | "", "first-line-indent") => {
            style.first_line_indent_em = number("em", 0.0..=30.)?
        }
        ("document-settings", "paper-format") => {
            style.page_size = match val.to_ascii_lowercase().as_str() {
                "letter" => PageSize::Letter,
                "trade6x9" | "6x9" => PageSize::Trade6x9,
                "a4" => PageSize::A4,
                _ => return Err(bad()),
            }
        }
        ("document-settings", "baseline-grid") => style.baseline_grid_pdf_only = flag()?,
        ("document-settings", "header-text") => style.header_text = val.into(),
        ("document-settings", "footer-page-number") => style.footer_page_number = flag()?,
        ("document-settings", "toc-depth") => {
            style.toc_depth = val.parse::<u8>().ok().filter(|v| *v <= 6).ok_or_else(bad)?
        }
        _ => {
            let name = if selector.is_empty() {
                key.into()
            } else {
                format!("{selector}.{key}")
            };
            style
                .unknown_properties
                .insert(name.clone(), val.to_owned());
            return Err(format!("preserved unknown ULSS property {name}"));
        }
    }
    Ok(())
}

impl ExportStyleIr {
    /// Keep the editable source next to the effective style so manual
    /// format adjustments also survive a restart.
    pub fn saved_style(&self, source: &str) -> Option<String> {
        serde_json::to_string(&(self, source)).ok()
    }

    pub fn from_saved_style(raw: &str) -> Option<(Self, String)> {
        let (style, source): (Self, String) = serde_json::from_str(raw).ok()?;
        if style.schema_version != 1
            || !(1.0..=200.).contains(&style.font_size_pt)
            || !(0.5..=10.).contains(&style.line_height)
            || !(0.0..=30.).contains(&style.first_line_indent_em)
            || style
                .font_family
                .contains([';', '{', '}', '<', '>', '\\', '(', ')'])
            || style.toc_depth > 6
        {
            return None;
        }
        Some((style, source))
    }
}
