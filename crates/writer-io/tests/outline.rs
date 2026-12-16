//! HTML and EPUB must put a child list inside its owning item.
use std::{fs::File, io::Read};
use writer_core::{
    ByteOffset, GroupId, InlineObject, ObjectId, ObjectKind, SheetId, SheetSnapshot,
};
use writer_io::{
    ExportIr, ExportMode, ExportScope, build_export_plan,
    html_rtf::{render_html, render_rtf},
    publish::{render_typst_source, write_epub3},
    render_export_ir,
    styles::ExportStyleIr,
};

fn output(src: &str) -> ExportIr {
    output_sheet(SheetSnapshot::new(
        SheetId("outline".into()),
        GroupId("g".into()),
        src,
    ))
}

fn output_sheet(sheet: SheetSnapshot) -> ExportIr {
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
fn real_link_at_list_start_takes_precedence_over_task_syntax() {
    let src = "- [x] 完成\n  3. [x] 链接\n  - [ ] [x] 旁注";
    let mut sheet = SheetSnapshot::new(SheetId("outline".into()), GroupId("g".into()), src);
    for (index, (start, _)) in src.match_indices("[x]").enumerate().skip(1) {
        sheet.objects.push(InlineObject {
            id: ObjectId(format!("link-{index}")),
            start: ByteOffset(start),
            end: ByteOffset(start + 3),
            kind: ObjectKind::Link {
                target_heading: None,
                url: Some(format!("https://example.org/{index}")),
                fallback_label: "x".into(),
            },
        });
    }
    let ir = output_sheet(sheet);
    assert_eq!(
        ir.markdown,
        "- [x] 完成\n  3. [x](https://example.org/1) 链接\n  - [ ] [x](https://example.org/2) 旁注"
    );
    for xml in markup(&ir) {
        assert!(xml.contains("<li>[x] 完成<ol"));
        assert!(xml.contains("<li><a href=\"https://example.org/1\">x</a> 链接</li>"));
        assert!(xml.contains("<li>[ ] <a href=\"https://example.org/2\">x</a> 旁注</li>"));
    }
}

fn markup(ir: &ExportIr) -> [String; 2] {
    let dir = tempfile::tempdir().unwrap();
    let epub = dir.path().join("outline.epub");
    write_epub3(&epub, "Outline", "Author", ir, &ExportStyleIr::book(), None).unwrap();
    let mut zip = zip::ZipArchive::new(File::open(epub).unwrap()).unwrap();
    let mut chapter = String::new();
    zip.by_name("OEBPS/chapter1.xhtml")
        .unwrap()
        .read_to_string(&mut chapter)
        .unwrap();
    [
        format!("<body>{}</body>", render_html(ir, false, "").content),
        chapter,
    ]
}

#[test]
fn mixed_lists_keep_branch_order_continuations_and_explicit_ordinals() {
    let ir = output(concat!(
        "3. [ ] **甲**++内部++\n",
        "  续行 & <x>\n",
        "  _再续_\n",
        "  - [-] 乙\n",
        "    注释\n",
        "      2. [x] 孙\n",
        "      6. 次孙\n",
        "\t* [X] 丙\n",
        "  1. 丁\n",
        "4. 戊\n",
        "正文\n",
        "- 另起\n",
        "  [链接](https://example.com)\n",
        "- [x](https://example.com)"
    ));
    for xml in markup(&ir) {
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let body = doc
            .descendants()
            .find(|e| e.tag_name().name() == "body")
            .unwrap();
        let children: Vec<_> = body.children().filter(|e| e.is_element()).collect();
        assert_eq!(
            children
                .iter()
                .map(|e| e.tag_name().name())
                .collect::<Vec<_>>(),
            ["ol", "p", "ul"]
        );
        assert_eq!(children[0].attribute("start"), Some("3"));
        let list = children[0].first_element_child().unwrap();
        assert_eq!(list.tag_name().name(), "li");
        assert_eq!(list.next_sibling_element().unwrap().text(), Some("戊"));
        assert!(!xml.contains("内部"));
        assert!(
            xml.contains(
                "<li>[ ] <strong>甲</strong><br/>续行 &amp; &lt;x&gt;<br/><em>再续</em><ul>"
            ),
            "{xml}"
        );
        assert!(xml.contains("<li>[-] 乙<br/>注释<ol start=\"2\">"), "{xml}");
        assert!(
            xml.contains(
                "<li>[x] 孙</li>\n<li value=\"6\">次孙</li>\n</ol>\n</li>\n<li>[X] 丙</li>"
            )
        );
        assert!(xml.contains("</ul>\n<ol>\n<li>丁</li>\n</ol>\n</li>\n<li>戊</li>"));
        assert!(xml.contains("<li>另起<br/><a href=\"https://example.com\">链接</a></li>"));
        assert!(xml.contains("<li><a href=\"https://example.com\">x</a></li>"));
    }
}

#[test]
fn task_markers_stay_literal_across_text_exports() {
    let src = "- [ ] Todo\n  - [-] Doing\n    extra\n  9. [x] Done\n- [X] Also done";
    let ir = output(src);
    assert_eq!(ir.markdown, src);
    assert_eq!(ir.plain_text, src);
    for text in [
        render_rtf(&ir, &[]).content,
        render_typst_source("", &ir, &ExportStyleIr::book()),
    ] {
        for marker in ["- [ ] ", "- [-] ", "9. [x] ", "- [X] "] {
            assert!(text.contains(marker), "{text}");
        }
    }
}

#[test]
fn blank_lines_code_and_unindented_text_break_the_current_list() {
    let ir = output(
        "  - a\n    b\n\n    c\n- root\n  - child\n  prose\n0. zero\n1. one\n```\n  - code\n```\n- z",
    );
    for xml in markup(&ir) {
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let top = doc
            .descendants()
            .find(|e| e.tag_name().name() == "body")
            .unwrap();
        let tags: Vec<_> = top
            .children()
            .filter(|e| e.is_element())
            .map(|e| e.tag_name().name())
            .collect();
        assert_eq!(tags, ["ul", "p", "ul", "p", "ol", "pre", "ul"]);
        assert!(xml.contains("<li>a<br/>b</li>"));
        assert!(xml.contains("<ol start=\"0\">\n<li>zero</li>\n<li>one</li>"));
        assert!(xml.contains(">  - code</code>"));
    }
}

#[test]
fn code_fences_and_list_continuations_keep_their_owner_and_literal_indentation() {
    let src = concat!(
        "- 计算\n",
        "  3. [ ] ```python\n",
        "     if x < 3:\n",
        "         print('**x**')\n",
        "     - $$x$$\n",
        "     ```\n",
        "    - 子项\n",
        "  4. 说明\n",
        "     ```rust\n",
        "     fn check() {}\n",
        "     ```\n",
        "- 结语",
    );
    let ir = output(src);
    assert_eq!(ir.markdown, src);
    assert!(
        ir.plain_text
            .contains("  3. [ ] if x < 3:\n         print('**x**')")
    );
    for xml in markup(&ir) {
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let listings = doc
            .descendants()
            .filter(|e| e.has_tag_name("pre"))
            .collect::<Vec<_>>();
        assert_eq!(listings.len(), 2);
        for n in &listings {
            assert!(n.parent_element().unwrap().has_tag_name("li"));
        }
        assert_eq!(
            listings[0].first_element_child().unwrap().text(),
            Some("if x < 3:\n    print('**x**')\n- $$x$$")
        );
        assert_eq!(
            listings[0]
                .next_sibling_element()
                .unwrap()
                .tag_name()
                .name(),
            "ul"
        );
        assert!(
            xml.contains("<li>说明<pre><code class=\"language-rust\">fn check() {}</code>"),
            "{xml}"
        );
        assert!(!xml.contains("<math"));
    }
}
