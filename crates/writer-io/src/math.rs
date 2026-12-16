//! Translate the editor's LaTeX syntax tree to a data-only subset shared by
//! HTML/EPUB and Typst. Degrade the complete formula rather than dropping an
//! unsupported child. Never include unescaped source in generated markup.
use crate::html_rtf::escape_html;
use latex_rust::{AccentKind, Delimiter, IntegralKind, MathNode, SpaceKind, TextItem};

enum Atom {
    Symbol(char),
    Text(String),
    Group(Vec<Atom>),
    Fraction(Box<Self>, Box<Self>),
    Overline(Box<Self>),
    Root(Option<Box<Self>>, Box<Self>),
    Scripts(Box<Self>, Option<Box<Self>>, Option<Box<Self>>),
}

impl Atom {
    fn parse(src: &str) -> Option<Self> {
        if src.len() > 4096 {
            return None;
        }
        Self::convert(&latex_rust::parse(src).ok()?, 0)
    }

    fn convert(node: &MathNode, depth: usize) -> Option<Self> {
        // Bound the generated math tree independently of TeX brace depth.
        if depth > 32 {
            return None;
        }
        let child = |n: &MathNode| Self::convert(n, depth + 1).map(Box::new);
        let attached = |n: Option<&MathNode>| match n {
            Some(n) => Some(Some(child(n)?)),
            None => Some(None),
        };
        let scripts = |base: Self, sub: Option<&MathNode>, sup: Option<&MathNode>| {
            if sub.is_none() && sup.is_none() {
                return Some(base);
            }
            Some(Self::Scripts(
                Box::new(base),
                attached(sub)?,
                attached(sup)?,
            ))
        };
        Some(match node {
            MathNode::Atom('-', _) => Self::Symbol('−'),
            MathNode::Atom(c, _) => Self::Symbol(*c),
            MathNode::Symbol(name) => Self::Symbol(match name.as_str() {
                "le" => '≤',
                "ge" => '≥',
                "ne" => '≠',
                _ => latex_rust::glyph_char(name)?,
            }),
            MathNode::Text(run, style) => {
                if run
                    .items()
                    .iter()
                    .any(|i| matches!(i, TextItem::Nested(..) | TextItem::Math(_)))
                {
                    return None;
                }
                Self::Text(
                    run.to_plain_string()
                        .chars()
                        .map(|c| latex_rust::styled_char(c, *style))
                        .collect(),
                )
            }
            MathNode::Operator(name, _) => Self::Text(name.clone()),
            MathNode::Space(kind) => Self::Text(
                match kind {
                    SpaceKind::Thin => " ",
                    SpaceKind::Quad => " ",
                    SpaceKind::Qquad => "  ",
                    SpaceKind::NegThin => "",
                    SpaceKind::Hspace(_) => return None,
                    _ => " ",
                }
                .into(),
            ),
            MathNode::Row(nodes) => Self::Group(
                nodes
                    .iter()
                    .map(|n| Self::convert(n, depth + 1))
                    .collect::<Option<_>>()?,
            ),
            MathNode::Delimited(left, expr, right) => {
                let delim = |d: &Delimiter| {
                    Some(match d {
                        Delimiter::Empty => Self::Group(vec![]),
                        Delimiter::Char(c) => Self::Symbol(*c),
                        Delimiter::Named(name) => Self::Symbol(latex_rust::glyph_char(name)?),
                    })
                };
                Self::Group(vec![
                    delim(left)?,
                    Self::convert(expr, depth + 1)?,
                    delim(right)?,
                ])
            }
            MathNode::Fraction(_, a, b) => Self::Fraction(child(a)?, child(b)?),
            MathNode::Accent(a, AccentKind::Bar | AccentKind::Overline) => {
                Self::Overline(child(a)?)
            }
            MathNode::Radical(i, a) => Self::Root(attached(i.as_deref())?, child(a)?),
            MathNode::Subscript(a, b) => Self::Scripts(child(a)?, Some(child(b)?), None),
            MathNode::Superscript(a, b) => Self::Scripts(child(a)?, None, Some(child(b)?)),
            MathNode::SubSup(a, b, c) => Self::Scripts(child(a)?, Some(child(b)?), Some(child(c)?)),
            MathNode::Sum(lo, hi) => scripts(Self::Symbol('∑'), lo.as_deref(), hi.as_deref())?,
            MathNode::Product(lo, hi) => scripts(Self::Symbol('∏'), lo.as_deref(), hi.as_deref())?,
            MathNode::Limit(lo) => scripts(Self::Text("lim".into()), lo.as_deref(), None)?,
            MathNode::Integral(kind, lo, hi) => {
                let op = match kind {
                    IntegralKind::Int => '∫',
                    IntegralKind::Iint => '∬',
                    IntegralKind::Iiint => '∭',
                    IntegralKind::Oint => '∮',
                    IntegralKind::Oiint => '∯',
                };
                scripts(Self::Symbol(op), lo.as_deref(), hi.as_deref())?
            }
            _ => return None,
        })
    }

