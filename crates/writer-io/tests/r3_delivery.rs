use writer_core::{
    ByteOffset, GroupId, InlineObject, ObjectId, ObjectKind, SheetId, SheetSnapshot, SubDocument,
};
use writer_io::{
    ExportIr, ExportMode, ExportScope, build_export_plan, render_export_ir, styles::parse_ulss,
};

fn final_output(src: &str, note: Option<&str>) -> ExportIr {
    let mut sheet = SheetSnapshot::new(SheetId("A".into()), GroupId("G".into()), src);
    if let Some(body) = note {
        let start = src.find("(fn)").unwrap();
        sheet.objects.push(InlineObject {
            id: ObjectId("note".into()),
            start: ByteOffset(start),
            end: ByteOffset(start + 4),
            kind: ObjectKind::Footnote {
                body: SubDocument::new(body),
            },
        });
    }
    let plan = build_export_plan(
        std::slice::from_ref(&sheet.id),
        std::slice::from_ref(&sheet),
        &[],
        ExportScope::SingleSheet,
        "markdown",
        "manuscript",
    );
    render_export_ir(plan, &[sheet], ExportMode::Final)
}

#[test]
fn nested_xl_final() {
    let ir = final_output("**_正文++内评++_**", None);
    assert!(
        ir.markdown.contains("正文")
            && !ir.markdown.contains("内评")
            && !ir.plain_text.contains("内评"),
        "{ir:#?}"
    );
}

#[test]
fn final_footnote_xl() {
    let ir = final_output("正文(fn)", Some("注正文++内评++"));
    assert!(
        ir.markdown.contains("注正文")
            && !ir.markdown.contains("内评")
            && !ir.plain_text.contains("内评"),
        "{ir:#?}"
    );
}

#[test]
fn code_literal_toc() {
    let ir = final_output("```text\n(toc)\n```\n# Title", None);
    assert!(
        ir.markdown.contains("(toc)") && ir.toc_titles.is_empty(),
        "{ir:#?}"
    );
}

#[test]
fn ulss_hint_accepts_shown_sample() {
    let parsed = parse_ulss(
        "custom-ulss",
        "Custom ULSS",
        "defaults { font-size: 11pt; line-height: 1.6; }",
    );
    assert!(
        parsed.style.font_size_pt == 11.0
            && parsed.style.line_height == 1.6
            && parsed.warnings.is_empty(),
        "{parsed:#?}"
    );
}

use std::{fs, io::Read, path::Path, sync::atomic::AtomicBool};
use writer_io::{
    external_folder::ExternalFolderMount,
    html_rtf::{render_html, render_rtf},
    publish::{
        atomic_write_with_cancel, export_via_pandoc_docx_with_style, export_via_typst_pdf,
        pdf_spread, render_typst_source, write_epub3,
    },
    styles::{ExportStyleIr, PageSize},
};

fn compound(mode: ExportMode) -> ExportIr {
    let src = "(toc)\n## _前言++internal++_\n**_正文(fn)_** $$E=mc^2$$ [站点](https://example.invalid/)\n(tbl)\n`++literal++`\n----\nI paid @home\nRight bracket ]\n测试 // 第二段不见了\nA <Tag> B";
    let mut sheet = SheetSnapshot::new(SheetId("test".into()), GroupId("g".into()), src);
    let start = src.find("(fn)").unwrap();
    sheet.objects.push(InlineObject {
        id: ObjectId("note".into()),
        start: ByteOffset(start),
        end: ByteOffset(start + 4),
        kind: ObjectKind::Footnote {
            body: SubDocument::new("**_脚注||deleted||++internal++_**\n%% internal"),
        },
    });
    let p = src.find("(tbl)").unwrap();
    let mut obj =
        InlineObject::default_table(ObjectId("table".into()), ByteOffset(p), ByteOffset(p + 5));
    if let ObjectKind::Table { rows, .. } = &mut obj.kind {
        for (i, row) in [["Color", "Count", ""], ["Red++internal++", "A | B", "4"]]
            .iter()
            .enumerate()
        {
            for (j, value) in row.iter().enumerate() {
                rows[i][j] = writer_core::TableCell::value(*value);
            }
        }
    }
    sheet.objects.push(obj);
    let plan = build_export_plan(
        std::slice::from_ref(&sheet.id),
        std::slice::from_ref(&sheet),
        &[],
        ExportScope::SingleSheet,
        "markdown",
        "book",
    );
    render_export_ir(plan, &[sheet], mode)
}

