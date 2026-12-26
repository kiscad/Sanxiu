use std::sync::atomic::AtomicBool;
use std::{
    fs,
    io::{Cursor, Read},
};
use tempfile::TempDir;
use sanxiu_core::{
    ByteOffset, GroupId, InlineObject, ObjectId, ObjectKind, SheetId, SheetSnapshot, SubDocument,
};
use sanxiu_export::{
    ExportMode, ExportScope, build_export_plan,
    html_rtf::render_html,
    publish::{PublishExportError, atomic_write_with_cancel, render_artifact, write_epub3},
    render_export_ir,
    styles::{ExportStyleIr, parse_ulss},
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
            toc-depth: 3;
            custom-vendor-flag: enabled;
        }
        paragraph {
            font-size: 11.5pt;
            first-line-indent: 1.5em;
        }
    "#;
    let parsed = parse_ulss("custom-1", "Custom", ulss);
    assert_eq!(parsed.style.toc_depth, 3);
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

#[test]
fn older_print_settings_do_not_discard_the_saved_style_or_its_source() {
    let source = "document-settings {paper-format: Letter; baseline-grid: yes;} paragraph {font-size: 14pt;}";
    let parsed = parse_ulss("book", "Book", source);
    assert_eq!(parsed.style.font_size_pt, 14.);
    assert_eq!(
        parsed.style.unknown_properties["document-settings.paper-format"],
        "Letter"
    );
    assert_eq!(
        parsed.style.unknown_properties["document-settings.baseline-grid"],
        "yes"
    );
    let mut old = serde_json::json!([ExportStyleIr::book(), source]);
    old[0]["page_size"] = serde_json::json!("Letter");
    old[0]["font_size_pt"] = serde_json::json!(14.);
    let (style, original) = ExportStyleIr::from_saved_style(&old.to_string()).unwrap();
    assert_eq!(style.font_size_pt, 14.);
    assert_eq!(original, source);
}

/// T19 checks the preview bytes, the packaged book, and cancellation before save.
#[test]
fn t19_epub3_structure_and_cancellation_preserves_target() {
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

    let html = render_html(&ir, true, "第一章");
    assert!(html.content.contains("<h1>第一章</h1>"));
    assert!(html.content.contains("<h2>潮汐</h2>"));
    assert!(html.content.contains("<hr/>"));

    let bytes = render_artifact("epub", |path| {
        write_epub3(path, "海岛手记", "Author", &ir, &book_style, None)
    })
    .unwrap();
    let mut book = zip::ZipArchive::new(Cursor::new(&bytes)).unwrap();
    let mut mimetype = String::new();
    {
        let mut first = book.by_index(0).unwrap();
        assert_eq!(first.name(), "mimetype");
        assert_eq!(first.compression(), zip::CompressionMethod::Stored);
        first.read_to_string(&mut mimetype).unwrap();
    }
    assert_eq!(mimetype, "application/epub+zip");
    for name in [
        "META-INF/container.xml",
        "OEBPS/content.opf",
        "OEBPS/nav.xhtml",
        "OEBPS/style.css",
    ] {
        assert!(book.by_name(name).unwrap().size() > 0);
    }
    let mut chapter = String::new();
    book.by_name("OEBPS/chapter1.xhtml")
        .unwrap()
        .read_to_string(&mut chapter)
        .unwrap();
    assert!(chapter.contains("<hr/>"));
    assert!(chapter.contains("第二页正文"));
    let epub_path = dir.path().join("book.epub");
    atomic_write_with_cancel(&epub_path, &bytes, None).unwrap();
    assert_eq!(fs::read(&epub_path).unwrap(), bytes);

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

    assert!(matches!(
        atomic_write_with_cancel(&existing, &bytes, Some(&cancelled)),
        Err(PublishExportError::Cancelled)
    ));
    assert_eq!(fs::read(&existing).unwrap(), b"KEEP-ME-INTACT");
}
