//! Syntax highlighting for fenced & single-line code blocks.
//!
//! Primary engine: **Tree-sitter** AST-based highlighter from `gpui-kit` (`SyntaxHighlighter` +
//! `HighlightTheme` Zed-compatible theme) for mainstream programming languages (Rust, Python,
//! JavaScript, TypeScript, TSX, Go, C, C++, Java, Bash, HTML, CSS, SQL, TOML, YAML, JSON, Markdown).
//! Fallback engine: `syntect` + `two-face` (200+ TextMate grammars) for any language without a
//! statically linked Tree-sitter grammar.

use gpui_kit::{
    FontFeatures, FontStyle, FontWeight, Hsla,
    component::{
        Rope,
        highlighter::{HighlightTheme, LanguageRegistry, SyntaxHighlighter},
    },
    rgb,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::sync::{Arc, LazyLock};
use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxReference, SyntaxSet};

/// Lazily deserialized TextMate syntax collection (~200+ languages) used as fallback when
/// Tree-sitter does not have a grammar for a given fence tag.
static SYNTAX_SET: LazyLock<SyntaxSet> = LazyLock::new(two_face::syntax::extra_newlines);

/// Preferred programming monospace fonts in priority order.
/// Note: `fontdb` / `cosmic-text` matches OpenType `name` table ID 1/16 (e.g. `"JetBrainsMono NFM"`,
/// `"Maple Mono NF"`), whereas `fc-list` may also report alias names like `"JetBrainsMono Nerd Font Mono"`.
/// Putting the exact `name`-table family names first guarantees `cosmic-text` loads the ligature-capable font!
const PREFERRED_CODE_FONTS: &[&str] = &[
    "JetBrainsMono NFM",
    "JetBrains Mono",
    "Maple Mono NF",
    "Maple Mono",
    "Fira Code",
    "Cascadia Code",
    "Source Code Pro",
    "Hack",
    "Noto Sans Mono",
    "DejaVu Sans Mono",
    "Liberation Mono",
    "Ubuntu Mono",
    "Menlo",
    "Monaco",
    "monospace",
];

/// OpenType font features enabling programming ligatures (`calt`, `liga`, `dlig`)
/// for fonts such as JetBrains Mono, Maple Mono, Fira Code, Cascadia Code, etc.
pub fn code_ligature_features() -> FontFeatures {
    FontFeatures(Arc::new(vec![
        ("calt".to_string(), 1),
        ("liga".to_string(), 1),
        ("dlig".to_string(), 1),
    ]))
}

/// OpenType font features explicitly disabling programming ligatures (`calt`, `liga`, `dlig` = 0).
pub fn code_no_ligature_features() -> FontFeatures {
    FontFeatures(Arc::new(vec![
        ("calt".to_string(), 0),
        ("liga".to_string(), 0),
        ("dlig".to_string(), 0),
    ]))
}

/// Helper to filter out weight/style sub-family variants (e.g. `"Maple Mono NF ExtraBold"`)
/// so font pickers show clean base family names.
fn is_style_variant_family(name: &str) -> bool {
    const SUFFIXES: &[&str] = &[
        " Thin",
        " ExtraLight",
        " Light",
        " Medium",
        " SemiBold",
        " Bold",
        " ExtraBold",
        " Black",
        " Heavy",
        " Condensed",
        " Narrow",
        " Italic",
        " Oblique",
    ];
    SUFFIXES.iter().any(|s| name.ends_with(s))
}

#[cfg(target_os = "macos")]
mod mac_fonts;
#[cfg(target_os = "macos")]
use mac_fonts::families as fc_families;

/// Read raw names rather than fontconfig's escaped pattern syntax (such
/// as `Family\-Bold`). GPUI's Linux fontdb cannot open X11 Type 1 fonts.
#[cfg(not(target_os = "macos"))]
fn fc_families(pattern: &str) -> Vec<String> {
    let Ok(output) = std::process::Command::new("fc-list")
        .args([pattern, "--format", "%{family}\t%{fontformat}\n"])
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .filter(|(_, format)| matches!(*format, "TrueType" | "CFF" | "CFF2"))
        .map(|(names, _)| names.to_owned())
        .collect()
}

