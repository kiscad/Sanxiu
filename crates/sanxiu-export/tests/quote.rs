//! One quote block must span every contiguous quoted paragraph in all formats.
use std::{fs, io::Read, path::Path};
use sanxiu_core::{GroupId, SheetId, SheetSnapshot};
use sanxiu_export::{
    ExportIr, ExportMode, ExportScope, build_export_plan,
    document::{Block, Line},
    html_rtf::{render_html, render_rtf},
    publish::write_epub3,
    render_export_ir,
    styles::ExportStyleIr,
};

fn output() -> ExportIr {
    let src = "> **first**++internal++\n> second\nprose\n> third";
    let sheet = SheetSnapshot::new(SheetId("q".into()), GroupId("g".into()), src);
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

fn member(path: &Path, name: &str) -> String {
    let mut zip = zip::ZipArchive::new(fs::File::open(path).unwrap()).unwrap();
    let mut text = String::new();
    zip.by_name(name)
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    text
}

#[test]
fn adjacent_quoted_lines_are_paragraphs_but_prose_splits_quotes() {
    let ir = output();
    assert!(
        matches!(ir.body(), [Block::Quote(first), Block::Line(Line::Paragraph,_), Block::Quote(second)] if first.len()==2 && second.len()==1)
    );
    assert_eq!(ir.markdown, "> **first**\n>\n> second\n\nprose\n> third");
    assert_eq!(ir.plain_text, "> first\n> second\nprose\n> third");
    let dir = tempfile::tempdir().unwrap();
    let epub = dir.path().join("q.epub");
    let style = ExportStyleIr::book();
    write_epub3(&epub, "Quotes", "Author", &ir, &style, None).unwrap();
    for text in [
        render_html(&ir, false, "").content,
        member(&epub, "OEBPS/chapter1.xhtml"),
    ] {
        assert_eq!(text.matches("<blockquote>").count(), 2);
        assert!(
            text.contains("<blockquote><p><strong>first</strong></p><p>second</p></blockquote>")
        );
        assert!(text.contains("<p>prose</p>\n<blockquote><p>third</p></blockquote>"));
        assert!(!text.contains("internal"));
    }
    let rtf = render_rtf(&ir, &[]).content;
    assert_eq!(rtf.matches("\\li360\\ri360 ").count(), 2);
    assert!(rtf.contains("first}\\par\nsecond\\par\n}prose"));
}
