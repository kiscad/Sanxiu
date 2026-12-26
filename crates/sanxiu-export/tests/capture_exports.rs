//! C15. Inspect the delivered artifacts, including the metadata and navigation
//! members of the EPUB. A selected quote stays readable without its local ID.
use std::{fs, io::Read};
use sanxiu_core::{GroupId, SheetId, SheetSnapshot};
use sanxiu_export::{
    ExportScope, build_export_plan,
    html_rtf::{render_html_with_style, render_rtf},
    publish::{atomic_write_with_cancel, render_artifact, write_epub3},
    render_export_ir,
    styles::ExportStyleIr,
};

const LOCAL: &str = "bbf8e469-c304-4158-891f-f355170d343d";
const QUOTE: &str = "指针稳定后再读数。";
const AUTHOR: &str = "林青";
const TITLE: &str = "实验记录";
const PUBLIC: &str = "https://capture.invalid/read";

fn private_fields_absent(name: &str, content: &str) {
    for forbidden in ["writer-local", LOCAL, "unselected-material"] {
        assert!(!content.contains(forbidden), "{name} contains {forbidden}");
    }
}

fn readable(name: &str, content: &str) {
    for expected in [QUOTE, TITLE, AUTHOR, PUBLIC] {
        // RTF represents each non-ASCII UTF-16 unit with a signed \u escape
        // and one fallback character, including the Chinese attribution.
        let expected = if name == "rtf" && !expected.is_ascii() {
            expected
                .encode_utf16()
                .map(|unit| format!("\\u{}?", unit as i16))
                .collect()
        } else {
            expected.to_string()
        };
        assert!(content.contains(&expected), "{name} lost {expected}");
    }
}

#[test]
fn citation_destinations_stay_local_in_all_five_publication_formats()
-> Result<(), Box<dyn std::error::Error>> {
    let uri = format!("writer-local://citation/{LOCAL}");
    // Put a link in the title as well. Titles feed HTML metadata, EPUB
    // navigation and the TOC, independently of the final body renderer.
    let source = format!(
        "# 复查 [依据](<{uri}> \"版本\")\n\n> {QUOTE}\n\n—— {TITLE} · {AUTHOR} · {PUBLIC}  [回到原句]({uri})"
    );
    let sheets = [
        SheetSnapshot::new(SheetId("note".into()), GroupId("inbox".into()), &source),
        SheetSnapshot::new(
            SheetId("other".into()),
            GroupId("inbox".into()),
            "unselected-material",
        ),
    ];
    for style in [ExportStyleIr::manuscript(), ExportStyleIr::revision()] {
        let dir = tempfile::tempdir()?;
        for ext in ["md", "txt", "html", "rtf", "epub"] {
            let plan = build_export_plan(
                std::slice::from_ref(&sheets[0].id),
                &sheets,
                &[],
                ExportScope::SingleSheet,
                ext,
                &style.id,
            );
            let ir = render_export_ir(plan, &sheets, style.mode.into());
            let title = ir
                .plain_text
                .lines()
                .find(|line| !line.trim().is_empty())
                .unwrap();
            let bytes = match ext {
                "md" => ir.markdown.into_bytes(),
                "txt" => ir.plain_text.into_bytes(),
                "html" => render_html_with_style(&ir, true, title, &style)
                    .content
                    .into_bytes(),
                "rtf" => render_rtf(&ir, &sheets).content.into_bytes(),
                "epub" => render_artifact("epub", |path| {
                    write_epub3(path, title, "", &ir, &style, None)
                })?,
                _ => unreachable!(),
            };
            let file = dir.path().join(format!("note.{ext}"));
            atomic_write_with_cancel(&file, &bytes, None)?;
            if ext == "epub" {
                let mut archive = zip::ZipArchive::new(fs::File::open(file)?)?;
                let mut checked_chapter = false;
                for i in 0..archive.len() {
                    let mut member = archive.by_index(i)?;
                    let mut content = String::new();
                    member.read_to_string(&mut content)?;
                    private_fields_absent("EPUB filename", member.name());
                    private_fields_absent(member.name(), &content);
                    if member.name() == "OEBPS/chapter1.xhtml" {
                        let doc = roxmltree::Document::parse(&content)?;
                        let body = doc
                            .descendants()
                            .find(|node| node.has_tag_name("body"))
                            .unwrap();
                        let text: String = body
                            .descendants()
                            .filter(|node| node.is_text())
                            .filter_map(|node| node.text())
                            .collect();
                        readable("EPUB chapter", &text);
                        checked_chapter = true;
                    }
                }
                assert!(checked_chapter);
            } else {
                let content = fs::read_to_string(file)?;
                private_fields_absent(ext, &content);
                readable(ext, &content);
            }
        }
    }
    assert_eq!(sheets[0].text_string(), source);
    Ok(())
}
