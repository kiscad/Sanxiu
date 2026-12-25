//! Pure-Rust extraction of `asset://` and inline object asset references from note content.
use super::valid_hash;
use std::collections::BTreeMap;
use writer_core::{
    BlockKind, InlineObject, InlineSpanKind, ObjectKind, SheetSnapshot,
    xl::{BlockScanner, parse_inline_spans},
};

type Refs = BTreeMap<String, &'static str>;

fn collect_source(source: &str, refs: &mut Refs) {
    if !source.contains("asset://") {
        return;
    }
    let mut blocks = BlockScanner::default();
    let mut offset = 0;
    for line in source.split('\n') {
        let kind = blocks.classify_markdown(line, offset);
        offset += line.len() + 1;
        if !line.contains("asset://")
            || matches!(
                kind,
                BlockKind::CodeBlock { .. } | BlockKind::RawSourceBlock
            )
        {
            continue;
        }
        let spans = if line.contains(['`', '~']) {
            parse_inline_spans(line, 0, &[])
        } else {
            Vec::new()
        };
        for (start, _) in line.match_indices("asset://") {
            if line[..start]
                .chars()
                .next_back()
                .is_some_and(|c| !c.is_whitespace() && !matches!(c, '(' | '<' | '[' | '"' | '\''))
                || spans.iter().any(|span| {
                    matches!(
                        span.kind,
                        InlineSpanKind::InlineCode | InlineSpanKind::RawSourceInline
                    ) && span.full_range.contains(&start)
                })
            {
                continue;
            }
            let value = &line[start + "asset://".len()..];
            let Some((hash, tail)) = value.split_at_checked(64) else {
                continue;
            };
            if !valid_hash(hash) {
                continue;
            }
            let (extension, tail) = if let Some(after_dot) = tail.strip_prefix('.') {
                let n = after_dot
                    .bytes()
                    .take_while(u8::is_ascii_alphanumeric)
                    .count();
                if n == 0 {
                    continue;
                }
                after_dot.split_at(n)
            } else {
                ("", tail)
            };
            if tail.chars().next().is_some_and(|c| {
                !c.is_whitespace()
                    && !matches!(c, ')' | '>' | ']' | '"' | '\'' | ',' | ';' | '。' | '，')
            }) {
                continue;
            }
            let role = if extension.eq_ignore_ascii_case("lottie") {
                "dotlottie"
            } else if !extension.is_empty()
                && !matches!(
                    extension.to_ascii_lowercase().as_str(),
                    "png"
                        | "jpg"
                        | "jpeg"
                        | "gif"
                        | "webp"
                        | "bmp"
                        | "svg"
                        | "avif"
                        | "tif"
                        | "tiff"
                        | "ico"
                        | "qoi"
                )
            {
                "file"
            } else {
                "image"
            };
            refs.insert(hash.to_owned(), role);
        }
    }
}

pub(crate) fn collect(source: &str, objects: &[InlineObject]) -> Refs {
    let mut refs = Refs::new();
    let mut stack = vec![(source, objects)];
    while let Some((source, objects)) = stack.pop() {
        collect_source(source, &mut refs);
        for object in objects {
            match &object.kind {
                ObjectKind::Image {
                    asset: Some(hash), ..
                } => {
                    refs.entry(hash.0.clone()).or_insert("image");
                }
                ObjectKind::Footnote { body } | ObjectKind::Annotation { note: body } => {
                    stack.push((&body.source, &body.objects));
                }
                ObjectKind::Video { url, .. } | ObjectKind::Link { url: Some(url), .. } => {
                    collect_source(url, &mut refs);
                }
                ObjectKind::Table { rows, .. } => {
                    for cell in rows.iter().flatten().filter(|cell| !cell.is_placeholder) {
                        collect_source(&cell.text, &mut refs);
                    }
                }
                _ => {}
            }
        }
    }
    refs
}

/// Extract all `asset://` and inline-object asset hashes referenced by a sheet.
pub fn referenced_hashes(sheet: &SheetSnapshot) -> Vec<String> {
    collect(&sheet.text_string(), &sheet.objects)
        .into_keys()
        .collect()
}
