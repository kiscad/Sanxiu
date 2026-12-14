//! Syntax highlighting for fenced & single-line code blocks powered by `syntect` + `two-face`
//! (bat's curated TextMate grammar set covering 200+ programming languages) and system
//! monospace / programming font resolution.

use gpui_kit::{Hsla, rgb};
use std::collections::HashMap;
use std::ops::Range;
use std::sync::LazyLock;
use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxReference, SyntaxSet};

/// Lazily deserialized syntax collection (~200+ languages from `bat` / `two-face`).
static SYNTAX_SET: LazyLock<SyntaxSet> = LazyLock::new(two_face::syntax::extra_newlines);

/// Preferred programming monospace fonts in priority order.
const PREFERRED_CODE_FONTS: &[&str] = &[
    "JetBrainsMono Nerd Font Mono",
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
    "monospace",
];

/// Detect the best installed programming monospace font family on the current system.
pub fn resolve_code_font_family() -> &'static str {
    static FONT: LazyLock<String> = LazyLock::new(|| {
        if let Ok(output) = std::process::Command::new("fc-list")
            .args([":", "family"])
            .output()
            && output.status.success()
        {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let available: Vec<&str> = stdout
                .lines()
                .flat_map(|line| line.split(','))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            for &candidate in PREFERRED_CODE_FONTS {
                if available.iter().any(|f| f.eq_ignore_ascii_case(candidate)) {
                    return candidate.to_string();
                }
            }
        }
        "monospace".to_string()
    });
    FONT.as_str()
}

/// Semantic token category mapped from TextMate scopes so colors harmonize with light/dark themes.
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

/// One highlighted token span within a single code line (UTF-8 byte range).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeTokenSpan {
    pub range: Range<usize>,
    pub kind: TokenKind,
    pub bold: bool,
    pub italic: bool,
}

/// Look up a `SyntaxReference` for a fence language tag (e.g. `rust`, `py`, `ts`, `tsx`, `cpp`, `sh`).
pub fn find_syntax(language: &str) -> Option<&'static SyntaxReference> {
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

/// Return the canonical display name for a language tag (e.g. `"rs"` -> `"Rust"`).
pub fn display_language_name(language: &str) -> String {
    if let Some(syn) = find_syntax(language) {
        syn.name.clone()
    } else if language.trim().is_empty() {
        "Plain Text".to_string()
    } else {
        language.trim().to_string()
    }
}

/// Highlight a contiguous sequence of code lines (preserving multi-line state such as block
/// comments and multi-line strings across lines). Returns one `Vec<CodeTokenSpan>` per input line.
pub fn highlight_code_lines(language: &str, lines: &[&str]) -> Vec<Vec<CodeTokenSpan>> {
    let Some(syntax) = find_syntax(language) else {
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

        let mut spans: Vec<CodeTokenSpan> = Vec::new();
        let line_len = line.len();

        if let Ok(ops) = parser.parse_line(&line_buf, ss) {
            let mut cursor = 0usize;
            for (index, op) in ops {
                let end = index.min(line_len);
                if end > cursor {
                    push_token(&mut spans, cursor..end, &scopes, &mut scope_cache);
                }
                let _ = scopes.apply(&op);
                cursor = end;
            }
            if line_len > cursor {
                push_token(&mut spans, cursor..line_len, &scopes, &mut scope_cache);
            }
        }
        out.push(spans);
    }

    out
}

fn push_token(
    spans: &mut Vec<CodeTokenSpan>,
    range: Range<usize>,
    scopes: &ScopeStack,
    cache: &mut HashMap<Scope, Option<TokenKind>>,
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

    let bold = matches!(kind, TokenKind::Keyword);
    let italic = matches!(kind, TokenKind::Comment);

    if let Some(last) = spans.last_mut()
        && last.range.end == range.start
        && last.kind == kind
    {
        last.range.end = range.end;
        return;
    }
    spans.push(CodeTokenSpan {
        range,
        kind,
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

/// Resolve a `TokenKind` to a theme-aware foreground color (One Dark / GitHub Light inspired).
pub fn token_color(kind: TokenKind, dark: bool) -> Hsla {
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