    fn mathml(&self) -> String {
        match self {
            Self::Symbol(c) => {
                let tag = if c.is_numeric() {
                    "mn"
                } else if c.is_alphabetic() {
                    "mi"
                } else {
                    "mo"
                };
                format!("<{tag}>{}</{tag}>", escape_html(&c.to_string()))
            }
            Self::Text(s) => format!("<mtext>{}</mtext>", escape_html(s)),
            Self::Group(items) => format!(
                "<mrow>{}</mrow>",
                items.iter().map(Self::mathml).collect::<String>()
            ),
            Self::Fraction(a, b) => format!("<mfrac>{}{}</mfrac>", a.mathml(), b.mathml()),
            Self::Overline(a) => format!(
                r#"<mover accent="true">{}<mo stretchy="true">¯</mo></mover>"#,
                a.mathml()
            ),
            Self::Root(None, a) => format!("<msqrt>{}</msqrt>", a.mathml()),
            Self::Root(Some(i), a) => format!("<mroot>{}{}</mroot>", a.mathml(), i.mathml()),
            Self::Scripts(base, sub, sup) => {
                let tag = match (sub, sup) {
                    (Some(_), Some(_)) => "msubsup",
                    (Some(_), None) => "msub",
                    _ => "msup",
                };
                let scripts: String = sub.iter().chain(sup).map(|n| n.mathml()).collect();
                format!("<{tag}>{}{scripts}</{tag}>", base.mathml())
            }
        }
    }

    fn typst(&self) -> String {
        match self {
            Self::Symbol(c) => format!("#symbol({})", quoted(&c.to_string())),
            Self::Text(s) => format!("#text({})", quoted(s)),
            Self::Group(items) => items.iter().map(Self::typst).collect(),
            Self::Fraction(a, b) => format!("#math.frac([{}],[{}])", a.typst(), b.typst()),
            Self::Overline(a) => format!("#math.overline([{}])", a.typst()),
            Self::Root(None, a) => format!("#math.sqrt([{}])", a.typst()),
            Self::Root(Some(i), a) => format!("#math.root([{}],[{}])", i.typst(), a.typst()),
            Self::Scripts(base, sub, sup) => {
                let mut args = format!("[{}]", base.typst());
                if let Some(lo) = sub {
                    args.push_str(&format!(",b:[{}]", lo.typst()));
                }
                if let Some(hi) = sup {
                    args.push_str(&format!(",t:[{}]", hi.typst()));
                }
                format!("#math.attach({args})")
            }
        }
    }
}

pub(super) fn supported(src: &str) -> bool {
    Atom::parse(src).is_some()
}

pub(super) fn mathml(src: &str, display: bool) -> String {
    if let Some(math) = Atom::parse(src) {
        let mode = if display { "block" } else { "inline" };
        format!(
            "<math xmlns=\"http://www.w3.org/1998/Math/MathML\" display=\"{mode}\">{}</math>",
            math.mathml()
        )
    } else {
        format!("<code>{}</code>", escape_html(src))
    }
}

// Typst uses \u{...} for escapes. Never interpolate user input into markup.
pub(super) fn quoted(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub(super) fn typst(src: &str, display: bool) -> String {
    if let Some(math) = Atom::parse(src) {
        let mut body = math.typst();
        if display {
            body = format!("#math.display([{body}])");
        }
        format!("#math.equation(block:false,[{body}])")
    } else {
        format!("#text({})", quoted(src))
    }
}
