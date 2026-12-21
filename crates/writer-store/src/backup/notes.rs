//! Find previous titles without using the current library index. The search
//! reads only the backup database. Preview and import verify its assets too.
use super::*;
use crate::writer_queue::load_snapshot_including_trash;
use rusqlite::{OpenFlags, OptionalExtension};

pub const NOTES_PER_PAGE: usize = 50;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackupNote {
    pub backup: String,
    pub db_sha256: String,
    pub time: i64,
    pub sheet: SheetId,
    pub title: String,
    pub trashed: bool,
}

#[derive(Default)]
pub struct NotePage {
    pub items: Vec<BackupNote>,
    pub more: bool,
    pub unreadable: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Attachment {
    pub name: String,
    pub bytes: u64,
    pub sha256: String,
}

pub struct NotePreview {
    pub saved: SheetSnapshot,
    pub saved_assets: Vec<Attachment>,
    pub current: Option<SheetSnapshot>,
    pub current_trashed: bool,
    pub current_assets: Vec<Attachment>,
}

fn reader(path: &Path) -> Result<Connection, StoreError> {
    if !path.symlink_metadata()?.is_file() {
        return Err(StoreError::IntegrityFailed("invalid note database".into()));
    }
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    conn.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON")?;
    Ok(conn)
}

fn attachments(conn: &Connection, id: &SheetId) -> Result<Vec<Attachment>, StoreError> {
    Ok(conn
        .prepare(
            "SELECT DISTINCT a.original_name, a.byte_len, a.sha256
         FROM asset_refs r JOIN assets a ON a.sha256=r.sha256
         WHERE r.owner_kind='sheet' AND r.owner_id=?1 AND r.role<>'history'
         ORDER BY a.original_name,a.sha256",
        )?
        .query_map([&id.0], |r| {
            Ok(Attachment {
                name: r.get(0)?,
                bytes: r.get(1)?,
                sha256: r.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

impl BackupManager {
    pub fn find_notes(
        &self,
        title: &str,
        offset: usize,
        mut include: impl FnMut(i64) -> bool,
    ) -> Result<NotePage, StoreError> {
        let needle = title.trim().to_lowercase();
        let mut skip = offset;
        let mut page = NotePage::default();
        for backup in self.list_backups()?.into_iter().rev() {
            if !include(backup.created_at_secs) {
                continue;
            }
            let available = NOTES_PER_PAGE + 1 - page.items.len();
            match self.note_hits(&backup, &needle, skip, available) {
                Ok((hits, left)) => {
                    skip = left;
                    page.items.extend(hits);
                    if page.items.len() > NOTES_PER_PAGE {
                        page.items.pop();
                        page.more = true;
                        break;
                    }
                }
                Err(_) => page.unreadable += 1,
            }
        }
        Ok(page)
    }

    fn note_hits(
        &self,
        backup: &BackupManifest,
        needle: &str,
        mut skip: usize,
        limit: usize,
    ) -> Result<(Vec<BackupNote>, usize), StoreError> {
        let db = self.backup_root.join(&backup.id).join("library.sqlite");
        let conn = reader(&db)?;
        if sha256_file(&db)? != backup.db_sha256 {
            return Err(StoreError::IntegrityFailed(
                "backup database changed".into(),
            ));
        }
        let indexed = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='sheet_index')",
            [],
            |r| r.get::<_, bool>(0),
        )?;
        let (title, join) = if indexed {
            (
                "i.title",
                "LEFT JOIN sheet_index i ON i.sheet_id=s.id AND i.rev=s.head_rev",
            )
        } else {
            ("NULL", "")
        };
        let mut stmt = conn.prepare(&format!(
            "SELECT s.id,s.deleted,{title} FROM sheets s {join} ORDER BY s.updated_at DESC,s.id"
        ))?;
        let mut rows = stmt.query([])?;
        let mut hits = Vec::new();
        while let Some(row) = rows.next()? {
            let sheet = SheetId(row.get(0)?);
            let title = if let Some(title) = row.get::<_, Option<String>>(2)? {
                title
            } else {
                let snap = load_snapshot_including_trash(&conn, &sheet)?;
                crate::library::derive_clean_title_and_preview(&snap).0
            };
            if !title.to_lowercase().contains(needle) {
                continue;
            }
            if skip > 0 {
                skip -= 1;
                continue;
            }
            hits.push(BackupNote {
                backup: backup.id.clone(),
                db_sha256: backup.db_sha256.clone(),
                time: backup.created_at_secs,
                sheet,
                title,
                trashed: row.get(1)?,
            });
            if hits.len() == limit {
                break;
            }
        }
        Ok((hits, skip))
    }

    pub fn preview_note(
        &self,
        store: &WriterStore,
        hit: &BackupNote,
    ) -> Result<NotePreview, StoreError> {
        let verified = self.verify_backup(&hit.backup)?;
        hit.check(&verified)?;
        let saved_db = reader(&self.backup_root.join(&hit.backup).join("library.sqlite"))?;
        let saved = load_snapshot_including_trash(&saved_db, &hit.sheet)?;
        let saved_assets = attachments(&saved_db, &hit.sheet)?;
        let conn = reader(store.db_path())?;
        let txn = conn.unchecked_transaction()?;
        let deleted = txn
            .query_row(
                "SELECT deleted FROM sheets WHERE id=?1",
                [&hit.sheet.0],
                |r| r.get::<_, bool>(0),
            )
            .optional()?;
        let current = deleted
            .map(|_| load_snapshot_including_trash(&txn, &hit.sheet))
            .transpose()?;
        let current_assets = attachments(&txn, &hit.sheet)?;
        Ok(NotePreview {
            saved,
            saved_assets,
            current,
            current_trashed: deleted == Some(true),
            current_assets,
        })
    }

    pub fn import_note(
        &self,
        store: &WriterStore,
        hit: &BackupNote,
        now_secs: i64,
    ) -> Result<SheetSnapshot, StoreError> {
        self.import_checked(
            store,
            &hit.backup,
            &hit.sheet,
            GroupId("inbox".into()),
            now_secs,
            Some(hit),
        )
    }
}

impl BackupNote {
    pub(super) fn check(&self, manifest: &BackupManifest) -> Result<(), StoreError> {
        if self.backup != manifest.id
            || self.db_sha256 != manifest.db_sha256
            || self.time != manifest.created_at_secs
        {
            return Err(StoreError::IntegrityFailed(
                "Backup changed · 备份已变化，请重新查找".into(),
            ));
        }
        Ok(())
    }
}
