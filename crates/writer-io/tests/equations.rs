//! Math presentation comes from the owning line, independently of the
//! enclosing list, neighboring inline math, or target publishing format.
use std::{fs, io::Read, path::Path};
use writer_core::{
    ByteOffset, GroupId, InlineObject, ObjectId, ObjectKind, SheetId, SheetSnapshot,
};
use writer_io::{
    ExportIr, ExportMode, ExportScope, build_export_plan,
    html_rtf::{render_html, render_rtf},
    publish::{export_via_pandoc_docx, export_via_typst_pdf, render_typst_source, write_epub3},
    render_export_ir,
    styles::ExportStyleIr,
};

fn output(sources: &[&str]) -> ExportIr {
    let sheets = sources
        .iter()
        .map(|s| SheetSnapshot::new(SheetId::generate(), GroupId("g".into()), s))
        .collect::<Vec<_>>();
    output_sheets(&sheets)
}

fn output_sheets(sheets: &[SheetSnapshot]) -> ExportIr {
    let ids = sheets.iter().map(|s| s.id.clone()).collect::<Vec<_>>();
    let plan = build_export_plan(&ids, sheets, &[], ExportScope::Collection, "html", "book");
    render_export_ir(plan, sheets, ExportMode::Final)
}

fn member(path: &Path, name: &str) -> String {
    let mut zip = zip::ZipArchive::new(fs::File::open(path).unwrap()).unwrap();
    let mut text = String::new();
    zip.by_name(name)
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    text
}

const MATH: &str = r"令$x_1^2$，$y$ 及 $$z$$ 都在正文。
$$\sigma^\theta$$
- 推导
  - $$a^2 + b^2 = c^2$$
    1. [ ] $$ \sum_{i=1}^n\frac{1}{\sqrt{i}} $$
  - 代码 `$literal$`，价格 $5 to $10
$x$
$$p$$ 和 $$q$$";

