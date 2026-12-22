//! Plain-text equation fallbacks for export previews, and editor helpers for images
//! (`![alt](path)` / `(img)` inline objects).
//!
//! Editor math uses native inline atoms with STIX Two Math glyphs in editor_element/equations.

use std::path::{Path, PathBuf};

/// Read the intrinsic display size of a local image without decoding its full
/// pixel buffer. SVG uses its declared view box or width/height through usvg,
/// while raster formats use the `imagesize` header parser. Vault blobs are
/// extensionless, so SVG is attempted as a fallback when raster sniffing fails.
pub fn image_dimensions(path: &Path) -> Option<(u32, u32)> {
    let is_svg = path
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case("svg"));
    if !is_svg && let Ok(size) = imagesize::size(path) {
        return Some((
            size.width.max(1).min(u32::MAX as usize) as u32,
            size.height.max(1).min(u32::MAX as usize) as u32,
        ));
    }

    // SVG has no cheap raster header. A Vault blob may also be extensionless,
    // so parse the bytes only after the header probe could not identify it.
    let bytes = std::fs::read(path).ok()?;
    let mut options = resvg::usvg::Options::default();
    options.image_href_resolver.resolve_string = Box::new(|_, _| None);
    let tree = resvg::usvg::Tree::from_data(&bytes, &options).ok()?;
    let size = tree.size();
    Some((
        size.width().round().max(1.0) as u32,
        size.height().round().max(1.0) as u32,
    ))
}

/// Compact labels and their byte ranges in a non-editable text field.
/// No URL lookup or path resolution is needed to show a link.
pub fn link_labels(text: &str) -> (String, Vec<std::ops::Range<usize>>) {
    let mut value = String::with_capacity(text.len());
    let mut labels = vec![];
    let mut cursor = 0;
    for link in writer_core::xl::display_links(text) {
        value.push_str(&text[cursor..link.full_range.start]);
        let start = value.len();
        value.push_str(&text[link.content_range]);
        labels.push(start..value.len());
        cursor = link.full_range.end;
    }
    value.push_str(&text[cursor..]);
    (value, labels)
}

/// The sheet index may already have truncated the preview in the middle
/// of a destination. Resolve that final label without guessing missing text
/// in the actual document or changing what is indexed for search.
pub fn summary_labels(text: &str) -> String {
    let (value, labels) = link_labels(text);
    let remaining = labels.last().map_or(0, |r| r.end);
    if text.ends_with('…')
        && value[remaining..].contains("](")
        && let Some((prefix, _)) = text.rsplit_once("](")
    {
        let (mut short, ranges) = link_labels(&format!("{prefix}]()"));
        if ranges.last().is_some_and(|label| label.end == short.len()) {
            short.push('…');
            return short;
        }
    }
    value
}

/// Supported image file extensions for drag-and-drop insertion.
pub fn is_image_path(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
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
}

/// Supported dotLottie v2 animation asset extension.
pub fn is_dotlottie_path(path: &Path) -> bool {
    if path.to_string_lossy().starts_with("asset://") {
        return path
            .to_string_lossy()
            .to_ascii_lowercase()
            .ends_with(".lottie");
    }
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("lottie"))
}

/// Return the MIME type used when importing a supported editor asset.
///
/// The vault stores bytes without an extension, so the URI preserves the
/// original extension and this metadata lets backup/export consumers identify
/// the payload without guessing from its content.
pub fn asset_mime_for_path(path: &Path) -> Option<&'static str> {
    if is_dotlottie_path(path) {
        return Some("application/zip+dotlottie");
    }
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "avif" => "image/avif",
        "tif" | "tiff" => "image/tiff",
        "ico" => "image/x-icon",
        "qoi" => "image/qoi",
        _ => return None,
    })
}

/// Resolve a content-addressed vault asset URI into its immutable blob path.
/// The hash is the on-disk filename, while the extension is retained only in
/// the URI so normal image and dotLottie readers can classify the bytes.
pub fn resolve_asset_path(src: &str, asset_root: Option<&Path>) -> Option<PathBuf> {
    let value = src.strip_prefix("asset://")?;
    let (hash, extension) = value.rsplit_once('.')?;
    if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let extension = extension.to_ascii_lowercase();
    if !matches!(
        extension.as_str(),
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
            | "lottie"
    ) {
        return None;
    }
    let root = asset_root?;
    let prefix = root.join(&hash[..2]);
    let path = prefix.join(hash);
    (root.symlink_metadata().ok()?.is_dir()
        && prefix.symlink_metadata().ok()?.is_dir()
        && path.symlink_metadata().ok()?.is_file())
    .then_some(path)
}

