//! Read-only, single-note documents for external tools.
//! Reads directly from the Plan B file library without requiring `cache/index.sqlite`.
use crate::file_library::fast::FastView;
use crate::file_library::read_note::read_note_from_view;
use crate::schema::StoreError;
use serde::Serialize;
use std::path::Path;
use writer_core::{BlockKind, CodeLineRole, InlineObject, SheetId, xl::BlockScanner};

mod markdown;
use markdown::note_markdown;

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct NoteDocument {
    pub format_version: u32,
    pub kind: &'static str,
    pub id: String,
    /// The editor's content revision. Tag changes do not advance it.
    pub revision: u64,
    pub title: String,
    pub tags: Vec<String>,
    pub markdown: String,
}

fn vault_root(path: &Path) -> &Path {
    if path.file_name().is_some_and(|n| n == "FORMAT" || n == "library.sqlite") {
        path.parent().unwrap_or(path)
    } else {
        path
    }
}

// Match the library's heading-first rule, but inspect only the Final copy.
// Its search index and source spans can contain private comments or edits.
fn visible_title(markdown: &str) -> String {
    let mut scanner = BlockScanner::default();
    let mut first = None;
    for line in markdown.lines() {
        let (kind, list) = scanner.scan(line, 0, &[]);
        match kind {
            BlockKind::Heading { title_range, .. } => {
                let title = line[title_range].trim();
                if !title.is_empty() {
                    first = Some(title);
                    break;
                }
            }
            BlockKind::CodeBlock {
                role: CodeLineRole::FenceOpen | CodeLineRole::FenceClose,
                ..
            }
            | BlockKind::Divider => {}
            _ if first.is_none() => {
                let text = line[list.map_or(0, |r| r.body)..].trim();
                if !text.is_empty() && text != "(toc)" {
                    first = Some(text);
                }
            }
            _ => {}
        }
    }
    first.unwrap_or("Untitled").chars().take(120).collect()
}

/// Render Final Markdown and its visible heading-first title directly from
/// a lossless editor source + inline object list.
pub(crate) fn render_final(source: &str, objects: &[InlineObject]) -> (String, String) {
    let markdown = note_markdown(source, objects);
    (visible_title(&markdown), markdown)
}

/// The startup reader only needs the active note IDs in a library or backup.
pub fn preview_ids(path: &Path) -> Result<Vec<SheetId>, StoreError> {
    let root = vault_root(path);
    let view = FastView::open(root)?;
    let active_groups = view.active_group_ids();
    let trashed: std::collections::HashSet<&str> = view.directory()["trash"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t["entity_id"].as_str())
        .collect();
    let mut rows: Vec<(i64, String)> = Vec::new();
    for row in view.all_note_rows()? {
        if row["deleted"] != 0 || row["markup"] != "xl-v1" {
            continue;
        }
        let Some(id) = row["id"].as_str() else {
            continue;
        };
        let Some(gid) = row["group_id"].as_str() else {
            continue;
        };
        if !active_groups.contains(gid) || trashed.contains(id) {
            continue;
        }
        let updated = row["updated_at"].as_i64().unwrap_or(0);
        rows.push((updated, id.to_owned()));
    }
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    Ok(rows.into_iter().map(|(_, id)| SheetId(id)).collect())
}

/// Read one current document and its tags from a single pinned Plan B snapshot.
/// Does not open a WriterStore, initialize the vault, repair a stale copy,
/// follow glued sheets, or export raw editor data.
pub fn read_document(path: &Path, id: &SheetId) -> Result<NoteDocument, StoreError> {
    let root = vault_root(path);
    let view = FastView::open(root)?;
    read_note_from_view(&view, &id.0)
}
