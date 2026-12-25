//! A short directory name is only a lookup hint. Asset identity, references,
//! backup objects and the wire format always use all 256 bits of the digest.
use super::*;
use crate::writer_queue::WriterStore;
use std::{
    collections::HashMap,
    io::{self, ErrorKind},
    os::unix::fs::MetadataExt,
    sync::LazyLock,
};

const PREFIXES: [usize; 5] = [12, 16, 24, 32, 64];

pub(super) fn named_bucket(name: &str) -> bool {
    PREFIXES.contains(&name.len()) && name.bytes().all(|b| b.is_ascii_hexdigit())
}

fn safe_name(input: &str) -> String {
    // Names from remote snapshots and old library databases are untrusted.
    let name: String = input
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .trim_matches(|c: char| c.is_whitespace() || c == '.')
        .chars()
        .map(|c| {
            if c.is_control() || "<>:\"|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    if name.is_empty() {
        return "attachment".into();
    }
    if name.len() <= 255 {
        return name;
    }
    let suffix = name
        .rfind('.')
        .map(|i| &name[i..])
        .filter(|s| s.len() <= 32)
        .unwrap_or("");
    format!(
        "{}{suffix}",
        &name[..name.floor_char_boundary(255 - suffix.len())]
    )
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct Stamp {
    dev: u64,
    inode: u64,
    len: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}
impl From<&fs::Metadata> for Stamp {
    fn from(m: &fs::Metadata) -> Self {
        Self {
            dev: m.dev(),
            inode: m.ino(),
            len: m.len(),
            modified: (m.mtime(), m.mtime_nsec()),
            changed: (m.ctime(), m.ctime_nsec()),
        }
    }
}

// The editor resolves a URI during layout. Never hash a whole animation on
// every frame. Only reuse a match while the exact file is unchanged.
type Verified = HashMap<(PathBuf, String), (PathBuf, Stamp)>;
static VERIFIED: LazyLock<Mutex<Verified>> = LazyLock::new(Mutex::default);

fn metadata(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match path.symlink_metadata() {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

pub(super) fn file_digest(root: &Path, path: &Path) -> io::Result<(String, u64)> {
    let relative = path.strip_prefix(root).map_err(io::Error::other)?;
    let mut f = crate::markdown::open_source(root, relative)?;
    let before = Stamp::from(&f.metadata()?);
    let mut hasher = Sha256::new();
    let len = io::copy(&mut f, &mut hasher)?;
    if before != Stamp::from(&f.metadata()?) || len != before.len {
        return Err(io::Error::other("attachment changed while hashing"));
    }
    Ok((format!("{:x}", hasher.finalize()), len))
}

fn current_stamp(path: &Path) -> Option<Stamp> {
    let m = path.symlink_metadata().ok()?;
    m.is_file().then(|| Stamp::from(&m))
}

fn cached_named_path(root: &Path, hash: &str) -> Option<PathBuf> {
    let key = (root.to_owned(), hash.to_owned());
    let (path, stamp) = VERIFIED.lock().unwrap().get(&key).cloned()?;
    (path.parent()?.symlink_metadata().ok()?.is_dir() && current_stamp(&path) == Some(stamp))
        .then_some(path)
}

fn named_path(root: &Path, hash: &str) -> io::Result<Option<PathBuf>> {
    if let Some(path) = cached_named_path(root, hash) {
        return Ok(Some(path));
    }
    for n in PREFIXES {
        let dir = root.join(&hash[..n]);
        if !metadata(&dir)?.is_some_and(|m| m.is_dir()) {
            continue;
        }
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            if !entry.file_type()?.is_file()
                || entry.file_name().as_encoded_bytes().starts_with(b".")
            {
                continue;
            }
            let path = entry.path();
            let Some(stamp) = current_stamp(&path) else {
                continue;
            };
            if file_digest(root, &path)?.0 == hash && current_stamp(&path) == Some(stamp) {
                let mut cache = VERIFIED.lock().unwrap();
                if cache.len() >= 4096 {
                    cache.clear();
                }
                cache.insert((root.to_owned(), hash.to_owned()), (path.clone(), stamp));
                return Ok(Some(path));
            }
        }
    }
    Ok(None)
}

pub(super) fn locate(root: &Path, hash: &str, named: bool) -> io::Result<Option<PathBuf>> {
    if !valid_hash(hash) || !metadata(root)?.is_some_and(|m| m.is_dir()) {
        return Ok(None);
    }
    if let Some(path) = legacy_path(root, hash)? {
        return Ok(Some(path));
    }
    if named {
        named_path(root, hash)
    } else {
        Ok(None)
    }
}

fn legacy_path(root: &Path, hash: &str) -> io::Result<Option<PathBuf>> {
    let legacy = root.join(&hash[..2]);
    if metadata(&legacy)?.is_some_and(|m| m.is_dir()) {
        let path = legacy.join(hash);
        if metadata(&path)?.is_some_and(|m| m.is_file()) {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

/// Resolve a bound asset URI without a database query, including pending
/// imports which have not been committed yet. Never accept a prefix alone.
pub fn resolve_blob_path(root: &Path, hash: &str) -> Option<PathBuf> {
    locate(root, hash, true).ok().flatten()
}

/// Layout may check file metadata, but must leave directory scans and digest
/// verification to a background call to `resolve_blob_path` on a cache miss.
pub fn cached_blob_path(root: &Path, hash: &str) -> Option<PathBuf> {
    if !valid_hash(hash) || !root.symlink_metadata().ok()?.is_dir() {
        return None;
    }
    legacy_path(root, hash)
        .ok()?
        .or_else(|| cached_named_path(root, hash))
}

pub(super) fn open_bucket(root: &File, name: &str) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags, openat};
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    Ok(File::from(openat(root, name, flags, Mode::empty())?))
}

fn invalid() -> StoreError {
    StoreError::IntegrityFailed("unsafe attachment path or occupied hash directory".into())
}

impl AssetStore {
    // Serialize competing names for the same content before making any file
    // visible. A different digest already in this bucket lengthens the prefix.
    fn destination(
        &self,
        hash: &str,
        name: &str,
        repair: bool,
    ) -> Result<Option<(File, PathBuf)>, StoreError> {
        let name = safe_name(name);
        let root = self.open_root()?;
        for n in PREFIXES {
            let prefix = &hash[..n];
            let dir = self.root.join(prefix);
            match fs::create_dir(&dir) {
                Err(e) if e.kind() == ErrorKind::AlreadyExists => (),
                result => result?,
            }
            let bucket = open_bucket(&root, prefix)?;
            bucket.lock()?;
            let path = dir.join(&name);
            let mut occupied = false;
            for entry in fs::read_dir(&dir)? {
                let entry = entry?;
                let ty = entry.file_type()?;
                if entry.file_name().as_encoded_bytes().starts_with(b".") {
                    continue;
                }
                if !ty.is_file() {
                    if entry.path() == path {
                        return Err(invalid());
                    }
                    occupied = true;
                    continue;
                }
                let digest = file_digest(&self.root, &entry.path())?.0;
                if digest == hash {
                    return Ok(None);
                }
                // Recovery preserves the damaged bytes before replacement.
                // A genuine collision must never replace the other attachment.
                if !(repair && entry.path() == path && !digest.starts_with(prefix)) {
                    occupied = true;
                }
            }
            if !occupied {
                return Ok(Some((bucket, path)));
            }
        }
        Err(invalid())
    }

    pub(crate) fn write_named(&self, data: &[u8], name: &str) -> Result<AssetHash, StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        let hash = format!("{:x}", Sha256::digest(data));
        if !self.verify_blob(&hash)? {
            let mut staged = self.stage_named()?;
            staged.write_all(data)?;
            staged.as_file().sync_all()?;
            self.publish_named(staged, &hash, name, false)?;
        }
        Ok(AssetHash(hash))
    }

    fn stage_named(&self) -> Result<NamedTempFile, StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        if metadata(&self.root)?.is_none() {
            crate::profile::create_private_dir(&self.root)?;
        }
        self.open_root()?;
        Ok(NamedTempFile::new_in(&self.root)?)
    }

    fn publish_named(
        &self,
        mut staged: NamedTempFile,
        hash: &str,
        name: &str,
        repair: bool,
    ) -> Result<(), StoreError> {
        use rustix::fs::{RenameFlags, renameat_with};
        if !valid_hash(hash) {
            return Err(invalid());
        }
        let root = self.open_root()?;
        let old = self.root.join(&hash[..2]);
        if metadata(&old)?.is_some_and(|m| !m.is_dir()) {
            return Err(invalid());
        }
        let legacy = old.join(hash);
        if metadata(&legacy)?.is_some() {
            return self.publish_at(staged, hash, &legacy);
        }
        if let Some((bucket, path)) = self.destination(hash, name, repair)? {
            if repair && metadata(&path)?.is_some() {
                return self.publish_at(staged, hash, &path);
            }
            // A competing creator must win even after the directory check.
            // Address both names through the already opened directories.
            renameat_with(
                &root,
                staged.path().file_name().ok_or_else(invalid)?,
                &bucket,
                path.file_name().ok_or_else(invalid)?,
                RenameFlags::NOREPLACE,
            )
            .map_err(io::Error::from)?;
            staged.disable_cleanup(true);
            bucket.sync_all()?;
            root.sync_all()?;
        }
        Ok(())
    }
}

impl WriterStore {
    /// Plan B already stores assets in canonical content-addressed layout.
    pub fn organize_assets(&self) -> Result<usize, StoreError> {
        if self.is_read_only() {
            return Err(StoreError::ReadOnly);
        }
        self.flush()?;
        Ok(0)
    }
}
