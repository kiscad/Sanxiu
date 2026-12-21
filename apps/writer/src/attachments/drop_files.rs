//! Dropping a path is a request for a choice, never an implicit file read.
use super::*;
use std::{io::Read, path::Path};
use writer_ui::{editor_session::DroppedFiles, preview};

const MAX_FILE: u64 = 128 << 20;

pub(super) struct Batch {
    pub target: Target,
    pub block: usize,
    pub paths: Vec<PathBuf>,
    pub cancel: Option<Arc<AtomicBool>>,
    pub finished: bool,
    pub lines: Vec<String>,
}

pub(super) struct FileLink {
    pub uri: String,
    pub label: String,
    pub image: bool,
    pub asset: Option<PendingAsset>,
}

pub(super) fn external_uri(path: &Path) -> Result<String, String> {
    let raw = path
        .to_str()
        .filter(|_| path.is_absolute())
        .ok_or("Unsupported path · 不支持的路径")?;
    let mut uri = "file://".to_string();
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~/".contains(&b) {
            uri.push(b as char);
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    Ok(uri)
}

fn read_file(path: &Path, len: u64) -> Result<Vec<u8>, String> {
    if len > MAX_FILE {
        return Err("File exceeds 128 MiB · 文件超过 128 MiB".into());
    }
    let file = writer_store::assets::open_regular(path).map_err(|e| e.to_string())?;
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return Err("Not a regular file · 非普通文件".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 != len {
        return Err("File changed · 文件已变化".into());
    }
    Ok(bytes)
}

pub(crate) fn file_type(path: &Path, data: &[u8]) -> Result<(&'static str, String, bool), String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty() && e.len() <= 16 && e.bytes().all(|b| b.is_ascii_alphanumeric()))
        .unwrap_or("bin")
        .to_ascii_lowercase();
    if let Some(mime) = preview::asset_mime_for_path(path) {
        match ext.as_str() {
            "lottie" => {
                writer_io::dotlottie::inspect_dotlottie_bytes(data).map_err(|e| e.to_string())?;
            }
            "svg" => {
                // An SVG may refer to local resources. Never resolve them on import.
                let mut opts = resvg::usvg::Options::default();
                opts.image_href_resolver.resolve_string = Box::new(|_, _| None);
                resvg::usvg::Tree::from_data(data, &opts).map_err(|e| e.to_string())?;
            }
            _ => {
                let actual = raster(data)?;
                if actual != ext
                    && !matches!((actual, ext.as_str()), ("jpg", "jpeg") | ("tiff", "tif"))
                {
                    return Err("Image type mismatch · 图片格式与扩展名不符".into());
                }
            }
        }
        return Ok((mime, ext, true));
    }
    let mime = match ext.as_str() {
        "txt" => "text/plain",
        "md" => "text/markdown",
        "csv" => "text/csv",
        "json" => "application/json",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "mp3" => "audio/mpeg",
        "mp4" => "video/mp4",
        _ => "application/octet-stream",
    };
    Ok((mime, ext, false))
}

pub(super) fn prepare(store: &WriterStore, path: &Path, copy: bool) -> Result<FileLink, String> {
    let metadata = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !metadata.is_file() {
        return Err("Skip folders, links and special files · 跳过目录、符号链接及特殊文件".into());
    }
    let name = path
        .file_name()
        .and_then(|p| p.to_str())
        .ok_or("Unsupported filename · 不支持的文件名")?;
    let label = name.replace(['[', ']', '\\', '`', '~', '\n', '\r'], "_");
    if !copy {
        return Ok(FileLink {
            uri: external_uri(path)?,
            label,
            image: false,
            asset: None,
        });
    }
    let bytes = read_file(path, metadata.len())?;
    let (mime, ext, image) = file_type(path, &bytes)?;
    let asset = store
        .stage_editor_asset(&bytes, mime, name)
        .map_err(|e| e.to_string())?;
    Ok(FileLink {
        uri: format!("asset://{}.{ext}", asset.hash()),
        label,
        image,
        asset: Some(asset),
    })
}

impl WriterWorkspace {
    pub(crate) fn request_drop(
        &mut self,
        editor: Entity<EditorSession>,
        event: &DroppedFiles,
        cx: &mut Context<Self>,
    ) {
        if event.paths.is_empty()
            || self.attachment_modal()
            || self.attachments.busy
            || self.waiting_for_save
            || self.sync.blocking()
            || self.overlay != OverlayMode::None
        {
            return;
        }
        let Some(target) = Target::new(self, editor, cx) else {
            return;
        };
        self.attachments.drop_files = Some(Batch {
            target,
            block: event.block,
            paths: event.paths.clone(),
            cancel: None,
            finished: false,
            lines: vec![],
        });
        cx.notify();
    }

    pub(super) fn cancel_drop(&mut self, cx: &mut Context<Self>) {
        if let Some(batch) = self.attachments.drop_files.take()
            && let Some(cancel) = batch.cancel
        {
            cancel.store(true, Ordering::Release);
        }
        self.attachments.busy = false;
        cx.notify();
    }

    pub(super) fn start_drop(&mut self, copy: bool, cx: &mut Context<Self>) {
        let Some(batch) = self.attachments.drop_files.as_mut() else {
            return;
        };
        if batch.finished || batch.cancel.is_some() {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        batch.cancel = Some(cancel.clone());
        self.attachments.busy = true;
        let paths = batch.paths.clone();
        let generation = self.generation;
        let store = self.store.clone();
        cx.spawn(async move |this, cx| {
            let mut assets = vec![];
            let mut payload = vec![];
            let mut seen_paths = HashSet::new();
            let mut seen_content = HashSet::new();
            for path in paths {
                if cancel.load(Ordering::Acquire) {
                    return;
                }
                let name = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                let result = if seen_paths.insert(path.clone()) {
                    let store = store.clone();
                    cx.background_spawn(async move { prepare(&store, &path, copy) })
                        .await
                } else {
                    Err("Duplicate · 重复路径".into())
                };
                if cancel.load(Ordering::Acquire) {
                    return;
                }
                let line = match result {
                    Ok(file) => {
                        let key = file
                            .asset
                            .as_ref()
                            .map_or_else(|| file.uri.clone(), |a| a.hash().to_owned());
                        if !seen_content.insert(key) {
                            format!("{name} · Duplicate · 内容重复")
                        } else {
                            let prefix = if file.image { "!" } else { "" };
                            payload.push(format!("{prefix}[{}]({})", file.label, file.uri));
                            assets.extend(file.asset);
                            format!("✓ {name}")
                        }
                    }
                    Err(e) => format!("{name} · {e}"),
                };
                if !this
                    .update(cx, |s, cx| {
                        if s.generation != generation {
                            return false;
                        }
                        let Some(batch) = &mut s.attachments.drop_files else {
                            return false;
                        };
                        batch.lines.push(line);
                        cx.notify();
                        true
                    })
                    .unwrap_or(false)
                {
                    return;
                }
            }
            let _ = this.update(cx, |s, cx| {
                if s.generation != generation || cancel.load(Ordering::Acquire) {
                    return;
                }
                let Some(mut batch) = s.attachments.drop_files.take() else {
                    return;
                };
                s.attachments.busy = false;
                batch.cancel = None;
                batch.finished = true;
                let count = payload.len();
                let import = Import {
                    text: payload.join("\n"),
                    assets,
                };
                let inserted = count > 0 && batch.target.matches(s, cx) && {
                    let tx = batch
                        .target
                        .editor
                        .read(cx)
                        .block_insert_edit(batch.block, &import.text);
                    s.commit_import(&batch.target, &import, tx, cx)
                };
                if !inserted && count > 0 {
                    batch.lines.push(
                        s.ui.text(
                            "Target changed or inside code. Nothing inserted.",
                            "落点已变化或处于代码块内，未插入任何内容。",
                        )
                        .into(),
                    );
                }
                if !inserted || count != batch.paths.len() {
                    s.attachments.drop_files = Some(batch);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