/// Lightweight metadata used by the editor's animation preview card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DotLottiePreview {
    pub path: PathBuf,
    pub animated_preview: Option<PathBuf>,
    pub poster: Option<PathBuf>,
    pub frame_paths: Vec<PathBuf>,
    pub animation_id: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub total_frames: u32,
}

/// Inspect a local dotLottie v2 archive without executing animation code or
/// fetching external resources. ThorVG emits a disposable display cache beside
/// the archive, with a deterministic poster fallback while it is preparing.
pub fn inspect_dotlottie(path: &Path) -> Option<DotLottiePreview> {
    // Content-addressed Vault blobs intentionally have no filename extension.
    // The editor has already classified the source URI as `.lottie` before
    // resolving it, so inspection must accept the extensionless blob path.
    if !path.is_file() {
        return None;
    }
    let info = writer_io::dotlottie::inspect_dotlottie_path(path).ok()?;
    let animation = info
        .animations
        .iter()
        .find(|animation| animation.id == info.initial_animation)
        .or_else(|| info.animations.first())?;
    Some(DotLottiePreview {
        path: path.to_path_buf(),
        animated_preview: writer_io::dotlottie::dotlottie_preview_path(path),
        poster: writer_io::dotlottie::dotlottie_poster_path(path),
        frame_paths: writer_io::dotlottie::dotlottie_frame_paths(path),
        animation_id: animation.id.clone(),
        width: animation.width,
        height: animation.height,
        fps: animation.fps,
        total_frames: animation.total_frames,
    })
}

/// Format a local dotLottie asset as a standalone Markdown image-like line.
/// The editor treats the `.lottie` extension specially and uses its poster.
pub fn format_markdown_dotlottie_for_path(path: &Path) -> String {
    let alt = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("animation")
        .trim();
    let alt = if alt.is_empty() { "animation" } else { alt };
    format!("![{alt}]({})", path.display())
}

/// Format a local image path as a standalone Markdown image line `![alt](path)`.
pub fn format_markdown_image_for_path(path: &Path) -> String {
    let alt = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("image")
        .trim();
    let alt = if alt.is_empty() { "image" } else { alt };
    format!("![{alt}]({})", path.display())
}

/// Parsed Markdown image syntax `![alt](src)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedImageLine {
    pub alt: String,
    pub src: String,
}

/// Detect a standalone Markdown image line `![alt](src)`.
pub fn parse_markdown_image_line(line: &str) -> Option<ParsedImageLine> {
    let trimmed = line.trim();
    let rest = trimmed.strip_prefix("![")?;
    let close_bracket = rest.find("](")?;
    let alt = rest[..close_bracket].trim().to_string();
    let src = writer_core::xl::markdown_link_target(&rest[close_bracket + 1..])?.to_owned();
    Some(ParsedImageLine { alt, src })
}

/// Detect a standalone display math equation line `$$latex$$` (trimmed).
pub fn parse_display_equation_line(line: &str) -> Option<String> {
    let trimmed = line.trim();
    let inner = trimmed.strip_prefix("$$")?.strip_suffix("$$")?;
    let latex = inner.trim();
    if latex.is_empty() || latex.contains("$$") {
        return None;
    }
    Some(latex.to_string())
}

/// Resolve an image `src` string into a local `PathBuf` (expanding `~/` and `file://` if present).
pub fn resolve_image_path(src: &str) -> Option<PathBuf> {
    let s = src.trim();
    if s.is_empty() || s.starts_with("http://") || s.starts_with("https://") {
        return None;
    }
    let path = if let Some(rest) = s.strip_prefix("file://") {
        PathBuf::from(rest)
    } else if let Some(rest) = s.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            PathBuf::from(home).join(rest)
        } else {
            PathBuf::from(s)
        }
    } else {
        PathBuf::from(s)
    };
    if path.exists() && path.is_file() {
        Some(path)
    } else {
        None
    }
}

