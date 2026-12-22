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
fn links_cannot_hide_review_markers_from_final_output() {
    let src = concat!(
        "(toc)\n# [Example](https://host/a_b(1)) ++private_data++\n",
        "**_[link](<https://host/a_b> \"caption )\") ||deleted_data||_**\n",
        "`[literal](a_b) ++code_data++` and ``literal `tick` [file](a_b)``",
    );
    let sheet = SheetSnapshot::new(SheetId("A".into()), GroupId("G".into()), src);
    let render = |mode| {
        let plan = build_export_plan(
            std::slice::from_ref(&sheet.id),
            std::slice::from_ref(&sheet),
            &[],
            ExportScope::SingleSheet,
            "markdown",
            "review",
        );
        render_export_ir(plan, std::slice::from_ref(&sheet), mode)
    };
    let clean = render(ExportMode::Final);
    let revision = render(ExportMode::Revision);
    for text in [&clean.markdown, &clean.plain_text, &clean.toc_titles[0]] {
        assert!(
            !text.contains("private") && !text.contains("deleted"),
            "{text}"
        );
        assert!(text.contains("a_b(1)"), "{text}");
    }
    assert!(clean.markdown.contains("++code_data++"));
    assert!(clean.markdown.contains("``literal `tick` [file](a_b)``"));
    for text in [&revision.markdown, &revision.plain_text] {
        assert!(
            text.contains("private_data") && text.contains("deleted_data"),
            "{text}"
        );
    }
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

use std::{fs, io::Read, path::Path};
use writer_io::{
    external_folder::ExternalFolderMount,
    html_rtf::{render_html, render_rtf},
    publish::{atomic_write_with_cancel, write_epub3},
    styles::ExportStyleIr,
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
fn html_and_epub_user_content_is_data() {
    let title = r#"论证 "</title><script>title</script>" & 证明"#;
    let author = "张三 & 李四 <作者>";
    let src = "文字 // visible @name <script>body</script> & ]";
    let ir = final_output(src, None);
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("escaped.epub");
    write_epub3(&path, title, author, &ir, &ExportStyleIr::book(), None).unwrap();
    for body in [
        render_html(&ir, true, title).content,
        member(&path, "OEBPS/chapter1.xhtml"),
    ] {
        assert!(!body.contains("<script>"));
        assert!(body.contains("&lt;/title&gt;&lt;script&gt;title&lt;/script&gt;"));
        assert!(body.contains("文字 // visible @name &lt;script&gt;body&lt;/script&gt; &amp; ]"));
    }
    let meta = member(&path, "OEBPS/content.opf");
    let metadata = roxmltree::Document::parse(&meta).unwrap();
    for (name, text) in [("creator", author), ("title", title)] {
        let node = metadata
            .descendants()
            .find(|n| n.tag_name().name() == name)
            .unwrap();
        assert_eq!(node.text(), Some(text));
    }
    let nav = member(&path, "OEBPS/nav.xhtml");
    assert!(!nav.contains("<script>"));
    assert!(nav.contains("&lt;/title&gt;"));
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
            "测试 // 第二段不见了",
            "I paid @home",
            "Right bracket ]",
            "脚注",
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
        "defaults {\n  line-height: NaN; font-size: 10pt;\n  font-family: \"</style><script>\";\n} document-settings {toc-depth: 3;}",
    );
    assert_eq!(result.style.toc_depth, 3);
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
