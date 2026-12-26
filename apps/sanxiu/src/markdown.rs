//! Whole-library Markdown exchange. Both entry points preview the same frozen
//! batch. Parsing never creates a vault, follows a link, or stages a blob.
use super::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::os::unix::fs::PermissionsExt;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read, Write},
    path::Path,
};
use sanxiu_core::xl::markdown_destinations;
use sanxiu_export::exchange::{
    FidelityStatus as Status, ImportItemReport as Item,
    markdown::{Names, portable_body, relative, resolve},
};
use sanxiu_store::{
    assets::referenced_hashes,
    markdown::{Folder, Import, open_source},
    note_links::NoteLink,
    space,
};

mod export;
mod import;
mod panel;

#[derive(Default)]
pub(super) struct Panel {
    request: uuid::Uuid,
    busy: bool,
    pub(super) applying: bool,
    status: String,
    page: usize,
    plan: Option<Plan>,
}
use export::preview_export;
use import::preview_import;
#[cfg(test)]
mod tests;

const SIDECAR: &str = ".sanxiu-report.json";
const MAX_FILE: u64 = 128 << 20;
const MAX_TEXT: u64 = 256 << 20;
const LOSS: &str = "Markdown excludes history, trash, drafts, project settings, tags, pins and reading positions. · 不保留历史、废纸篓、草稿、项目设置、标签、置顶和阅读位置。 Only inline Markdown links are rewritten. Hidden files are skipped. · 只转换行内 Markdown 链接，跳过隐藏文件。";
type Outcome<T> = Result<T, String>;
fn message(e: impl std::fmt::Display) -> String {
    e.to_string()
}
fn digest(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}
fn read(root: &Path, rel: &Path, limit: u64) -> Outcome<Vec<u8>> {
    let file = open_source(root, rel).map_err(message)?;
    let len = file.metadata().map_err(message)?.len();
    if len > limit {
        return Err("File or batch exceeds limit · 文件或批次过大".into());
    }
    let mut data = Vec::new();
    file.take(len + 1).read_to_end(&mut data).map_err(message)?;
    if data.len() as u64 != len {
        return Err("File changed during preview · 预览期间文件已变化".into());
    }
    Ok(data)
}

#[derive(Default, Serialize, Deserialize)]
struct Layout {
    folders: BTreeMap<PathBuf, String>,
    inbox: Option<PathBuf>,
    resources: BTreeSet<PathBuf>,
}
#[derive(Serialize)]
struct Report {
    operation: &'static str,
    limitations: &'static str,
    notes: usize,
    skipped: usize,
    assets: usize,
    items: Vec<Item>,
    layout: Layout,
}
impl Report {
    fn new(operation: &'static str) -> Self {
        Self {
            operation,
            limitations: LOSS,
            notes: 0,
            skipped: 0,
            assets: 0,
            items: Vec::new(),
            layout: Layout::default(),
        }
    }
    fn failed(&self) -> bool {
        self.items.iter().any(|i| i.status == Status::Failed)
    }
    fn problem(&mut self, path: &Path, reason: String) {
        self.items.push(Item {
            source_id: path.display().to_string(),
            status: Status::Failed,
            details: vec![reason],
        });
    }
}

fn item(path: &Path) -> Item {
    Item {
        source_id: path.display().to_string(),
        status: Status::Exact,
        details: Vec::new(),
    }
}
fn warn(i: &mut Item, reason: impl Into<String>) {
    if i.status == Status::Exact {
        i.status = Status::Transformed;
    }
    let reason = reason.into();
    if !i.details.contains(&reason) {
        i.details.push(reason);
    }
}

struct Blob {
    path: PathBuf,
    hash: String,
    mime: &'static str,
    len: u64,
}
impl Blob {
    fn verified(&self, root: &Path) -> Outcome<Vec<u8>> {
        let data = read(root, &self.path, MAX_FILE)
            .map_err(|e| format!("{} · {e}", self.path.display()))?;
        if digest(&data) != self.hash {
            return Err(format!(
                "{} · Attachment changed · 附件已变化",
                self.path.display()
            ));
        }
        Ok(data)
    }
}
enum Work {
    Export(BTreeMap<PathBuf, String>),
    Import(Import),
}
struct Plan {
    report: Report,
    root: PathBuf,
    vault: PathBuf,
    blobs: BTreeMap<PathBuf, Blob>,
    work: Work,
}