/// Extract one display name per installed family.
fn query_fc_families(pattern: &str, prefer_short_ascii: bool) -> Vec<String> {
    let mut out = Vec::new();
    for line in fc_families(pattern) {
        let parts: Vec<&str> = line
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if parts.is_empty() {
            continue;
        }
        // Prefer the OpenType ASCII primary name when multiple aliases exist on one line
        // (e.g. "LXGW WenKai GB Screen,霞鹜文楷 GB 屏幕阅读版" -> "LXGW WenKai GB Screen";
        //  "JetBrainsMono Nerd Font Mono,JetBrainsMono NFM" -> "JetBrainsMono NFM").
        let chosen = if prefer_short_ascii {
            parts
                .iter()
                .copied()
                .filter(|p| p.is_ascii() && !is_style_variant_family(p))
                .min_by_key(|p| p.len())
                .or_else(|| parts.iter().copied().find(|p| p.is_ascii()))
                .unwrap_or(parts[0])
        } else {
            parts
                .iter()
                .copied()
                .find(|p| p.is_ascii() && !is_style_variant_family(p))
                .or_else(|| parts.iter().copied().find(|p| p.is_ascii()))
                .unwrap_or(parts[0])
        };
        if !is_style_variant_family(chosen) {
            out.push(chosen.to_string());
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Dynamically discovered Chinese / CJK font families installed on the current machine.
pub fn installed_cjk_fonts() -> &'static [String] {
    static CJK: LazyLock<Vec<String>> = LazyLock::new(|| {
        let mut list = query_fc_families(":lang=zh-cn", false);
        // Move popular CJK reading fonts (e.g. LXGW WenKai) to the top for convenience
        list.sort_by_key(|f| {
            let lower = f.to_ascii_lowercase();
            let rank = if lower.contains("lxgw") || lower.contains("wenkai") {
                0
            } else if lower.contains("noto serif cjk sc") || lower.contains("source han serif") {
                1
            } else if lower.contains("noto sans cjk sc") || lower.contains("source han sans") {
                2
            } else {
                3
            };
            (rank, f.clone())
        });
        list
    });
    CJK.as_slice()
}

/// Dynamically discovered monospace / programming font families installed on the current machine.
pub fn installed_code_fonts() -> &'static [String] {
    static CODE: LazyLock<Vec<String>> = LazyLock::new(|| {
        let mut list = query_fc_families(":spacing=100", true);
        list.retain(|f| {
            let l = f.to_ascii_lowercase();
            !l.contains("emoji") && !l.contains("signwriting") && !l.contains("mitra")
        });
        list.sort_by_key(|f| {
            let rank = PREFERRED_CODE_FONTS
                .iter()
                .position(|p| p.eq_ignore_ascii_case(f))
                .unwrap_or(PREFERRED_CODE_FONTS.len());
            (rank, f.clone())
        });
        list
    });
    CODE.as_slice()
}

/// Dynamically discovered Latin / English proportional font families installed on the current machine.
pub fn installed_latin_fonts() -> &'static [String] {
    static LATIN: LazyLock<Vec<String>> = LazyLock::new(|| {
        let mut list = query_fc_families(":lang=en", false);
        list.retain(|f| {
            let l = f.to_ascii_lowercase();
            !l.contains("emoji")
                && !l.contains("symbol")
                && !l.contains("math")
                && !l.contains("dingbat")
                && !l.contains("mono")
                && !l.contains("nfm")
                && !l.contains("cjk")
                && !installed_cjk_fonts().contains(f)
        });
        list
    });
    LATIN.as_slice()
}

/// Cached sorted list of all font family names installed on the system (from `fc-list`).
fn installed_font_families() -> &'static [String] {
    static ALL_FAMILIES: LazyLock<Vec<String>> = LazyLock::new(|| {
        let mut out = Vec::new();
        for line in fc_families(":") {
            out.extend(
                line.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            );
        }
        out.sort();
        out.dedup();
        out
    });
    ALL_FAMILIES.as_slice()
}