/// Structured math expression piece for preview rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MathNode {
    /// Ordinary mathematical text / symbols.
    Text(String),
    /// Fraction `\frac{num}{den}` rendered vertically with a horizontal bar.
    Frac { num: String, den: String },
    /// Square root `\sqrt{body}` rendered with radical sign + overline.
    Sqrt(String),
}

/// Convert a LaTeX math expression into structured preview nodes with rich Unicode math
/// typography (Greek letters, operators, arrows, superscripts, subscripts, `\frac`, `\sqrt`).
pub fn parse_latex_preview(latex: &str) -> Vec<MathNode> {
    parse_nodes(latex, 0)
}

fn parse_nodes(latex: &str, depth: usize) -> Vec<MathNode> {
    if depth >= 32 || latex.len() > 4096 {
        return vec![MathNode::Text(latex.into())];
    }
    let mut nodes = Vec::new();
    let mut buf = String::new();
    let chars: Vec<char> = latex.chars().collect();
    let mut i = 0usize;

    while i < chars.len() {
        if chars[i] == '\\' {
            // Read command name
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_ascii_alphabetic() {
                j += 1;
            }
            if j == i + 1 && j < chars.len() {
                // Single-char escaped symbol like \{ \} \, \; \! \\
                match chars[j] {
                    '{' | '}' | '%' | '#' | '&' | '_' => buf.push(chars[j]),
                    ',' | ';' | ':' | ' ' => buf.push(' '),
                    '!' => {}
                    '\\' => buf.push_str("  "),
                    other => buf.push(other),
                }
                i = j + 1;
                continue;
            }
            let cmd: String = chars[i + 1..j].iter().collect();

            if cmd == "frac" || cmd == "dfrac" || cmd == "tfrac" {
                let mut k = skip_ws(&chars, j);
                if let Some((num_raw, next_k)) = take_group(&chars, k) {
                    k = skip_ws(&chars, next_k);
                    if let Some((den_raw, end_k)) = take_group(&chars, k) {
                        flush_text(&mut nodes, &mut buf);
                        nodes.push(MathNode::Frac {
                            num: render_plain(&num_raw, depth + 1),
                            den: render_plain(&den_raw, depth + 1),
                        });
                        i = end_k;
                        continue;
                    }
                }
            }

            if cmd == "sqrt" {
                let k = skip_ws(&chars, j);
                if let Some((body_raw, end_k)) = take_group(&chars, k) {
                    flush_text(&mut nodes, &mut buf);
                    nodes.push(MathNode::Sqrt(render_plain(&body_raw, depth + 1)));
                    i = end_k;
                    continue;
                }
            }

            if matches!(
                cmd.as_str(),
                "text" | "mathrm" | "mathbf" | "mathit" | "mathbb" | "mathcal" | "operatorname"
            ) {
                let k = skip_ws(&chars, j);
                if let Some((inner, end_k)) = take_group(&chars, k) {
                    if cmd == "mathbb" {
                        buf.push_str(&to_blackboard_bold(&inner));
                    } else {
                        buf.push_str(&inner);
                    }
                    i = end_k;
                    continue;
                }
            }

            if matches!(cmd.as_str(), "left" | "right" | "big" | "Big" | "bigg") {
                i = j;
                continue;
            }

            if let Some(sym) = latex_command_to_unicode(&cmd) {
                buf.push_str(sym);
            } else {
                buf.push_str(&cmd);
            }
            i = j;
            continue;
        }

        // Superscript `^` and subscript `_`
        if chars[i] == '^' || chars[i] == '_' {
            let is_sup = chars[i] == '^';
            let k = skip_ws(&chars, i + 1);
            if let Some((group, end_k)) = take_group(&chars, k) {
                let expanded = render_plain(&group, depth + 1);
                if is_sup {
                    buf.push_str(&to_superscript(&expanded));
                } else {
                    buf.push_str(&to_subscript(&expanded));
                }
                i = end_k;
                continue;
            }
        }

        // Skip bare grouping braces `{` `}`
        if chars[i] == '{' || chars[i] == '}' {
            i += 1;
            continue;
        }

        buf.push(chars[i]);
        i += 1;
    }

    flush_text(&mut nodes, &mut buf);
    nodes
}

