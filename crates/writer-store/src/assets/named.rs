//! A short directory name is only a lookup hint. Asset identity, references,
//! backup objects and the wire format always use all 256 bits of the digest.
use super::*;
use std::{
    collections::HashMap,
    io::{self, ErrorKind},
    os::unix::fs::MetadataExt,
    sync::LazyLock,
};

const PREFIXES: [usize; 5] = [12, 16, 24, 32, 64];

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