/// Resolve a user-selected font preset name (such as `"JetBrains Mono"`, `"Maple Mono"`,
/// `"LXGW WenKai"`, `"Noto Sans CJK SC"`) to an exact installed OpenType `name`-table family
/// that `cosmic-text` / `fontdb` can load without falling back to the default system font.
pub fn resolve_installed_font_family(requested: &str) -> Option<String> {
    let req = requested.trim();
    if req.is_empty()
        || req.eq_ignore_ascii_case("system default")
        || req.eq_ignore_ascii_case("auto")
    {
        return None;
    }
    let available = installed_font_families();
    // 1. Exact case-insensitive match
    if let Some(exact) = available.iter().find(|f| f.eq_ignore_ascii_case(req)) {
        return Some(exact.clone());
    }
    // 2. Known Nerd Font / OpenType name-table aliases
    let aliases: &[&str] = match req.to_ascii_lowercase().as_str() {
        "jetbrains mono" => &[
            "JetBrainsMono NFM",
            "JetBrainsMono Nerd Font Mono",
            "JetBrains Mono NL",
        ],
        "maple mono" => &["Maple Mono NF", "Maple Mono CN"],
        "fira code" => &["FiraCode Nerd Font Mono", "FiraCode NFM", "Fira Mono"],
        "cascadia code" => &["CaskaydiaCove NFM", "CaskaydiaMono NFM", "Cascadia Mono"],
        "lxgw wenkai" | "霞鹜文楷" => &[
            "LXGW WenKai GB Screen",
            "LXGW WenKai Screen",
            "LXGW WenKai Mono",
        ],
        "ubuntu mono" => &["Ubuntu Sans Mono", "Ubuntu Mono"],
        "ubuntu" => &["Ubuntu Sans", "Ubuntu"],
        _ => &[],
    };
    for &alias in aliases {
        if let Some(found) = available.iter().find(|f| f.eq_ignore_ascii_case(alias)) {
            return Some(found.clone());
        }
    }
    // 3. Normalized alphanumeric prefix match (e.g. "JetBrains Mono" -> "JetBrainsMono NFM")
    let norm = |s: &str| -> String {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(|c| c.to_lowercase())
            .collect()
    };
    let req_norm = norm(req);
    if !req_norm.is_empty()
        && let Some(found) = available
            .iter()
            .filter(|f| norm(f).starts_with(&req_norm))
            .min_by_key(|f| f.len())
    {
        return Some(found.clone());
    }
    // Without fontconfig the platform can still try its own resolver.
    (available.is_empty() || matches!(req, "monospace" | "serif" | "sans-serif" | "system-ui"))
        .then(|| req.to_owned())
}

/// GPUI's generic Linux UI font can resolve all weights to one face.
/// Use a family with real bold and italic faces for the default editor only.
/// Leave explicit selections and the platform's CJK fallbacks intact.
pub fn default_body_font() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        static FAMILY: LazyLock<Option<String>> = LazyLock::new(|| {
            ["Noto Sans", "DejaVu Sans", "Liberation Sans"]
                .into_iter()
                .find(|name| installed_font_families().iter().any(|f| f == name))
                .map(str::to_owned)
        });
        FAMILY.clone()
    }
    #[cfg(not(target_os = "linux"))]
    None
}

/// Use the same family chain for shaping, measuring, and previewing prose.
/// GPUI on Linux always takes ASCII from the primary face. Most CJK fonts
/// include ASCII too, so they must come after the Latin face, even when
/// the user has only customized the Chinese font.
pub fn body_text_style(
    mut style: gpui_kit::TextStyle,
    latin: Option<&str>,
    cjk: Option<&str>,
) -> gpui_kit::TextStyle {
    if let Some(family) = latin
        .and_then(resolve_installed_font_family)
        .or_else(default_body_font)
    {
        style.font_family = family.into();
    }
    if let Some(family) = cjk.and_then(resolve_installed_font_family)
        && style.font_family != family
    {
        let mut fallbacks = style
            .font_fallbacks
            .as_ref()
            .map_or_else(Vec::new, |f| f.fallback_list().to_vec());
        fallbacks.retain(|name| name != &family);
        fallbacks.insert(0, family);
        style.font_fallbacks = Some(gpui_kit::FontFallbacks::from_fonts(fallbacks));
    }
    style
}

