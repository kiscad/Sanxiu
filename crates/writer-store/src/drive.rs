//! Portable Vault snapshots. Serialize only durable rows in canonical key order
//! followed by referenced blobs, never arbitrary SQLite files, SQL or paths.
//! Remote data gets bound to statements in a fresh, locally defined schema.
mod merge;
pub mod repository;
pub use merge::{
    ConflictDetails, MergeConflict, MergePolicy, MergeReport, NoteChoice, NoteChoices,
};

use crate::backup::{BackupManager, BackupSource, copy_blob, snapshot_assets};
use crate::schema::{self, StoreError};
use crate::space::{self, Area};
use crate::writer_queue::WriterStore;
use flate2::{Compression, bufread::ZlibDecoder, write::ZlibEncoder};
use rusqlite::{
    Connection, OpenFlags, params_from_iter,
    types::{ToSqlOutput, ValueRef},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
use tempfile::{NamedTempFile, TempDir};

const MAGIC: &[u8] = b"SANXIU-VAULT\x01";
pub const BUNDLE_VERSION: u32 = 1;
pub const MAX_BUNDLE_BYTES: u64 = 64 * 1024 * 1024 * 1024;
const MAX_ROW: usize = 64 * 1024 * 1024;
// Stable v1 wire order. All identifiers come from this list. The names of
// DB tables and columns cannot be chosen by a remote client.
const TABLES: &[(&str, &str, &str)] = &[
    ("spaces", "id", "id,kind,name,sort_order"),
    (
        "nodes",
        "id",
        "id,space_id,parent_id,kind,name,manual_order,sort_mode,archived,deleted",
    ),
    (
        "sheets",
        "id",
        "id,group_id,manual_order,markup,material,favorite,created_at,updated_at,head_rev,checkpoint_rev,deleted",
    ),
    (
        "checkpoints",
        "sheet_id,rev",
        "sheet_id,rev,source,objects_json,checksum",
    ),
    (
        "changes",
        "sheet_id,rev",
        "sheet_id,rev,base_rev,tx_id,tx_json,created_at",
    ),
    (
        "versions",
        "id",
        "id,sheet_id,rev,label,source,objects_json,created_at",
    ),
    (
        "objects",
        "id",
        "id,sheet_id,start_byte,end_byte,kind,payload_json",
    ),
    (
        "assets",
        "sha256",
        "sha256,mime,byte_len,original_name,created_at",
    ),
    (
        "asset_refs",
        "sha256,owner_kind,owner_id,role",
        "sha256,owner_kind,owner_id,role",
    ),
    (
        "glue_members",
        "chain_id,seq",
        "chain_id,group_id,sheet_id,seq",
    ),
    (
        "trash",
        "entity_id",
        "entity_id,entity_kind,original_parent_id,original_order,batch_id,deleted_at",
    ),
    (
        "keywords",
        "id",
        "id,scope_id,name,match_key,color,favorite",
    ),
    ("sheet_goals", "sheet_id", "sheet_id,words,direction"),
    ("sheet_pins", "sheet_id", "sheet_id,group_id,slot"),
    (
        "sheet_keywords",
        "sheet_id,keyword_id",
        "sheet_id,keyword_id",
    ),
    ("filters", "id", "id,parent_group_id,name,definition_json"),
    // Optional final section. Omit even its terminator when empty to keep
    // legacy digests and wire bytes stable for every unaffected vault.
    (
        "unbound_asset_uris",
        "sheet_id,rev,sha256",
        "sheet_id,rev,sha256",
    ),
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BundleManifest {
    pub version: u32,
    /// Canonical durable rows incl. immutable asset keys, independent of
    /// timestamps on the bundle, SQLite page layout and local UI state.
    pub digest: String,
    pub sha256: String,
    pub bytes: u64,
    pub sheets: u64,
    pub assets: u64,
    pub created_at_secs: i64,
}

pub struct VaultBundle;

/// Check data_version on the same read-only connection each time. Never
/// compare values between connections or hold a read transaction while idle.
pub(crate) struct DigestCache {
    db: Connection,
    last: Option<(i64, String, u64)>,
}

fn invalid(message: &str) -> StoreError {
    StoreError::IntegrityFailed(message.into())
}
fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn replace_local_id(conn: &Connection, id: &str) -> Result<(), StoreError> {
    if conn.execute("UPDATE schema_meta SET value=?1 WHERE key='local_id'", [id])? != 1 {
        return Err(invalid("missing local library identity"));
    }
    Ok(())
}

impl VaultBundle {
    pub fn local_id(vault: &Path) -> Result<String, StoreError> {
        Self::read_identity(vault, false)
    }

    /// Stable only for display. Never use this value to look up permissions.
    pub fn sync_origin_id(vault: &Path) -> Result<String, StoreError> {
        Self::read_identity(vault, true)
    }

    fn read_identity(vault: &Path, origin: bool) -> Result<String, StoreError> {
        let db = Connection::open_with_flags(
            vault.join("library.sqlite"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let id: String = db.query_row(
            "SELECT value FROM schema_meta WHERE key='local_id' OR (?1 AND key='sync_origin_id')
             ORDER BY key='sync_origin_id' DESC LIMIT 1",
            [origin],
            |r| r.get(0),
        )?;
        uuid::Uuid::parse_str(&id).map_err(|_| invalid("invalid local library identity"))?;
        Ok(id)
    }

    /// A confirmed first publication or an identical-content join needs no
    /// replacement, but must still revoke grants in every other profile.
    /// Preserve the optional label already attached to the first publication.
    pub fn renew_sync_identity(store: &WriterStore) -> Result<(), StoreError> {
        let id = uuid::Uuid::new_v4().to_string();
        let next = id.clone();
        let result = store.write(move |conn| {
            conn.execute(
                "INSERT OR IGNORE INTO schema_meta(key,value)
                 SELECT 'sync_origin_id',value FROM schema_meta WHERE key='local_id'",
                [],
            )?;
            replace_local_id(conn, &next)
        });
        if matches!(&result, Err(StoreError::InjectedFault(stage)) if stage == "after_commit_before_ack")
            && Self::local_id(parent(store.db_path()))? == id
        {
            return Ok(());
        }
        result
    }
    /// Use the same fenced, asset-leased online backup as local recovery.
    /// Staging under a private directory avoids rotating existing backups.
    pub fn create(
        store: &WriterStore,
        output: impl AsRef<Path>,
        now_secs: i64,
    ) -> Result<BundleManifest, StoreError> {
        if store.is_read_only() {
            return Err(StoreError::ReadOnly);
        }
        let output = output.as_ref();
        let directory = parent(output);
        fs::create_dir_all(directory)?;
        // The full local backup includes private state. Keep it in the Vault
        // even when the caller places the output in a shared directory.
        let staging = staging_dir(parent(store.db_path()))?;
        let backup = BackupManager::new(staging.path())?.create_backup(store, now_secs, true)?;
        let root = staging.path().join(backup.id);
        let db = Connection::open_with_flags(
            root.join("library.sqlite"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        validate_content(&db)?;
        let size = space::database_bytes(&db)?.saturating_add(space::attachment_bytes(&db, None)?);
        space::require(&[(Area::Output, directory, size)])?;
        let mut tmp = NamedTempFile::new_in(directory)?;
        let mut out = BufWriter::new(&mut tmp);
        out.write_all(MAGIC)?;
        out.write_all(&now_secs.to_le_bytes())?;
        // Adjacent checkpoints share most of their text. Compress durable
        // rows as a stream, leaving attachments independently verifiable.
        let sizes = out.stream_position()?;
        out.write_all(&[0; 16])?;
        let mut rows = ZlibEncoder::new(&mut out, Compression::fast());
        let digest = encode(&db, &mut rows)?;
        let expanded = rows.total_in();
        rows.finish()?;
        let end = out.stream_position()?;
        let packed = end - sizes - 16;
        if expanded > MAX_BUNDLE_BYTES {
            return Err(invalid("vault exceeds expansion limit"));
        }
        out.seek(SeekFrom::Start(sizes))?;
        out.write_all(&packed.to_le_bytes())?;
        out.write_all(&expanded.to_le_bytes())?;
        out.seek(SeekFrom::Start(end))?;
        for sha in &backup.assets {
            let mut file = File::open(root.join("assets").join(&sha[..2]).join(sha))?;
            let bytes = file.metadata()?.len();
            if bytes
                != db.query_row("SELECT byte_len FROM assets WHERE sha256=?1", [sha], |r| {
                    r.get::<_, u64>(0)
                })?
            {
                return Err(invalid("asset metadata length mismatch"));
            }
            out.write_all(&bytes.to_le_bytes())?;
            if io::copy(&mut file, &mut out)? != bytes {
                return Err(invalid("snapshot changed during transfer"));
            }
        }
        out.flush()?;
        #[cfg(test)]
        space::fault("pack")?;
        drop(out);
        let bytes = tmp.as_file().metadata()?.len() + 32;
        if bytes > MAX_BUNDLE_BYTES {
            return Err(invalid("vault exceeds bundle limit"));
        }
        let mut hash = Sha256::new();
        io::copy(&mut File::open(tmp.path())?, &mut hash)?;
        let trailer = hash.clone().finalize();
        tmp.write_all(&trailer)?;
        hash.update(trailer);
        let manifest = BundleManifest {
            version: BUNDLE_VERSION,
            digest,
            bytes,
            sha256: format!("{:x}", hash.finalize()),
            sheets: db.query_row("SELECT count(*) FROM sheets", [], |r| r.get(0))?,
            assets: backup.assets.len() as u64,
            created_at_secs: now_secs,
        };
        tmp.as_file().sync_all()?;
        tmp.persist_noclobber(output).map_err(|e| e.error)?;
        File::open(directory)?.sync_all()?;
        Ok(manifest)
    }

    pub fn logical_digest(store: &WriterStore) -> Result<String, StoreError> {
        Self::local_summary(store).map(|(digest, _)| digest)
    }

    pub fn local_summary(store: &WriterStore) -> Result<(String, u64), StoreError> {
        store.flush()?;
        let mut slot = store
            .digest_cache
            .lock()
            .map_err(|_| invalid("digest cache unavailable"))?;
        if slot.is_none() {
            *slot = Some(DigestCache {
                db: Connection::open_with_flags(store.db_path(), OpenFlags::SQLITE_OPEN_READ_ONLY)?,
                last: None,
            });
        }
        let cache = slot.as_mut().unwrap();
        let version: i64 = cache
            .db
            .query_row("PRAGMA data_version", [], |r| r.get(0))?;
        if let Some((last, digest, sheets)) = &cache.last
            && version == *last
        {
            return Ok((digest.clone(), *sheets));
        }
        // One snapshot even if another process writes between tables.
        let tx = cache.db.transaction()?;
        let digest = encode(&tx, &mut io::sink())?;
        let sheets = tx.query_row("SELECT count(*) FROM sheets", [], |r| r.get(0))?;
        tx.commit()?;
        cache.last = Some((version, digest.clone(), sheets));
        Ok((digest, sheets))
    }

    pub fn verify(path: impl AsRef<Path>, max_bytes: u64) -> Result<BundleManifest, StoreError> {
        let dir = staging_dir(&std::env::temp_dir())?;
        unpack(path.as_ref(), dir.path(), max_bytes, Area::Temp)
    }

    /// Display only a bounded title sample, derived in a private staging
    /// database from a verified bundle. Never trust a remote search index.
    pub fn title_sample(path: impl AsRef<Path>, max_bytes: u64) -> Result<Vec<String>, StoreError> {
        let dir = staging_dir(&std::env::temp_dir())?;
        unpack(path.as_ref(), dir.path(), max_bytes, Area::Temp)?;
        let db = Connection::open_with_flags(
            dir.path().join("library.sqlite"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        Self::recent_titles(&db)
    }

    /// Use the same ordering, cap and trash filter as the verified remote sample.
    pub fn local_titles(store: &WriterStore) -> Result<Vec<String>, StoreError> {
        store.flush()?;
        let db = Connection::open_with_flags(store.db_path(), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        Self::recent_titles(&db)
    }

    fn recent_titles(db: &Connection) -> Result<Vec<String>, StoreError> {
        Ok(db
            .prepare(
                "SELECT substr(i.title,1,80) FROM sheets s JOIN sheet_index i ON i.sheet_id=s.id
             WHERE s.deleted=0 ORDER BY s.updated_at DESC,s.id LIMIT 5",
            )?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?)
    }

    /// Publish only a fully verified new vault. A nonempty target is never
    /// replaced, even if a file appears while the bundle is being decoded.
    pub fn restore(
        path: impl AsRef<Path>,
        target: impl AsRef<Path>,
        max_bytes: u64,
    ) -> Result<WriterStore, StoreError> {
        let target = target.as_ref();
        if target.try_exists()?
            && (!target.symlink_metadata()?.is_dir() || fs::read_dir(target)?.next().is_some())
        {
            return Err(invalid("restore requires a clean destination"));
        }
        let base = parent(target);
        fs::create_dir_all(base)?;
        let stage = staging_dir(base)?;
        unpack(path.as_ref(), stage.path(), max_bytes, Area::Output)?;
        File::open(stage.path())?.sync_all()?;
        fs::rename(stage.path(), target)?;
        let _ = stage.keep();
        File::open(base)?.sync_all()?;
        WriterStore::open(target)
    }

    /// Apply a fully validated snapshot only to the exact local state that
    /// was compared to the remote. Never swap files below a running writer.
    pub fn apply(
        store: &WriterStore,
        path: impl AsRef<Path>,
        expected_local_digest: &str,
        max_bytes: u64,
    ) -> Result<BundleManifest, StoreError> {
        Self::apply_with_source(
            store,
            path,
            expected_local_digest,
            max_bytes,
            BackupSource::Sync,
        )
    }

    /// Explicit replacement and conflict decisions retain protected backups.
    pub fn apply_with_source(
        store: &WriterStore,
        path: impl AsRef<Path>,
        expected_local_digest: &str,
        max_bytes: u64,
        source: BackupSource,
    ) -> Result<BundleManifest, StoreError> {
        if store.is_read_only() {
            return Err(StoreError::ReadOnly);
        }
        if !matches!(
            source,
            BackupSource::Sync | BackupSource::BeforeJoin | BackupSource::BeforeConflict
        ) {
            return Err(invalid("invalid sync backup source"));
        }
        let dir = staging_dir(parent(store.db_path()))?;
        let manifest = unpack(path.as_ref(), dir.path(), max_bytes, Area::Vault)?;
        let expected = expected_local_digest.to_owned();
        let db = store.db_path().to_owned();
        let assets = store.assets().clone();
        let _lease = assets.acquire_lease(uuid::Uuid::new_v4().to_string());
        let incoming = manifest.digest.clone();
        let result = store.write(move |conn| {
            if encode(conn, &mut io::sink())? != expected {
                return Err(invalid("local vault changed during synchronization"));
            }
            let root = parent(&db);
            let backup_dir = root.join("backups");
            let pool = backup_dir.join("objects-v1");
            let previous = space::database_bytes(conn)?;
            let copy = space::attachment_bytes(
                conn,
                (source == BackupSource::Sync).then_some(pool.as_path()),
            )?;
            let src = Connection::open_with_flags(
                dir.path().join("library.sqlite"),
                OpenFlags::SQLITE_OPEN_READ_ONLY,
            )?;
            let incoming_db = space::database_bytes(&src)?;
            let missing = space::attachment_bytes(&src, Some(assets.root()))?;
            space::require(&[
                (Area::Backup, &backup_dir, previous.saturating_add(copy)),
                (Area::Vault, root, previous.saturating_add(incoming_db)),
                (Area::Vault, assets.root(), missing),
            ])?;
            // Already holding BEGIN IMMEDIATE. As for schema upgrades, snapshot
            // the previous committed state with a separate reader and no rotation.
            BackupManager::before_replacement(&db, source)?;
            for sha in snapshot_assets(&dir.path().join("library.sqlite"))? {
                if assets.verify_blob(&sha)? {
                    continue;
                }
                let blob = assets.stage(&sha)?;
                copy_blob(
                    &dir.path().join("assets").join(&sha[..2]).join(&sha),
                    blob.path(),
                    &sha,
                )?;
                assets.publish(blob, &sha)?;
            }
            clear(conn)?;
            #[cfg(test)]
            space::fault("replace")?;
            for &(table, _, columns) in TABLES {
                let mut stmt = src.prepare(&format!("SELECT {columns} FROM {table}"))?;
                let n = stmt.column_count();
                let mut insert = inserter(conn, table, columns, n)?;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    let vals = (0..n)
                        .map(|i| row.get_ref(i).map(ToSqlOutput::Borrowed))
                        .collect::<Result<Vec<_>, _>>()?;
                    insert.execute(params_from_iter(vals))?;
                }
            }
            rebuild(conn)?;
            if encode(conn, &mut io::sink())? != incoming {
                return Err(invalid("imported vault digest mismatch"));
            }
            // Joining a new destination replaces the vault in place. Revoke
            // the old background grant in the very same transaction. Until
            // the desktop persists a binding for the new identity, reopening
            // this vault (including in another profile) is unbound. Normal
            // pulls and conflict resolutions keep the existing identity.
            if source == BackupSource::BeforeJoin {
                conn.execute("DELETE FROM schema_meta WHERE key='sync_origin_id'", [])?;
                replace_local_id(conn, &uuid::Uuid::new_v4().to_string())?;
            }
            Ok(())
        });
        #[cfg(test)]
        if result.is_ok() {
            space::fault("committed")?;
        }
        // Reconcile a lost acknowledgement only if this operation actually
        // reached the commit and we can see the expected incoming state.
        if let Err(err) = result
            && (!matches!(&err, StoreError::InjectedFault(stage) if stage == "after_commit_before_ack")
                || Self::logical_digest(store)? != manifest.digest)
        {
            return Err(err);
        }
        // Cleanup is maintenance after a successful commit. Never report a
        // committed import as failed or rotate during a failed replacement.
        if source == BackupSource::Sync
            && let Err(error) = BackupManager::new(parent(store.db_path()).join("backups"))
                .and_then(|manager| manager.rotate_backups())
        {
            tracing::warn!(%error, "automatic backup cleanup deferred");
        }
        Ok(manifest)
    }
}

fn clear(c: &Connection) -> Result<(), StoreError> {
    c.execute_batch("PRAGMA defer_foreign_keys=ON;")?;
    for &(table, _, _) in TABLES.iter().rev() {
        c.execute(&format!("DELETE FROM {table}"), [])?;
    }
    Ok(())
}
fn inserter<'a>(
    db: &'a Connection,
    table: &str,
    columns: &str,
    n: usize,
) -> Result<rusqlite::Statement<'a>, StoreError> {
    let slots = vec!["?"; n].join(",");
    Ok(db.prepare(&format!("INSERT INTO {table} ({columns}) VALUES ({slots})"))?)
}
// An otherwise valid SQLite row can still hold an unusable object (including
// embedded documents) or refer to a blob the sender never registered.
pub(crate) fn validate_content(db: &Connection) -> Result<(), StoreError> {
    if !db
        .prepare(
            "SELECT 1 FROM nodes WHERE id='inbox'
                AND EXISTS (SELECT 1 FROM spaces WHERE id='notes')
                AND EXISTS (SELECT 1 FROM spaces WHERE id='projects')",
        )?
        .exists([])?
        || db
            .prepare("SELECT 1 FROM sheets WHERE checkpoint_rev<>head_rev OR head_rev<0")?
            .exists([])?
        || db
            .prepare(
                "SELECT 1 FROM sheet_pins p JOIN sheets s ON s.id=p.sheet_id
                      WHERE p.group_id<>s.group_id OR s.deleted<>0",
            )?
            .exists([])?
        || db
            .prepare(
                "WITH RECURSIVE roots(id) AS (
                        SELECT id FROM nodes WHERE parent_id IS NULL
                        UNION SELECT n.id FROM nodes n JOIN roots r ON n.parent_id=r.id
                      ) SELECT 1 FROM nodes WHERE id NOT IN (SELECT id FROM roots)",
            )?
            .exists([])?
    {
        return Err(invalid("invalid hierarchy, sheet revision or pin"));
    }
    let mut stmt = db.prepare(
        "SELECT source,objects_json FROM checkpoints
        UNION ALL SELECT source,objects_json FROM versions",
    )?;
    let mut rows = stmt.query([])?;
    let mut references = db.prepare("SELECT 1 FROM asset_refs WHERE sha256=?1")?;
    while let Some(row) = rows.next()? {
        let source: String = row.get(0)?;
        let json: String = row.get(1)?;
        let objects: Vec<writer_core::InlineObject> = serde_json::from_str(&json)?;
        let mut pending = vec![(source.as_str(), &objects)];
        while let Some((source, list)) = pending.pop() {
            for object in list {
                use writer_core::ObjectKind;
                if source.get(object.byte_range()).is_none() {
                    return Err(invalid("invalid object range"));
                }
                match &object.kind {
                    ObjectKind::Image {
                        asset: Some(hash), ..
                    } if !references.exists([&hash.0])? => {
                        return Err(invalid("image missing asset reference"));
                    }
                    ObjectKind::Footnote { body } | ObjectKind::Annotation { note: body } => {
                        pending.push((&body.source, &body.objects));
                    }
                    ObjectKind::Table { rows, .. }
                        if rows.is_empty()
                            || rows[0].is_empty()
                            || rows.iter().any(|r| r.len() != rows[0].len()) =>
                    {
                        return Err(invalid("invalid table geometry"));
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

fn rebuild(db: &Connection) -> Result<(), StoreError> {
    if db.prepare("PRAGMA foreign_key_check")?.exists([])? {
        return Err(invalid("missing library root or reference"));
    }
    crate::library::backfill(db)?;
    crate::documents::backfill(db, false)?;
    Ok(())
}

fn staging_dir(directory: &Path) -> io::Result<TempDir> {
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    builder.prefix(".sanxiu-sync-").tempdir_in(directory)
}

// Nullable strings and integers are the only durable SQLite field types in
// this version. Tables end with a zero-length marker; each row is bounded.
fn encode(c: &Connection, out: &mut impl Write) -> Result<String, StoreError> {
    if schema::schema_version(c)? != Some(schema::CURRENT_SCHEMA_VERSION) {
        return Err(invalid("unsupported vault schema"));
    }
    let mut digest = Sha256::new();
    let mut row_bytes = Vec::new();
    for &(table, key, columns) in TABLES {
        if table == "unbound_asset_uris"
            && (!crate::assets::tracks_unbound(c)?
                || !c
                    .prepare("SELECT 1 FROM unbound_asset_uris LIMIT 1")?
                    .exists([])?)
        {
            continue;
        }
        let mut q = c.prepare(&format!("SELECT {columns} FROM {table} ORDER BY {key}"))?;
        let n = q.column_count();
        let mut rows = q.query([])?;
        while let Some(row) = rows.next()? {
            row_bytes.clear();
            for i in 0..n {
                match row.get_ref(i)? {
                    ValueRef::Null if i == 0 => return Err(invalid("missing primary key")),
                    ValueRef::Null => row_bytes.push(0),
                    ValueRef::Integer(v) => {
                        row_bytes.push(1);
                        row_bytes.extend(v.to_le_bytes());
                    }
                    ValueRef::Text(t) => {
                        if row_bytes.len() + t.len() + 5 > MAX_ROW {
                            return Err(invalid("bundle row too large"));
                        }
                        row_bytes.push(2);
                        row_bytes.extend((t.len() as u32).to_le_bytes());
                        row_bytes.extend(t);
                    }
                    _ => return Err(invalid("unsupported vault field type")),
                }
            }
            if row_bytes.len() > MAX_ROW {
                return Err(invalid("bundle row too large"));
            }
            let len = (row_bytes.len() as u32).to_le_bytes();
            for bytes in [&len[..], &row_bytes] {
                digest.update(bytes);
                out.write_all(bytes)?;
            }
        }
        digest.update([0u8; 4]);
        out.write_all(&[0; 4])?;
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn read<const N: usize>(input: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}
fn decode(c: &Connection, input: &mut io::Take<impl Read>) -> Result<(), StoreError> {
    clear(c)?;
    let mut buf = Vec::new();
    for &(table, _, columns) in TABLES {
        if table == "unbound_asset_uris" && input.limit() == 0 {
            break;
        }
        let n = columns.split(',').count();
        let mut insert = inserter(c, table, columns, n)?;
        let mut empty_extension = table == "unbound_asset_uris";
        loop {
            let len = u32::from_le_bytes(read(input)?) as usize;
            if len == 0 {
                if empty_extension {
                    return Err(invalid("empty attachment URI extension"));
                }
                break;
            }
            if len > MAX_ROW || (len as u64) > input.limit() {
                return Err(invalid("bundle row too large"));
            }
            buf.resize(len, 0);
            input.read_exact(&mut buf)?;
            let mut row = buf.as_slice();
            let mut fields = Vec::with_capacity(n);
            for _ in 0..n {
                let value = match read::<1>(&mut row)?[0] {
                    0 => ValueRef::Null,
                    1 => ValueRef::Integer(i64::from_le_bytes(read(&mut row)?)),
                    2 => {
                        let size = u32::from_le_bytes(read(&mut row)?) as usize;
                        let (text, rest) = row
                            .split_at_checked(size)
                            .ok_or_else(|| invalid("truncated field"))?;
                        row = rest;
                        std::str::from_utf8(text).map_err(|_| invalid("invalid vault text"))?;
                        ValueRef::Text(text)
                    }
                    _ => return Err(invalid("unsupported bundle field type")),
                };
                fields.push(ToSqlOutput::Borrowed(value));
            }
            if !row.is_empty() {
                return Err(invalid("wrong number of row fields"));
            }
            insert.execute(params_from_iter(fields))?;
            empty_extension = false;
        }
    }
    validate_content(c)?;
    rebuild(c)
}

// Hash exactly the bytes being parsed, including on non-seekable reads.
struct HashReader<R> {
    input: R,
    hash: Sha256,
}
impl<R: Read> Read for HashReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.input.read(buf)?;
        self.hash.update(&buf[..n]);
        Ok(n)
    }
}

fn unpack(
    path: &Path,
    root: &Path,
    max_bytes: u64,
    area: Area,
) -> Result<BundleManifest, StoreError> {
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    let bytes = metadata.len();
    if !metadata.is_file() || bytes > max_bytes.min(MAX_BUNDLE_BYTES) || bytes < 64 {
        return Err(invalid("invalid vault bundle size"));
    }
    let mut input = HashReader {
        input: BufReader::new(file).take(bytes),
        hash: Sha256::new(),
    };
    if read::<{ MAGIC.len() }>(&mut input)? != MAGIC {
        return Err(invalid("unsupported bundle version"));
    }
    let created_at_secs = i64::from_le_bytes(read(&mut input)?);
    let packed = u64::from_le_bytes(read(&mut input)?);
    let expanded = u64::from_le_bytes(read(&mut input)?);
    if packed > input.input.limit().saturating_sub(32) || expanded > MAX_BUNDLE_BYTES {
        return Err(invalid("invalid compressed vault size"));
    }
    // SQLite staging can temporarily hold a full WAL beside the rebuilt database.
    let required = bytes
        .saturating_sub(packed)
        .saturating_add(expanded.saturating_mul(2));
    space::require(&[(area, root, required)])?;
    let db = root.join("library.sqlite");
    let conn = Connection::open(&db)?;
    schema::init_schema(&conn)?;
    let tx = schema::write_transaction(&conn)?;
    let mut rows = ZlibDecoder::new(BufReader::new((&mut input).take(packed))).take(expanded);
    decode(&tx, &mut rows)?;
    #[cfg(test)]
    space::fault("unpack")?;
    let mut decoder = rows.into_inner();
    if decoder.read(&mut [0])? != 0
        || decoder.total_out() != expanded
        || decoder.total_in() != packed
    {
        return Err(invalid("invalid compressed vault data"));
    }
    let digest = encode(&tx, &mut io::sink())?;
    let sheets = tx.query_row("SELECT count(*) FROM sheets", [], |r| r.get(0))?;
    tx.commit()?;
    let hashes = snapshot_assets(&db)?;
    let assets = root.join("assets");
    fs::create_dir(&assets)?;
    let mut size = conn.prepare("SELECT byte_len FROM assets WHERE sha256=?1")?;
    for hash in &hashes {
        let n = u64::from_le_bytes(read(&mut input)?);
        let expected: u64 = size.query_row([hash], |r| r.get(0))?;
        if n != expected || n > input.input.limit().saturating_sub(32) {
            return Err(invalid("invalid blob size"));
        }
        let dir = assets.join(&hash[..2]);
        fs::create_dir_all(&dir)?;
        let mut out = File::create_new(dir.join(hash))?;
        let mut blob = HashReader {
            input: (&mut input).take(n),
            hash: Sha256::new(),
        };
        if io::copy(&mut blob, &mut out)? != n || format!("{:x}", blob.hash.finalize()) != *hash {
            return Err(invalid("asset checksum mismatch"));
        }
        out.sync_all()?;
        File::open(dir)?.sync_all()?;
    }
    File::open(assets)?.sync_all()?;
    let payload_hash = input.hash.clone().finalize();
    if read::<32>(&mut input)?[..] != payload_hash[..]
        || input.input.limit() != 0
        || input.input.into_inner().read(&mut [0])? != 0
    {
        return Err(invalid("vault bundle checksum mismatch or unexpected data"));
    }
    Ok(BundleManifest {
        version: BUNDLE_VERSION,
        digest,
        bytes,
        created_at_secs,
        sheets,
        assets: hashes.len() as u64,
        sha256: format!("{:x}", input.hash.finalize()),
    })
}
