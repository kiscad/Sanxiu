//! Read-only, single-note documents for external tools. The editor journal
//! remains lossless. Only the current Markdown view is materialized, in the
//! same transaction as the corresponding checkpoint.
use crate::schema::{CURRENT_SCHEMA_VERSION, StoreError, schema_version};
use crate::writer_queue::sha256_str;
use rusqlite::{Connection, OpenFlags, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;
use writer_core::{InlineObject, SheetId};

mod markdown;
use markdown::note_markdown;

const FORMAT_VERSION: u32 = 1;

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

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Metadata {
    title: String,
}

// Bind each document to both the exact editor snapshot and the requested ID.
// Lengths disambiguate embedded delimiters (including NULs in pasted text).
fn checksum(id: &SheetId, rev: u64, source_hash: &str, metadata: &str, markdown: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(b"sanxiu/note");
    digest.update(FORMAT_VERSION.to_be_bytes());
    digest.update(rev.to_be_bytes());
    for value in [&id.0[..], source_hash, metadata, markdown] {
        digest.update((value.len() as u64).to_be_bytes());
        digest.update(value.as_bytes());
    }
    format!("{:x}", digest.finalize())
}

pub(crate) fn persist(
    conn: &Connection,
    id: &SheetId,
    rev: u64,
    source: &str,
    objects: &[InlineObject],
    source_hash: &str,
) -> Result<(), StoreError> {
    let markdown = note_markdown(source, objects);
    // Derive the title only from visible content. The editor's search index
    // may contain private comments and revision text.
    let title = markdown
        .lines()
        .map(|line| line.trim().trim_start_matches('#').trim_start())
        .find(|line| !line.is_empty())
        .unwrap_or("Untitled")
        .chars()
        .take(120)
        .collect();
    let metadata = serde_json::to_string(&Metadata { title })?;
    let digest = checksum(id, rev, source_hash, &metadata, &markdown);
    conn.execute(
        "INSERT OR REPLACE INTO note_documents
           (sheet_id,rev,format_version,markdown,metadata_json,source_checksum,checksum)
         VALUES (?1,?2,?3,?4,?5,?6,?7)",
        params![
            id.0,
            rev,
            FORMAT_VERSION,
            markdown,
            metadata,
            source_hash,
            digest
        ],
    )?;
    Ok(())
}

/// Build missing documents once at upgrade and handle externally imported
/// checkpoints. Do not overwrite a newer format or touch any editor data.
pub(crate) fn backfill(conn: &Connection) -> Result<(), StoreError> {
    let pending = conn
        .prepare(
            "SELECT s.id FROM sheets s LEFT JOIN note_documents d ON s.id=d.sheet_id
         WHERE s.deleted=0 AND d.sheet_id IS NULL",
        )?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    let mut stmt = conn.prepare(
        "SELECT c.rev,c.source,c.objects_json,c.checksum
         FROM sheets s JOIN checkpoints c ON s.id=c.sheet_id AND s.checkpoint_rev=c.rev
         WHERE s.id=?1 AND s.head_rev=c.rev",
    )?;
    for id in pending {
        let (rev, source, json, hash): (u64, String, String, String) =
            stmt.query_row([&id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        if sha256_str(&source, &json) != hash {
            return Err(StoreError::IntegrityFailed(
                "invalid checkpoint during document upgrade".into(),
            ));
        }
        let objects: Vec<InlineObject> = serde_json::from_str(&json)?;
        persist(conn, &SheetId(id), rev, &source, &objects, &hash)?;
    }
    Ok(())
}

/// Read one current document and its tags from a single SQLite snapshot.
/// Does not open a WriterStore, initialize the vault, repair a stale copy,
/// follow glued sheets, or export raw editor data.
pub fn read_document(db_path: &Path, id: &SheetId) -> Result<NoteDocument, StoreError> {
    let mut conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    conn.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF;")?;
    let tx = conn.transaction()?;
    if schema_version(&tx)? != Some(CURRENT_SCHEMA_VERSION) {
        return Err(StoreError::IntegrityFailed(
            "unsupported document schema; open the vault with a compatible Sanxiu version first"
                .into(),
        ));
    }
    let mut stmt = tx.prepare(
        "WITH RECURSIVE parents(id,parent_id) AS (
           SELECT n.id,n.parent_id FROM nodes n JOIN sheets s ON s.group_id=n.id
           WHERE s.id=?1 AND n.deleted=0
           UNION
           SELECT n.id,n.parent_id FROM parents p JOIN nodes n ON n.id=p.parent_id
           WHERE n.deleted=0
         )
         SELECT d.rev,d.format_version,d.markdown,d.metadata_json,d.source_checksum,d.checksum,
                s.head_rev,c.rev,c.source,c.objects_json,c.checksum
         FROM sheets s JOIN note_documents d ON d.sheet_id=s.id
         JOIN checkpoints c ON c.sheet_id=s.id AND c.rev=s.checkpoint_rev
         WHERE s.id=?1 AND s.deleted=0
           AND EXISTS(SELECT 1 FROM parents WHERE parent_id IS NULL)",
    )?;
    let mut rows = stmt.query([&id.0])?;
    let row = rows
        .next()?
        .ok_or_else(|| StoreError::NotFound(id.0.clone()))?;
    let revision: u64 = row.get(0)?;
    let format_version: u32 = row.get(1)?;
    let markdown: String = row.get(2)?;
    let metadata: String = row.get(3)?;
    let source_hash: String = row.get(4)?;
    let digest: String = row.get(5)?;
    if format_version != FORMAT_VERSION
        || revision != row.get::<_, u64>(6)?
        || revision != row.get::<_, u64>(7)?
        || source_hash != row.get::<_, String>(10)?
        || source_hash
            != sha256_str(
                row.get_ref(8)?.as_str().map_err(rusqlite::Error::from)?,
                row.get_ref(9)?.as_str().map_err(rusqlite::Error::from)?,
            )
        || digest != checksum(id, revision, &source_hash, &metadata, &markdown)
    {
        return Err(StoreError::IntegrityFailed(
            "stale or corrupt note document".into(),
        ));
    }
    let Metadata { title } = serde_json::from_str(&metadata)?;
    let tags = tx
        .prepare(
            "SELECT k.name FROM keywords k JOIN sheet_keywords sk ON k.id=sk.keyword_id
         WHERE sk.sheet_id=?1 ORDER BY k.name",
        )?
        .query_map([&id.0], |r| r.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(NoteDocument {
        id: id.0.clone(),
        kind: "note",
        revision,
        format_version,
        title,
        tags,
        markdown,
    })
}
