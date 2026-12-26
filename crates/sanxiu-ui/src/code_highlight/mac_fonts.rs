//! Core Text enumerates installed families even when Finder has no shell PATH.
//! Cache strings and simple classifications only, never platform font objects.
use core_text::{font, font_descriptor::SymbolicTraitAccessors, font_manager};
use std::sync::LazyLock;

struct Family {
    name: String,
    cjk: bool,
    latin: bool,
    fixed: bool,
}

fn has_glyphs(font: &font::CTFont, text: &str) -> bool {
    let characters: Vec<_> = text.encode_utf16().collect();
    let mut glyphs = vec![0; characters.len()];
    // SAFETY: both slices are live and have the same non-zero UTF-16 length.
    unsafe {
        font.get_glyphs_for_characters(
            characters.as_ptr(),
            glyphs.as_mut_ptr(),
            characters.len() as _,
        )
    }
}

static FAMILIES: LazyLock<Vec<Family>> = LazyLock::new(|| {
    font_manager::copy_available_font_family_names()
        .iter()
        .filter_map(|name| {
            let name = name.to_string();
            let face = font::new_from_name(&name, 16.).ok()?;
            Some(Family {
                name,
                cjk: has_glyphs(&face, "中文笔记"),
                latin: has_glyphs(&face, "Aa"),
                fixed: face.symbolic_traits().is_monospace(),
            })
        })
        .collect()
});

pub(super) fn families(pattern: &str) -> Vec<String> {
    FAMILIES
        .iter()
        .filter(|family| match pattern {
            ":lang=zh-cn" => family.cjk,
            ":lang=en" => family.latin,
            ":spacing=100" => family.fixed,
            _ => true,
        })
        .map(|family| family.name.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn core_text_enumerates_code_latin_and_chinese_families() {
        for pattern in [":spacing=100", ":lang=en", ":lang=zh-cn"] {
            assert!(!families(pattern).is_empty(), "no families for {pattern}");
        }
    }
}