/// Render a LaTeX expression into a flat Unicode math string (useful for inline preview,
/// fraction numerators/denominators, and tests).
pub fn render_latex_unicode(latex: &str) -> String {
    render_plain(latex, 0)
}

fn render_plain(latex: &str, depth: usize) -> String {
    let nodes = parse_nodes(latex, depth);
    let mut out = String::new();
    for node in nodes {
        match node {
            MathNode::Text(t) => out.push_str(&t),
            MathNode::Frac { num, den } => {
                out.push('(');
                out.push_str(&num);
                out.push_str(")/(");
                out.push_str(&den);
                out.push(')');
            }
            MathNode::Sqrt(body) => {
                out.push('√');
                out.push('(');
                out.push_str(&body);
                out.push(')');
            }
        }
    }
    out
}

fn flush_text(nodes: &mut Vec<MathNode>, buf: &mut String) {
    if !buf.is_empty() {
        nodes.push(MathNode::Text(std::mem::take(buf)));
    }
}

fn skip_ws(chars: &[char], mut i: usize) -> usize {
    while i < chars.len() && chars[i].is_whitespace() {
        i += 1;
    }
    i
}

/// Take either a `{...}` braced group (respecting nested braces) or a single token/command.
fn take_group(chars: &[char], i: usize) -> Option<(String, usize)> {
    if i >= chars.len() {
        return None;
    }
    if chars[i] == '{' {
        let mut depth = 1usize;
        let mut j = i + 1;
        while j < chars.len() && depth > 0 {
            if chars[j] == '{' {
                depth += 1;
            } else if chars[j] == '}' {
                depth -= 1;
                if depth == 0 {
                    let s: String = chars[i + 1..j].iter().collect();
                    return Some((s, j + 1));
                }
            }
            j += 1;
        }
        let s: String = chars[i + 1..].iter().collect();
        return Some((s, chars.len()));
    }
    if chars[i] == '\\' {
        let mut j = i + 1;
        while j < chars.len() && chars[j].is_ascii_alphabetic() {
            j += 1;
        }
        let s: String = chars[i..j].iter().collect();
        return Some((s, j));
    }
    Some((chars[i].to_string(), i + 1))
}

fn to_superscript(s: &str) -> String {
    let mut out = String::new();
    let mut all_mapped = true;
    for ch in s.chars() {
        if let Some(m) = match ch {
            '0' => Some('⁰'),
            '1' => Some('¹'),
            '2' => Some('²'),
            '3' => Some('³'),
            '4' => Some('⁴'),
            '5' => Some('⁵'),
            '6' => Some('⁶'),
            '7' => Some('⁷'),
            '8' => Some('⁸'),
            '9' => Some('⁹'),
            '+' => Some('⁺'),
            '-' | '−' => Some('⁻'),
            '=' => Some('⁼'),
            '(' => Some('⁽'),
            ')' => Some('⁾'),
            'θ' => Some('ᶿ'),
            'n' => Some('ⁿ'),
            'i' => Some('ⁱ'),
            'x' => Some('ˣ'),
            'y' => Some('ʸ'),
            't' => Some('ᵗ'),
            'k' => Some('ᵏ'),
            'a' => Some('ᵃ'),
            'b' => Some('ᵇ'),
            'c' => Some('ᶜ'),
            'd' => Some('ᵈ'),
            'e' => Some('ᵉ'),
            'm' => Some('ᵐ'),
            'p' => Some('ᵖ'),
            'r' => Some('ʳ'),
            's' => Some('ˢ'),
            ' ' => Some(' '),
            _ => None,
        } {
            out.push(m);
        } else {
            all_mapped = false;
            break;
        }
    }
    if all_mapped { out } else { format!("^({s})") }
}

