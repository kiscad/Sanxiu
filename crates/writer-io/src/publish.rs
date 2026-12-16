//! E05 Pure-Rust EPUB 3 Packager and E03/E04 Controlled PDF (Typst) / DOCX (Pandoc) Adapters.
//! Never executes embedded scripts, runs offline, and cancels cleanly without overwriting existing files (T19).

use crate::ExportIr;
use crate::document::{Block, Inline, Line, MathStyle, Style};
use crate::html_rtf::{escape_html as xml_escape, html_body};
use crate::math::quoted;
use crate::styles::{ExportStyleIr, PageSize};
use std::fs;
use std::io::Write;
use std::io::{Cursor, Read, Seek};
use std::path::Path;
use std::process::Command;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use thiserror::Error;
use zip::write::SimpleFileOptions;

#[derive(Debug, Error)]
pub enum PublishExportError {
    #[error("invalid output: {0}")]
    Invalid(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("export cancelled before commit; existing target untouched")]
    Cancelled,
    #[error("external converter '{tool}' is not installed on this machine")]
    BackendUnavailable { tool: &'static str },
    #[error("external converter '{tool}' failed with status {code}: {stderr}")]
    BackendFailed {
        tool: &'static str,
        code: i32,
        stderr: String,
    },
}

/// E05: Build an EPUB 3 archive (valid stored ZIP with uncompressed `mimetype` first entry,
/// `META-INF/container.xml`, `OEBPS/content.opf`, `OEBPS/nav.xhtml`, `OEBPS/style.css`, `OEBPS/chapter1.xhtml`).
pub fn write_epub3(
    target_path: impl AsRef<Path>,
    title: &str,
    author: &str,
    ir: &ExportIr,
    style: &ExportStyleIr,
    cancel_flag: Option<&AtomicBool>,
) -> Result<(), PublishExportError> {
    if cancel_flag.is_some_and(|c| c.load(Ordering::Relaxed)) {
        return Err(PublishExportError::Cancelled);
    }

    let (chapter_body, mut nav_items) = html_body(ir, Some(style.toc_depth));
    let math_property = if chapter_body.contains("<math ") {
        r#" properties="mathml""#
    } else {
        ""
    };
    let now = time::OffsetDateTime::now_utc();
    let modified = format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        now.year(),
        now.month() as u8,
        now.day(),
        now.hour(),
        now.minute(),
        now.second()
    );
    let identifier = writer_core::SheetId::generate().0;
    if nav_items.is_empty() {
        nav_items.push_str(&format!(
            "<li><a href=\"chapter1.xhtml\">{}</a></li>\n",
            xml_escape(title)
        ));
    }

    let container_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>
"#;

    let content_opf = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" unique-identifier="bookid" version="3.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:identifier id="bookid">urn:uuid:{identifier}</dc:identifier>
    <meta property="dcterms:modified">{modified}</meta>
    <dc:title>{title}</dc:title>
    <dc:creator>{author}</dc:creator>
    <dc:language>zh-CN</dc:language>
  </metadata>
  <manifest>
    <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
    <item id="css" href="style.css" media-type="text/css"/>
    <item id="ch1" href="chapter1.xhtml" media-type="application/xhtml+xml"{math_property}/>
  </manifest>
  <spine>
    <itemref idref="ch1"/>
  </spine>
</package>
"#,
        title = xml_escape(title),
        author = xml_escape(author),
    );

    let nav_xhtml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
<head><meta charset="utf-8"/><title>Table of Contents</title></head>
<body>
<nav epub:type="toc" id="toc">
<h1>Contents</h1>
<ol>
{nav_items}</ol>
</nav>
</body>
</html>
"#
    );

    let chapter_xhtml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
<head>
  <meta charset="utf-8"/>
  <title>{title}</title>
  <link rel="stylesheet" type="text/css" href="style.css"/>
