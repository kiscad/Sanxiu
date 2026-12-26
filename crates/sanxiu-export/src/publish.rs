//! Offline EPUB 3 packaging and atomic export writes.
use crate::ExportIr;
use crate::html_rtf::{escape_html as xml_escape, html_body};
use crate::styles::ExportStyleIr;
use std::fs;
use std::io::{Cursor, Write};
use std::path::Path;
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
    check_cancel(cancel_flag)?;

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
    let identifier = sanxiu_core::SheetId::generate().0;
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
        check_cancel(cancel_flag)?;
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

fn check_cancel(flag: Option<&AtomicBool>) -> Result<(), PublishExportError> {
    if flag.is_some_and(|c| c.load(Ordering::Acquire)) {
        return Err(PublishExportError::Cancelled);
    }
    Ok(())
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
