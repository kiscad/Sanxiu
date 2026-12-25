//! A local-only, versioned reading library. Nothing here participates in the
//! durable row allowlist or the attachment graph of a note snapshot.
//!
//! A writer holds the vault lease, then the capture directory lock. It never
//! acquires a note write lock. Backups can therefore take the shared directory
//! lock while holding BEGIN IMMEDIATE on the note database. Only references to
//! durable files are committed. A failed commit leaves reclaimable files.
use crate::{
    assets::AssetStore,
    schema::StoreError,
    space, vault_lock,
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

mod model;
pub use model::*;
mod ingest;
mod query;
mod snapshots;
mod threads;
pub(crate) use snapshots::{
    imported_from, prepare_import, quarantine_if_mismatched, rebind,
};
pub use snapshots::{snapshot, verify};

type Result<T> = std::result::Result<T, StoreError>;
const DIRECTORY: &str = "capture-v1";
const DATABASE: &str = "catalog.sqlite";
const VERSION: i64 = 1;
const DDL: &str = include_str!("capture/schema.sql");

fn invalid(message: &str) -> StoreError {
    StoreError::IntegrityFailed(message.into())
}
fn absent() -> StoreError {
    StoreError::NotFound("capture · 资料或版本不存在".into())
}
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
fn uuid() -> String {
    Uuid::new_v4().to_string()
}
fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn check_file(path: &Path) -> Result<()> {
    let m = path.symlink_metadata()?;
    if !m.is_file() || m.nlink() != 1 {
        return Err(invalid("unsafe capture file"));
    }
    Ok(())
}
pub(crate) fn directory_lock(dir: &Path, write: bool) -> Result<File> {
    let meta = dir.symlink_metadata()?;
    if !meta.is_dir() {
        return Err(invalid("unsafe capture directory"));
    }
    let file = File::open(dir)?;
    if write {
        file.lock()?;
    } else {
        file.lock_shared()?;
    }
    let after = dir.symlink_metadata()?;
    if !after.is_dir() || (meta.dev(), meta.ino()) != (after.dev(), after.ino()) {
        return Err(invalid("capture directory changed"));
    }
    Ok(file)
}
fn sqlite(path: &Path, write: bool) -> Result<Connection> {
    check_file(path)?;
    let mode = if write {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let conn = Connection::open_with_flags(path, mode | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
    conn.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL; PRAGMA busy_timeout=3000;")?;
    if !write {
        conn.execute_batch("PRAGMA query_only=ON;")?;
    }
    Ok(conn)
}
fn vault_identity(vault: &Path) -> Result<String> {
    let view = crate::file_library::fast::FastView::open(vault)?;
    Ok(view.instance_id().to_owned())
}
fn catalog(dir: &Path, write: bool) -> Result<Connection> {
    if !dir.join("blobs").symlink_metadata()?.is_dir() {
        return Err(invalid("missing capture blobs"));
    }
    // This catalog always uses DELETE journalling. Only an interrupted
    // transaction can leave a rollback journal beside the main file.
    for suffix in ["-journal", "-wal", "-shm"] {
        let path = dir.join(format!("{DATABASE}{suffix}"));
        match path.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
            Ok(m) if suffix == "-journal" && m.is_file() && m.nlink() == 1 => {}
            Ok(_) => return Err(invalid("unexpected capture sidecar")),
        }
    }
    let db = sqlite(&dir.join(DATABASE), write)?;
    let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version != VERSION {
        return Err(StoreError::ReadOnly);
    }
    Ok(db)
}
fn bound(db: &Connection, id: &str) -> Result<bool> {
    Ok(db
        .prepare("SELECT 1 FROM metadata WHERE singleton=1 AND (vault=?1 OR pending=?1)")?
        .exists([id])?)
}
fn initialize(vault: &Path, id: &str) -> Result<()> {
    let stage = tempfile::Builder::new()
        .prefix(".new-capture-")
        .tempdir_in(vault)?;
    fs::set_permissions(stage.path(), fs::Permissions::from_mode(0o700))?;
    crate::profile::create_private_dir(&stage.path().join("blobs"))?;
    let path = stage.path().join(DATABASE);
    let mut db = Connection::open(&path)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    db.execute_batch(
        "PRAGMA journal_mode=DELETE; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON;",
    )?;
    let tx = db.transaction()?;
    tx.execute_batch(DDL)?;
    tx.execute(
        "INSERT INTO metadata(singleton,library,vault) VALUES(1,?,?)",
        params![uuid(), id],
    )?;
    tx.commit()?;
    drop(db);
    File::open(&path)?.sync_all()?;
    match space::publish_directory(stage, &vault.join(DIRECTORY)) {
        Err(StoreError::Io(e)) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        result => result,
    }
}

#[derive(Clone, Debug)]
pub struct CaptureStore {
    vault: PathBuf,
    dir: PathBuf,
    owner: String,
    library: String,
}
impl CaptureStore {
    pub fn open(vault: &Path) -> Result<Self> {
        Self::open_inner(vault, true)?.ok_or_else(absent)
    }
    /// Opening the normal notes UI should not materialize a capture database.
    pub fn open_existing(vault: &Path) -> Result<Option<Self>> {
        Self::open_inner(vault, false)
    }
    fn open_inner(vault: &Path, create: bool) -> Result<Option<Self>> {
        let vault = vault.canonicalize()?;
        let _writer = if vault.join("FORMAT").is_file() {
            None
        } else {
            Some(vault_lock::acquire(&vault, false)?)
        };
        let owner = vault_identity(&vault)?;
        let dir = vault.join(DIRECTORY);
        if create {
            quarantine_if_mismatched(&vault)?;
        }
        if !dir.try_exists()? {
            if !create {
                return Ok(None);
            }
            initialize(&vault, &owner)?;
        }
        let _lock = directory_lock(&dir, false)?;
        let db = catalog(&dir, false)?;
        let matches = bound(&db, &owner)?;
        if !create && !matches {
            return Ok(None);
        }
        if !matches || vault_identity(&vault)? != owner {
            return Err(invalid("capture vault changed"));
        }
        let library = db.query_row("SELECT library FROM metadata WHERE singleton=1", [], |r| {
            r.get(0)
        })?;
        Ok(Some(Self {
            vault,
            dir,
            owner,
            library,
        }))
    }
    pub fn id(&self) -> &str {
        &self.library
    }
    pub fn vault_id(&self) -> &str {
        &self.owner
    }

    fn access<T>(&self, write: bool, f: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
        let _writer = if self.vault.join("FORMAT").is_file() {
            None
        } else {
            Some(vault_lock::acquire(&self.vault, false)?)
        };
        let _lock = directory_lock(&self.dir, write)?;
        let mut db = catalog(&self.dir, write)?;
        if vault_identity(&self.vault)? != self.owner
            || !bound(&db, &self.owner)?
            || !db
                .prepare("SELECT 1 FROM metadata WHERE library=?1")?
                .exists([&self.library])?
        {
            return Err(invalid("capture target changed · 资料库已切换"));
        }
        f(&mut db)
    }
    fn read<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.access(false, |db| f(db))
    }
    fn write<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.access(true, |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let before = tx.total_changes();
            let value = f(&tx)?;
            if vault_identity(&self.vault)? != self.owner {
                return Err(invalid("capture target changed"));
            }
            // Receipt replay leaves the backup generation unchanged.
            if tx.total_changes() != before {
                tx.execute(
                    "UPDATE metadata SET vault=?1,
                     pending=CASE WHEN pending=?1 THEN NULL ELSE pending END,
                     serial=serial+1 WHERE singleton=1",
                    [&self.owner],
                )?;
            }
            tx.commit()?;
            Ok(value)
        })
    }
    fn blobs(&self) -> Result<AssetStore> {
        AssetStore::for_pool(self.dir.join("blobs"), true)
    }
    pub fn image_path(&self, hash: &str) -> Result<PathBuf> {
        self.read(|db| {
            if !db
                .prepare("SELECT 1 FROM images WHERE hash=?")?
                .exists([hash])?
                || !self.blobs()?.verify_blob(hash)?
            {
                return Err(invalid("image missing or damaged · 图片缺失或损坏"));
            }
            Ok(self.blobs()?.path_for(hash))
        })
    }
}
