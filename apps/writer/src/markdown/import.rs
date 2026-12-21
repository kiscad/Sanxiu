use super::*;
use std::ops::Range;

fn inventory(root: &Path, report: &mut Report) -> Outcome<(BTreeSet<PathBuf>, BTreeSet<PathBuf>)> {
    let mut files = BTreeSet::new();
    let mut dirs = BTreeSet::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        let dir = root.join(&rel);
        if !dir.symlink_metadata().map_err(message)?.is_dir() {
            return Err("Source changed · 来源已变化".into());
        }
        for entry in fs::read_dir(dir).map_err(message)? {
            let entry = entry.map_err(message)?;
            let path = rel.join(entry.file_name());
            if path.to_str().is_none() {
                report.problem(&path, "Non-UTF-8 filename · 文件名不是 UTF-8".into());
                continue;
            }
            if entry.file_name().as_encoded_bytes().starts_with(b".") {
                continue;
            }
            let kind = entry.file_type().map_err(message)?;
            if kind.is_file() {
                files.insert(path);
            } else if kind.is_dir() {
                dirs.insert(path.clone());
                stack.push(path);
            } else {
                report.items.push(Item {
                    source_id: path.display().to_string(),
                    status: Status::Unsupported,
                    details: vec![
                        "Symlink or special file ignored · 已跳过符号链接或特殊文件".into(),
                    ],
                });
            }
            if files.len() + dirs.len() > 100_000 {
                return Err("Too many entries · 目录条目超过十万".into());
            }
        }
    }
    Ok((files, dirs))
}

#[derive(Deserialize)]
struct Sidecar {
    layout: Layout,
}
fn layout(root: &Path) -> Outcome<Layout> {
    match root.join(SIDECAR).symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Layout::default()),
        Ok(m) if m.is_file() => {
            serde_json::from_slice::<Sidecar>(&read(root, Path::new(SIDECAR), 16 << 20)?)
                .map(|s| s.layout)
                .map_err(message)
        }
        _ => Err("Unsafe Markdown report · 迁移报告不安全".into()),
    }
}

struct Draft {
    path: PathBuf,
    body: String,
    row: Item,
    links: Vec<(Range<usize>, PathBuf)>,
    skip: bool,
}

fn resource(root: &Path, path: &Path) -> Outcome<Blob> {
    let data = read(root, path, MAX_FILE)?;
    let (mime, _, _) = attachments::drop_files::file_type(path, &data)?;
    Ok(Blob {
        path: path.to_owned(),
        hash: digest(&data),
        mime,
        len: data.len() as u64,
    })
}

