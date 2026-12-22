use crate::assets::AssetStore;
use crate::schema::StoreError;
use crate::space::{self, Area};
use crate::writer_queue::{WriterStore, load_sheet_from_conn, remap_objects};
use rusqlite::{Connection, backup::Backup};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::time::Duration;
use writer_core::{GroupId, SheetId, SheetSnapshot};

mod notes;
mod objects;
pub use notes::{Attachment, BackupNote, NOTES_PER_PAGE, NotePage, NotePreview};
mod recovery;
mod retention;
pub use objects::BackupAssets;
pub use retention::{BackupPolicy, BackupPreview};

/// Automatic retention is opt-in. Old and unknown manifests stay protected.
/// Keep writing the legacy lock bit so older readers also respect protection.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, Eq, PartialEq, Ord, PartialOrd)]
#[serde(rename_all = "snake_case")]
pub enum BackupSource {
    Manual,
    BeforeUpgrade,
    BeforeJoin,
    BeforeConflict,
    Sync,
    Scheduled,
    #[default]
    #[serde(other)]
    Unknown,
}

impl BackupSource {
    fn protected(self) -> bool {
        !matches!(self, Self::Scheduled | Self::Sync)
    }
}

/// Manifest stored inside every atomic backup snapshot directory.
#[derive(Debug, Clone, Serialize, Deserialize, Eq, PartialEq)]
pub struct BackupManifest {
    pub id: String,
    pub created_at_secs: i64,
    #[serde(default)]
    pub published_at_nanos: u64,
    pub manual_locked: bool,
    #[serde(default)]
    pub source: BackupSource,
    #[serde(default)]
    pub layout: BackupAssets,
    pub db_sha256: String,
    pub assets: Vec<String>,
}

impl BackupManifest {
    pub fn is_protected(&self) -> bool {
        self.manual_locked || self.source.protected()
    }
}

/// B02/B03 backup manager using SQLite Online Backup API + asset lease + bucket rotation.
#[derive(Debug, Clone)]
pub struct BackupManager {
    backup_root: PathBuf,
    read_only: bool,
}

/// A verified, read-only snapshot held open in the startup preview. Rotation
/// must skip the directory (and its pooled attachments) until the preview closes.
pub struct OpenBackup {
    manager: BackupManager,
    manifest: BackupManifest,
    lease: crate::vault_lock::Lease,
}

impl OpenBackup {
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        let path = path.canonicalize()?;
        let invalid = || StoreError::IntegrityFailed("invalid backup directory".into());
        let id = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(invalid)?;
        let manager = BackupManager::for_vault(path.parent().ok_or_else(invalid)?, true)?;
        let lease = crate::vault_lock::Lease::lock(File::open(&path)?)?;
        if !lease.matches(&path)? {
            return Err(invalid());
        }
        let manifest = manager.verify_backup(id)?;
        Ok(Self {
            manager,
            manifest,
            lease,
        })
    }

    pub fn path(&self) -> PathBuf {
        self.manager.backup_root.join(&self.manifest.id)
    }

    pub fn restore_to_new(&self, target: &Path) -> Result<(), StoreError> {
        let path = self.path();
        if !self.lease.matches(&path)? {
            return Err(StoreError::IntegrityFailed(
                "backup changed during preview".into(),
            ));
        }
        let parent = target
            .parent()
            .ok_or_else(|| StoreError::IntegrityFailed("invalid destination".into()))?;
        if target.try_exists()?
            || parent
                .canonicalize()?
                .starts_with(&self.manager.backup_root)
        {
            return Err(StoreError::IntegrityFailed(
                "choose a new folder outside the backups directory · 请选择备份目录之外的新目录"
                    .into(),
            ));
        }
        self.manager
            .restore(&self.manifest.id, target, Some(&self.manifest))?;
        Ok(())
    }
}

impl BackupManager {
    pub fn new(backup_root: impl AsRef<Path>) -> Result<Self, StoreError> {
        Self::for_vault(backup_root, false)
    }