#[test]
fn final_cleans_toc_cells_and_recursive_notes() {
    let ir = compound(ExportMode::Final);
    assert_eq!(ir.toc_titles, ["前言"]);
    assert_eq!(ir.footnotes, [(1, "脚注".into())]);
    assert!(ir.markdown.contains("A \\| B"));
    assert!(ir.markdown.contains("++literal++"));
    for text in [
        &ir.markdown,
        &ir.plain_text,
        &render_html(&ir, true, "title").content,
        &render_rtf(&ir, &[]).content,
    ] {
        for forbidden in ["internal", "deleted", "示例"] {
            assert!(!text.contains(forbidden), "{text}");
        }
    }
    let revision = compound(ExportMode::Revision);
    assert!(revision.markdown.contains("internal"));
    assert!(revision.plain_text.contains("deleted"));
    assert!(!revision.markdown.contains("示例"));
    let plain = final_output("    **bold**\n\n\\++literal\\++", None).plain_text;
    assert_eq!(plain, "    bold\n\n\\++literal\\++");
}

#[test]
fn typst_user_content_is_data() {
    let src = "文字 // visible @name <Tag> ] #pagebreak()";
    let ir = final_output(src, None);
    let typst = render_typst_source("Title", &ir, &ExportStyleIr::book());
    assert!(typst.contains(&format!("#text(\"{src}\")")), "{typst}");
    let escaped = render_typst_source("\" #pagebreak() \\", &ir, &ExportStyleIr::book());
    assert!(escaped.contains("text(\"\\\" #pagebreak() \\\\\")"));
}

fn member(path: &Path, entry: &str) -> String {
    let mut archive = zip::ZipArchive::new(fs::File::open(path).unwrap()).unwrap();
    let mut text = String::new();
    archive
        .by_name(entry)
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    text
}

#[test]
fn html_epub_share_semantic_structure() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("doc.epub");
    let ir = compound(ExportMode::Final);
    write_epub3(
        &path,
        "<title>",
        "author",
        &ir,
        &ExportStyleIr::book(),
        None,
    )
    .unwrap();
    let html = render_html(&ir, false, "").content;
    let epub = member(&path, "OEBPS/chapter1.xhtml");
    for text in [html, epub] {
        for required in [
            "<strong><em>正文",
            "<math ",
            "<msup>",
            "<table>",
            "<th>Color</th>",
            "<td>A | B</td>",
            "id=\"fn-1\"",
            "href=\"#ref-1\"",
            "&lt;Tag&gt;",
            "https://example.invalid/",
        ] {
            assert!(text.contains(required), "Missing {required} in {text}");
        }
        assert!(!text.contains("internal"));
    }
    let nav = member(&path, "OEBPS/nav.xhtml");
    assert!(!nav.contains("internal"));
    assert!(nav.contains("chapter1.xhtml#h-1"));
    assert!(member(&path, "OEBPS/content.opf").contains("properties=\"mathml\""));
}

#[test]
fn concurrent_saves_never_replace_an_existing_file() {
    let temp = tempfile::tempdir().unwrap();
    let p = temp.path().join("result.md");
    let wins = std::thread::scope(|scope| {
        let jobs = (0..8)
            .map(|_| scope.spawn(|| atomic_write_with_cancel(&p, b"saved", None)))
            .collect::<Vec<_>>();
        jobs.into_iter()
            .filter_map(|j| j.join().unwrap().ok())
            .count()
    });
    assert_eq!(wins, 1);
    assert!(atomic_write_with_cancel(&p, b"replacement", None).is_err());
    assert_eq!(fs::read(&p).unwrap(), b"saved");
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
}

#[test]
fn invalid_ulss_is_localized_and_cannot_modify_markup() {
    let result = parse_ulss(
        "custom",
        "Test",
        "defaults {\n  line-height: NaN; font-size: 10pt;\n  font-family: \"</style><script>\";\n} document-settings {paper-format: letter;}",
    );
    assert_eq!(result.style.page_size, PageSize::Letter);
    assert_eq!(result.style.font_size_pt, 10.);
    assert_eq!(
        result.style.line_height,
        ExportStyleIr::manuscript().line_height
    );
    assert_eq!(result.warnings.len(), 2);
    assert!(result.warnings[0].starts_with("2:3"));
    assert!(!result.style.to_css().contains("<script>"));
}

