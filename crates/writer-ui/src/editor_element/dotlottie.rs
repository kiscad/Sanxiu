//! Background preview generation for standalone dotLottie files.
//!
//! The editor uses the native `dotlottie-rs + ThorVG` cache as its display
//! source. When a user drops a `.lottie` archive, this cache asks writer-io to
//! generate bounded animated frames without blocking the GPUI render thread.

use super::EditorView;
use crate::preview::{DotLottiePreview, inspect_dotlottie};
use gpui_kit::{AppContext, Context, Entity};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Default)]
struct Entry {
    pending: bool,
    result: Option<Result<PathBuf, String>>,
}

#[derive(Default)]
struct MetadataEntry {
    pending: bool,
    result: Option<Result<DotLottiePreview, String>>,
}

pub(super) enum MetadataState {
    Pending,
    Ready(DotLottiePreview),
    Failed,
}

#[derive(Default)]
pub(super) struct Cache {
    entries: HashMap<PathBuf, Entry>,
    metadata: HashMap<PathBuf, MetadataEntry>,
    running: usize,
}

impl Cache {
    pub(super) fn ready(&self, path: &Path) -> Option<DotLottiePreview> {
        self.metadata
            .get(path)
            .and_then(|entry| entry.result.as_ref())
            .and_then(|result| result.as_ref().ok())
            .cloned()
    }

    pub(super) fn lookup_metadata(
        &mut self,
        path: &Path,
        view: Entity<EditorView>,
        cx: &mut Context<EditorView>,
    ) -> MetadataState {
        let entry = self.metadata.entry(path.to_path_buf()).or_default();
        if entry.result.is_none() && !entry.pending && self.running < 2 {
            entry.pending = true;
            self.running += 1;
            let key = path.to_path_buf();
            let work_key = key.clone();
            let task = cx.background_spawn(async move {
                inspect_dotlottie(&work_key).ok_or_else(|| "invalid dotLottie".to_owned())
            });
            cx.spawn(async move |_this, cx| {
                let result = task.await;
                let _ = view.update(cx, |view, cx| {
                    let cache = view.dotlottie_cache.get_mut();
                    cache.running = cache.running.saturating_sub(1);
                    if let Some(entry) = cache.metadata.get_mut(&key) {
                        entry.pending = false;
                        entry.result = Some(result);
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        match self
            .metadata
            .get(path)
            .and_then(|entry| entry.result.as_ref())
        {
            Some(Ok(preview)) => MetadataState::Ready(preview.clone()),
            Some(Err(_)) => MetadataState::Failed,
            None => MetadataState::Pending,
        }
    }

    pub(super) fn lookup(
        &mut self,
        path: &Path,
        view: Entity<EditorView>,
        cx: &mut Context<EditorView>,
    ) -> Option<PathBuf> {
        let entry = self.entries.entry(path.to_path_buf()).or_default();
        if entry.result.is_none() && !entry.pending && self.running < 2 {
            entry.pending = true;
            self.running += 1;
            let key = path.to_path_buf();
            let work_key = key.clone();
            let task = cx.background_spawn(async move {
                let output = writer_io::dotlottie::ensure_dotlottie_preview(&work_key)
                    .map_err(|error| error.to_string())?;
                let preview = inspect_dotlottie(&work_key)
                    .ok_or_else(|| "generated dotLottie preview metadata is invalid".to_owned())?;
                Ok::<_, String>((output, preview))
            });
            // The native renderer publishes the first poster before finishing
            // all sampled frames. Watch for that sidecar off the UI executor so
            // the reader can show an immediate visual response without a
            // render-loop poll or a second ThorVG worker.
            let poster_key = key.clone();
            let poster_view = view.clone();
            let poster_metadata_key = key.clone();
            let poster_task = cx.background_spawn(async move {
                for _ in 0..600 {
                    if let Some(poster) = writer_io::dotlottie::dotlottie_poster_path(&poster_key) {
                        return Some(poster);
                    }
                    async_io::Timer::after(std::time::Duration::from_millis(100)).await;
                }
                None
            });
            cx.spawn(async move |_this, cx| {
                if let Some(poster) = poster_task.await {
                    let _ = poster_view.update(cx, |view, cx| {
                        if let Some(entry) = view
                            .dotlottie_cache
                            .get_mut()
                            .metadata
                            .get_mut(&poster_metadata_key)
                        {
                            if let Some(Ok(preview)) = entry.result.as_mut() {
                                preview.poster = Some(poster);
                            }
                        }
                        cx.notify();
                    });
                }
            })
            .detach();
            cx.spawn(async move |_this, cx| {
                let result = task.await;
                let _ = view.update(cx, |view, cx| {
                    let cache = view.dotlottie_cache.get_mut();
                    cache.running = cache.running.saturating_sub(1);
                    let metadata_result = result
                        .as_ref()
                        .map(|(_, preview)| Ok(preview.clone()))
                        .unwrap_or_else(|error| Err(error.clone()));
                    if let Some(entry) = cache.entries.get_mut(&key) {
                        entry.pending = false;
                        entry.result = Some(result.map(|(output, _)| output));
                    }
                    if let Some(entry) = cache.metadata.get_mut(&key) {
                        entry.result = Some(metadata_result);
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        self.entries
            .get(path)
            .and_then(|entry| entry.result.as_ref())
            .and_then(|result| result.as_ref().ok())
            .cloned()
    }

    pub(super) fn failed(&self, path: &Path) -> bool {
        self.entries
            .get(path)
            .and_then(|entry| entry.result.as_ref())
            .is_some_and(Result::is_err)
    }
}