/// Detect the best installed programming monospace font family on the current system.
pub fn resolve_code_font_family() -> &'static str {
    static FONT: LazyLock<String> = LazyLock::new(|| {
        let available = installed_font_families();
        for &candidate in PREFERRED_CODE_FONTS {
            if available.iter().any(|f| f.eq_ignore_ascii_case(candidate)) {
                return candidate.to_string();
            }
        }
        "monospace".to_string()
    });
    FONT.as_str()
}

/// Which backend highlighted a language.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HighlightBackend {
    TreeSitter,
    Syntect,
    None,
}

/// A styled token span within a single code line (UTF-8 byte range).
#[derive(Debug, Clone, PartialEq)]
pub struct StyledCodeSpan {
    pub range: Range<usize>,
    pub color: Option<Hsla>,
    pub bold: bool,
    pub italic: bool,
}

/// Semantic token category used by the `syntect` fallback path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    Comment,
    Keyword,
    String,
    Number,
    Type,
    Function,
    Variable,
    Constant,
    Operator,
    Punctuation,
    Attribute,
    Tag,
}

/// Map a fence language tag to a Tree-sitter canonical language name if supported.
pub fn tree_sitter_language(language: &str) -> Option<&'static str> {
    let lower = language.trim().to_ascii_lowercase();
    let canonical = match lower.as_str() {
        "rust" | "rs" => "rust",
        "python" | "py" | "python3" => "python",
        "javascript" | "js" | "mjs" | "cjs" | "jsx" => "javascript",
        "typescript" | "ts" | "mts" | "cts" => "typescript",
        "tsx" => "tsx",
        "go" | "golang" => "go",
        "c" | "h" => "c",
        "cpp" | "c++" | "cc" | "cxx" | "hpp" => "cpp",
        "java" => "java",
        "bash" | "sh" | "zsh" | "shell" => "bash",
        "html" | "htm" => "html",
        "css" => "css",
        "sql" => "sql",
        "toml" => "toml",
        "yaml" | "yml" => "yaml",
        "json" | "jsonc" => "json",
        "markdown" | "md" => "markdown",
        _ => return None,
    };
    if LanguageRegistry::singleton()
        .language(canonical)
        .is_some_and(|cfg| cfg.has_grammar())
    {
        Some(canonical)
    } else {
        None
    }
}

/// Report which syntax backend handles `language`.
pub fn backend_for_language(language: &str) -> HighlightBackend {
    if tree_sitter_language(language).is_some() {
        HighlightBackend::TreeSitter
    } else if find_syntect_syntax(language).is_some() {
        HighlightBackend::Syntect
    } else {
        HighlightBackend::None
    }
}

/// Look up a `SyntaxReference` for a fence language tag in the `syntect` fallback set.
pub fn find_syntect_syntax(language: &str) -> Option<&'static SyntaxReference> {
    let raw = language.trim();
    if raw.is_empty() {
        return None;
    }
    let lower = raw.to_ascii_lowercase();
    let alias = match lower.as_str() {
        "text" | "txt" | "plain" | "plaintext" => return None,
        "rs" => "rust",
        "py" | "python3" => "python",
        "js" | "mjs" | "cjs" => "javascript",
        "ts" | "mts" | "cts" => "typescript",
        "jsx" => "JavaScript (Babel)",
        "tsx" => "TypeScriptReact",
        "sh" | "zsh" | "shell" | "bash" => "bash",
        "yml" => "yaml",
        "cs" | "csharp" | "c#" => "cs",
        "cpp" | "c++" | "cc" | "cxx" | "hpp" => "cpp",
        "objc" | "objective-c" => "Objective-C",
        "rb" => "ruby",
        "kt" | "kts" => "kotlin",
        "md" | "markdown" => "md",
        "dockerfile" => "Dockerfile",
        "make" | "makefile" => "Makefile",
        "golang" => "go",
        "proto" | "protobuf" => "Protobuf",
        "toml" => "TOML",
        "jsonc" => "json",
        other => other,
    };

    let ss = &*SYNTAX_SET;
    [raw, lower.as_str(), alias]
        .into_iter()
        .find_map(|tok| {
            ss.find_syntax_by_token(tok)
                .or_else(|| ss.find_syntax_by_name(tok))
        })
        .filter(|s| s.name != "Plain Text")
}

