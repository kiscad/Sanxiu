//! One local recovery payload, deliberately separate from the note sync wire
//! format. Entries are framed bytes, never user-controlled paths or SQL.
//! Whole-vault recovery preserves topic links. Explicit migration strips them.
use super::*;
use crate::{capture, drive::VaultBundle};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use tempfile::{NamedTempFile, TempDir};

const MAGIC: &[u8] = b"SANXIU-CAPTURE\x01";
const SHARED: &[u8] = b"SANXIU-CAPTURE\x02";
const LIMIT: u64 = 64 << 30;
const MAX_BLOBS: u64 = 1_000_000;
const CATALOG: &str = "catalog.sqlite";
const LIBRARY: &str = "capture-v1";
pub(super) const PACKAGE: &str = "capture-v1.bundle";
pub(super) const PREFIX: &str = "bk-c1-";

/// A hash covers the complete transport file, including its internal trailer.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CaptureSummary {
    pub version: u32,
    pub bytes: u64,
    pub blobs: u64,
    pub sha256: String,
    pub sources: u64,
    pub revisions: u64,
    pub anchors: u64,
    /// Unique images referenced from the capture-only backup pool.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) pooled: Vec<String>,
    #[serde(default)]
    pub shared_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    generation: Option<CaptureStamp>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct CaptureStamp {
    origin: String,
    serial: u64,
}

pub struct CapturePackage;

fn invalid() -> StoreError {
    StoreError::IntegrityFailed("invalid capture package · 资料包格式或校验错误".into())
}

fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn private_file(path: &Path) -> Result<File, StoreError> {
    Ok(File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?)
}

