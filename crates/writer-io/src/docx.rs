//! Pass data to Pandoc via its native AST. This prevents user text being
//! reinterpreted as HTML, metadata, Markdown attributes, or resource paths.
use crate::ExportIr;
use crate::document::{Block, Inline, Line, MathStyle, Style};
use crate::html_rtf::escape_html;
use crate::publish::PublishExportError;
use crate::styles::{ExportStyleIr, PageSize};
use serde_json::{Value, json};
use std::io::{Cursor, Read, Write};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

pub(super) fn document(ir: &ExportIr, api: &Value) -> Vec<u8> {
    json!({"pandoc-api-version": api, "meta": {}, "blocks": blocks(ir,&ir.blocks)})
        .to_string()
        .into_bytes()
}

fn inlines(ir: &ExportIr, nodes: &[Inline]) -> Vec<Value> {
    nodes
        .iter()
        .map(|node| match node {
            Inline::Text(s) => json!({"t":"Str","c":s}),
            Inline::Code(s) => json!({"t":"Code","c":[["",[],[]],s]}),
            Inline::Math { latex, style } => {
                let math = json!({"t":"Math","c":[{"t":"InlineMath"},latex]});
                if let MathStyle::Display(n) = style {
                    // An inline OMML equation keeps the number and any list
                    // prefix in the same paragraph in Word and LibreOffice.
                    let tab = json!({"t":"RawInline","c":["openxml","<w:r><w:tab/></w:r>"]});
                    json!({"t":"Span","c":[["",[],[]],[tab,math,tab,{"t":"Str","c":format!("({n})") }]]})
                } else {
                    math
                }
            }
            Inline::Note(n) => json!({"t":"Note","c":blocks(ir,&ir.notes[*n-1])}),
            Inline::Style(style, children) => {
                let inside = inlines(ir, children);
                match style {
                    Style::Strong => json!({"t":"Strong","c":inside}),
                    Style::Emphasis => json!({"t":"Emph","c":inside}),
                    Style::Deletion => json!({"t":"Strikeout","c":inside}),
                    Style::Link(Some(target)) => {
                        json!({"t":"Link","c":[["",[],[]],inside,[target,""]]})
                    }
                    _ => json!({"t":"Span","c":[["",[],[]],inside]}),
                }
            }
        })
        .collect()
}

fn table(ir: &ExportIr, rows: &[Vec<Vec<Inline>>]) -> Value {
    let attr = json!(["", [], []]);
    let align = json!({"t":"AlignDefault"});
    let cols = vec![json!([align,{"t":"ColWidthDefault"}]); rows[0].len()];
    let render_row = |r: &Vec<Vec<Inline>>| {
        let cells = r
            .iter()
            .map(|cell| json!([attr,align,1,1,[{"t":"Plain","c":inlines(ir,cell)}]]))
            .collect::<Vec<_>>();
        json!([attr, cells])
    };
    let header = render_row(&rows[0]);
    let body = rows[1..].iter().map(render_row).collect::<Vec<_>>();
    json!({"t":"Table","c":[attr,[null,[]],cols,[attr,[header]],[[attr,0,[],body]],[attr,[]]]})
}

