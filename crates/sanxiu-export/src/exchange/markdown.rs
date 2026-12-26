//! Relative, UTF-8 Markdown paths. These helpers never access the filesystem.
use super::{FidelityStatus, ImportItemReport};
use crate::{ExportMode, ExportScope, build_export_plan, render_export_ir};
use std::{
    borrow::Cow,
    collections::HashSet,
    path::{Component, Path, PathBuf},
};
use sanxiu_core::{
    SheetSnapshot,
    xl::{display_links, local_citation_suffix},
};

#[derive(Default)]
pub struct Names {
    used: HashSet<String>,
}

impl Names {
    /// Files and directories share a single case-insensitive namespace.
    pub fn allocate(&mut self, parent: &Path, title: &str, extension: &str) -> PathBuf {
        // A heading can itself contain a citation. Strip its destination
        // before truncation, collision handling and recording the filename
        // in the export report. The original title in the vault stays intact.
        let mut label = Cow::Borrowed(title);
        if title.contains("writer-local://citation/") {
            for span in display_links(title).into_iter().rev() {
                let suffix = &title[span.content_range.end + 1..span.full_range.end];
                if local_citation_suffix(suffix).is_some() {
                    label
                        .to_mut()
                        .replace_range(span.full_range, &title[span.content_range]);
                }
            }
        }
        let mut base = String::new();
        for c in label.trim().chars() {
            if base.len() + c.len_utf8() > 160 {
                break;
            }
            base.push(if c.is_control() || "<>:\"/\\|?*".contains(c) {
                '_'
            } else {
                c
            });
        }
        let base = base.trim_matches(['.', ' ']);
        let base = if base.is_empty() { "Untitled" } else { base };
        let stem = base.split('.').next().unwrap().to_ascii_uppercase();
        let reserved = matches!(stem.as_str(), "CON" | "NUL" | "PRN" | "AUX")
            || (stem.len() == 4
                && (stem.starts_with("COM") || stem.starts_with("LPT"))
                && stem.as_bytes()[3].is_ascii_digit());
        let prefix = if reserved { "_" } else { "" };
        for i in 1.. {
            let suffix = if i == 1 {
                String::new()
            } else {
                format!(" ({i})")
            };
            let path = parent.join(format!("{prefix}{base}{suffix}{extension}"));
            if self.used.insert(path.to_string_lossy().to_lowercase()) {
                return path;
            }
        }
        unreachable!()
    }
}

pub fn decode_path(raw: &str) -> Option<String> {
    let mut result = Vec::new();
    let mut bytes = raw.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let hi = (bytes.next()? as char).to_digit(16)?;
            let lo = (bytes.next()? as char).to_digit(16)?;
            result.push((hi * 16 + lo) as u8);
        } else {
            result.push(b);
        }
    }
    String::from_utf8(result)
        .ok()
        .filter(|s| !s.is_empty() && !s.contains('\0'))
}

pub fn resolve(source: &Path, raw: &str) -> Option<PathBuf> {
    let decoded = decode_path(raw)?;
    if decoded.contains('\\') || decoded.starts_with("~/") {
        return None;
    }
    let mut path = source.parent()?.to_path_buf();
    for part in Path::new(&decoded).components() {
        match part {
            Component::CurDir => {}
            Component::Normal(s) => path.push(s),
            Component::ParentDir if path.pop() => {}
            _ => return None,
        }
    }
    Some(path)
}

/// URL-encode each component, retaining only path separators. The caller
/// passes normalized paths relative to the same export root.
pub fn relative(source: &Path, target: &Path) -> String {
    let dir = source.parent().expect("source path");
    let common = dir
        .components()
        .zip(target.components())
        .take_while(|(a, b)| a == b)
        .count();
    let mut result = "../".repeat(dir.components().count() - common);
    for (i, part) in target.components().skip(common).enumerate() {
        if i > 0 {
            result.push('/');
        }
        for byte in part.as_os_str().as_encoded_bytes() {
            if byte.is_ascii_alphanumeric() || b"-_.~".contains(byte) {
                result.push(*byte as char);
            } else {
                result.push_str(&format!("%{byte:02X}"));
            }
        }
    }
    result
}

pub fn portable_body(sheet: &SheetSnapshot, report: &mut ImportItemReport) -> String {
    if sheet.objects.is_empty() {
        return sheet.text_string();
    }
    let sheets = std::slice::from_ref(sheet);
    let plan = build_export_plan(
        std::slice::from_ref(&sheet.id),
        sheets,
        &[],
        ExportScope::SingleSheet,
        "markdown",
        "default",
    );
    let ir = render_export_ir(plan, sheets, ExportMode::Revision);
    report.status = FidelityStatus::Transformed;
    report
        .details
        .push("Structured objects rendered as Markdown · 结构化对象转为 Markdown".into());
    report.details.extend(ir.warnings);
    ir.markdown
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn citation_titles_collide_only_after_the_private_destinations_are_removed() {
        let mut names = Names::default();
        let first = names.allocate(
            Path::new(""),
            "读数 [初版](writer-local://citation/a) [修订](<writer-local://citation/b> \"标题\")",
            ".md",
        );
        assert_eq!(first, Path::new("读数 初版 修订.md"));
        assert_eq!(
            names.allocate(Path::new(""), "读数 初版 修订", ".md"),
            Path::new("读数 初版 修订 (2).md"),
        );
    }

    #[test]
    fn safe_case_collisions_unicode_and_traversal() {
        let mut n = Names::default();
        let a = n.allocate(Path::new(""), "../中文 #100%", "");
        assert_eq!(a, Path::new("_中文 #100%"));
        let file = n.allocate(&a, "Intro", ".md");
        let alias = n.allocate(&a, "intro", ".md");
        assert_eq!(alias.file_name().unwrap(), "intro (2).md");
        let other = Path::new("Chapter A/v1.md");
        let url = relative(other, &alias);
        assert!(url.contains("%23") && url.contains("%25") && url.contains("%20"));
        assert_eq!(resolve(other, &url).unwrap(), alias);
        assert_eq!(relative(&file, &alias), "intro%20%282%29.md");
        for bad in [
            "../../a",
            "%2Fprivate",
            "%2e%2e/../x",
            "bad%xx",
            "%00",
            "a%5Cb",
        ] {
            assert_eq!(resolve(other, bad), None);
        }
    }
}
