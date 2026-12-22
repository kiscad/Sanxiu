//! Read-only, single-note documents for external tools. The editor journal
//! remains lossless. Only the current Markdown view is materialized, in the
//! same transaction as the corresponding checkpoint.
use crate::schema::{CURRENT_SCHEMA_VERSION, StoreError, schema_version};
use crate::writer_queue::sha256_str;
use rusqlite::{Connection, OpenFlags, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;
use writer_core::{BlockKind, CodeLineRole, InlineObject, SheetId, xl::BlockScanner};

mod markdown;
use markdown::note_markdown;

// v1 used review-mode footnotes and v2 could leak comments following links.
// Refuse both even with valid checksums and rebuild from the checkpoint.
const FORMAT_VERSION: u32 = 3;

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
    let metadata = serde_json::to_string(&Metadata {
        title: visible_title(&markdown),
    })?;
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

/// Build missing and obsolete documents at upgrade, including externally
/// imported checkpoints. Do not overwrite a newer format or touch editor data.
pub(crate) fn backfill(conn: &Connection, upgrading: bool) -> Result<(), StoreError> {
    if upgrading {
        // Remove every old review copy, even if a stale one survived in
        // trash. Restore-from-trash creates a new Final copy on demand.
        conn.execute(
            "DELETE FROM note_documents WHERE format_version IN (1,2)",
            [],
        )?;
    }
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

fn reader(db: &Path) -> Result<Connection, StoreError> {
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    conn.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF;")?;
    Ok(conn)
}

/// The startup reader only needs the IDs. Old backups may have neither
/// a search index nor materialized documents, and their titles can include
/// review-only text that must not be shown before rendering the Final copy.
pub fn preview_ids(db: &Path) -> Result<Vec<SheetId>, StoreError> {
    let conn = reader(db)?;
    let mut stmt = conn.prepare(
        "WITH RECURSIVE visible(id) AS (
            SELECT id FROM nodes WHERE parent_id IS NULL AND deleted=0
            UNION
            SELECT n.id FROM nodes n JOIN visible v ON n.parent_id=v.id WHERE n.deleted=0
         )
         SELECT s.id FROM sheets s JOIN visible v ON v.id=s.group_id
         WHERE s.deleted=0 AND s.markup='xl-v1'
           AND NOT EXISTS(SELECT 1 FROM trash WHERE entity_id=s.id)
         ORDER BY s.updated_at DESC,s.rowid",
    )?;
    Ok(stmt
        .query_map([], |r| Ok(SheetId(r.get(0)?)))?
        .collect::<Result<_, _>>()?)
}

/// Render the title and body of a verified backup from its checkpoint.
/// Older backups can predate note_documents or contain a review-mode copy.
/// Never upgrade the backup in place or use its index as a public title.
pub fn preview_backup(
    backup: &crate::backup::OpenBackup,
    id: &SheetId,
) -> Result<(String, String), StoreError> {
    let conn = reader(&backup.path().join("library.sqlite"))?;
    let snapshot = crate::writer_queue::load_sheet_from_conn(&conn, id)?;
    if snapshot.markup != "xl-v1" {
        return Err(StoreError::IntegrityFailed(
            "unsupported note markup".into(),
        ));
    }
    let markdown = note_markdown(&snapshot.text_string(), &snapshot.objects);
    Ok((visible_title(&markdown), markdown))
}

/// Read one current document and its tags from a single SQLite snapshot.
/// Does not open a WriterStore, initialize the vault, repair a stale copy,
/// follow glued sheets, or export raw editor data.
pub fn read_document(db_path: &Path, id: &SheetId) -> Result<NoteDocument, StoreError> {
    let mut conn = reader(db_path)?;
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
         WHERE s.id=?1 AND s.deleted=0 AND s.markup='xl-v1'
           AND NOT EXISTS(SELECT 1 FROM trash WHERE entity_id=s.id)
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
