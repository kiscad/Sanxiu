//! Snapshot and transaction boundaries for portable Markdown folder exchange.
//! The input parser has no access to the live database.
use crate::{
    assets::{self, PendingAsset},
    library::LibraryRepository,
    schema::StoreError,
    writer_queue::{WriterStore, ensure_group_writable, insert_sheet, load_sheet_from_conn},
};
use rusqlite::params;
use std::{
    collections::HashMap,
    fs::File,
    path::{Component, Path},
};
use writer_core::{GroupId, SheetId, SheetSnapshot};

#[derive(Clone, Debug)]
pub struct Folder {
    pub id: GroupId,
    pub parent: Option<GroupId>,
    pub name: String,
}

pub struct Note {
    pub sheet: SheetSnapshot,
    pub title: String,
    pub created: i64,
    /// Includes independent attachments which have no inline token.
    pub attachments: Vec<String>,
}

pub struct Snapshot {
    pub groups: Vec<Folder>,
    pub notes: Vec<Note>,
    pub assets: HashMap<String, String>,
}

impl LibraryRepository {
    /// One read transaction covers names, parent relationships, link identity
    /// and checkpoint contents, including project nodes and archived notes.
    pub fn markdown_snapshot(&self) -> Result<Snapshot, StoreError> {
        let db = self.open_conn()?;
        let tx = db.unchecked_transaction()?;
        let groups = tx
            .prepare(
                "SELECT id,parent_id,name FROM nodes WHERE deleted=0 ORDER BY manual_order,id",
            )?
            .query_map([], |r| {
                Ok(Folder {
                    id: GroupId(r.get(0)?),
                    parent: r.get::<_, Option<String>>(1)?.map(GroupId),
                    name: r.get(2)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut attachments: HashMap<String, Vec<String>> = HashMap::new();
        let mut refs = tx.prepare(
            "SELECT r.owner_id,r.sha256 FROM asset_refs r JOIN sheets s ON s.id=r.owner_id
             WHERE r.owner_kind='sheet' AND r.role<>'history' AND s.deleted=0",
        )?;
        let mut rows = refs.query([])?;
        while let Some(row) = rows.next()? {
            attachments
                .entry(row.get(0)?)
                .or_default()
                .push(row.get(1)?);
        }
        let mut notes = Vec::new();
        let mut stmt = tx.prepare(
            "SELECT s.id, s.created_at, coalesce(i.title,'Untitled') FROM sheets s
            LEFT JOIN sheet_index i ON i.sheet_id=s.id AND i.rev=s.head_rev
            WHERE s.deleted=0 ORDER BY s.group_id,s.manual_order,s.id",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let sheet = load_sheet_from_conn(&tx, &SheetId(row.get(0)?))?;
            notes.push(Note {
                attachments: attachments.remove(&sheet.id.0).unwrap_or_default(),
                sheet,
                created: row.get(1)?,
                title: row.get(2)?,
            });
        }
        let assets = tx
            .prepare("SELECT sha256,coalesce(original_name,'') FROM assets")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<HashMap<_, _>, _>>()?;
        Ok(Snapshot {
            groups,
            notes,
            assets,
        })
    }

    /// Deleted targets also reserve their IDs. Never resurrect a note behind
    /// the user's back, or redirect an incoming link to a trashed target.
    pub fn markdown_origins(&self) -> Result<HashMap<SheetId, (i64, bool)>, StoreError> {
        let db = self.open_conn()?;
        let mut stmt =
            db.prepare("SELECT id,created_at,deleted FROM sheets WHERE id GLOB 'md-*'")?;
        Ok(stmt
            .query_map([], |r| Ok((SheetId(r.get(0)?), (r.get(1)?, r.get(2)?))))?
            .collect::<Result<_, _>>()?)
    }
}

pub struct Import {
    /// Ordered parents first. Reuse an earlier import's folder only if its
    /// original name and placement still match.
    pub groups: Vec<Folder>,
    pub notes: Vec<SheetSnapshot>,
    pub skipped: Vec<(SheetId, i64)>,
    pub created: i64,
}

impl WriterStore {
    pub fn import_markdown(
        &self,
        batch: Import,
        pending: HashMap<String, PendingAsset>,
    ) -> Result<(), StoreError> {
        for asset in pending.values() {
            asset.check_vault(self.assets())?;
        }
        self.write(move |conn| {
            for (id, created) in batch.skipped {
                let active = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sheets WHERE id=?1 AND created_at=?2 AND deleted=0)",
                    params![id.0, created],
                    |r| r.get::<_, bool>(0),
                )?;
                if !active {
                    return Err(StoreError::IntegrityFailed(
                        "import target changed, preview again".into(),
                    ));
                }
            }
            let mut order: i64 = conn.query_row(
                "SELECT coalesce(max(manual_order),-1) FROM nodes", [], |r| r.get(0),
            )?;
            for folder in batch.groups {
                if let Some(parent) = &folder.parent {
                    ensure_group_writable(conn, parent)?;
                }
                let parent = folder.parent.as_ref().map(|p| &p.0);
                order = order.checked_add(1).ok_or_else(|| {
                    StoreError::IntegrityFailed("group order exceeds integer range".into())
                })?;
                conn.execute(
                    "INSERT INTO nodes (id,space_id,parent_id,kind,name,manual_order,sort_mode)
                     VALUES (?1,'notes',?2,'group',?3,?4,'manual') ON CONFLICT(id) DO NOTHING",
                    params![folder.id.0, parent, folder.name, order],
                )?;
                let unchanged = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM nodes WHERE id=?1 AND parent_id IS ?2
                        AND name=?3 AND kind='group' AND space_id='notes')",
                    params![folder.id.0, parent, folder.name],
                    |r| r.get::<_, bool>(0),
                )?;
                if !unchanged {
                    return Err(StoreError::IntegrityFailed(
                        "import folder moved or renamed, choose copies".into(),
                    ));
                }
                ensure_group_writable(conn, &folder.id)?;
            }
            for sheet in batch.notes {
                ensure_group_writable(conn, &sheet.group_id)?;
                let bindings = assets::referenced_hashes(&sheet)
                    .into_iter()
                    .map(|hash| pending.get(&hash).cloned().ok_or_else(|| {
                        StoreError::IntegrityFailed(format!("unresolved imported attachment {hash}"))
                    }))
                    .collect::<Result<Vec<_>, _>>()?;
                assets::bind_pending(conn, &sheet, &bindings, batch.created)?;
                insert_sheet(conn, &sheet, batch.created)?;
            }
            Ok(())
        })
    }
}

/// Resolve an untrusted, normalized relative name one component at a time.
/// NOFOLLOW on the final file alone would still allow a swapped parent.
pub fn open_source(root: &Path, rel: &Path) -> std::io::Result<File> {
    use rustix::fs::{Mode, OFlags, open, openat};
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let mut dir = open(root, flags | OFlags::DIRECTORY, Mode::empty())?;
    let mut parts = rel.components().peekable();
    while let Some(part) = parts.next() {
        let Component::Normal(name) = part else { break };
        if parts.peek().is_some() {
            dir = openat(&dir, name, flags | OFlags::DIRECTORY, Mode::empty())?;
        } else {
            let file = File::from(openat(&dir, name, flags, Mode::empty())?);
            if file.metadata()?.is_file() {
                return Ok(file);
            }
        }
    }
    Err(std::io::Error::other("unsafe source path"))
}