#[test]
fn html_and_epub_number_only_standalone_pairs_including_nested_list_items() {
    let ir = output(&[MATH]);
    assert!(ir.warnings.is_empty(), "{:?}", ir.warnings);
    assert_eq!(ir.markdown, MATH);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("math.epub");
    let style = ExportStyleIr::book();
    write_epub3(&path, "Math", "", &ir, &style, None).unwrap();
    assert!(member(&path, "OEBPS/content.opf").contains(r#"properties="mathml""#));
    for body in [
        format!("<main>{}</main>", render_html(&ir, false, "").content),
        member(&path, "OEBPS/chapter1.xhtml"),
    ] {
        let xml = roxmltree::Document::parse(&body).unwrap();
        let numbers = xml
            .descendants()
            .filter(|n| n.attribute("class") == Some("equation-number"))
            .map(|n| n.text().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(numbers, ["(1)", "(2)", "(3)"]);
        let parents = xml
            .descendants()
            .filter(|n| n.attribute("class") == Some("equation"))
            .map(|n| n.parent_element().unwrap().tag_name().name())
            .collect::<Vec<_>>();
        assert_eq!(parents, ["p", "li", "li"]);
        assert_eq!(body.matches(r#"display="inline""#).count(), 6);
        assert_eq!(body.matches(r#"display="block""#).count(), 3);
        assert!(body.contains("<msup><mi>σ</mi><mi>θ</mi></msup>"), "{body}");
        assert!(body.contains("<msubsup><mi>x</mi><mn>1</mn><mn>2</mn></msubsup>"));
        assert!(body.contains("<mfrac>") && body.contains("<msqrt>"));
        assert!(body.contains("<code>$literal$</code>，价格 $5 to $10"));
    }
    for text in [
        render_typst_source("", &ir, &style),
        render_rtf(&ir, &[]).content,
    ] {
        for n in 1..=3 {
            assert_eq!(text.matches(&format!("({n})")).count(), 1, "{text}");
        }
    }
}

#[test]
fn numbering_restarts_per_sheet_and_ignores_markers_in_non_equation_lines() {
    let ir = output(&[
        "# $$x$$\n```\n$$code$$\n```\n++draft++$$y$$\n$$a$$\n$$b$$",
        "- $$c$$",
    ]);
    let html = render_html(&ir, false, "").content;
    assert_eq!(html.matches(">(1)</span>").count(), 2, "{html}");
    assert_eq!(html.matches(">(2)</span>").count(), 1);
    assert_eq!(html.matches("equation-number").count(), 3);
}

#[test]
fn standalone_anchored_block_equations_share_the_source_numbering_sequence() {
    let source = "  (eq) \n- 公式\n  1. [ ] $单$  \n说明 (in)\n$small$\n$$z$$";
    let mut sheet = SheetSnapshot::new(SheetId::generate(), GroupId("g".into()), source);
    for (token, latex, is_block) in [
        ("(eq)", r"\sigma^\theta", true),
        ("$单$", "a^2", true),
        ("(in)", "c^2", true),
        ("$small$", "d", false),
    ] {
        let start = source.find(token).unwrap();
        sheet.objects.push(InlineObject {
            id: ObjectId::generate(),
            start: ByteOffset(start),
            end: ByteOffset(start + token.len()),
            kind: ObjectKind::Equation {
                latex: latex.into(),
                is_block,
            },
        });
    }
    let ir = output_sheets(&[sheet]);
    let body = format!("<main>{}</main>", render_html(&ir, false, "").content);
    let doc = roxmltree::Document::parse(&body).unwrap();
    let math = doc
        .descendants()
        .filter(|node| node.tag_name().name() == "math")
        .filter_map(|node| node.attribute("display"))
        .collect::<Vec<_>>();
    assert_eq!(math, ["block", "block", "inline", "inline", "block"]);
    assert!(body.contains(">(3)</span>"));
    assert!(body.contains("<msup><mi>σ</mi><mi>θ</mi></msup>"));
    assert!(!body.contains("(eq)") && !body.contains("单"));
    assert!(ir.markdown.contains("$$a^2$$"));
}

const VARIANCE: &str = r"$$\frac{1}{n}\sum_{i=1}^{n}\left(x_i-\bar{x}\right)^2$$";

#[test]
fn bar_and_overline_in_a_sum_keep_their_own_base() {
    let ir = output(&[VARIANCE, r"$\overline{ab}$"]);
    assert!(ir.warnings.is_empty(), "{:?}", ir.warnings);
    let body = render_html(&ir, false, "").content;
    assert!(body.contains(r#"<mover accent="true"><mi>x</mi>"#));
    assert!(body.contains(r#"<mover accent="true"><mrow><mi>a</mi><mi>b</mi></mrow>"#));
    assert!(body.contains("<mfrac>") && body.contains("<msubsup><mo>∑</mo>"));
    let typst = render_typst_source("", &ir, &ExportStyleIr::book());
    assert_eq!(typst.matches("#math.overline(").count(), 2);
}

#[test]
fn unknown_or_overlong_latex_is_visible_escaped_and_still_editable() {
    let long = "x".repeat(4097);
    let src = format!("$\\unsupported{{<script>}}$\n$${long}$$");
    let ir = output(&[&src]);
    let html = render_html(&ir, false, "").content;
    assert!(html.contains("&lt;script&gt;"));
    assert!(!html.contains("<script>"));
    assert!(html.contains(&format!("<code>{long}</code>")));
    assert_eq!(ir.markdown, src);
    assert_eq!(ir.warnings.len(), 1);
}

#[test]
#[ignore = "Needs Pandoc, Typst and pdftotext"]
fn numbered_math_survives_docx_and_pdf_conversion() {
    let extra = r"$\sin x$ $\int_a^b f(x)\,dx$ $\left(\sqrt[3]{x}\right)$";
    let ir = output(&[MATH, extra, VARIANCE]);
    assert!(ir.warnings.is_empty(), "{:?}", ir.warnings);
    let dir = tempfile::tempdir().unwrap();
    let docx = dir.path().join("math.docx");
    let pdf = dir.path().join("math.pdf");
    export_via_pandoc_docx(&docx, &ir, None).unwrap();
    let xml = member(&docx, "word/document.xml");
    assert!(xml.contains("<m:sSup>") && xml.contains("θ"), "{xml}");
    assert!(!xml.contains(r#"<m:accPr><m:chr m:val="‾""#));
    assert_eq!(xml.matches(r#"w:val="EquationLine""#).count(), 4);
    let styles = member(&docx, "word/styles.xml");
    assert!(styles.contains(r#"<w:tab w:val="center""#));
    assert!(styles.contains(r#"<w:tab w:val="right""#));
    export_via_typst_pdf(&pdf, "", &ir, &ExportStyleIr::book(), None).unwrap();
    let result = std::process::Command::new("pdftotext")
        .arg("-layout")
        .arg(&pdf)
        .arg("-")
        .output()
        .unwrap();
    assert!(result.status.success());
    let text = String::from_utf8(result.stdout).unwrap();
    assert!(text.contains(['θ', '𝜃']), "{text}");
    for n in 1..=3 {
        let number = format!("({n})");
        assert!(xml.contains(&number), "{xml}");
        assert!(text.contains(&number), "{text}");
    }
}
