//! A short directory name cannot establish an attachment's identity. Hash
//! unverified files off the layout thread and coalesce repeated frame requests.
use super::EditorView;
use gpui_kit::{AppContext, Context};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use writer_store::assets::{cached_blob_path, resolve_blob_path};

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
