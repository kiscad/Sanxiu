//! B04.07: Read-only single-note `read-note` compatibility (v3 JSON & Final Markdown).
//! Reads from a single pinned `FastView` without requiring `cache/index.sqlite`,
//! never creates or repairs a library, never follows glued chains, and never
//! leaks unsaved buffer text, history, trash, private annotations, or deleted spans.
use super::{Result, fast::FastView, invalid};
use crate::{
    documents::{NoteDocument, render_final},
    schema::StoreError,
};
use std::path::Path;

/// Read a single committed active note from a B file library as a v3 `NoteDocument`.
/// Does not require `cache/index.sqlite` and never mutates the library.
pub fn read_note(library_root: &Path, id: &str) -> Result<NoteDocument> {
    let view = FastView::open(library_root)?;
    read_note_from_view(&view, id)
}

/// Read a single committed active note from an already-pinned `FastView`.
pub fn read_note_from_view(view: &FastView, id: &str) -> Result<NoteDocument> {
    let Some(row) = view.note_row(id)? else {
        return Err(StoreError::NotFound(id.into()));
    };
    if row["deleted"] != 0 {
        return Err(StoreError::NotFound(id.into()));
    }
    let group_id = row["group_id"]
        .as_str()
        .ok_or_else(|| invalid("missing note group"))?;
    if !view.active_group_ids().contains(group_id) {
        return Err(StoreError::NotFound(id.into()));
    }
    // Check trash table explicitly as well.
    if let Some(trash) = view.directory()["trash"].as_array()
        && trash.iter().any(|t| t["entity_id"] == id)
    {
        return Err(StoreError::NotFound(id.into()));
    }

    let doc = view.load_note_doc(&row)?;
    let sheet = FastView::snapshot_from_doc(&row, &doc)?;
    if sheet.markup != "xl-v1" {
        return Err(invalid("unsupported note markup"));
    }

    let (title, markdown) = render_final(&sheet.text_string(), &sheet.objects);
    let mut tags = view.note_tags_map().remove(id).unwrap_or_default();
    tags.sort();
    tags.dedup();

    Ok(NoteDocument {
        format_version: 3,
        kind: "note",
        id: sheet.id.0,
        revision: sheet.rev.0,
        title,
        tags,
        markdown,
    })
}