/// Return whether any backend (Tree-sitter or syntect) supports `language`.
pub fn supports_language(language: &str) -> bool {
    backend_for_language(language) != HighlightBackend::None
}

/// Return the canonical display name for a language tag (e.g. `"rs"` -> `"Rust"`).
pub fn display_language_name(language: &str) -> String {
    if let Some(ts_lang) = tree_sitter_language(language) {
        return match ts_lang {
            "rust" => "Rust",
            "python" => "Python",
            "javascript" => "JavaScript",
            "typescript" => "TypeScript",
            "tsx" => "TSX",
            "go" => "Go",
            "c" => "C",
            "cpp" => "C++",
            "java" => "Java",
            "bash" => "Bash",
            "html" => "HTML",
            "css" => "CSS",
            "sql" => "SQL",
            "toml" => "TOML",
            "yaml" => "YAML",
            "json" => "JSON",
            "markdown" => "Markdown",
            other => other,
        }
        .to_string();
    }
    if let Some(syn) = find_syntect_syntax(language) {
        syn.name.clone()
    } else if language.trim().is_empty() {
        "Plain Text".to_string()
    } else {
        language.trim().to_string()
    }
}

type HighlightCacheKey = (String, bool, u64);
type HighlightedBlockLines = Vec<Vec<StyledCodeSpan>>;

thread_local! {
    /// Reusable per-language Tree-sitter `SyntaxHighlighter` instances so we don't recompile
    /// Tree-sitter queries (`Query::new`) on every keystroke.
    static TS_HIGHLIGHTERS: RefCell<HashMap<&'static str, SyntaxHighlighter>> =
        RefCell::new(HashMap::new());
    /// Content-addressed cache `(lang, dark, content_hash) -> per-line highlighted spans`.
    /// Unchanged code blocks return in O(1) without touching Tree-sitter or syntect.
    static HIGHLIGHT_CACHE: RefCell<HashMap<HighlightCacheKey, HighlightedBlockLines>> =
        RefCell::new(HashMap::new());
}

/// Highlight a contiguous sequence of code lines using Tree-sitter (primary) or `syntect`
/// (fallback), with thread-local query reuse and content-hash memoization so rapid typing
/// elsewhere in the document never re-parses unchanged code blocks.
pub fn highlight_code_lines_styled(
    language: &str,
    lines: &[&str],
    dark: bool,
) -> Vec<Vec<StyledCodeSpan>> {
    if lines.is_empty() {
        return Vec::new();
    }

    let mut hasher = DefaultHasher::new();
    for &line in lines {
        line.hash(&mut hasher);
        0xffu8.hash(&mut hasher);
    }
    let content_hash = hasher.finish();
    let cache_key = (language.to_ascii_lowercase(), dark, content_hash);

    if let Some(cached) = HIGHLIGHT_CACHE.with(|c| c.borrow().get(&cache_key).cloned()) {
        return cached;
    }

    let result = if let Some(ts_lang) = tree_sitter_language(language) {
        highlight_with_tree_sitter(ts_lang, lines, dark)
    } else {
        highlight_with_syntect(language, lines, dark)
    };

    HIGHLIGHT_CACHE.with(|c| {
        let mut map = c.borrow_mut();
        if map.len() > 256 {
            map.clear();
        }
        map.insert(cache_key, result.clone());
    });

    result
}

