use std::fs;
use std::sync::atomic::AtomicBool;
use tempfile::TempDir;
use writer_core::{
    ByteOffset, GroupId, InlineObject, ObjectId, ObjectKind, SheetId, SheetSnapshot, SubDocument,
};
use writer_io::{
    ExportMode, ExportScope, build_export_plan,
    html_rtf::render_html,
    publish::{PublishExportError, export_via_typst_pdf, render_typst_source, write_epub3},
    render_export_ir,
    styles::{ExportStyleIr, PageSize, parse_ulss},
};

/// T11: TOC depth 2, Final vs Revision export modes, editor theme independence from ExportStyleIr,
/// and ULSS parser preserving unknown properties with warnings.
#[test]
fn t11_toc_depth_final_vs_revision_and_ulss_style_ir() {
    let mut a = SheetSnapshot::new(
        SheetId("A".into()),
        GroupId("G".into()),
        "# 卷首\n(toc)\n## 潮汐\n潮起++内部意见++(fn)",
    );
    let fn_pos = a.text_string().find("(fn)").unwrap();
    a.objects.push(InlineObject {
        id: ObjectId("fn-a".into()),
        start: ByteOffset(fn_pos),
        end: ByteOffset(fn_pos + 4),
        kind: ObjectKind::Footnote {
            body: SubDocument::new("海图"),
        },
    });
    let b = SheetSnapshot::new(
        SheetId("B".into()),
        GroupId("G".into()),
        "## 归航\n### 尾声\n潮落",
    );
    let sheets = vec![a, b];
    let glued = vec![vec![SheetId("A".into()), SheetId("B".into())]];

    let plan = build_export_plan(
        &[SheetId("A".into())],
        &sheets,
        &glued,
        ExportScope::Collection,
        "html",
        "manuscript",
    );

    // Final mode: TOC depth 2 has ["潮汐", "归航"], excludes "内部意见"
    let final_ir = render_export_ir(plan.clone(), &sheets, ExportMode::Final);
    assert_eq!(final_ir.toc_titles, vec!["潮汐", "归航"]);
    assert!(!final_ir.markdown.contains("内部意见"));
    assert!(final_ir.markdown.contains("[^1]: 海图"));

    // Revision mode: includes comments
    let rev_ir = render_export_ir(plan, &sheets, ExportMode::Revision);
    assert!(rev_ir.markdown.contains("内部意见"));

    // ULSS parser maps known keys and preserves unknown keys with warnings
    let ulss = r#"
        document-settings {
            paper-format: Letter;
            baseline-grid: yes;
            custom-vendor-flag: enabled;
        }
        paragraph {
            font-size: 11.5pt;
            first-line-indent: 1.5em;
        }
    "#;
    let parsed = parse_ulss("custom-1", "Custom", ulss);
    assert_eq!(parsed.style.page_size, PageSize::Letter);
    assert!(parsed.style.baseline_grid_pdf_only);
    assert_eq!(parsed.style.font_size_pt, 11.5);
    assert_eq!(parsed.style.first_line_indent_em, 1.5);
    assert_eq!(
        parsed
            .style
            .unknown_properties
            .get("document-settings.custom-vendor-flag"),
        Some(&"enabled".to_string())
    );
    assert_eq!(parsed.warnings.len(), 1);
}

/// T19: Multi-format export (HTML, EPUB 3 valid ZIP structure, Typst PDF source),
/// clean cancellation preserving existing target file, and graceful missing-backend handling.
#[test]
fn t19_epub3_structure_typst_source_and_cancellation_preserves_target() {
    let dir = TempDir::new().unwrap();
    let s = SheetSnapshot::new(
        SheetId("t19".into()),
        GroupId("g1".into()),
        "# 第一章\n## 潮汐\n中文正文与公式 $$E=mc^2$$\n----\n第二页正文",
    );
    let plan = build_export_plan(
        &[SheetId("t19".into())],
        std::slice::from_ref(&s),
        &[],
        ExportScope::SingleSheet,
        "epub",
        "book",
    );
    let ir = render_export_ir(plan, &[s], ExportMode::Final);
    let book_style = ExportStyleIr::book();

    // 1. HTML output
    let html = render_html(&ir, true, "第一章");
    assert!(html.content.contains("<h1>第一章</h1>"));
    assert!(html.content.contains("<h2>潮汐</h2>"));

    // 2. EPUB 3 output: valid ZIP magic + uncompressed mimetype first + OPF/NAV/XHTML entries
    let epub_path = dir.path().join("book.epub");
    write_epub3(&epub_path, "海岛手记", "Author", &ir, &book_style, None).unwrap();
    let bytes = fs::read(&epub_path).unwrap();
    assert_eq!(&bytes[0..4], b"PK\x03\x04");
    let raw_lossy = String::from_utf8_lossy(&bytes);
    assert!(raw_lossy.contains("mimetypeapplication/epub+zip"));
    assert!(raw_lossy.contains("META-INF/container.xml"));
    assert!(raw_lossy.contains("OEBPS/content.opf"));
    assert!(raw_lossy.contains("OEBPS/nav.xhtml"));
    assert!(raw_lossy.contains("OEBPS/chapter1.xhtml"));

    // 3. Cancelled export MUST NOT overwrite an existing file
    let existing = dir.path().join("existing.epub");
    fs::write(&existing, b"KEEP-ME-INTACT").unwrap();
    let cancelled = AtomicBool::new(true);
    assert!(matches!(
        write_epub3(
            &existing,
            "海岛手记",
            "Author",
            &ir,
            &book_style,
            Some(&cancelled)
        ),
        Err(PublishExportError::Cancelled)
    ));
    assert_eq!(fs::read(&existing).unwrap(), b"KEEP-ME-INTACT");

    // 4. Typst PDF source generation includes pagebreak for `----`
    let typst_src = render_typst_source("海岛手记", &ir, &book_style);
    assert!(typst_src.contains("#pagebreak()"));

    // 5. Missing backend or cancellation fails cleanly without panic
    let pdf_path = dir.path().join("out.pdf");
    let pdf_res = export_via_typst_pdf(&pdf_path, "海岛手记", &ir, &book_style, Some(&cancelled));
    assert!(matches!(pdf_res, Err(PublishExportError::Cancelled)));
}