    /// A future-schema vault may be browsed without creating any backup
    /// directory or rotating snapshots written by a newer application.
    pub fn for_vault(backup_root: impl AsRef<Path>, read_only: bool) -> Result<Self, StoreError> {
        if !read_only {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(backup_root.as_ref())?;
        }
        Ok(Self {
            read_only,
            backup_root: backup_root.as_ref().to_path_buf(),
        })
    }

    /// Create a verified atomic backup snapshot using SQLite Online Backup API.
    pub fn create_backup(
        &self,
        store: &WriterStore,
        now_secs: i64,
        manual_locked: bool,
    ) -> Result<BackupManifest, StoreError> {
        if self.read_only || store.is_read_only() {
            return Err(StoreError::ReadOnly);
        }
        store.flush()?;
        let source = if manual_locked {
            BackupSource::Manual
        } else {
            BackupSource::Scheduled
        };
        let manifest = self.snapshot(store.db_path(), store.assets(), now_secs, source)?;
        if !manifest.is_protected() {
            self.rotate_backups()?;
        }
        Ok(manifest)
    }

    /// The upgrader or sync transaction holds BEGIN IMMEDIATE and has made no changes yet.
    /// An independent reader can back up exactly the last committed state.
    /// Never rotate other backups during replacement.
    pub(crate) fn before_replacement(db: &Path, source: BackupSource) -> Result<(), StoreError> {
        let root = db
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let manager = Self::new(root.join("backups"))?;
        let assets = AssetStore::for_vault(root.join("assets"), true)?;
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        manager.snapshot(db, &assets, now_secs, source)?;
        sync_dir(root)
    }