</head>
<body>
{chapter_body}</body>
</html>
"#,
        title = xml_escape(title),
    );

    let css = style.to_css();
    let entries: Vec<(&str, &[u8])> = vec![
        ("mimetype", b"application/epub+zip"),
        ("META-INF/container.xml", container_xml.as_bytes()),
        ("OEBPS/content.opf", content_opf.as_bytes()),
        ("OEBPS/nav.xhtml", nav_xhtml.as_bytes()),
        ("OEBPS/style.css", css.as_bytes()),
        ("OEBPS/chapter1.xhtml", chapter_xhtml.as_bytes()),
    ];

    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::<u8>::new()));
    for (name, bytes) in entries {
        if name.ends_with("xml") || name.ends_with("opf") || name.ends_with("xhtml") {
            let xml = std::str::from_utf8(bytes)
                .map_err(|e| PublishExportError::Invalid(e.to_string()))?;
            roxmltree::Document::parse(xml)
                .map_err(|e| PublishExportError::Invalid(format!("{name}: {e}")))?;
        }
        zip.start_file(
            name,
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
        )
        .map_err(std::io::Error::from)?;
        zip.write_all(bytes)?;
    }
    let zip_bytes = zip.finish().map_err(std::io::Error::from)?.into_inner();
    atomic_write_with_cancel(target_path.as_ref(), &zip_bytes, cancel_flag)
}

/// E03: Generate deterministic Typst source from `ExportIr` + `ExportStyleIr` (data-only, no user scripts).
pub fn render_typst_source(title: &str, ir: &ExportIr, style: &ExportStyleIr) -> String {
    let page_spec = match style.page_size {
        PageSize::A4 => "paper: \"a4\"",
        PageSize::Letter => "paper: \"us-letter\"",
        PageSize::Trade6x9 => "width: 6in, height: 9in",
    };
    let numbering = if style.footer_page_number {
        "\"1\""
    } else {
        "none"
    };
    let fonts = style
        .font_family
        .split(',')
        .map(|s| s.trim().trim_matches('"'))
        .filter(|s| !s.is_empty())
        .map(quoted)
        .collect::<Vec<_>>()
        .join(",");
    let mut out = format!(
        "#set page({page_spec}, numbering: {numbering})\n#set text(font: ({fonts},), size: {}pt)\n#set par(leading: {}em, first-line-indent: {}em)\n",
        style.font_size_pt,
        (style.line_height - 1.).max(0.2),
        style.first_line_indent_em
    );
    if !style.header_text.is_empty() {
        out.push_str(&format!(
            "#set page(header: text({}))\n",
            quoted(&style.header_text.replace("{{title}}", title))
        ));
    }
    if !title.is_empty() {
        out.push_str(&format!("#heading(level: 1, text({}))\n\n", quoted(title)));
    }
    out.push_str(&typst_blocks(ir, &ir.blocks));
    out
}

fn typst_inline(ir: &ExportIr, nodes: &[Inline]) -> String {
    let mut out = String::new();
    for node in nodes {
        match node {
            Inline::Text(s) => out.push_str(&format!("#text({})", quoted(s))),
            Inline::Code(s) => out.push_str(&format!("#raw({})", quoted(s))),
            Inline::Math { latex, style } => {
                let math = crate::math::typst(latex, matches!(style, MathStyle::Display(_)));
                if let MathStyle::Display(n) = style {
                    out.push_str(&format!("#h(1fr){math}#h(1fr)#text(\"({n})\")"));
                } else {
                    out.push_str(&math);
                }
            }
            Inline::Note(n) => out.push_str(&format!(
                "#footnote([{}])",
                typst_blocks(ir, &ir.notes[n - 1])
            )),
            Inline::Style(style, items) => {
                let inner = typst_inline(ir, items);
                let function = match style {
                    Style::Strong => "strong",
                    Style::Emphasis => "emph",
                    Style::Deletion => "strike",
                    Style::Highlight | Style::Comment => "highlight",
                    Style::Link(Some(url)) if !url.starts_with('#') => {
                        out.push_str(&format!("#link({},[{inner}])", quoted(url)));
                        continue;
                    }
                    Style::Link(_) => "underline",
                };
                out.push_str(&format!("#{function}([{inner}])"));
            }
        }
    }
    out
}