#[test]
fn rescans_and_deleted_external_files_never_drop_dirty_content() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("f.md");
    let rel = Path::new("f.md");
    fs::write(&path, "before").unwrap();
    let mut mount = ExternalFolderMount::open(d.path(), "md").unwrap();
    assert!(mount.edit_in_memory(rel, "unsaved"));
    fs::remove_file(&path).unwrap();
    assert!(mount.scan().unwrap().is_empty());
    assert_eq!(mount.get(rel).unwrap().content, "unsaved");
    assert!(mount.save_if_dirty(rel).is_err());
    assert!(!path.exists());
}

#[test]
#[ignore = "Needs typst, pdfinfo, pdftoppm, pdftotext, and pandoc"]
fn real_pdf_and_docx_are_readable_and_preserve_the_same_compound_document() {
    let temp = tempfile::tempdir().unwrap();
    let style = ExportStyleIr::book();
    let doc = temp.path().join("compound.docx");
    let pdf = temp.path().join("compound.pdf");
    let ir = compound(ExportMode::Final);
    export_via_pandoc_docx_with_style(&doc, &ir, &style, None).unwrap();
    let xml = member(&doc, "word/document.xml");
    for needle in [
        "<w:footnoteReference",
        "<m:oMath",
        "<w:tbl>",
        "w:w=\"8640\"",
        "&lt;Tag&gt;",
    ] {
        assert!(xml.contains(needle), "Missing {needle} in {xml}");
    }
    let doc_root = roxmltree::Document::parse(&xml).unwrap();
    let full = doc_root
        .descendants()
        .filter(|n| n.is_text())
        .filter_map(|n| n.text())
        .collect::<String>();
    assert!(full.contains("测试 // 第二段不见了"));
    assert!(!xml.contains("internal"));
    let notes = member(&doc, "word/footnotes.xml");
    assert!(notes.contains("脚注") && !notes.contains("internal"));
    export_via_typst_pdf(&pdf, "Title", &ir, &style, None).unwrap();
    let bytes = fs::read(&pdf).unwrap();
    let (count, images) = pdf_spread(&bytes, 1, true, &AtomicBool::new(false)).unwrap();
    assert_eq!(count, 2);
    assert_eq!(images.len(), 2);
    assert!(images.iter().all(|img| img.starts_with(b"\x89PNG")));
    let text = std::process::Command::new("pdftotext")
        .arg(pdf)
        .arg("-")
        .output()
        .unwrap();
    let out = String::from_utf8(text.stdout).unwrap();
    for needle in [
        "@home",
        "Right bracket ]",
        "// 第二段不见了",
        "<Tag>",
        "脚注",
    ] {
        assert!(out.contains(needle), "Missing {needle} in {out}");
    }
    assert!(!out.contains("internal"));
}

#[test]
fn edited_media_metadata_replaces_stale_tokens_and_warns_before_export() {
    let src = "(img) $$x$$ (fn)";
    let mut sheet = SheetSnapshot::new(SheetId::generate(), GroupId("g".into()), src);
    for (token, kind) in [
        (
            "(img)",
            ObjectKind::Image {
                asset: None,
                caption: "海图++internal++".into(),
            },
        ),
        (
            "$$x$$",
            ObjectKind::Equation {
                latex: "E=mc^2".into(),
                is_block: false,
            },
        ),
    ] {
        let start = src.find(token).unwrap();
        sheet.objects.push(InlineObject {
            id: ObjectId::generate(),
            start: ByteOffset(start),
            end: ByteOffset(start + token.len()),
            kind,
        });
    }
    let plan = build_export_plan(
        std::slice::from_ref(&sheet.id),
        std::slice::from_ref(&sheet),
        &[],
        ExportScope::SingleSheet,
        "html",
        "book",
    );
    let ir = render_export_ir(plan, &[sheet], ExportMode::Final);
    assert_eq!(ir.plain_text, "海图 E=mc^2 (fn)");
    assert!(ir.warnings.iter().any(|s| s.contains("Image assets")));
    assert!(ir.warnings.iter().any(|s| s.contains("Unlinked")));
    assert!(!render_html(&ir, true, "").content.contains("internal"));
}