fn summary(
    dir: &Path,
    bytes: u64,
    blobs: u64,
    sha256: String,
    pooled: Vec<String>,
    shared_bytes: u64,
) -> Result<CaptureSummary, StoreError> {
    let db = Connection::open_with_flags(
        dir.join(CATALOG),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON")?;
    let (sources, revisions, anchors) = db.query_row(
        "SELECT (SELECT count(*) FROM sources), (SELECT count(*) FROM revisions), (SELECT count(*) FROM anchors)",
        [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    Ok(CaptureSummary {
        version: 1,
        bytes,
        blobs,
        sha256,
        sources,
        revisions,
        anchors,
        pooled,
        shared_bytes,
        generation: generation(&db)?,
    })
}

fn generation(db: &Connection) -> Result<Option<CaptureStamp>, StoreError> {
    // A restore, explicit import or switch of the remote can produce a
    // different catalog with the same serial as a previous recovery point.
    let (origin, serial): (String, u64) = db.query_row(
        "SELECT library || '/' || vault || '/' || coalesce(package,''), serial
           FROM metadata WHERE singleton=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok((serial != 0).then(|| CaptureStamp {
        origin: format!("{:x}", Sha256::digest(origin)),
        serial,
    }))
}


fn stage(dir: &Path) -> Result<TempDir, StoreError> {
    Ok(tempfile::Builder::new()
        .prefix(".capture-stage-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(dir)?)
}

fn package_reader(path: &Path) -> Result<(BufReader<File>, u64), StoreError> {
    let f: File = rustix::fs::open(
        path,
        rustix::fs::OFlags::RDONLY
            | rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::NONBLOCK
            | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .map_err(io::Error::from)?
    .into();
    let meta = f.metadata()?;
    if !meta.is_file() || !(MAGIC.len() as u64 + 48..=LIMIT).contains(&meta.len()) {
        return Err(invalid());
    }
    Ok((BufReader::new(f), meta.len()))
}

/// Reads and hashes exactly the data being used, even if the source file is
/// replaced while it is being verified. The last 32 bytes are a SHA-256 trailer.
struct Payload<R> {
    reader: R,
    hash: Sha256,
    remaining: u64,
}
impl<R: Read> Read for Payload<R> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let end = bytes
            .len()
            .min(self.remaining.try_into().unwrap_or(usize::MAX));
        let n = self.reader.read(&mut bytes[..end])?;
        self.hash.update(&bytes[..n]);
        self.remaining -= n as u64;
        Ok(n)
    }
}
impl<R: Read> Payload<R> {
    fn word(&mut self) -> Result<u64, StoreError> {
        let mut raw = [0; 8];
        self.read_exact(&mut raw)?;
        Ok(u64::from_le_bytes(raw))
    }

    fn file(&mut self, dest: &Path) -> Result<(), StoreError> {
        let size = self.word()?;
        if size == 0 || size > self.remaining {
            return Err(invalid());
        }
        let mut f = private_file(dest)?;
        if io::copy(&mut self.take(size), &mut f)? != size {
            return Err(invalid());
        }
        f.sync_all()?;
        Ok(())
    }

    fn finish(mut self) -> Result<String, StoreError> {
        let mut trailer = [0; 32];
        self.reader.read_exact(&mut trailer)?;
        if self.remaining != 0
            || self.reader.read(&mut [0])? != 0
            || self.hash.clone().finalize()[..] != trailer
        {
            return Err(invalid());
        }
        self.hash.update(trailer);
        Ok(format!("{:x}", self.hash.finalize()))
    }
}

fn unpack(
    path: &Path,
    target: &Path,
    area: Area,
    pool: Option<&AssetStore>,
) -> Result<CaptureSummary, StoreError> {
    let (reader, bytes) = package_reader(path)?;
    space::require(&[(area, target, bytes)])?;
    let mut input = Payload {
        reader,
        hash: Sha256::new(),
        remaining: bytes.checked_sub(32).ok_or_else(invalid)?,
    };
    let mut magic = [0; MAGIC.len()];
    input.read_exact(&mut magic)?;
    if magic != if pool.is_some() { SHARED } else { MAGIC } {
        return Err(invalid());
    }
    input.file(&target.join(CATALOG))?;
    let blobs = input.word()?;
    if blobs > MAX_BLOBS || blobs > input.remaining / 72 {
        return Err(invalid());
    }
    let root = target.join("blobs");
    fs::DirBuilder::new().mode(0o700).create(&root)?;
    let mut last = String::new();
    let mut pooled = Vec::new();
    let mut shared_bytes = 0u64;
    for _ in 0..blobs {
        let mut key = [0; 64];
        input.read_exact(&mut key)?;
        let name = std::str::from_utf8(&key).map_err(|_| invalid())?;
        if !crate::assets::valid_hash(name) || name <= last.as_str() {
            return Err(invalid());
        }
        let bucket = root.join(&name[..2]);
        if !last.starts_with(&name[..2]) {
            if !last.is_empty() {
                sync_dir(&root.join(&last[..2]))?;
            }
            fs::DirBuilder::new().mode(0o700).create(&bucket)?;
        }
        let file = bucket.join(name);
        if let Some(pool) = pool {
            let size = input.word()?;
            let source = pool.existing_blob(name)?.ok_or_else(invalid)?;
            if source.metadata()?.len() != size || size == 0 || size > 12 << 20 {
                return Err(invalid());
            }
            shared_bytes = shared_bytes.checked_add(size).ok_or_else(invalid)?;
            if shared_bytes > LIMIT {
                return Err(invalid());
            }
            copy_blob(&source, &file, name)?;
            pooled.push(name.to_owned());
        } else {
            input.file(&file)?;
            if sha256_file(&file)? != name {
                return Err(invalid());
            }
        }
        last = name.to_owned();
    }
    if !last.is_empty() {
        sync_dir(&root.join(&last[..2]))?;
    }
    let hash = input.finish()?;
    sync_dir(&root)?;
    sync_dir(target)?;
    capture::verify(target)?;
    summary(target, bytes, blobs, hash, pooled, shared_bytes)
}

fn append(path: &Path, out: &mut impl Write) -> Result<(), StoreError> {
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || meta.len() == 0 {
        return Err(invalid());
    }
    out.write_all(&meta.len().to_le_bytes())?;
    if io::copy(&mut File::open(path)?, out)? != meta.len() {
        return Err(invalid());
    }
    Ok(())
}

fn pack(dir: &Path, output: &Path, shared: bool) -> Result<CaptureSummary, StoreError> {
    capture::verify(dir)?;
    let catalog = dir.join(CATALOG);
    let mut bytes = MAGIC.len() as u64 + 48 + catalog.metadata()?.len();
    let mut blobs = Vec::new();
    let mut shared_bytes = 0u64;
    for bucket in fs::read_dir(dir.join("blobs"))? {
        let bucket = bucket?;
        if !bucket.file_type()?.is_dir() {
            return Err(invalid());
        }
        for entry in fs::read_dir(bucket.path())? {
            let entry = entry?;
            let hash = entry.file_name().into_string().map_err(|_| invalid())?;
            if blobs.len() as u64 >= MAX_BLOBS
                || !crate::assets::valid_hash(&hash)
                || bucket.file_name() != std::ffi::OsStr::new(&hash[..2])
                || !entry.file_type()?.is_file()
            {
                return Err(invalid());
            }
            bytes = bytes.saturating_add(72);
            if shared {
                shared_bytes = shared_bytes.saturating_add(entry.metadata()?.len());
            } else {
                bytes = bytes.saturating_add(entry.metadata()?.len());
            }
            blobs.push((hash, entry.path()));
        }
    }
    if bytes.saturating_add(shared_bytes) > LIMIT {
        return Err(invalid());
    }
    let base = parent(output);
    space::require(&[(Area::Output, base, bytes)])?;
    let mut tmp = NamedTempFile::new_in(base)?;
    let count = blobs.len() as u64;
    let pool = if shared && !blobs.is_empty() {
        Some(AssetStore::new(objects::capture_root(parent(base), true)?)?)
    } else {
        None
    };
    let mut pooled = Vec::new();
    {
        let mut out = BufWriter::new(&mut tmp);
        out.write_all(if pool.is_some() { SHARED } else { MAGIC })?;
        append(&catalog, &mut out)?;
        out.write_all(&count.to_le_bytes())?;
        blobs.sort_unstable();
        for (name, path) in blobs {
            out.write_all(name.as_bytes())?;
            if let Some(pool) = &pool {
                let size = path.metadata()?.len();
                out.write_all(&size.to_le_bytes())?;
                if !pool.verify_blob(&name)? {
                    space::require(&[(Area::Backup, pool.root(), size.saturating_add(bytes))])?;
                    let staged = pool.stage(&name)?;
                    copy_blob(&path, staged.path(), &name)?;
                    pool.publish(staged, &name)?;
                }
                pooled.push(name);
            } else {
                append(&path, &mut out)?;
            }
        }
        out.flush()?;
    }
    let mut hash = Sha256::new();
    if io::copy(&mut File::open(tmp.path())?, &mut hash)? + 32 != bytes {
        return Err(invalid());
    }
    let trailer = hash.clone().finalize();
    tmp.write_all(&trailer)?;
    hash.update(trailer);
    if let Some(pool) = pool {
        sync_dir(pool.root())?;
    }
    let result = summary(
        dir,
        bytes,
        count,
        format!("{:x}", hash.finalize()),
        pooled,
        shared_bytes,
    )?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(output).map_err(|e| e.error)?;
    sync_dir(base)?;
    Ok(result)
}

impl CapturePackage {
    /// Export only durable offline reading material. Never carry device
    /// bindings or topic relationships to another vault.
    pub fn export(store: &WriterStore, output: &Path) -> Result<CaptureSummary, StoreError> {
        if store.is_read_only() {
            return Err(StoreError::ReadOnly);
        }
        store.flush()?;
        let root = parent(store.db_path());
        if output.try_exists()?
            || parent(output)
                .canonicalize()?
                .starts_with(root.canonicalize()?)
        {
            return Err(StoreError::IntegrityFailed(
                "Choose a new file outside the vault · 请选择文库外的新文件".into(),
            ));
        }
        let temp = stage(root)?;
        let dir = temp.path().join(LIBRARY);
        if !capture::snapshot(root, &dir)? {
            return Err(StoreError::NotFound(
                "No local captures · 还没有本机资料".into(),
            ));
        }
        capture::verify(&dir)?;
        capture::prepare_import(&dir, &uuid::Uuid::new_v4().to_string(), &"0".repeat(64))?;
        let db = Connection::open(dir.join(CATALOG))?;
        db.execute_batch("PRAGMA trusted_schema=OFF; VACUUM")?;
        drop(db);
        pack(&dir, output, false)
    }

    /// Read and verify all records in a private temporary directory.
    pub fn preview(path: &Path) -> Result<CaptureSummary, StoreError> {
        let temp = stage(&std::env::temp_dir())?;
        unpack(path, temp.path(), Area::Temp, None)
    }

    /// A re-import of the same file is harmless, including after later edits.
    /// Never replace or merge an existing, independently created catalog.
    pub fn import(store: &WriterStore, path: &Path) -> Result<bool, StoreError> {
        if store.is_read_only() {
            return Err(StoreError::ReadOnly);
        }
        store.flush()?;
        let vault = parent(store.db_path());
        let id = VaultBundle::local_id(vault)?;
        let temp = stage(vault)?;
        let summary = unpack(path, temp.path(), Area::Vault, None)?;
        let target = vault.join(LIBRARY);
        let existing = capture::CaptureStore::open_existing(vault)?;
        if existing.is_some() {
            if !target.symlink_metadata()?.is_dir() {
                return Err(invalid());
            }
            capture::verify(&target)?;
            if capture::imported_from(&target)?.as_deref() == Some(&summary.sha256) {
                return Ok(false);
            }
        }
        capture::prepare_import(temp.path(), &id, &summary.sha256)?;
        capture::verify(temp.path())?;
        File::open(temp.path().join(CATALOG))?.sync_all()?;
        // Pin the verified identity until publication. A competing capture
        // writer can only create a new directory, never lose its own work.
        if store.writer().snapshot()?.sync_local_id() != id {
            return Err(StoreError::VaultBusy);
        }
        if let Some(existing) = existing {
            install_over_empty(temp, &target, &existing)?;
        } else {
            space::publish_directory(temp, &target)?;
        }
        Ok(true)
    }
}

/// Merely opening the capture panel creates a pristine catalog. Allow that
/// case only, and never remove the destination before a successful exchange.
fn install_over_empty(
    temp: TempDir,
    target: &Path,
    existing: &capture::CaptureStore,
) -> Result<(), StoreError> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    let _guard = capture::directory_lock(target, true)?;
    let db = Connection::open_with_flags(
        target.join(CATALOG),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON")?;
    // All durable capture data references sources, except retired request
    // IDs. Also refuse catalogs with any history of writes or an earlier import.
    if !db
        .prepare(
            "SELECT 1 FROM metadata WHERE singleton=1 AND serial=0 AND package IS NULL
            AND library=?1 AND (vault=?2 OR pending=?2)
            AND NOT EXISTS (SELECT 1 FROM sources) AND NOT EXISTS (SELECT 1 FROM retired)",
        )?
        .exists([existing.id(), existing.vault_id()])?
        || fs::read_dir(target.join("blobs"))?.next().is_some()
    {
        return Err(StoreError::IntegrityFailed(
            "This vault already has local captures · 此文库已有本机资料，不会覆盖".into(),
        ));
    }
    drop(db);
    sync_dir(temp.path())?;
    renameat_with(CWD, temp.path(), CWD, target, RenameFlags::EXCHANGE).map_err(io::Error::from)?;
    // From now on the temporary path denotes the old catalog. Only unlink
    // the known empty workspace, never recursively delete unexpected files.
    let old = temp.keep();
    sync_dir(parent(target))?;
    fs::remove_dir(old.join("blobs"))?;
    fs::remove_file(old.join(CATALOG))?;
    fs::remove_dir(old)?;
    sync_dir(parent(target))
}