fn typst_blocks(ir: &ExportIr, blocks: &[Block]) -> String {
    let mut out = String::new();
    for block in blocks {
        match block {
            Block::Line(line, items) => {
                let inner = typst_inline(ir, items);
                match line {
                    Line::Heading(level) => {
                        out.push_str(&format!("#heading(level:{level}, [{inner}])"))
                    }
                    Line::List(prefix) => {
                        out.push_str(&format!("#text({}){inner}", quoted(prefix)))
                    }
                    Line::Paragraph => out.push_str(&inner),
                }
            }
            Block::Quote(paragraphs) => {
                out.push_str("#quote(block:true,[");
                for (index, paragraph) in paragraphs.iter().enumerate() {
                    if index > 0 {
                        out.push_str("\n\n");
                    }
                    out.push_str(&typst_inline(ir, paragraph));
                }
                out.push_str("])");
            }
            Block::Table(rows) => {
                out.push_str(&format!("#table(columns:{},", rows[0].len()));
                for (index, row) in rows.iter().enumerate() {
                    if index == 0 {
                        out.push_str("table.header(");
                    }
                    for cell in row {
                        out.push_str(&format!("[{}],", typst_inline(ir, cell)));
                    }
                    if index == 0 {
                        out.push_str("),");
                    }
                }
                out.push(')');
            }
            Block::Divider => out.push_str("#pagebreak()"),
            Block::Code { text, prefix, .. } => {
                let code = crate::document::code_with_prefix(prefix, text);
                out.push_str(&format!("#raw({}, block:true)", quoted(&code)))
            }
            Block::Contents(titles) => {
                for t in titles {
                    out.push_str(&format!("#text({})\n\n", quoted(t)));
                }
            }
        }
        out.push_str("\n\n");
    }
    out
}

fn check_cancel(flag: Option<&AtomicBool>) -> Result<(), PublishExportError> {
    if flag.is_some_and(|c| c.load(Ordering::Acquire)) {
        return Err(PublishExportError::Cancelled);
    }
    Ok(())
}

// Use a private scratch directory per invocation. Spooling stderr to disk
// lets us poll cancellation without blocking on a full process pipe.
fn run(
    tool: &'static str,
    dir: &Path,
    args: &[&str],
    cancel: Option<&AtomicBool>,
) -> Result<Vec<u8>, PublishExportError> {
    check_cancel(cancel)?;
    let stdout = tempfile::tempfile_in(dir)?;
    let stderr = tempfile::tempfile_in(dir)?;
    let mut child = Command::new(tool)
        .current_dir(dir)
        .env("LC_ALL", "C")
        .args(args)
        .stdin(Stdio::null())
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?)
        .spawn()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                PublishExportError::BackendUnavailable { tool }
            } else {
                e.into()
            }
        })?;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if check_cancel(cancel).is_err() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(PublishExportError::Cancelled);
        }
        std::thread::sleep(std::time::Duration::from_millis(12));
    };
    let mut stream = if status.success() { stdout } else { stderr };
    stream.rewind()?;
    let mut bytes = vec![];
    stream.take(64 * 1024).read_to_end(&mut bytes)?;
    if !status.success() {
        return Err(PublishExportError::BackendFailed {
            tool,
            code: status.code().unwrap_or(-1),
            stderr: String::from_utf8_lossy(&bytes).into_owned(),
        });
    }
    Ok(bytes)
}

pub fn export_via_typst_pdf(
    target_pdf: impl AsRef<Path>,
    title: &str,
    ir: &ExportIr,
    style: &ExportStyleIr,
    cancel_flag: Option<&AtomicBool>,
) -> Result<(), PublishExportError> {
    check_cancel(cancel_flag)?;
    let dir = tempfile::tempdir()?;
    fs::write(
        dir.path().join("doc.typ"),
        render_typst_source(title, ir, style),
    )?;
    run(
        "typst",
        dir.path(),
        &["compile", "--root", ".", "doc.typ", "out.pdf"],
        cancel_flag,
    )?;
    let pdf = fs::read(dir.path().join("out.pdf"))?;
    if !pdf.starts_with(b"%PDF-") || !pdf.trim_ascii_end().ends_with(b"%%EOF") {
        return Err(PublishExportError::Invalid("truncated PDF".into()));
    }
    atomic_write_with_cancel(target_pdf.as_ref(), &pdf, cancel_flag)
}