fn highlight_with_tree_sitter(
    ts_lang: &'static str,
    lines: &[&str],
    dark: bool,
) -> Vec<Vec<StyledCodeSpan>> {
    let mut joined = String::new();
    let mut line_offsets: Vec<Range<usize>> = Vec::with_capacity(lines.len());
    for (i, &line) in lines.iter().enumerate() {
        let start = joined.len();
        joined.push_str(line);
        let end = joined.len();
        line_offsets.push(start..end);
        if i + 1 < lines.len() {
            joined.push('\n');
        }
    }

    let rope = Rope::from_str(&joined);
    let theme = if dark {
        HighlightTheme::default_dark()
    } else {
        HighlightTheme::default_light()
    };

    let styles = TS_HIGHLIGHTERS.with(|pool| {
        let mut map = pool.borrow_mut();
        let highlighter = map
            .entry(ts_lang)
            .or_insert_with(|| SyntaxHighlighter::new(ts_lang));
        highlighter.update(None, &rope, None);
        highlighter.styles(&(0..joined.len()), theme.as_ref())
    });

    let mut per_line: Vec<Vec<StyledCodeSpan>> = vec![Vec::new(); lines.len()];
    let mut line_idx = 0usize;

    for (range, style) in styles {
        if range.is_empty() {
            continue;
        }
        let bold = style
            .font_weight
            .is_some_and(|w| w.0 >= FontWeight::SEMIBOLD.0);
        let italic = matches!(
            style.font_style,
            Some(FontStyle::Italic | FontStyle::Oblique)
        );
        if style.color.is_none() && !bold && !italic {
            continue;
        }

        // Advance line_idx to the first line overlapping `range`
        while line_idx < line_offsets.len() && line_offsets[line_idx].end <= range.start {
            line_idx += 1;
        }
        let mut scan = line_idx;
        while scan < line_offsets.len() && line_offsets[scan].start < range.end {
            let lr = &line_offsets[scan];
            let s = range.start.max(lr.start) - lr.start;
            let e = range.end.min(lr.end) - lr.start;
            if s < e {
                per_line[scan].push(StyledCodeSpan {
                    range: s..e,
                    color: style.color,
                    bold,
                    italic,
                });
            }
            scan += 1;
        }
    }

    per_line
}

fn highlight_with_syntect(language: &str, lines: &[&str], dark: bool) -> Vec<Vec<StyledCodeSpan>> {
    let Some(syntax) = find_syntect_syntax(language) else {
        return vec![Vec::new(); lines.len()];
    };

    let ss = &*SYNTAX_SET;
    let mut parser = ParseState::new(syntax);
    let mut scopes = ScopeStack::new();
    let mut scope_cache: HashMap<Scope, Option<TokenKind>> = HashMap::new();
    let mut out = Vec::with_capacity(lines.len());
    let mut line_buf = String::new();

    for &line in lines {
        line_buf.clear();
        line_buf.push_str(line);
        line_buf.push('\n');

        let mut spans: Vec<StyledCodeSpan> = Vec::new();
        let line_len = line.len();

        if let Ok(ops) = parser.parse_line(&line_buf, ss) {
            let mut cursor = 0usize;
            for (index, op) in ops {
                let end = index.min(line_len);
                if end > cursor {
                    push_syntect_token(&mut spans, cursor..end, &scopes, &mut scope_cache, dark);
                }
                let _ = scopes.apply(&op);
                cursor = end;
            }
            if line_len > cursor {
                push_syntect_token(
                    &mut spans,
                    cursor..line_len,
                    &scopes,
                    &mut scope_cache,
                    dark,
                );
            }
        }
        out.push(spans);
    }

    out
}

