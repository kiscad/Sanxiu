//! A read-only inventory of registered assets. Destructive cleanup is bound
//! to the candidate list shown to the user and is rechecked under GC locks.
use super::*;
use crate::writer_queue::WriterStore;
use rusqlite::OpenFlags;
use std::{
    collections::{BTreeMap, HashSet},
    os::unix::fs::MetadataExt,
    time::SystemTime,
};
use writer_core::{SheetId, model::AssetMetadata};

impl AssetStore {
    /// Separate explicit staged imports and managed files from literal URLs.
    /// A file with the same digest can belong to a different draft or vault.
    pub fn recovery_assets(
        &self,
        draft: &writer_core::SheetSnapshot,
        base: Option<(writer_core::Revision, [u8; 32])>,
        pending: &[PendingAsset],
    ) -> Result<(BTreeMap<String, AssetMetadata>, Vec<String>), StoreError> {
        use rusqlite::OptionalExtension;
        let source = draft.text_string();
        let refs = references::collect(&source, &draft.objects);
        let mut files = BTreeMap::new();
        let mut literals = Vec::new();
        if refs.is_empty() {
            return Ok((files, literals));
        }
        let objects = references::collect("", &draft.objects);
        let db = self
            .root
            .parent()
            .filter(|_| self.root.ends_with("assets"))
            .and_then(|dir| {
                crate::library::LibraryRepository::read_only(dir.join("library.sqlite"))
                    .open_conn()
                    .ok()
            });
        let tx = db
            .as_ref()
            .map(|db| db.unchecked_transaction())
            .transpose()?;
        let saved = if let Some(conn) = &tx {
            let checksum =
                crate::writer_queue::sha256_str(&source, &serde_json::to_string(&draft.objects)?);
            conn.prepare(
                "SELECT 1 FROM sheets s JOIN checkpoints c ON s.id=c.sheet_id
                 WHERE s.id=?1 AND c.rev=?2 AND c.checksum=?3 AND s.markup=?4 AND s.created_at=?5",
            )?
            .exists(params![
                draft.id.0,
                draft.rev.0,
                checksum,
                draft.markup,
                draft.created_at
            ])?
        } else {
            false
        };
        // A draft ahead of storage may inherit literal links from its exact
        // edit base. A replaced note or a different edit at the same revision
        // must not lend its marks to this draft.
        let previous = if let (Some(conn), Some((rev, content))) = (&tx, base)
            && !saved
            && rev < draft.rev
        {
            crate::writer_queue::load_snapshot_including_trash(conn, &draft.id)
                .ok()
                .filter(|s| {
                    s.rev == rev && s.created_at == draft.created_at && s.content_id() == content
                })
        } else {
            None
        };
        let marked_rev = saved
            .then_some(draft.rev)
            .or_else(|| previous.as_ref().map(|s| s.rev));
        let inherited = previous
            .map(|s| references::collect(&s.text_string(), &s.objects))
            .unwrap_or_default();
        let tracked = tx
            .as_deref()
            .map(tracks_unbound)
            .transpose()?
            .unwrap_or(false);
        for hash in refs.into_keys() {
            if let Some(asset) = pending.iter().find(|a| a.hash() == hash) {
                asset.check_vault(self)?;
                files.insert(hash, asset.metadata.clone());
                continue;
            }
            let plain = !objects.contains_key(&hash);
            if let Some(conn) = &tx {
                if plain && tracked && let Some(rev) = marked_rev && conn.prepare_cached(
                    "SELECT 1 FROM unbound_asset_uris WHERE sheet_id=?1 AND rev=?2 AND sha256=?3"
                )?.exists(params![draft.id.0, rev.0, hash])? {
                    literals.push(hash);
                    continue;
                }
                if let Some(meta) = conn
                    .prepare_cached("SELECT original_name,mime FROM assets WHERE sha256=?1")?
                    .query_row([&hash], |r| {
                        Ok(AssetMetadata {
                            name: r.get(0)?,
                            mime: r.get(1)?,
                        })
                    })
                    .optional()?
                {
                    files.insert(hash, meta);
                    continue;
                }
                // A new URL in an unsaved edit has no checkpoint mark yet.
                // Even stray files must not turn it into an attachment.
                if plain
                    && !saved
                    && !inherited.contains_key(&hash)
                    && !conn
                        .prepare_cached("SELECT 1 FROM asset_refs WHERE sha256=?1")?
                        .exists([&hash])?
                {
                    literals.push(hash);
                    continue;
                }
            } else if plain && self.root.ends_with("assets") {
                return Err(StoreError::IntegrityFailed(
                    "Cannot verify draft attachment ownership · 无法核实草稿附件的归属".into(),
                ));
            }
            // A detached draft can have a private blob store but no database.
            // The caller rechecks every required file before publishing.
            files.insert(
                hash.clone(),
                AssetMetadata {
                    name: hash,
                    mime: "application/octet-stream".into(),
                },
            );
        }
        Ok((files, literals))
    }
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct AssetFile {
    pub path: PathBuf,
    pub bytes: u64,
    modified: SystemTime,
    inode: u64,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct AssetCleanup {
    root: PathBuf,
    pub files: Vec<AssetFile>,
    pub metadata: Vec<String>,
}

impl AssetStore {
    pub(super) fn cleanup_plan(&self, conn: &Connection) -> Result<AssetCleanup, StoreError> {
        validate_references(conn)?;
        if !self.root.symlink_metadata()?.is_dir() {
            return Err(StoreError::IntegrityFailed("unsafe asset root".into()));
        }
        let referenced = conn
            .prepare("SELECT DISTINCT sha256 FROM asset_refs")?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<HashSet<_>, _>>()?;
        let mut candidates = Vec::new();
        for prefix in fs::read_dir(&self.root)? {
            let prefix = prefix?;
            let name = prefix.file_name();
            let Some(name) = name.to_str() else { continue };
            if name.len() != 2
                || !name.bytes().all(|b| b.is_ascii_hexdigit())
                || !prefix.file_type()?.is_dir()
            {
                continue;
            }
            for file in fs::read_dir(prefix.path())? {
                let file = file?;
                let filename = file.file_name();
                let Some((hash, suffix)) = filename.to_str().and_then(|s| s.split_at_checked(64))
                else {
                    continue;
                };
                if valid_hash(hash)
                    && hash.starts_with(name)
                    && !referenced.contains(hash)
                    && (matches!(
                        suffix,
                        "" | ".poster.png" | ".preview.gif" | ".preview.thorvg"
                    ) || suffix
                        .strip_prefix(".frame-")
                        .and_then(|s| s.strip_suffix(".png"))
                        .is_some_and(|s| s.len() == 5 && s.bytes().all(|b| b.is_ascii_digit())))
                    && file.file_type()?.is_file()
                {
                    let metadata = file.metadata()?;
                    candidates.push(AssetFile {
                        path: file.path(),
                        bytes: metadata.len(),
                        modified: metadata.modified()?,
                        inode: metadata.ino(),
                    });
                }
            }
        }

        candidates.sort_by(|a, b| a.path.cmp(&b.path));
        let metadata = conn
            .prepare(
                "SELECT sha256 FROM assets WHERE NOT EXISTS
            (SELECT 1 FROM asset_refs r WHERE r.sha256=assets.sha256) ORDER BY sha256",
            )?
            .query_map([], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(AssetCleanup {
            root: self.root.clone(),
            files: candidates,
            metadata,
        })
    }
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct AssetLocation {
    pub sheet: Option<SheetId>,
    pub title: String,
    pub history: bool,
    pub trash: bool,
}

#[derive(Debug, Clone)]
pub struct AssetRecord {
    pub hash: String,
    pub name: String,
    pub mime: String,
    pub bytes: u64,
    pub locations: Vec<AssetLocation>,
    /// None until the user requests a full byte check.
    pub verified: Option<bool>,
}

impl WriterStore {
    pub fn asset_inventory(&self, verify: bool) -> Result<Vec<AssetRecord>, StoreError> {
        self.flush()?;
        let _lease = self.assets().acquire_lease("attachment inventory");
        let db = Connection::open_with_flags(self.db_path(), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let tx = db.unchecked_transaction()?;
        let mut records = BTreeMap::new();
        let mut query = tx.prepare(
            "SELECT a.sha256,a.original_name,a.mime,a.byte_len,
             r.owner_kind,r.owner_id,r.role='history',s.deleted,substr(c.source,1,120)
             FROM assets a LEFT JOIN asset_refs r ON r.sha256=a.sha256
             LEFT JOIN sheets s ON r.owner_kind='sheet' AND s.id=r.owner_id
             LEFT JOIN checkpoints c ON c.sheet_id=s.id AND c.rev=s.checkpoint_rev
             ORDER BY a.sha256,r.owner_id,r.role",
        )?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let hash: String = row.get(0)?;
            if !valid_hash(&hash) {
                return Err(StoreError::IntegrityFailed("invalid asset key".into()));
            }
            let entry = records.entry(hash.clone()).or_insert(AssetRecord {
                hash,
                name: row.get(1)?,
                mime: row.get(2)?,
                bytes: row.get(3)?,
                locations: Vec::new(),
                verified: None,
            });
            if let Some(owner) = row.get::<_, Option<String>>(4)? {
                let id: String = row.get(5)?;
                let title: Option<String> = row.get(8)?;
                let title = title
                    .as_deref()
                    .and_then(|s| s.lines().find(|l| !l.trim().is_empty()))
                    .map(str::to_owned)
                    .unwrap_or_else(|| id.clone());
                let location = AssetLocation {
                    sheet: (owner == "sheet").then_some(SheetId(id)),
                    title,
                    history: row.get(6)?,
                    trash: row.get::<_, Option<bool>>(7)?.unwrap_or(false),
                };
                if entry.locations.last() != Some(&location) {
                    entry.locations.push(location);
                }
            }
        }
        let mut rows: Vec<_> = records.into_values().collect();
        if verify {
            for record in &mut rows {
                record.verified =
                    Some(self.assets().checked_len(&record.hash)? == Some(record.bytes));
            }
        }
        rows.sort_by_key(|r| std::cmp::Reverse(r.bytes));
        Ok(rows)
    }

    pub fn preview_asset_cleanup(&self) -> Result<AssetCleanup, StoreError> {
        self.flush()?;
        if self.is_read_only() {
            return Err(StoreError::ReadOnly);
        }
        let db = Connection::open_with_flags(self.db_path(), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let tx = db.unchecked_transaction()?;
        self.assets().cleanup_plan(&tx)
    }

    pub fn apply_asset_cleanup(&self, plan: &AssetCleanup) -> Result<usize, StoreError> {
        self.flush()?;
        if self.is_read_only() {
            return Err(StoreError::ReadOnly);
        }
        let db = Connection::open_with_flags(self.db_path(), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        self.assets().run_cleanup(&db, Some(plan))
    }
}