pub fn export_via_pandoc_docx(
    target: impl AsRef<Path>,
    ir: &ExportIr,
    cancel: Option<&AtomicBool>,
) -> Result<(), PublishExportError> {
    let style = ExportStyleIr::builtins()
        .into_iter()
        .find(|s| s.id == ir.plan.style)
        .unwrap_or_else(ExportStyleIr::manuscript);
    export_via_pandoc_docx_with_style(target, ir, &style, cancel)
}

pub fn export_via_pandoc_docx_with_style(
    target: impl AsRef<Path>,
    ir: &ExportIr,
    style: &ExportStyleIr,
    cancel: Option<&AtomicBool>,
) -> Result<(), PublishExportError> {
    check_cancel(cancel)?;
    let dir = tempfile::tempdir()?;
    let api = run(
        "pandoc",
        dir.path(),
        &["--from=markdown", "--to=json"],
        cancel,
    )?;
    let api: serde_json::Value =
        serde_json::from_slice(&api).map_err(|e| PublishExportError::Invalid(e.to_string()))?;
    let version = api
        .get("pandoc-api-version")
        .ok_or_else(|| PublishExportError::Invalid("Missing Pandoc API version".into()))?;
    fs::write(
        dir.path().join("doc.json"),
        crate::docx::document(ir, version),
    )?;
    run(
        "pandoc",
        dir.path(),
        &[
            "--sandbox",
            "--from=json",
            "--to=docx",
            "-o",
            "out.docx",
            "doc.json",
        ],
        cancel,
    )?;
    let bytes = crate::docx::finish(&fs::read(dir.path().join("out.docx"))?, style)?;
    atomic_write_with_cancel(target.as_ref(), &bytes, cancel)
}

/// Save a completed export without replacing another program's file, even
/// when the name was still available at the start of the export.
pub fn atomic_write_with_cancel(
    target: &Path,
    bytes: &[u8],
    cancel: Option<&AtomicBool>,
) -> Result<(), PublishExportError> {
    check_cancel(cancel)?;
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    if tmp.as_file().metadata()?.len() != bytes.len() as u64 {
        return Err(PublishExportError::Invalid("short write".into()));
    }
    check_cancel(cancel)?;
    tmp.persist_noclobber(target).map_err(|e| e.error)?;
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

/// Build once in a private directory, then let preview and Save consume the
/// same bytes. The caller can drop a superseded render without orphan files.
pub fn render_artifact(
    extension: &str,
    render: impl FnOnce(&Path) -> Result<(), PublishExportError>,
) -> Result<Vec<u8>, PublishExportError> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join(format!(
        "output.{}",
        extension
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .collect::<String>()
    ));
    render(&path)?;
    Ok(fs::read(path)?)
}

/// Rasterize only the displayed spread with Poppler. PDF export still works
/// on machines without Poppler.
pub fn pdf_spread(
    pdf: &[u8],
    page: usize,
    spread: bool,
    cancel: &AtomicBool,
) -> Result<(usize, Vec<Vec<u8>>), PublishExportError> {
    let dir = tempfile::tempdir()?;
    fs::write(dir.path().join("preview.pdf"), pdf)?;
    let meta = run("pdfinfo", dir.path(), &["preview.pdf"], Some(cancel))?;
    let pages = String::from_utf8_lossy(&meta)
        .lines()
        .find_map(|line| line.strip_prefix("Pages:")?.trim().parse::<usize>().ok())
        .filter(|v| *v > 0)
        .ok_or_else(|| PublishExportError::Invalid("Cannot determine page count".into()))?;
    let from = page.clamp(1, pages);
    let mut images = Vec::new();
    for n in from..=(from + usize::from(spread)).min(pages) {
        let prefix = format!("sheet{n}");
        run(
            "pdftoppm",
            dir.path(),
            &[
                "-singlefile",
                "-scale-to",
                "1400",
                "-png",
                "-f",
                &n.to_string(),
                "-l",
                &n.to_string(),
                "preview.pdf",
                &prefix,
            ],
            Some(cancel),
        )?;
        images.push(fs::read(dir.path().join(format!("{prefix}.png")))?);
    }
    Ok((pages, images))
}
