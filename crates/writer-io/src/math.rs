//! Small, data-only LaTeX subset shared by the HTML and PDF renderers.
//! Unknown syntax remains visible as escaped source, with a preview warning.
use crate::html_rtf::escape_html;
use std::{iter::Peekable, str::Chars};

enum Atom {
    Symbol(char),
    Group(Vec<Atom>),
    Fraction(Box<Self>, Box<Self>),
    Root(Box<Self>),
    Script(Box<Self>, char, Box<Self>),
}
type Input<'a> = Peekable<Chars<'a>>;

impl Atom {
    fn parse(src: &str) -> Option<Self> {
        Self::group(&mut src.chars().peekable(), 0)
    }

    fn group(chars: &mut Input<'_>, depth: usize) -> Option<Self> {
        if depth > 24 {
            return None;
        }
        let mut items = Vec::new();
        while let Some(&c) = chars.peek() {
            if c == '}' {
                if depth == 0 {
                    return None;
                }
                chars.next();
                return Some(Self::Group(items));
            }
            if c.is_whitespace() {
                chars.next();
                continue;
            }
            let mut item = Self::parse_atom(chars, depth)?;
            for _ in 0..2 {
                if let Some(&op @ ('^' | '_')) = chars.peek() {
                    chars.next();
                    let arg = Self::parse_atom(chars, depth)?;
                    item = Self::Script(Box::new(item), op, Box::new(arg));
                }
            }
            items.push(item);
        }
        (depth == 0 && !items.is_empty()).then_some(Self::Group(items))
    }

    fn parse_atom(chars: &mut Input<'_>, depth: usize) -> Option<Self> {
        if depth > 24 {
            return None;
        }
        match chars.next()? {
            '{' => Self::group(chars, depth + 1),
            '}' | '^' | '_' => None,
            '\\' => {
                let mut name = String::new();
                while chars.peek().is_some_and(|c| c.is_ascii_alphabetic()) {
                    name.push(chars.next()?);
                }
                while chars.peek().is_some_and(|c| c.is_whitespace()) {
                    chars.next();
                }
                let c = match name.as_str() {
                    "frac" => {
                        return Some(Self::Fraction(
                            Box::new(Self::parse_atom(chars, depth + 1)?),
                            Box::new(Self::parse_atom(chars, depth + 1)?),
                        ));
                    }
                    "sqrt" => {
                        return Some(Self::Root(Box::new(Self::parse_atom(chars, depth + 1)?)));
                    }
                    "pi" => 'π',
                    "alpha" => 'α',
                    "beta" => 'β',
                    "gamma" => 'γ',
                    "delta" => 'δ',
                    "theta" => 'θ',
                    "lambda" => 'λ',
                    "mu" => 'μ',
                    "sigma" => 'σ',
                    "omega" => 'ω',
                    "Delta" => 'Δ',
                    "times" => '×',
                    "pm" => '±',
                    "cdot" => '·',
                    "le" | "leq" => '≤',
                    "ge" | "geq" => '≥',
                    "neq" => '≠',
                    "infty" => '∞',
                    "sum" => '∑',
                    "int" => '∫',
                    _ => return None,
                };
                Some(Self::Symbol(c))
            }
            c => Some(Self::Symbol(c)),
        }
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
            Self::Group(items) => format!(
                "<mrow>{}</mrow>",
                items.iter().map(Self::mathml).collect::<String>()
            ),
            Self::Fraction(a, b) => format!("<mfrac>{}{}</mfrac>", a.mathml(), b.mathml()),
            Self::Root(a) => format!("<msqrt>{}</msqrt>", a.mathml()),
            Self::Script(a, op, b) => {
                let tag = if *op == '^' { "msup" } else { "msub" };
                format!("<{tag}>{}{}</{tag}>", a.mathml(), b.mathml())
            }
        }
    }

    fn typst(&self) -> String {
        match self {
            Self::Symbol(c) => format!("#text({})", quoted(&c.to_string())),
            Self::Group(items) => items.iter().map(Self::typst).collect(),
            Self::Fraction(a, b) => format!("#math.frac([{}],[{}])", a.typst(), b.typst()),
            Self::Root(a) => format!("#math.sqrt([{}])", a.typst()),
            Self::Script(a, op, b) => format!(
                "#math.attach([{}],{}:[{}])",
                a.typst(),
                if *op == '^' { "t" } else { "b" },
                b.typst()
            ),
        }
    }
}

pub(super) fn supported(src: &str) -> bool {
    Atom::parse(src).is_some()
}

pub(super) fn mathml(src: &str) -> String {
    if let Some(math) = Atom::parse(src) {
        format!(
            "<math xmlns=\"http://www.w3.org/1998/Math/MathML\">{}</math>",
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

pub(super) fn typst(src: &str) -> String {
    if let Some(math) = Atom::parse(src) {
        format!("#math.equation(block:false,[{}])", math.typst())
    } else {
        format!("#text({})", quoted(src))
    }
}
