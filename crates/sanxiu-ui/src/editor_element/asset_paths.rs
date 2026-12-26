//! A short directory name cannot establish an attachment's identity. Hash
//! unverified files off the layout thread and coalesce repeated frame requests.
use super::EditorView;
use gpui_kit::{AppContext, Context};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// Open an existing regular file without following symlinks on Unix.
pub(super) fn open_regular(path: &Path) -> io::Result<File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = opts.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    Ok(file)
}

fn valid_hex_hash(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())
}

fn flat_blob_path(root: &Path, hash: &str) -> Option<PathBuf> {
    if !valid_hex_hash(hash) {
        return None;
    }
    let lower = hash.to_ascii_lowercase();
    let candidate = root.join(&lower[..2]).join(&lower);
    candidate
        .symlink_metadata()
        .is_ok_and(|m| m.file_type().is_file())
        .then_some(candidate)
}

fn cached_blob_path(root: &Path, hash: &str) -> Option<PathBuf> {
    flat_blob_path(root, hash)
}

fn resolve_blob_path(root: &Path, hash: &str) -> Option<PathBuf> {
    flat_blob_path(root, hash)
}

type Key = (PathBuf, String);

#[derive(Default)]
pub(super) struct Lookups {
    checking: HashSet<Key>,
    missing: HashMap<Key, Instant>,
}

pub(super) enum State {
    Ready(PathBuf),
    Pending,
    Missing,
}

impl From<Option<PathBuf>> for State {
    fn from(path: Option<PathBuf>) -> Self {
        path.map_or(Self::Missing, Self::Ready)
    }
}

impl Lookups {
    pub(super) fn clear_missing(&mut self) {
        self.missing.clear();
    }

    pub(super) fn lookup(
        &mut self,
        root: &Path,
        hash: &str,
        cx: &mut Context<EditorView>,
    ) -> State {
        if let Some(path) = cached_blob_path(root, hash) {
            return State::Ready(path);
        }
        let key = (root.to_owned(), hash.to_owned());
        if self
            .missing
            .get(&key)
            .is_some_and(|time| time.elapsed() < Duration::from_secs(5))
        {
            return State::Missing;
        }
        if self.checking.len() < 2 && self.checking.insert(key.clone()) {
            let (dir, digest) = key.clone();
            let check = cx.background_spawn(async move { resolve_blob_path(&dir, &digest) });
            cx.spawn(async move |view, cx| {
                let result = check.await;
                let _ = view.update(cx, |view, cx| {
                    let lookups = view.asset_paths.get_mut();
                    lookups.checking.remove(&key);
                    if result.is_none() {
                        lookups.missing.insert(key, Instant::now());
                    } else {
                        lookups.missing.remove(&key);
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        State::Pending
    }
}