pub(super) fn preview_import(vault: &Path, source: &Path, copies: bool) -> Outcome<Plan> {
    if !source.symlink_metadata().map_err(message)?.is_dir() {
        return Err("Choose a folder · 请选普通目录".into());
    }
    let root = source.canonicalize().map_err(message)?;
    // Canonicalize the nearest existing ancestor even on first import.
    let proposed = std::path::absolute(vault).map_err(message)?;
    if proposed
        .components()
        .any(|p| p == std::path::Component::ParentDir)
    {
        return Err("Use a vault path without '..' · 请指定无上级跳转的文库路径".into());
    }
    let dest = proposed
        .ancestors()
        .find_map(|p| p.canonicalize().ok())
        .ok_or("Cannot resolve vault directory")?;
    if dest.starts_with(&root) || (vault.exists() && root.starts_with(&dest)) {
        return Err("Separate source and vault · 导入目录与文库不能互相包含".into());
    }
    let mut report = Report::new(if copies {
        "import-copies"
    } else {
        "import-skip"
    });
    let layout = layout(&root)?;
    let (files, dirs) = inventory(&root, &mut report)?;
    let paths: BTreeSet<_> = files
        .iter()
        .filter(|p| {
            !layout.resources.contains(*p)
                && p.extension()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| matches!(s.to_ascii_lowercase().as_str(), "md" | "markdown"))
        })
        .cloned()
        .collect();
    let db = vault.join("library.sqlite");
    let existing = if !copies && db.try_exists().map_err(message)? {
        LibraryRepository::read_only(db)
            .markdown_origins()
            .map_err(message)?
    } else {
        HashMap::new()
    };
    let now = now_secs();
    let mut batch = Import {
        notes: Vec::new(),
        groups: Vec::new(),
        created: now,
        skipped: Vec::new(),
    };
    let mut blobs = BTreeMap::new();
    let mut drafts = Vec::new();
    let mut ids = HashMap::new();
    let mut remaining = MAX_TEXT;
    let mut needed = BTreeSet::new();
    for path in &paths {
        let mut row = item(path);
        let raw = match read(&root, path, remaining.min(16 << 20))
            .and_then(|v| String::from_utf8(v).map_err(message))
        {
            Ok(body) => body,
            Err(e) => {
                report.problem(path, e);
                continue;
            }
        };
        remaining -= raw.len() as u64;
        let mut fingerprint = Sha256::new();
        fingerprint.update(path.as_os_str().as_encoded_bytes());
        fingerprint.update([0]);
        fingerprint.update(Sha256::digest(raw.as_bytes()));
        let mut links = Vec::new();
        for range in markdown_destinations(&raw) {
            let url = &raw[range.clone()];
            if url.starts_with('#') {
                continue;
            }
            if url.starts_with('/')
                || url.starts_with("~/")
                || url.starts_with("file:")
                || url.starts_with("writer-local:")
            {
                warn(
                    &mut row,
                    "External or library-specific link retained · 保留外部或原文库专属链接",
                );
                continue;
            }
            if url.split('/').next().is_some_and(|s| s.contains(':')) {
                continue;
            }
            let file = url.split(['?', '#']).next().unwrap();
            let Some(to) = resolve(path, file).filter(|p| files.contains(p)) else {
                row.status = Status::Failed;
                row.details
                    .push(format!("Unresolved relative file · 相对链接不可用 {file}"));
                continue;
            };
            if !paths.contains(&to) {
                if !blobs.contains_key(&to) {
                    match resource(&root, &to) {
                        Ok(blob) => {
                            blobs.insert(to.clone(), blob);
                        }
                        Err(e) => {
                            row.status = Status::Failed;
                            row.details.push(format!("{} · {e}", to.display()));
                            continue;
                        }
                    }
                }
                fingerprint.update(blobs[&to].hash.as_bytes());
            }
            if file != url {
                warn(
                    &mut row,
                    "Link fragment or query omitted · 省略链接锚点或查询参数",
                );
            }
            links.push((range, to));
        }
        let id = if copies {
            SheetId::generate()
        } else {
            SheetId(format!("md-{:x}", fingerprint.finalize()))
        };
        let mut skip = false;
        let mut created = now;
        if let Some(&(at, deleted)) = existing.get(&id) {
            if deleted {
                row.status = Status::Failed;
                row.details.push("Original in trash, restore or import copies · 原笔记在废纸篓中，请恢复或导入副本".into());
            } else {
                created = at;
                skip = true;
                batch.skipped.push((id.clone(), at));
                row.details
                    .push("Already imported, keeping local edits · 已导入，保留本地修改".into());
                if row.status != Status::Failed {
                    row.status = Status::Skipped;
                }
            }
        }
        if !skip {
            for parent in path
                .ancestors()
                .skip(1)
                .filter(|p| !p.as_os_str().is_empty())
            {
                needed.insert(parent.to_owned());
            }
        }
        ids.insert(
            path.clone(),
            NoteLink {
                id,
                created: Some(created),
            },
        );
        drafts.push(Draft {
            path: path.clone(),
            body: raw,
            row,
            links,
            skip,
        });
    }
    let mut groups = HashMap::new();
    let inbox = GroupId("inbox".into());
    for path in dirs {
        if !needed.contains(&path) && !layout.folders.contains_key(&path) {
            continue;
        }
        if layout.inbox.as_ref() == Some(&path) && path.components().count() == 1 {
            groups.insert(path, inbox.clone());
            continue;
        }
        let id = if copies {
            GroupId(uuid::Uuid::new_v4().to_string())
        } else {
            GroupId(format!(
                "md-folder-{}",
                digest(path.as_os_str().as_encoded_bytes())
            ))
        };
        let parent = path.parent().and_then(|p| groups.get(p)).cloned();
        let name = layout
            .folders
            .get(&path)
            .filter(|s| !s.trim().is_empty())
            .cloned()
            .unwrap_or_else(|| path.file_name().unwrap().to_string_lossy().into_owned());
        batch.groups.push(Folder {
            id: id.clone(),
            parent,
            name: name.clone(),
        });
        report.layout.folders.insert(path.clone(), name);
        groups.insert(path, id);
    }
    let mut used = BTreeSet::new();
    for Draft {
        path,
        mut body,
        mut row,
        links,
        skip,
    } in drafts
    {
        if !skip {
            let mut bound = HashSet::new();
            for (range, to) in links.into_iter().rev() {
                let uri = if let Some(note) = ids.get(&to) {
                    note.uri()
                } else if let Some(blob) = blobs.get(&to) {
                    let ext = to
                        .extension()
                        .and_then(|s| s.to_str())
                        .filter(|s| {
                            !s.is_empty()
                                && s.len() <= 16
                                && s.bytes().all(|b| b.is_ascii_alphanumeric())
                        })
                        .unwrap_or("bin");
                    bound.insert(blob.hash.clone());
                    used.insert(to.clone());
                    format!("asset://{}.{}", blob.hash, ext.to_ascii_lowercase())
                } else {
                    row.status = Status::Failed;
                    row.details
                        .push(format!("Unreadable target · 无法读取 {}", to.display()));
                    continue;
                };
                body.replace_range(range, &uri);
                warn(&mut row, "Linked inside vault · 已转为文库内链接");
            }
            let group = path
                .parent()
                .and_then(|p| groups.get(p))
                .unwrap_or(&inbox)
                .clone();
            let sheet = SheetSnapshot::new(ids[&path].id.clone(), group, &body);
            if referenced_hashes(&sheet)
                .into_iter()
                .collect::<HashSet<_>>()
                != bound
            {
                row.status = Status::Failed;
                row.details
                    .push("Unresolved embedded asset · 存在未解析的文库附件".into());
            }
            batch.notes.push(sheet);
        }
        report.items.push(row);
    }
    blobs.retain(|k, _| used.contains(k));
    report.notes = batch.notes.len();
    report.skipped = batch.skipped.len();
    report.assets = blobs.len();
    report.layout.resources = used;
    if paths.is_empty() {
        report.problem(
            Path::new("."),
            "No Markdown notes found · 未找到 Markdown 笔记".into(),
        );
    }
    Ok(Plan {
        report,
        root,
        vault: vault.to_path_buf(),
        blobs,
        work: Work::Import(batch),
    })
}