fn to_subscript(s: &str) -> String {
    let mut out = String::new();
    let mut all_mapped = true;
    for ch in s.chars() {
        if let Some(m) = match ch {
            '0' => Some('₀'),
            '1' => Some('₁'),
            '2' => Some('₂'),
            '3' => Some('₃'),
            '4' => Some('₄'),
            '5' => Some('₅'),
            '6' => Some('₆'),
            '7' => Some('₇'),
            '8' => Some('₈'),
            '9' => Some('₉'),
            '+' => Some('₊'),
            '-' | '−' => Some('₋'),
            '=' => Some('₌'),
            '(' => Some('₍'),
            ')' => Some('₎'),
            'a' => Some('ₐ'),
            'e' => Some('ₑ'),
            'i' => Some('ᵢ'),
            'j' => Some('ⱼ'),
            'k' => Some('ₖ'),
            'm' => Some('ₘ'),
            'n' => Some('ₙ'),
            'o' => Some('ₒ'),
            'p' => Some('ₚ'),
            'r' => Some('ᵣ'),
            's' => Some('ₛ'),
            't' => Some('ₜ'),
            'u' => Some('ᵤ'),
            'v' => Some('ᵥ'),
            'x' => Some('ₓ'),
            ' ' => Some(' '),
            _ => None,
        } {
            out.push(m);
        } else {
            all_mapped = false;
            break;
        }
    }
    if all_mapped { out } else { format!("_({s})") }
}

fn to_blackboard_bold(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'R' => 'ℝ',
            'N' => 'ℕ',
            'Z' => 'ℤ',
            'Q' => 'ℚ',
            'C' => 'ℂ',
            'P' => 'ℙ',
            'E' => '𝔼',
            other => other,
        })
        .collect()
}

fn latex_command_to_unicode(cmd: &str) -> Option<&'static str> {
    Some(match cmd {
        // Greek lowercase
        "alpha" => "α",
        "beta" => "β",
        "gamma" => "γ",
        "delta" => "δ",
        "epsilon" | "varepsilon" => "ε",
        "zeta" => "ζ",
        "eta" => "η",
        "theta" | "vartheta" => "θ",
        "iota" => "ι",
        "kappa" => "κ",
        "lambda" => "λ",
        "mu" => "μ",
        "nu" => "ν",
        "xi" => "ξ",
        "pi" | "varpi" => "π",
        "rho" | "varrho" => "ρ",
        "sigma" | "varsigma" => "σ",
        "tau" => "τ",
        "upsilon" => "υ",
        "phi" | "varphi" => "φ",
        "chi" => "χ",
        "psi" => "ψ",
        "omega" => "ω",
        // Greek uppercase
        "Gamma" => "Γ",
        "Delta" => "Δ",
        "Theta" => "Θ",
        "Lambda" => "Λ",
        "Xi" => "Ξ",
        "Pi" => "Π",
        "Sigma" => "Σ",
        "Phi" => "Φ",
        "Psi" => "Ψ",
        "Omega" => "Ω",
        // Calculus & big operators
        "sum" => "∑",
        "prod" => "∏",
        "int" => "∫",
        "iint" => "∬",
        "iiint" => "∭",
        "oint" => "∮",
        "partial" => "∂",
        "nabla" => "∇",
        "infty" => "∞",
        // Relations & logic
        "pm" => "±",
        "mp" => "∓",
        "times" => "×",
        "cdot" | "centerdot" => "·",
        "div" => "÷",
        "neq" | "ne" => "≠",
        "leq" | "le" => "≤",
        "geq" | "ge" => "≥",
        "approx" => "≈",
        "equiv" => "≡",
        "sim" => "∼",
        "propto" => "∝",
        "ll" => "≪",
        "gg" => "≫",
        "in" => "∈",
        "notin" => "∉",
        "subset" => "⊂",
        "subseteq" => "⊆",
        "supset" => "⊃",
        "supseteq" => "⊇",
        "cup" => "∪",
        "cap" => "∩",
        "emptyset" | "varnothing" => "∅",
        "forall" => "∀",
        "exists" => "∃",
        "neg" | "lnot" => "¬",
        "land" | "wedge" => "∧",
        "lor" | "vee" => "∨",
        "implies" | "Rightarrow" => "⇒",
        "iff" | "Leftrightarrow" => "⇔",
        "to" | "rightarrow" => "→",
        "leftarrow" => "←",
        "leftrightarrow" => "↔",
        "mapsto" => "↦",
        "dots" | "ldots" => "…",
        "cdots" => "⋯",
        "vdots" => "⋮",
        "quad" => "  ",
        "qquad" => "    ",
        // Common functions
        "sin" => "sin",
        "cos" => "cos",
        "tan" => "tan",
        "log" => "log",
        "ln" => "ln",
        "exp" => "exp",
        "lim" => "lim",
        "max" => "max",
        "min" => "min",
        "sup" => "sup",
        "inf" => "inf",
        "det" => "det",
        _ => return None,
    })
}

