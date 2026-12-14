//! E05 Pure-Rust EPUB 3 Packager and E03/E04 Controlled PDF (Typst) / DOCX (Pandoc) Adapters.
//! Never executes embedded scripts, runs offline, and cancels cleanly without overwriting existing files (T19).

use crate::ExportIr;
use crate::styles::{ExportStyleIr, PageSize};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum PublishExportError {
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

    let mut chapter_body = String::new();
    let mut heading_idx = 0usize;
    let mut nav_items = String::new();

    for line in ir.markdown.lines() {
        if let Some(rest) = line.strip_prefix("### ") {
            heading_idx += 1;
            let id = format!("h-{heading_idx}");
            chapter_body.push_str(&format!("<h3 id=\"{id}\">{}</h3>\n", xml_escape(rest)));
            if style.toc_depth >= 3 {
                nav_items.push_str(&format!(
                    "<li><a href=\"chapter1.xhtml#{id}\">{}</a></li>\n",
                    xml_escape(rest)
                ));
            }
        } else if let Some(rest) = line.strip_prefix("## ") {
            heading_idx += 1;
            let id = format!("h-{heading_idx}");
            chapter_body.push_str(&format!("<h2 id=\"{id}\">{}</h2>\n", xml_escape(rest)));
            if style.toc_depth >= 2 {
                nav_items.push_str(&format!(
                    "<li><a href=\"chapter1.xhtml#{id}\">{}</a></li>\n",
                    xml_escape(rest)
                ));
            }
        } else if let Some(rest) = line.strip_prefix("# ") {
            heading_idx += 1;
            let id = format!("h-{heading_idx}");
            chapter_body.push_str(&format!("<h1 id=\"{id}\">{}</h1>\n", xml_escape(rest)));
            if style.toc_depth >= 1 {
                nav_items.push_str(&format!(
                    "<li><a href=\"chapter1.xhtml#{id}\">{}</a></li>\n",
                    xml_escape(rest)
                ));
            }
        } else if !line.trim().is_empty() {
            chapter_body.push_str(&format!("<p>{}</p>\n", xml_escape(line)));
        }
    }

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
    <dc:identifier id="bookid">urn:uuid:writer-epub-export</dc:identifier>
    <dc:title>{title}</dc:title>
    <dc:creator>{author}</dc:creator>
    <dc:language>zh-CN</dc:language>
  </metadata>
  <manifest>
    <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
    <item id="css" href="style.css" media-type="text/css"/>
    <item id="ch1" href="chapter1.xhtml" media-type="application/xhtml+xml"/>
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
<!DOCTYPE html>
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
<!DOCTYPE html>
<html xmlns="http://www.w3.org/1999/xhtml">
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

    let zip_bytes = build_stored_zip(&entries);
    atomic_write_with_cancel(target_path.as_ref(), &zip_bytes, cancel_flag)
}

/// E03: Generate deterministic Typst source from `ExportIr` + `ExportStyleIr` (data-only, no user scripts).
pub fn render_typst_source(title: &str, ir: &ExportIr, style: &ExportStyleIr) -> String {
    let page_spec = match style.page_size {
        PageSize::A4 => "paper: \"a4\"",
        PageSize::Letter => "paper: \"us-letter\"",
        PageSize::Trade6x9 => "width: 6in, height: 9in",
    };
    let mut out = format!(
        "#set page({page_spec}, numbering: {})\n\
         #set text(size: {}pt)\n\
         #set par(leading: {}em, first-line-indent: {}em)\n\n",
        if style.footer_page_number {
            "\"1\""
        } else {
            "none"
        },
        style.font_size_pt,
        (style.line_height - 1.0).max(0.2),
        style.first_line_indent_em,
    );
    if !title.is_empty() {
        out.push_str(&format!("= {}\n\n", escape_typst(title)));
    }
    for line in ir.markdown.lines() {
        if let Some(rest) = line.strip_prefix("### ") {
            out.push_str(&format!("=== {}\n\n", escape_typst(rest)));
        } else if let Some(rest) = line.strip_prefix("## ") {
            out.push_str(&format!("== {}\n\n", escape_typst(rest)));
        } else if let Some(rest) = line.strip_prefix("# ") {
            out.push_str(&format!("= {}\n\n", escape_typst(rest)));
        } else if line.trim() == "----" {
            out.push_str("#pagebreak()\n\n");
        } else if !line.trim().is_empty() {
            out.push_str(&format!("{}\n\n", escape_typst(line)));
        }
    }
    out
}

