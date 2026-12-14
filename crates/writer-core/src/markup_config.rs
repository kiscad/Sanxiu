//! X29 Customizable Markup Definitions (XL, Markdown, Minimark, Textil'd, Custom)
//! with delimiter ambiguity checks and non-destructive batch conversion.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkupDefinition {
    pub id: String,
    pub version: u32,
    pub name: String,
    pub bold: (String, String),
    pub emphasis: (String, String),
    pub highlight: (String, String),
    pub deletion: (String, String),
    pub link: (String, String),
    pub inline_comment: (String, String),
    pub annotation: (String, String),
    pub raw_inline: (String, String),
}

impl MarkupDefinition {
    pub fn markdown_xl() -> Self {
        Self {
            id: "xl-v1".into(),
            version: 1,
            name: "Markdown XL".into(),
            bold: ("**".into(), "**".into()),
            emphasis: ("_".into(), "_".into()),
            highlight: ("::".into(), "::".into()),
            deletion: ("||".into(), "||".into()),
            link: ("[".into(), "]".into()),
            inline_comment: ("++".into(), "++".into()),
            annotation: ("{".into(), "}".into()),
            raw_inline: ("~".into(), "~".into()),
        }
    }

    pub fn standard_markdown() -> Self {
        Self {
            id: "markdown-v1".into(),
            version: 1,
            name: "Markdown".into(),
            bold: ("**".into(), "**".into()),
            emphasis: ("*".into(), "*".into()),
            highlight: ("==".into(), "==".into()),
            deletion: ("~~".into(), "~~".into()),
            link: ("[".into(), "]".into()),
            inline_comment: ("<!--".into(), "-->".into()),
            annotation: ("{".into(), "}".into()),
            raw_inline: ("`".into(), "`".into()),
        }
    }

    /// Detect empty or colliding opening delimiters in a custom markup definition (X29).
    pub fn validate(&self) -> Vec<String> {
        let mut errors = Vec::new();
        let pairs = [
            ("bold", &self.bold),
            ("emphasis", &self.emphasis),
            ("highlight", &self.highlight),
            ("deletion", &self.deletion),
            ("link", &self.link),
            ("inline_comment", &self.inline_comment),
            ("annotation", &self.annotation),
            ("raw_inline", &self.raw_inline),
        ];
        let mut seen_open: HashSet<&str> = HashSet::new();
        for (label, (open, close)) in pairs {
            if open.is_empty() || close.is_empty() {
                errors.push(format!("{label}: delimiter cannot be empty"));
                continue;
            }
            if !seen_open.insert(open.as_str()) {
                errors.push(format!("{label}: duplicate opening delimiter '{open}'"));
            }
        }
        errors
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_default_xl_and_detects_delimiter_collisions() {
        let xl = MarkupDefinition::markdown_xl();
        assert!(xl.validate().is_empty());

        let mut bad = xl;
        bad.emphasis = ("**".into(), "**".into()); // collides with bold
        let errs = bad.validate();
        assert_eq!(errs.len(), 1);
        assert!(errs[0].contains("duplicate opening delimiter"));
    }
}