    fn snapshot(
        &self,
        db: &Path,
        assets: &AssetStore,
        now_secs: i64,
        source: BackupSource,
    ) -> Result<BackupManifest, StoreError> {
        let src = Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        if crate::schema::has_newer_schema(&src)? {
            return Err(StoreError::ReadOnly);
        }
        let objects = self.backup_root.join(objects::OBJECTS);
        let pooled = (!source.protected()).then_some(objects.as_path());
        let size =
            space::database_bytes(&src)?.saturating_add(space::attachment_bytes(&src, pooled)?);
        space::require(&[(Area::Backup, &self.backup_root, size)])?;
        let backup_id = format!("bk-{}-{}", now_secs, &uuid::Uuid::new_v4().to_string()[..8]);
        let _lease = assets.acquire_lease(&backup_id);

        let tmp_dir = self.backup_root.join(format!(".tmp-{backup_id}"));
        let final_dir = self.backup_root.join(&backup_id);
        let staging = StagingDirectory::new(&tmp_dir)?;

        let dst_db_path = tmp_dir.join("library.sqlite");
        {
            let mut dst = Connection::open(&dst_db_path)?;
            let backup = Backup::new(&src, &mut dst)?;
            backup.run_to_completion(100, Duration::from_millis(5), None)?;
            drop(backup);
            // The upgrader takes its safety copy before installing the
            // current schema. Recover proven references in that private copy
            // only, leaving the source untouched until the backup is verified.
            if crate::schema::requires_upgrade(&dst)? {
                crate::assets::repair_references(&dst, assets)?;
            }
        }

        // The snapshot does not have a populated assets directory yet.
        // Check the source for orphaned payloads before treating any missing
        // Markdown references as pasted text.
        let asset_hashes = checked_assets(
            &Connection::open_with_flags(&dst_db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?,
            Some(assets),
        )?;
        let _guard = self.lock_catalog()?;
        let layout = self.snapshot_blobs(assets, &tmp_dir, &asset_hashes, source)?;
        File::open(&dst_db_path)?.sync_all()?;
        let db_sha256 = sha256_file(&dst_db_path)?;
        let manifest = BackupManifest {
            id: backup_id,
            created_at_secs: now_secs,
            published_at_nanos: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos() as u64,
            manual_locked: source.protected(),
            source,
            layout,
            db_sha256,
            assets: asset_hashes,
        };
        let manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
        #[cfg(test)]
        space::fault("backup")?;
        let manifest_path = tmp_dir.join("manifest.json");
        fs::write(&manifest_path, manifest_bytes)?;
        File::open(&manifest_path)?.sync_all()?;
        sync_dir(&tmp_dir)?;
        verify_dir(&tmp_dir, &manifest.id)?;

        // Atomically publish snapshot directory.
        staging.publish(&final_dir)?;
        sync_dir(&self.backup_root)?;

        Ok(manifest)
    }

    pub fn list_backups(&self) -> Result<Vec<BackupManifest>, StoreError> {
        let mut out = Vec::new();
        let entries = match fs::read_dir(&self.backup_root) {
            Ok(entries) => entries,
            Err(e) if self.read_only && e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(e.into()),
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().to_string();
            if !is_backup_id(&name) || !entry.file_type()?.is_dir() {
                continue;
            }
            let mpath = entry.path().join("manifest.json");
            if mpath.exists() {
                let raw = fs::read_to_string(mpath)?;
                if let Ok(m) = serde_json::from_str::<BackupManifest>(&raw)
                    && m.id == name
                {
                    out.push(m);
                }
            }
        }
        out.sort_by(|a, b| {
            (a.created_at_secs, a.published_at_nanos, &a.id).cmp(&(
                b.created_at_secs,
                b.published_at_nanos,
                &b.id,
            ))
        });
        Ok(out)
    }

    /// Verify a backup directory's DB hash, SQLite integrity, and all listed assets.
    pub fn verify_backup(&self, backup_id: &str) -> Result<BackupManifest, StoreError> {
        if !is_backup_id(backup_id) {
            return Err(StoreError::IntegrityFailed("invalid backup id".into()));
        }
        verify_dir(&self.backup_root.join(backup_id), backup_id)
    }

    /// B03 read-only single-sheet restore: reads from backup without mutating backup,
    /// returns a copy targeting `inbox` (or caller-specified group) with fresh `SheetId`
    /// and freshly minted `ObjectId`s (B06/B07: prevents UNIQUE constraint failures on restore).
    pub fn restore_sheet_as_copy(
        &self,
        backup_id: &str,
        sheet_id: &SheetId,
        target_group: GroupId,
    ) -> Result<SheetSnapshot, StoreError> {
        let manifest = self.verify_backup(backup_id)?;
        self.read_sheet_copy(&manifest, sheet_id, target_group)
    }

    fn read_sheet_copy(
        &self,
        manifest: &BackupManifest,
        sheet_id: &SheetId,
        target_group: GroupId,
    ) -> Result<SheetSnapshot, StoreError> {
        let db_path = self.backup_root.join(&manifest.id).join("library.sqlite");
        let conn =
            Connection::open_with_flags(&db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let mut snap = crate::writer_queue::load_snapshot_including_trash(&conn, sheet_id)?;
        snap.id = SheetId::generate();
        snap.created_at = None;
        snap.group_id = target_group;
        snap.rev = writer_core::Revision(0);
        remap_objects(&mut snap.objects);
        Ok(snap)
    }

    /// Import a verified copy and its reachable sheet assets. Immutable blobs
    /// must be durable before the transaction can expose the new sheet.
    pub fn import_sheet_copy(
        &self,
        store: &WriterStore,
        backup_id: &str,
        id: &SheetId,
        target: GroupId,
        now_secs: i64,
    ) -> Result<SheetSnapshot, StoreError> {
        self.import_checked(store, backup_id, id, target, now_secs, None)
    }

    fn import_checked(
        &self,
        store: &WriterStore,
        backup_id: &str,
        id: &SheetId,
        target: GroupId,
        now_secs: i64,
        expected: Option<&BackupNote>,
    ) -> Result<SheetSnapshot, StoreError> {
        if self.read_only || store.is_read_only() {
            return Err(StoreError::ReadOnly);
        }
        let _lease = store
            .assets()
            .acquire_lease(uuid::Uuid::new_v4().to_string());
        let manifest = self.verify_backup(backup_id)?;
        if let Some(hit) = expected {
            hit.check(&manifest)?;
        }
        let copy = self.read_sheet_copy(&manifest, id, target)?;
        let dir = self.backup_root.join(backup_id);
        let asset_dir = manifest.assets_root(&dir)?;
        let backup = Connection::open_with_flags(
            dir.join("library.sqlite"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let rows = backup
            .prepare(
                "SELECT a.sha256,a.mime,a.byte_len,a.original_name,r.role
             FROM asset_refs r JOIN assets a ON a.sha256=r.sha256
             WHERE r.owner_kind='sheet' AND r.owner_id=?1 AND r.role<>'history'",
            )?
            .query_map([&id.0], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, usize>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        // A verified legacy backup can predate explicit literal markers.
        // In that case only its own live bindings can supply attachments.
        let literals = if crate::assets::tracks_unbound(&backup)? {
            crate::assets::current_unbound(&backup, id)?
        } else {
            crate::assets::referenced_hashes(&copy)
                .into_iter()
                .filter(|hash| !rows.iter().any(|row| &row.0 == hash))
                .collect()
        };
        let assets = store.assets().clone();
        // A second process may have upgraded the target since the preview.
        // Check under the writer lock before copying any blobs into it.
        store.write(move |conn| {
            crate::writer_queue::ensure_group_writable(conn, &copy.group_id)?;
            for (hash, _, size, _, _) in &rows {
                if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(StoreError::IntegrityFailed(
                        "invalid backup asset key".into(),
                    ));
                }
                let bytes = fs::read(asset_dir.join(&hash[..2]).join(hash))?;
                if bytes.len() != *size || assets.write_blob(&bytes)?.0 != *hash {
                    return Err(StoreError::IntegrityFailed(
                        "could not verify restored asset".into(),
                    ));
                }
            }
            // Register verified bytes before the checkpoint classifies its
            // links. Both steps are part of this same transaction.
            for (hash, mime, size, name, role) in rows {
                crate::assets::AssetStore::register_asset_ref(
                    conn,
                    &writer_core::AssetHash(hash),
                    &mime,
                    size,
                    &name,
                    "sheet",
                    &copy.id.0,
                    &role,
                    now_secs,
                )?;
            }
            crate::writer_queue::insert_sheet(conn, &copy, now_secs)?;
            crate::assets::mark_unbound(conn, &copy, &literals)?;
            load_sheet_from_conn(conn, &copy.id)
        })
    }

    /// B03 isolated full-library restore into a clean target directory.
    /// Fails cleanly without touching `target_dir` if backup verification fails.
    pub fn restore_full_library(
        &self,
        backup_id: &str,
        target_dir: impl AsRef<Path>,
    ) -> Result<WriterStore, StoreError> {
        self.restore(backup_id, target_dir.as_ref(), None)
    }

    fn restore(
        &self,
        backup_id: &str,
        dst: &Path,
        preview: Option<&BackupManifest>,
    ) -> Result<WriterStore, StoreError> {
        let manifest = self.verify_backup(backup_id)?;
        if preview.is_some_and(|expected| expected != &manifest) {
            return Err(StoreError::IntegrityFailed(
                "backup changed during preview".into(),
            ));
        }
        let src_dir = self.backup_root.join(backup_id);
        if dst.exists()
            && (!dst.symlink_metadata()?.is_dir() || fs::read_dir(dst)?.next().is_some())
        {
            return Err(StoreError::IntegrityFailed(
                "restore requires a clean destination".into(),
            ));
        }
        reject_snapshot_as_vault(dst)?;
        let parent = dst
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
        let db = Connection::open_with_flags(
            src_dir.join("library.sqlite"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let required =
            space::database_bytes(&db)?.saturating_add(space::attachment_bytes(&db, None)?);
        space::require(&[(Area::Output, parent, required)])?;
        let stage =
            StagingDirectory::new(&parent.join(format!(".restore-{}", uuid::Uuid::new_v4())))?;
        let restored = &stage.0;
        let assets = restored.join("assets");
        fs::create_dir(&assets)?;
        let staged_db = restored.join("library.sqlite");
        copy_blob(
            &src_dir.join("library.sqlite"),
            &staged_db,
            &manifest.db_sha256,
        )?;
        // Restoring to the old location can reuse both the path and inode.
        // Detach the copy from any saved sync grant before it becomes visible,
        // including on a crash between publication and the first writer open.
        let identity = uuid::Uuid::new_v4().to_string();
        {
            let copy = Connection::open_with_flags(
                &staged_db,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
            )?;
            copy.execute_batch(
                "PRAGMA trusted_schema=OFF; PRAGMA synchronous=FULL; PRAGMA journal_mode=DELETE",
            )?;
            copy.execute("DELETE FROM schema_meta WHERE key='sync_origin_id'", [])?;
            copy.execute(
                "INSERT OR REPLACE INTO schema_meta(key,value) VALUES ('local_id',?1)",
                [&identity],
            )?;
        }
        if crate::drive::VaultBundle::local_id(restored)? != identity {
            return Err(StoreError::IntegrityFailed(
                "failed to reset restored library identity".into(),
            ));
        }
        let asset_dir = manifest.assets_root(&src_dir)?;
        for sha in &manifest.assets {
            let prefix = &sha[..2];
            let child = assets.join(prefix);
            fs::create_dir_all(&child)?;
            copy_blob(&asset_dir.join(prefix).join(sha), &child.join(sha), sha)?;
            sync_dir(&child)?;
        }
        sync_dir(&assets)?;
        sync_dir(restored)?;
        if preview.is_some() {
            // A folder selected in the preview must still be absent at publish.
            stage.publish_new(dst)?;
        } else {
            stage.publish(dst)?;
        }
        sync_dir(parent)?;
        WriterStore::open(dst)
    }
}

/// Only staging directories created here are removed. Never remove the
/// existing destination, even if publication or verification fails.
struct StagingDirectory(PathBuf);
impl StagingDirectory {
    fn new(path: &Path) -> Result<Self, StoreError> {
        fs::DirBuilder::new().mode(0o700).create(path)?;
        Ok(Self(path.to_path_buf()))
    }
    fn publish(mut self, target: &Path) -> Result<(), StoreError> {
        fs::rename(&self.0, target)?;
        self.0.clear();
        Ok(())
    }
    fn publish_new(mut self, target: &Path) -> Result<(), StoreError> {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        renameat_with(CWD, &self.0, CWD, target, RenameFlags::NOREPLACE)
            .map_err(std::io::Error::from)?;
        self.0.clear();
        Ok(())
    }
}
impl Drop for StagingDirectory {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

fn sync_dir(path: &Path) -> Result<(), StoreError> {
    File::open(path)?.sync_all()?;
    Ok(())
}

fn is_backup_id(id: &str) -> bool {
    id.starts_with("bk-") && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// A backup may be retired by a different vault. Reject it before SQLite
/// can change any files (including during upgrades or short CLI writes).
pub fn reject_snapshot_as_vault(root: &Path) -> Result<(), StoreError> {
    let root = match root.canonicalize() {
        Ok(path) => path,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // Before mkdir, resolve aliases of an existing backup catalog.
            // Ordinary new vaults may also have missing parent directories.
            let Some(name) = root.file_name() else {
                return Ok(());
            };
            let parent = root
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            match parent.canonicalize() {
                Ok(path) => path.join(name),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => root.to_owned(),
                Err(e) => return Err(e.into()),
            }
        }
        Err(e) => return Err(e.into()),
    };
    let reserved = matches!(
        root.parent()
            .and_then(Path::file_name)
            .and_then(|n| n.to_str()),
        Some("backups" | ".retired-v1")
    );
    let named = root
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(is_backup_id);
    if (named && reserved)
        || (root.join("manifest.json").try_exists()?
            && (named || read_manifest(&root).is_ok_and(|m| is_backup_id(&m.id))))
    {
        return Err(StoreError::BackupSnapshot);
    }
    Ok(())
}

impl WriterStore {
    /// Verify the same snapshot and attachment invariants as a portable
    /// export, without building a backup or a bundle. Returns unique blobs.
    pub fn verify_integrity(&self) -> Result<usize, StoreError> {
        self.flush()?;
        verify_local(self.db_path(), self.assets())
    }

    /// Inspect an existing vault without opening a writer, repairing records,
    /// upgrading its schema or creating any missing directories.
    pub fn verify_integrity_at(root_dir: impl AsRef<Path>) -> Result<usize, StoreError> {
        let root = root_dir.as_ref();
        let assets = AssetStore::for_vault(root.join("assets"), true)?;
        verify_local(&root.join("library.sqlite"), &assets)
    }
}

fn verify_local(db: &Path, assets: &AssetStore) -> Result<usize, StoreError> {
    let _lease = assets.acquire_lease("integrity-check");
    let mut conn = Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    conn.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON")?;
    let tx = conn.transaction()?;
    checked_assets(&tx, Some(assets))?;
    // Old backups may predate the pin table used by the v2 validator.
    if crate::schema::schema_version(&tx)? == Some(crate::schema::CURRENT_SCHEMA_VERSION) {
        crate::drive::validate_content(&tx)?;
    }
    let count = assets.verify_files(&tx)?;
    tx.commit()?;
    Ok(count)
}

pub(crate) fn snapshot_assets(db: &Path) -> Result<Vec<String>, StoreError> {
    let conn = Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    checked_assets(&conn, None)
}

fn checked_assets(
    conn: &Connection,
    source_assets: Option<&AssetStore>,
) -> Result<Vec<String>, StoreError> {
    if crate::schema::has_newer_schema(conn)? {
        return Err(StoreError::ReadOnly);
    }
    let integrity: String = conn.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    if integrity != "ok" || conn.prepare("PRAGMA foreign_key_check")?.exists([])? {
        return Err(StoreError::IntegrityFailed(format!(
            "backup integrity or foreign key check failed: {integrity}"
        )));
    }
    crate::assets::validate_references_with_assets(conn, source_assets)?;
    let assets = conn
        .prepare("SELECT DISTINCT sha256 FROM asset_refs ORDER BY sha256")?
        .query_map([], |row| row.get(0))?
        .collect::<Result<Vec<String>, _>>()?;
    if assets.iter().any(|sha| !crate::assets::valid_hash(sha)) {
        return Err(StoreError::IntegrityFailed("malformed asset key".into()));
    }
    Ok(assets)
}

fn read_manifest(dir: &Path) -> Result<BackupManifest, StoreError> {
    let path = dir.join("manifest.json");
    if !path.symlink_metadata()?.is_file() {
        return Err(StoreError::IntegrityFailed("unsafe backup manifest".into()));
    }
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn verify_dir(dir: &Path, id: &str) -> Result<BackupManifest, StoreError> {
    let manifest = read_manifest(dir)?;
    let db = dir.join("library.sqlite");
    for sidecar in [
        "library.sqlite-wal",
        "library.sqlite-shm",
        "library.sqlite-journal",
    ] {
        match dir.join(sidecar).symlink_metadata() {
            Ok(meta) if meta.is_file() && (sidecar == "library.sqlite-shm" || meta.len() == 0) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => {
                return Err(StoreError::IntegrityFailed(
                    "unexpected backup journal".into(),
                ));
            }
        }
    }
    if manifest.id != id
        || !db.symlink_metadata()?.is_file()
        || sha256_file(&db)? != manifest.db_sha256
    {
        return Err(StoreError::IntegrityFailed(
            "backup id or database hash mismatch".into(),
        ));
    }
    let conn = Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    conn.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON")?;
    let hashes = checked_assets(&conn, None)?;
    let mut listed = manifest.assets.clone();
    listed.sort();
    if hashes != listed {
        return Err(StoreError::IntegrityFailed(
            "backup asset list mismatch".into(),
        ));
    }
    AssetStore::for_vault(manifest.assets_root(dir)?, true)?.verify_files(&conn)?;
    Ok(manifest)
}

pub(crate) fn copy_blob(from: &Path, to: &Path, hash: &str) -> Result<(), StoreError> {
    if !from.is_file() {
        return Err(StoreError::IntegrityFailed(format!(
            "missing source {hash}"
        )));
    }
    fs::copy(from, to)?;
    File::open(to)?.sync_all()?;
    if sha256_file(to)? != hash {
        return Err(StoreError::IntegrityFailed(format!(
            "copy checksum mismatch {hash}"
        )));
    }
    Ok(())
}

fn sha256_file(path: &Path) -> Result<String, StoreError> {
    let mut hash = Sha256::new();
    std::io::copy(&mut File::open(path)?, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}