/// E03/E04: Controlled subprocess runner for `typst` (PDF) or `pandoc` (DOCX).
/// Uses arg arrays, isolated temp directory, and clean unavailability reporting.
pub fn export_via_typst_pdf(
    target_pdf: impl AsRef<Path>,
    title: &str,
    ir: &ExportIr,
    style: &ExportStyleIr,
    cancel_flag: Option<&AtomicBool>,
) -> Result<(), PublishExportError> {
    if cancel_flag.is_some_and(|c| c.load(Ordering::Relaxed)) {
        return Err(PublishExportError::Cancelled);
    }
    if Command::new("typst").arg("--version").output().is_err() {
        return Err(PublishExportError::BackendUnavailable { tool: "typst" });
    }
    let tmp_dir = std::env::temp_dir().join(format!("writer-typst-{}", std::process::id()));
    fs::create_dir_all(&tmp_dir)?;
    let src_path = tmp_dir.join("doc.typ");
    let out_tmp = tmp_dir.join("out.pdf");
    fs::write(&src_path, render_typst_source(title, ir, style))?;

    let output = Command::new("typst")
        .args(["compile", "--root"])
        .arg(&tmp_dir)
        .arg(&src_path)
        .arg(&out_tmp)
        .output()?;

    if !output.status.success() {
        let _ = fs::remove_dir_all(&tmp_dir);
        return Err(PublishExportError::BackendFailed {
            tool: "typst",
            code: output.status.code().unwrap_or(-1),
            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
        });
    }
    let pdf_bytes = fs::read(&out_tmp)?;
    let _ = fs::remove_dir_all(&tmp_dir);
    atomic_write_with_cancel(target_pdf.as_ref(), &pdf_bytes, cancel_flag)
}

/// E04: Controlled subprocess runner for `pandoc` (DOCX with native headings/footnotes/OMML math).
pub fn export_via_pandoc_docx(
    target_docx: impl AsRef<Path>,
    ir: &ExportIr,
    cancel_flag: Option<&AtomicBool>,
) -> Result<(), PublishExportError> {
    if cancel_flag.is_some_and(|c| c.load(Ordering::Relaxed)) {
        return Err(PublishExportError::Cancelled);
    }
    if Command::new("pandoc").arg("--version").output().is_err() {
        return Err(PublishExportError::BackendUnavailable { tool: "pandoc" });
    }
    let tmp_dir = std::env::temp_dir().join(format!("writer-pandoc-{}", std::process::id()));
    fs::create_dir_all(&tmp_dir)?;
    let md_path = tmp_dir.join("input.md");
    let out_tmp = tmp_dir.join("out.docx");
    fs::write(&md_path, ir.markdown.as_bytes())?;

    let output = Command::new("pandoc")
        .args([
            "--from=markdown+tex_math_dollars+footnotes",
            "--to=docx",
            "-o",
        ])
        .arg(&out_tmp)
        .arg(&md_path)
        .output()?;

    if !output.status.success() {
        let _ = fs::remove_dir_all(&tmp_dir);
        return Err(PublishExportError::BackendFailed {
            tool: "pandoc",
            code: output.status.code().unwrap_or(-1),
            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
        });
    }
    let docx_bytes = fs::read(&out_tmp)?;
    let _ = fs::remove_dir_all(&tmp_dir);
    atomic_write_with_cancel(target_docx.as_ref(), &docx_bytes, cancel_flag)
}

fn atomic_write_with_cancel(
    target: &Path,
    bytes: &[u8],
    cancel_flag: Option<&AtomicBool>,
) -> Result<(), PublishExportError> {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let tmp = parent.join(format!(
        ".writer-export-tmp-{}",
        target
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "out".into())
    ));
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    if cancel_flag.is_some_and(|c| c.load(Ordering::Relaxed)) {
        let _ = fs::remove_file(&tmp);
        return Err(PublishExportError::Cancelled);
    }
    fs::rename(&tmp, target)?;
    Ok(())
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn escape_typst(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('#', "\\#")
        .replace('$', "\\$")
}

/// Minimal pure-Rust Stored (method 0) ZIP writer compliant with EPUB 3 (`mimetype` first, uncompressed).
fn build_stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central_dir = Vec::new();

    for (name, data) in entries {
        let local_offset = out.len() as u32;
        let crc = crc32(data);
        let size = data.len() as u32;
        let name_bytes = name.as_bytes();
        let name_len = name_bytes.len() as u16;

        // Local file header
        out.extend_from_slice(&0x04034b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&0u16.to_le_bytes()); // method 0 (stored)
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0u16.to_le_bytes()); // mod date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        // Central directory header
        central_dir.extend_from_slice(&0x02014b50u32.to_le_bytes());
        central_dir.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central_dir.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // flags
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // method 0
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // mod time
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // mod date
        central_dir.extend_from_slice(&crc.to_le_bytes());
        central_dir.extend_from_slice(&size.to_le_bytes());
        central_dir.extend_from_slice(&size.to_le_bytes());
        central_dir.extend_from_slice(&name_len.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // extra len
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // comment len
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // disk number
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central_dir.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central_dir.extend_from_slice(&local_offset.to_le_bytes());
        central_dir.extend_from_slice(name_bytes);
    }

    let cd_offset = out.len() as u32;
    let cd_size = central_dir.len() as u32;
    let count = entries.len() as u16;
    out.extend_from_slice(&central_dir);

    // End of central directory record
    out.extend_from_slice(&0x06054b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // disk
    out.extend_from_slice(&0u16.to_le_bytes()); // start disk
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len

    out
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}