fn push_syntect_token(
    spans: &mut Vec<StyledCodeSpan>,
    range: Range<usize>,
    scopes: &ScopeStack,
    cache: &mut HashMap<Scope, Option<TokenKind>>,
    dark: bool,
) {
    if range.is_empty() {
        return;
    }
    let kind = scopes.scopes.iter().rev().find_map(|scope| {
        *cache
            .entry(*scope)
            .or_insert_with(|| classify_scope(*scope))
    });

    let Some(kind) = kind else {
        return;
    };

    let color = Some(token_color(kind, dark));
    let bold = matches!(kind, TokenKind::Keyword);
    let italic = matches!(kind, TokenKind::Comment);

    if let Some(last) = spans.last_mut()
        && last.range.end == range.start
        && last.color == color
        && last.bold == bold
        && last.italic == italic
    {
        last.range.end = range.end;
        return;
    }
    spans.push(StyledCodeSpan {
        range,
        color,
        bold,
        italic,
    });
}

fn classify_scope(scope: Scope) -> Option<TokenKind> {
    let s = scope.build_string();
    let is = |prefix: &str| {
        s == prefix
            || s.strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('.'))
    };

    if is("punctuation.definition.string")
        || is("punctuation.definition.comment")
        || is("meta")
        || is("source")
        || is("text")
    {
        return None;
    }

    if is("comment") {
        Some(TokenKind::Comment)
    } else if is("string") {
        Some(TokenKind::String)
    } else if is("constant.numeric") {
        Some(TokenKind::Number)
    } else if is("constant.language") || is("constant.other") || is("constant.character") {
        Some(TokenKind::Constant)
    } else if is("keyword.operator") {
        Some(TokenKind::Operator)
    } else if is("keyword") || is("storage.type") || is("storage.modifier") {
        Some(TokenKind::Keyword)
    } else if is("entity.name.function") || is("support.function") || is("variable.function") {
        Some(TokenKind::Function)
    } else if is("entity.name.type")
        || is("entity.name.class")
        || is("entity.name.struct")
        || is("entity.name.enum")
        || is("entity.name.trait")
        || is("entity.name.interface")
        || is("entity.other.inherited-class")
        || is("support.type")
        || is("support.class")
    {
        Some(TokenKind::Type)
    } else if is("entity.name.tag") {
        Some(TokenKind::Tag)
    } else if is("entity.other.attribute-name") || is("meta.annotation") {
        Some(TokenKind::Attribute)
    } else if is("variable.parameter") || is("variable.language") || is("variable.other.member") {
        Some(TokenKind::Variable)
    } else if is("punctuation") {
        Some(TokenKind::Punctuation)
    } else {
        None
    }
}

fn token_color(kind: TokenKind, dark: bool) -> Hsla {
    if dark {
        match kind {
            TokenKind::Comment => rgb(0x7f848e).into(),
            TokenKind::Keyword => rgb(0xc678dd).into(),
            TokenKind::String => rgb(0x98c379).into(),
            TokenKind::Number => rgb(0xd19a66).into(),
            TokenKind::Type => rgb(0xe5c07b).into(),
            TokenKind::Function => rgb(0x61afef).into(),
            TokenKind::Variable => rgb(0xe06c75).into(),
            TokenKind::Constant => rgb(0xd19a66).into(),
            TokenKind::Operator => rgb(0x56b6c2).into(),
            TokenKind::Punctuation => rgb(0xabb2bf).into(),
            TokenKind::Attribute => rgb(0xd19a66).into(),
            TokenKind::Tag => rgb(0xe06c75).into(),
        }
    } else {
        match kind {
            TokenKind::Comment => rgb(0x6e7781).into(),
            TokenKind::Keyword => rgb(0xcf222e).into(),
            TokenKind::String => rgb(0x0a3069).into(),
            TokenKind::Number => rgb(0x0550ae).into(),
            TokenKind::Type => rgb(0x953800).into(),
            TokenKind::Function => rgb(0x8250df).into(),
            TokenKind::Variable => rgb(0x953800).into(),
            TokenKind::Constant => rgb(0x0550ae).into(),
            TokenKind::Operator => rgb(0x0550ae).into(),
            TokenKind::Punctuation => rgb(0x57606a).into(),
            TokenKind::Attribute => rgb(0x116329).into(),
            TokenKind::Tag => rgb(0x116329).into(),
        }
    }
}
