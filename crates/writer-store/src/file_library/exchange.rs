//! B04.08: Distinct entrypoints for:
//! 1. Locating the lossless original manuscript (`locate_original`)
//! 2. Exporting a standalone, offline-verifiable portable pack (`export_portable_pack`)
//! 3. Exporting Final Markdown (single-note & library preview/publish) with explicit format-loss notices.
use super::{
    Result, Source,
    fast::FastView,
    format::digest,
    invalid,
    model::{number, string},
    output_parent,
    read_note::read_note_from_view,
};
use crate::{
    documents::NoteDocument,
    profile::create_private_dir,
    schema::StoreError,
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

pub const PRIVATE_ORIGINAL_NOTICE: &str =
    "原稿文件包含完整正文、对象、批注、脚注、未绑定地址与结构身份，未加密，不可直接当作公开成稿分享。";

pub const FINAL_MARKDOWN_LOSS_NOTICE: &str =
    "成稿 Markdown 仅保留公开可见正文与脚注；行内批注、标记删除内容、对象身份、精确字节锚点、独立附件与部分排版元数据不会保留。";

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct OriginalLocation {
    pub sheet_id: String,
    pub relative_path: String,
    pub absolute_path: PathBuf,
    pub byte_len: u64,
    pub sha256: String,
    pub revision: u64,
    pub privacy_notice: &'static str,
}

/// 1. Locate the verified lossless original manuscript file on disk.
pub fn locate_original(view: &FastView, id: &str) -> Result<OriginalLocation> {
    let row = view
        .note_row(id)?
        .ok_or_else(|| StoreError::NotFound(id.into()))?;
    if row["deleted"] != 0 {
        return Err(StoreError::NotFound(id.into()));
    }
    let file = &row["file"];
    let rel = string(&file["path"])?.to_owned();
    let expected_sha = string(&file["sha256"])?.to_owned();
    let expected_len = number(&file["byte_len"])?;
    // Verify the manuscript on disk before returning its path.
    let _ = view.load_note_doc(&row)?;
    let abs = view.path().join(&rel);
    Ok(OriginalLocation {
        sheet_id: id.to_owned(),
        relative_path: rel,
        absolute_path: abs,
        byte_len: expected_len,
        sha256: expected_sha,
        revision: number(&row["head_rev"])?,
        privacy_notice: PRIVATE_ORIGINAL_NOTICE,
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PortablePackReport {
    pub sheet_id: String,
    pub destination: PathBuf,
    pub verified_offline: bool,
    pub privacy_notice: &'static str,
}

/// Export a standalone lossless portable single-note pack verifiable offline
/// via `tools/read_file_library.py verify-pack`.
///
/// Refuses existing destinations or destinations inside the library.
pub fn export_portable_pack(
    view: &FastView,
    id: &str,
    destination: &Path,
) -> Result<PortablePackReport> {
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()?;
    output_parent(&parent, view.path(), Source::Vault)?;
    if destination.symlink_metadata().is_ok() {
        return Err(invalid("portable pack destination already exists"));
    }
    // Verify the note is active and valid before packing.
    let _ = view.load_note(id)?;

    let out = Command::new("python3")
        .args([
            "-I",
            "-S",
            "-c",
            include_str!("../../../../tools/read_file_library.py"),
            "pack",
        ])
        .arg(view.path())
        .arg(id)
        .arg(destination)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| invalid(&format!("portable pack requires Python 3.9+: {e}")))?;
    if !out.status.success() {
        return Err(invalid(&format!(
            "portable pack export failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    let verify = Command::new("python3")
        .args([
            "-I",
            "-S",
            "-c",
            include_str!("../../../../tools/read_file_library.py"),
            "verify-pack",
        ])
        .arg(destination)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| invalid(&format!("portable pack verify failed: {e}")))?;
    if !verify.status.success() {
        return Err(invalid(&format!(
            "portable pack verification failed: {}",
            String::from_utf8_lossy(&verify.stderr).trim()
        )));
    }

    Ok(PortablePackReport {
        sheet_id: id.to_owned(),
        destination: destination.to_owned(),
        verified_offline: true,
        privacy_notice: PRIVATE_ORIGINAL_NOTICE,
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FinalMarkdownExport {
    pub document: NoteDocument,
    pub format_loss_notice: &'static str,
}

/// 3a. Single-note Final Markdown export, guaranteed identical to `read-note`.
pub fn export_markdown_final(view: &FastView, id: &str) -> Result<FinalMarkdownExport> {
    let document = read_note_from_view(view, id)?;
    Ok(FinalMarkdownExport {
        document,
        format_loss_notice: FINAL_MARKDOWN_LOSS_NOTICE,
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MarkdownExportEntry {
    pub sheet_id: String,
    pub relative_path: String,
    pub title: String,
    pub byte_len: usize,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MarkdownExportPreview {
    pub source_instance: String,
    pub source_sequence: u64,
    pub source_logical_sha256: String,
    pub entries: Vec<MarkdownExportEntry>,
    pub collisions_resolved: usize,
    pub format_loss_notice: &'static str,
}

fn sanitize_filename(name: &str) -> String {
    let cleaned: String = name
        .trim()
        .chars()
        .map(|c| match c {
            '/' | '\\' | '\0' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim_matches('.');
    if trimmed.is_empty() {
        "Untitled".into()
    } else {
        trimmed.chars().take(80).collect()
    }
}

/// 3b. Read-only preview of a whole-library Final Markdown export.
/// Performs ZERO writes, resolves filename collisions deterministically, and
/// pins the source generation so publish can detect any source change.
pub fn preview_markdown_library_export(view: &FastView) -> Result<MarkdownExportPreview> {
    let group_paths = view.group_paths();
    let active_groups = view.active_group_ids();
    let mut rows = Vec::new();
    for bucket in view.bucket_names() {
        for row in view.bucket_rows(&bucket)? {
            if row["deleted"] == 0
                && row["group_id"]
                    .as_str()
                    .is_some_and(|g| active_groups.contains(g))
            {
                rows.push(row);
            }
        }
    }
    rows.sort_by(|a, b| {
        a["group_id"]
            .as_str()
            .cmp(&b["group_id"].as_str())
            .then_with(|| a["manual_order"].as_i64().cmp(&b["manual_order"].as_i64()))
            .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
    });

    let mut used_paths = BTreeSet::new();
    let mut entries = Vec::with_capacity(rows.len());
    let mut collisions_resolved = 0usize;

    for row in &rows {
        let id = string(&row["id"])?;
        let group_id = string(&row["group_id"])?;
        let doc = read_note_from_view(view, id)?;
        let dir_parts: Vec<String> = group_paths
            .get(group_id)
            .map(|p| p.split(" / ").map(sanitize_filename).collect())
            .unwrap_or_else(|| vec![sanitize_filename(group_id)]);
        let stem = sanitize_filename(&doc.title);
        let dir = dir_parts.join("/");
        let mut rel = format!("{dir}/{stem}.md");
        if !used_paths.insert(rel.clone()) {
            collisions_resolved += 1;
            let mut n = 2usize;
            loop {
                let candidate = format!("{dir}/{stem}-{n}.md");
                if used_paths.insert(candidate.clone()) {
                    rel = candidate;
                    break;
                }
                n += 1;
            }
        }
        let bytes = doc.markdown.as_bytes();
        entries.push(MarkdownExportEntry {
            sheet_id: id.to_owned(),
            relative_path: rel,
            title: doc.title,
            byte_len: bytes.len(),
            sha256: digest(bytes),
        });
    }

    Ok(MarkdownExportPreview {
        source_instance: view.instance_id().to_owned(),
        source_sequence: view.sequence(),
        source_logical_sha256: view.logical_sha256().to_owned(),
        entries,
        collisions_resolved,
        format_loss_notice: FINAL_MARKDOWN_LOSS_NOTICE,
    })
}

/// 3c. Execute a previewed Final Markdown library export into a new destination.
/// Re-verifies the source library has not changed since preview, writes into a
/// private staging directory on the destination volume, and publishes atomically.
pub fn export_markdown_library(
    view: &FastView,
    preview: &MarkdownExportPreview,
    destination: &Path,
) -> Result<usize> {
    if view.instance_id() != preview.source_instance
        || view.sequence() != preview.source_sequence
        || view.logical_sha256() != preview.source_logical_sha256
    {
        return Err(invalid("source library changed since export preview"));
    }
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()?;
    output_parent(&parent, view.path(), Source::Vault)?;
    if destination.symlink_metadata().is_ok() {
        return Err(invalid("export destination already exists"));
    }

    let stage = tempfile::Builder::new()
        .prefix(".sanxiu-md-export-")
        .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .tempdir_in(&parent)?;
    let mut written_dirs = BTreeMap::<PathBuf, ()>::new();

    for entry in &preview.entries {
        let doc = read_note_from_view(view, &entry.sheet_id)?;
        let bytes = doc.markdown.as_bytes();
        if digest(bytes) != entry.sha256 {
            return Err(invalid("note content changed during markdown export"));
        }
        let target = stage.path().join(&entry.relative_path);
        if let Some(dir) = target.parent() {
            create_private_dir(dir)?;
            written_dirs.insert(dir.to_path_buf(), ());
        }
        let mut f = File::options().create_new(true).write(true).open(&target)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    for dir in written_dirs.keys() {
        File::open(dir)?.sync_all()?;
    }
    File::open(stage.path())?.sync_all()?;
    fs::rename(stage.path(), destination)?;
    let _ = stage.keep();
    File::open(&parent)?.sync_all()?;
    Ok(preview.entries.len())
}