impl Plan {
    fn can_apply(&self) -> bool {
        !self.report.failed() && (self.report.notes > 0 || matches!(self.work, Work::Export(_)))
    }
    fn apply(self, store: Option<&WriterStore>) -> Outcome<()> {
        if !self.can_apply() {
            return Err("Resolve preview errors first · 请先解决预览错误".into());
        }
        let bytes = self.blobs.values().map(|b| b.len).sum::<u64>();
        match self.work {
            Work::Export(notes) => {
                let report = serde_json::to_vec_pretty(&self.report).map_err(message)?;
                let bytes = bytes
                    + report.len() as u64
                    + notes.values().map(|s| s.len() as u64).sum::<u64>();
                space::require_output(&self.root, bytes).map_err(message)?;
                let dir = tempfile::Builder::new()
                    .prefix(".sanxiu-markdown-")
                    .permissions(fs::Permissions::from_mode(0o700))
                    .tempdir_in(self.root.parent().unwrap())
                    .map_err(message)?;
                let write = |rel: &Path, data: &[u8]| -> Outcome<()> {
                    let path = dir.path().join(rel);
                    fs::create_dir_all(path.parent().unwrap()).map_err(message)?;
                    let mut f = fs::File::create_new(&path).map_err(message)?;
                    f.write_all(data).map_err(message)?;
                    f.sync_all().map_err(message)
                };
                for path in self.report.layout.folders.keys() {
                    fs::create_dir_all(dir.path().join(path)).map_err(message)?;
                }
                for (path, text) in notes {
                    write(&path, text.as_bytes())?;
                }
                for (path, blob) in self.blobs {
                    write(&path, &blob.verified(&self.vault)?)?;
                }
                write(Path::new(SIDECAR), &report)?;
                space::publish_directory(dir, &self.root).map_err(message)
            }
            Work::Import(batch) => {
                let store = store.ok_or("Open the destination vault first")?;
                if store.db_path().parent()
                    != Some(self.vault.canonicalize().map_err(message)?.as_path())
                {
                    return Err("Vault changed · 文库已切换".into());
                }
                let mut pending = HashMap::new();
                space::require_output(
                    &self.vault,
                    bytes
                        + batch
                            .notes
                            .iter()
                            .map(|n| n.len_bytes() as u64 * 5)
                            .sum::<u64>(),
                )
                .map_err(message)?;
                // Stage each digest once with its previewable name when
                // available, but recheck every alias against the preview.
                let mut resources: Vec<_> = self.blobs.values().collect();
                resources.sort_by_cached_key(|b| {
                    sanxiu_ui::preview::asset_mime_for_path(&b.path).is_none()
                });
                for blob in resources {
                    let data = blob.verified(&self.root)?;
                    if pending.contains_key(&blob.hash) {
                        continue;
                    }
                    let name = blob.path.file_name().unwrap().to_string_lossy();
                    let asset = store
                        .stage_editor_asset(&data, blob.mime, &name)
                        .map_err(message)?;
                    pending.insert(blob.hash.clone(), asset);
                }
                store.import_markdown(batch, pending).map_err(message)
            }
        }
    }
}

pub(super) fn command(cmd: &str, args: &[std::ffi::OsString]) -> i32 {
    let [vault, path, options @ ..] = args else {
        return 2;
    };
    if [vault, path]
        .into_iter()
        .any(|s| s.is_empty() || s.as_encoded_bytes().starts_with(b"-"))
    {
        return 2;
    }
    let importing = cmd == "import-markdown";
    let (copies, apply) = match options {
        [] => (false, false),
        [a] if a == "--apply" => (false, true),
        [a] if importing && a == "--copies" => (true, false),
        [a, b] if importing && a == "--copies" && b == "--apply" => (true, true),
        _ => return 2,
    };
    let vault = Path::new(vault);
    let run = || -> Outcome<()> {
        let plan = if importing {
            preview_import(vault, Path::new(path), copies)?
        } else {
            preview_export(vault, Path::new(path))?
        };
        println!(
            "{}",
            serde_json::to_string_pretty(&plan.report).map_err(message)?
        );
        if plan.report.failed() {
            return Err("Preview failed · 预览失败".into());
        }
        if apply && plan.can_apply() {
            if importing {
                if sanxiu_store::profile::needs_confirmation(vault)
                    && std::env::var_os("SANXIU_ALLOW_SHARED_VAULT").as_deref()
                        != Some(std::ffi::OsStr::new("1"))
                {
                    return Err(
                        "Review vault permissions before import · 请先确认文库目录权限".into(),
                    );
                }
                let store = WriterStore::open_exclusive(vault).map_err(message)?;
                plan.apply(Some(&store))?;
            } else {
                plan.apply(None)?;
            }
        }
        Ok(())
    };
    match run() {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("Markdown · {e}");
            1
        }
    }
}