fn blocks(ir: &ExportIr, nodes: &[Block]) -> Vec<Value> {
    let mut body = vec![];
    for node in nodes {
        body.push(match node {
            Block::Line(line,items)=>{
                let mut content=inlines(ir,items);
                if let Line::List(prefix) = line {
                    content.insert(0,json!({"t":"Str","c":prefix}));
                }
                if let Line::Heading(level) = line {
                    json!({"t":"Header","c":[level,["",[],[]],content]})
                } else if content.is_empty() {
                    continue;
                } else if items.iter().any(|item| item.equation_number().is_some()) {
                    let paragraph = json!({"t":"Para","c":content});
                    json!({"t":"Div","c":[["",[],[["custom-style","EquationLine"]]],[paragraph]]})
                } else {
                    json!({"t":"Para","c":content})
                }
            }
            Block::Quote(paragraphs) => {
                let children = paragraphs.iter().map(|p| json!({"t":"Para","c":inlines(ir, p)})).collect::<Vec<_>>();
                json!({"t":"BlockQuote","c":children})
            }
            Block::Table(rows)=>table(ir,rows),
            Block::Contents(titles)=>{
                for title in titles {
                    body.push(json!({"t":"Para","c":[{"t":"Str","c":title}]}));
                }
                continue;
            }
            Block::Code{text,prefix,..}=>json!({"t":"CodeBlock","c":[["",[],[]],crate::document::code_with_prefix(prefix,text)]}),
            Block::Divider=>json!({"t":"RawBlock","c":["openxml",r#"<w:p><w:r><w:br w:type="page"/></w:r></w:p>"#]}),
        });
    }
    body
}

fn invalid(e: impl std::fmt::Display) -> PublishExportError {
    PublishExportError::Invalid(format!("DOCX: {e}"))
}

// Pandoc leaves the section's paper size unspecified. Set it alongside the
// document defaults before publishing the checked package.
fn style_xml(name: &str, src: &str, style: &ExportStyleIr) -> Result<String, PublishExportError> {
    let doc = roxmltree::Document::parse(src).map_err(invalid)?;
    let mut changes = vec![];
    let (w, h) = match style.page_size {
        PageSize::A4 => (11906, 16838),
        PageSize::Letter => (12240, 15840),
        PageSize::Trade6x9 => (8640, 12960),
    };
    if name == "word/document.xml" {
        let page = format!(r#"<w:pgSz w:w="{w}" w:h="{h}"/>"#);
        let mut updated = false;
        for sect in doc
            .descendants()
            .filter(|n| n.tag_name().name() == "sectPr")
        {
            if let Some(size) = sect.children().find(|n| n.tag_name().name() == "pgSz") {
                changes.push((size.range(), page.clone()));
            } else {
                let raw = &src[sect.range()];
                if raw.ends_with("/>") {
                    changes.push((sect.range(), format!("<w:sectPr>{page}</w:sectPr>")));
                } else {
                    let offset = sect.range().start
                        + raw
                            .find("</w:sectPr>")
                            .ok_or_else(|| invalid("missing section close"))?;
                    changes.push((offset..offset, page.clone()));
                }
            }
            updated = true;
        }
        if !updated {
            return Err(invalid("missing section properties"));
        }
        // Pandoc emits a spacing overline for \bar. LibreOffice interprets
        // it as an acute accent in OMML. Use the combining macron for
        // accent runs alone, leaving literal overline characters intact.
        for chr in doc.descendants().filter(|n| {
            n.tag_name().name() == "chr"
                && n.parent_element()
                    .is_some_and(|p| p.tag_name().name() == "accPr")
                && n.attributes()
                    .any(|a| a.name() == "val" && a.value() == "‾")
        }) {
            changes.push((chr.range(), src[chr.range()].replace('‾', "\u{304}")));
        }
    } else if name == "word/styles.xml" {
        // Center the editable native math and align its label with the
        // right margin. Pandoc's default document uses one-inch margins.
        if let Some(eq) = doc.descendants().find(|n| {
            n.attributes()
                .any(|a| a.name() == "styleId" && a.value() == "EquationLine")
        }) {
            let right = w - 2 * 1440;
            let center = right / 2;
            let prop = format!(
                r#"<w:pPr><w:tabs><w:tab w:val="center" w:pos="{center}"/><w:tab w:val="right" w:pos="{right}"/></w:tabs><w:ind w:firstLine="0"/></w:pPr>"#
            );
            if let Some(offset) = src[eq.range()].rfind("</w:style>") {
                let pos = eq.range().start + offset;
                changes.push((pos..pos, prop));
            }
        }
        let font = escape_html(
            style
                .font_family
                .split(',')
                .next()
                .unwrap_or("serif")
                .trim()
                .trim_matches('"'),
        );
        let half = (2. * style.font_size_pt).round();
        let line = (240. * style.line_height).round();
        let indent = (20. * style.font_size_pt * style.first_line_indent_em).round();
        if let Some(defaults) = doc
            .descendants()
            .find(|n| n.tag_name().name() == "docDefaults")
        {
            for child in defaults.descendants().filter(|n| n.is_element()) {
                let tag = child.tag_name().name();
                let change = match tag {
                    "rFonts" => format!(
                        r#"<w:rFonts w:ascii="{font}" w:hAnsi="{font}" w:eastAsia="{font}"/>"#
                    ),
                    "sz" | "szCs" => format!(r#"<w:{tag} w:val="{half}"/>"#),
                    "spacing" => format!(r#"<w:spacing w:line="{line}" w:lineRule="auto"/>"#),
                    _ => continue,
                };
                changes.push((child.range(), change));
            }
        }
        for p in doc.descendants().filter(|n| {
            n.attributes()
                .any(|a| a.name() == "styleId" && a.value() == "BodyText")
        }) {
            let Some(prop) = p.children().find(|n| n.tag_name().name() == "pPr") else {
                continue;
            };
            let mut extra = String::new();
            if !prop.children().any(|n| n.tag_name().name() == "ind") {
                extra.push_str(&format!(r#"<w:ind w:firstLine="{indent}"/>"#));
            }
            if let Some(spacing) = prop.children().find(|n| n.tag_name().name() == "spacing") {
                changes.push((
                    spacing.range(),
                    format!(r#"<w:spacing w:line="{line}" w:lineRule="auto"/>"#),
                ));
            }
            if let Some(off) = src[prop.range()].find("</w:pPr>") {
                let off = off + prop.range().start;
                changes.push((off..off, extra));
            }
        }
    }
    let mut xml = src.to_string();
    changes.sort_by_key(|(range, _)| range.start);
    for (range, replacement) in changes.into_iter().rev() {
        xml.replace_range(range, &replacement);
    }
    roxmltree::Document::parse(&xml).map_err(invalid)?;
    Ok(xml)
}

pub(super) fn finish(docx: &[u8], style: &ExportStyleIr) -> Result<Vec<u8>, PublishExportError> {
    let mut archive = ZipArchive::new(Cursor::new(docx)).map_err(invalid)?;
    for required in [
        "[Content_Types].xml",
        "word/document.xml",
        "word/styles.xml",
    ] {
        if archive.by_name(required).is_err() {
            return Err(invalid(format!("missing {required}")));
        }
    }
    let mut out = ZipWriter::new(Cursor::new(Vec::<u8>::new()));
    for i in 0..archive.len() {
        let mut member = archive.by_index(i).map_err(invalid)?;
        match member.name() {
            "word/document.xml" | "word/styles.xml" => {
                let mut raw = String::new();
                member.read_to_string(&mut raw)?;
                let styled = style_xml(member.name(), &raw, style)?;
                out.start_file(member.name(), SimpleFileOptions::default())
                    .map_err(invalid)?;
                out.write_all(styled.as_bytes())?;
            }
            _ => out.raw_copy_file(member).map_err(invalid)?,
        }
    }
    Ok(out.finish().map_err(invalid)?.into_inner())
}
