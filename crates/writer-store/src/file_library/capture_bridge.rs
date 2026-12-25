//! B04.09: Capture library (`capture-v1`) and project integration for B file libraries.
//! Binds `capture-v1` to the B library's `instance_id`, resolves project state
//! (active/archived/deleted/missing), enforces confirm-capture-then-write-note
//! ordering with idempotent retry, and imports standalone capture bundles without
//! inheriting sync/delivery authorizations or project bindings.
use super::{Action, Key, Request, Result, Writer, fast::FastView, invalid};
use crate::capture::CaptureStore;
use rusqlite::Connection;
use serde::Serialize;
use std::path::Path;
use writer_core::{ByteOffset, EditTransaction, Selection, TextEdit};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum ProjectState {
    Active { name: String },
    Archived { name: String },
    Deleted,
    Missing,
}

/// Open or initialize `capture-v1` bound to the B library's `instance_id`.
pub fn open_capture(view: &FastView) -> Result<CaptureStore> {
    CaptureStore::open(view.path())
}

/// Open `capture-v1` only if it already exists and matches `view.instance_id()`.
pub fn open_existing_capture(view: &FastView) -> Result<Option<CaptureStore>> {
    CaptureStore::open_existing(view.path())
}

/// Explain a project's current state (active, archived, deleted, or missing)
/// from `view.directory()` without mutating `capture-v1`.
pub fn project_state(view: &FastView, project_id: &str) -> ProjectState {
    let Some(nodes) = view.directory()["nodes"].as_array() else {
        return ProjectState::Missing;
    };
    let Some(node) = nodes.iter().find(|n| n["id"] == project_id) else {
        return ProjectState::Missing;
    };
    if node["deleted"] != 0 {
        return ProjectState::Deleted;
    }
    let name = node["name"].as_str().unwrap_or("").to_owned();
    if node["archived"] != 0 {
        ProjectState::Archived { name }
    } else {
        ProjectState::Active { name }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedQuote {
    pub source_id: String,
    pub version_id: String,
    pub quote_text: String,
    pub citation_line: String,
}

/// Step 1 of quote-to-note: verify the `CaptureStore` still belongs to the
/// active library instance and that `(source_id, version_id)` exists on disk.
/// Even after newer versions of `source_id` are ingested, older versions remain
/// retrievable and verifiable.
pub fn verify_capture_version(
    view: &FastView,
    capture: &CaptureStore,
    source_id: &str,
    version_id: &str,
    quote_text: &str,
) -> Result<VerifiedQuote> {
    if capture.vault_id() != view.instance_id() {
        return Err(invalid("capture store belongs to a different library instance"));
    }
    let dir = view.path().join("capture-v1");
    crate::capture::verify(&dir)?;
    let article = capture.get(source_id, Some(version_id))?;
    let title = article.summary.title;
    let citation_line = format!(
        "\n\n> {quote_text}\n> — [{title}](writer-local://capture/{source_id}?version={version_id})"
    );
    Ok(VerifiedQuote {
        source_id: source_id.to_owned(),
        version_id: version_id.to_owned(),
        quote_text: quote_text.to_owned(),
        citation_line,
    })
}

/// Step 2 of quote-to-note: append a previously verified quote to `sheet_id`
/// using an explicit request `key` so that if the note commit fails (e.g.
/// transient failure or lost ack), retrying with the same key is idempotent.
pub fn append_verified_quote(
    writer: &Writer,
    key: Key,
    sheet_id: &str,
    quote: &VerifiedQuote,
    now: i64,
) -> Result<u64> {
    let snap = writer.snapshot()?.load(sheet_id)?;
    let end = snap.len_bytes();
    let tx = EditTransaction::simple_text(
        &snap,
        TextEdit::insert(ByteOffset(end), &quote.citation_line),
        Selection::caret(ByteOffset(end)),
        Selection::caret(ByteOffset(end + quote.citation_line.len())),
        false,
        "capture-quote",
    );
    let req = Request {
        key: key.clone(),
        now,
        action: Action::Edit {
            created_at: snap.created_at.unwrap_or(0),
            tx,
        },
        assets: vec![],
    };
    let replies = writer.commit(&[req])?;
    writer.ack(&key)?;
    Ok(replies[0].revisions[sheet_id])
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CaptureBundleImport {
    pub destination_instance: String,
    pub inherited_authorizations: bool,
    pub inherited_project_bindings: bool,
}

/// Import a standalone `capture-v1` bundle into an empty capture slot of a B
/// file library, rebinding it to `view.instance_id()` and clearing any prior
/// project bindings so neither authorizations nor project links are inherited.
pub fn import_standalone_bundle(
    bundle_dir: &Path,
    view: &FastView,
) -> Result<CaptureBundleImport> {
    let dest = view.path().join("capture-v1");
    if dest.try_exists()? {
        return Err(invalid("capture-v1 already exists in destination library"));
    }
    crate::capture::verify(bundle_dir)?;
    let stage = tempfile::Builder::new()
        .prefix(".sanxiu-cap-import-")
        .tempdir_in(view.path())?;
    let staged_cap = stage.path().join("capture-v1");
    copy_dir_recursive(bundle_dir, &staged_cap)?;
    crate::capture::rebind(&staged_cap, view.instance_id())?;
    // Clear inherited project bindings so standalone bundles never bind implicitly.
    {
        let conn = Connection::open(staged_cap.join("catalog.sqlite"))?;
        conn.execute("DELETE FROM projects", [])?;
    }
    crate::capture::verify(&staged_cap)?;
    std::fs::rename(&staged_cap, &dest)?;
    std::fs::File::open(view.path())?.sync_all()?;
    Ok(CaptureBundleImport {
        destination_instance: view.instance_id().to_owned(),
        inherited_authorizations: false,
        inherited_project_bindings: false,
    })
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    crate::profile::create_private_dir(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let to = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive(&entry.path(), &to)?;
        } else if ty.is_file() {
            std::fs::copy(entry.path(), &to)?;
            std::fs::File::open(&to)?.sync_all()?;
        } else {
            return Err(invalid("unsafe entry in capture bundle"));
        }
    }
    std::fs::File::open(dst)?.sync_all()?;
    Ok(())
}