#[cfg(test)]
mod link_tests {
    use super::*;

    #[test]
    fn only_the_sheet_summary_can_shorten_a_truncated_destination() {
        let clipped = "参阅[网页](https://example.org)，或[笔记](../资料/第(一)版…";
        assert_eq!(summary_labels(clipped), "参阅网页，或笔记…");
        assert_eq!(
            summary_labels("[文字](a) 接下来的内容…"),
            "文字 接下来的内容…"
        );
        assert_eq!(
            link_labels(clipped).0,
            "参阅网页，或[笔记](../资料/第(一)版…"
        );
        let (text, labels) = link_labels("读[网页](a)\n见[文档](b)！");
        assert_eq!(text, "读网页\n见文档！");
        assert_eq!(&text[labels[1].clone()], "文档");
    }

    #[test]
    fn dotlottie_paths_are_inserted_as_image_like_lines() {
        let path = Path::new("assets/zb-h1-overlap.lottie");
        assert!(is_dotlottie_path(path));
        assert!(!is_dotlottie_path(Path::new("assets/diagram.json")));
        assert_eq!(
            format_markdown_dotlottie_for_path(path),
            "![zb-h1-overlap](assets/zb-h1-overlap.lottie)"
        );
    }

    #[test]
    fn asset_dotlottie_uri_resolves_only_inside_the_vault_root() {
        let dir =
            std::env::temp_dir().join(format!("sanxiu-preview-asset-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let hash = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let path = dir.join(&hash[..2]).join(hash);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"dotlottie").unwrap();
        assert_eq!(
            resolve_asset_path(&format!("asset://{hash}.lottie"), Some(&dir)),
            Some(path)
        );
        assert!(resolve_asset_path("asset://../escape.lottie", Some(&dir)).is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn asset_image_uri_resolves_and_mime_is_classified() {
        let dir = std::env::temp_dir().join(format!(
            "sanxiu-preview-image-asset-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let hash = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";
        let path = dir.join(&hash[..2]).join(hash);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"png").unwrap();
        let uri = format!("asset://{hash}.png");
        for suffix in [
            format!("({uri})"),
            format!("(<{uri}> \"caption (1)\")"),
            format!("({uri} '说明')"),
        ] {
            let image = parse_markdown_image_line(&format!("![图]{suffix}")).unwrap();
            assert_eq!(image.alt, "图");
            assert_eq!(image.src, uri);
            assert_eq!(
                resolve_asset_path(&image.src, Some(&dir)).as_ref(),
                Some(&path)
            );
        }
        assert_eq!(
            parse_markdown_image_line("![图](a(b).png \"标题\")")
                .unwrap()
                .src,
            "a(b).png"
        );
        assert_eq!(
            parse_markdown_image_line("![图](<a b.png> '说明')")
                .unwrap()
                .src,
            "a b.png"
        );
        assert_eq!(
            parse_markdown_image_line(r#"![图](a\(b\).png "说明")"#)
                .unwrap()
                .src,
            r"a\(b\).png"
        );
        for bad in [
            "![xy]()",
            "![xy](img.png) (text)",
            "![xy](a(b.png)",
            "![xy](<>)",
        ] {
            assert!(parse_markdown_image_line(bad).is_none(), "{bad}");
        }
        assert_eq!(
            asset_mime_for_path(Path::new("figure.JPEG")),
            Some("image/jpeg")
        );
        assert_eq!(
            asset_mime_for_path(Path::new("diagram.svg")),
            Some("image/svg+xml")
        );
        assert!(asset_mime_for_path(Path::new("notes.txt")).is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn image_dimensions_reads_svg_intrinsic_size() {
        let path = std::env::temp_dir().join(format!(
            "sanxiu-preview-svg-size-test-{}.svg",
            std::process::id()
        ));
        std::fs::write(
            &path,
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="640" height="360" viewBox="0 0 640 360"></svg>"#,
        )
        .unwrap();
        assert_eq!(image_dimensions(&path), Some((640, 360)));
        let _ = std::fs::remove_file(path);
    }
}
