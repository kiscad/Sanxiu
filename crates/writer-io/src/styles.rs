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
             p {{ text-indent: {}em; margin: 0.5em 0; }}\n",
            self.font_family, self.font_size_pt, self.line_height, self.first_line_indent_em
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
    style.id = id.to_string();
    style.name = name.to_string();
    let mut warnings = Vec::new();

    let mut current_selector = String::new();
    for raw_line in source.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        if let Some(sel) = line.strip_suffix('{') {
            current_selector = sel.trim().to_string();
            continue;
        }
        if line == "}" {
            current_selector.clear();
            continue;
        }
        let cleaned = line.trim_end_matches(';');
        if let Some((k, v)) = cleaned.split_once(':') {
            let key = k.trim();
            let val = v.trim().trim_matches('"');
            match (current_selector.as_str(), key) {
                ("defaults" | "document-settings" | "", "font-family") => {
                    style.font_family = val.to_string();
                }
                ("defaults" | "paragraph" | "", "font-size") => {
                    if let Ok(pt) = val.trim_end_matches("pt").parse::<f32>() {
                        style.font_size_pt = pt;
                    }
                }
                ("defaults" | "paragraph" | "", "line-height") => {
                    if let Ok(lh) = val.parse::<f32>() {
                        style.line_height = lh;
                    }
                }
                ("paragraph", "first-line-indent") => {
                    if let Ok(em) = val.trim_end_matches("em").parse::<f32>() {
                        style.first_line_indent_em = em;
                    }
                }
                ("document-settings", "paper-format") => {
                    style.page_size = match val.to_lowercase().as_str() {
                        "letter" => PageSize::Letter,
                        "trade6x9" => PageSize::Trade6x9,
                        _ => PageSize::A4,
                    };
                }
                ("document-settings", "baseline-grid") => {
                    style.baseline_grid_pdf_only = val == "yes" || val == "true";
                }
                _ => {
                    let full_key = if current_selector.is_empty() {
                        key.to_string()
                    } else {
                        format!("{current_selector}.{key}")
                    };
                    warnings.push(format!("preserved unknown ULSS property: {full_key}"));
                    style.unknown_properties.insert(full_key, val.to_string());
                }
            }
        }
    }

    UlssParseResult { style, warnings }
}
