use super::*;

// A digest identifies bytes, not a filename. The same blob may appear as
// both a picture and a generic download. Each spelling needs a compatible
// extension when exported. Restrict paths to a digest and a short suffix.
fn export_resource(
    vault: &Path,
    blobs: &mut BTreeMap<PathBuf, Blob>,
    names: &HashMap<String, String>,
    hash: &str,
    suffix: Option<&str>,
) -> Outcome<PathBuf> {
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Invalid attachment ID · 附件标识无效".into());
    }
    let name = names
        .get(hash)
        .ok_or_else(|| format!("Missing asset · 缺失附件 {hash}"))?;
    let ext = suffix
        .into_iter()
        .chain(Path::new(name).extension().and_then(|v| v.to_str()))
        .find(|s| !s.is_empty() && s.len() <= 16 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
        .unwrap_or("bin")
        .to_ascii_lowercase();
    let resource = PathBuf::from(format!("assets/{hash}.{ext}"));
    if !blobs.contains_key(&resource) {
        let mut blob = Blob {
            path: sanxiu_store::assets::resolve_blob_path(&vault.join("assets"), hash)
                .and_then(|p| p.strip_prefix(vault).ok().map(Path::to_owned))
                .ok_or_else(|| format!("Missing asset · 缺失附件 {hash}"))?,
            hash: hash.to_owned(),
            mime: "",
            len: 0,
        };
        blob.len = blob.verified(vault)?.len() as u64;
        blobs.insert(resource.clone(), blob);
    }
    Ok(resource)
}

pub(super) fn preview_export(vault: &Path, target: &Path) -> Outcome<Plan> {
    let vault = vault.canonicalize().map_err(message)?;
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()
        .map_err(message)?;
    let target = parent.join(
        target
            .file_name()
            .ok_or("Choose a new folder · 请选择新目录")?,
    );
    if parent.starts_with(&vault) || target.symlink_metadata().is_ok() {
        return Err("Choose a new directory outside the vault · 请选择文库外未占用的新目录".into());
    }
    let snapshot = LibraryRepository::read_only(vault.join("FORMAT"))
        .markdown_snapshot()
        .map_err(message)?;
    let mut report = Report::new("export");
    let mut names = Names::default();
    names.allocate(Path::new(""), "assets", "");
    let mut folders: HashMap<FolderId, PathBuf> = HashMap::new();
    let mut groups = snapshot.groups;
    while !groups.is_empty() {
        let before = groups.len();
        groups.retain(|group| {
            let parent = match &group.parent {
                Some(id) => match folders.get(id) {
                    Some(path) => path,
                    None => return true,
                },
                None => Path::new(""),
            };
            let path = names.allocate(parent, &group.name, "");
            if group.id.0 == "inbox" {
                report.layout.inbox = Some(path.clone());
            }
            report
                .layout
                .folders
                .insert(path.clone(), group.name.clone());
            folders.insert(group.id.clone(), path);
            false
        });
        if groups.len() == before {
            return Err("Missing folder or parent cycle · 文件夹缺失或层级循环".into());
        }
    }
    let mut paths = HashMap::new();
    for note in &snapshot.notes {
        let folder = folders
            .get(&note.sheet.group_id)
            .ok_or("Missing note folder")?;
        let path = names.allocate(folder, &note.title, ".md");
        paths.insert(note.sheet.id.clone(), (path, note.created));
    }
    let mut blobs = BTreeMap::new();
    let mut texts = BTreeMap::new();
    for note in snapshot.notes {
        let path = &paths[&note.sheet.id].0;
        let mut row = item(path);
        if path.file_stem().and_then(|s| s.to_str()) != Some(&note.title) {
            warn(
                &mut row,
                "Filename adjusted for portability · 已规避文件名冲突或非法字符",
            );
        }
        let mut text = portable_body(&note.sheet, &mut row);
        let mut linked: BTreeMap<_, _> = note
            .attachments
            .into_iter()
            .map(|hash| (hash, false))
            .collect();
        // A shared digest in another note or a historical binding cannot
        // supply a missing current relationship for this note.
        for hash in referenced_hashes(&note.sheet) {
            if !linked.contains_key(&hash) {
                row.status = Status::Failed;
                row.details
                    .push(format!("Unresolved attachment · 附件未绑定 {hash}"));
            }
        }
        let mut resource = |hash: &str, suffix: Option<&str>, row: &mut Item| match export_resource(
            &vault,
            &mut blobs,
            &snapshot.assets,
            hash,
            suffix,
        ) {
            Ok(resource) => Some(relative(path, &resource)),
            Err(e) => {
                row.status = Status::Failed;
                row.details.push(e);
                None
            }
        };
        for range in markdown_destinations(&text).into_iter().rev() {
            let raw = &text[range.clone()];
            if raw.starts_with("writer-local://citation/") {
                text.replace_range(range, "#");
                warn(
                    &mut row,
                    "Local citation exported as text · 资料引用已保留可读出处",
                );
            } else if let Some(dest) = NoteLink::parse(raw) {
                if let Some((to, _)) = paths
                    .get(&dest.id)
                    .filter(|(_, created)| dest.created.is_none_or(|at| at == *created))
                {
                    text.replace_range(range, &relative(path, to));
                    warn(&mut row, "Relative links · 已转为相对链接");
                } else {
                    warn(&mut row, "Unresolved note link · 笔记链接失效");
                }
            } else if let Some(target) = raw.strip_prefix("asset://") {
                let (hash, suffix) = target
                    .split_once('.')
                    .map_or((target, None), |(h, ext)| (h, Some(ext)));
                if let Some(used) = linked.get_mut(hash) {
                    *used = true;
                    if let Some(to) = resource(hash, suffix, &mut row) {
                        text.replace_range(range, &to);
                        warn(&mut row, "Relative links · 已转为相对链接");
                    }
                } else {
                    row.status = Status::Failed;
                    let reason = format!("Unresolved attachment · 附件未绑定 {hash}");
                    if !row.details.contains(&reason) {
                        row.details.push(reason);
                    }
                }
            } else if raw.starts_with("file:") || (!raw.contains(':') && !raw.starts_with('#')) {
                warn(
                    &mut row,
                    "External file path retained without copying · 外部文件路径原样保留，未复制",
                );
            }
        }
        for (hash, used) in linked {
            if !used && let Some(to) = resource(&hash, None, &mut row) {
                text.push_str(&format!("\n\n[Attachment]({to})\n"));
                warn(
                    &mut row,
                    "Attachment appended as a link · 附件已作为链接附在末尾",
                );
            }
        }
        texts.insert(path.clone(), text);
        report.items.push(row);
    }
    report.notes = texts.len();
    report.assets = blobs.len();
    report.layout.resources = blobs.keys().cloned().collect();
    Ok(Plan {
        report,
        root: target,
        vault,
        blobs,
        work: Work::Export(texts),
    })
}
