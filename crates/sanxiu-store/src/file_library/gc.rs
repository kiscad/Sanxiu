//! Reachability comes only from verified generations, never an index.
//! A preview is advisory. Recompute it while holding both the writer's queue
//! and the exclusive counterpart of the cross-process reader lease.
use super::{
    Result, Writer,
    disk::{self, Generation},
    format::digest,
    invalid,
    model::{rows, string},
};
use crate::profile::create_private_dir;
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    os::unix::fs::MetadataExt,
    path::Path,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Preview {
    pub token: String,
    pub candidates: BTreeMap<String, u64>,
    pub attachments: BTreeMap<String, u64>,
    pub protected: BTreeMap<String, Vec<String>>,
}

fn protect(plan: &mut Preview, g: &Generation, reason: &str) -> Result<()> {
    let mut mark = |r: &Value| -> Result<()> {
        let name = string(&r["path"])?;
        plan.protected
            .entry(name.into())
            .or_default()
            .push(reason.into());
        Ok(())
    };
    mark(&g.pointer["root"])?;
    for r in g.root["parts"].as_object().unwrap().values() {
        mark(r)?;
    }
    for r in [&g.root["local"], &g.root["report"]] {
        mark(r)?;
    }
    if let Some(journal) = g.root.get("journal") {
        mark(journal)?;
        for r in rows(&g.journal["pages"])? {
            mark(r)?;
        }
    }
    for row in g.state.notes.values().chain(&g.state.history) {
        mark(&row["file"])?;
    }
    for r in rows(&g.local["resources"]["files"])? {
        mark(r)?;
    }
    Ok(())
}

fn bucket(s: &str) -> bool {
    s.len() == 2
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}
fn candidate_hash(name: &str) -> Result<&str> {
    let parts = name.split('/').collect::<Vec<_>>();
    let hash = match parts.as_slice() {
        ["receipts" | "manifests", file] => file.strip_suffix(".json"),
        ["notes", dir, file] if bucket(dir) => file.strip_suffix(".note.json"),
        ["assets", dir, file] if bucket(dir) && file.starts_with(dir) => Some(*file),
        _ => None,
    }
    .ok_or_else(|| invalid("unknown file in collection area"))?;
    if !crate::assets::valid_hash(hash) || hash.to_ascii_lowercase() != hash {
        return Err(invalid("invalid collectible name"));
    }
    Ok(hash)
}
fn verify_candidate(path: &Path, rel: &str, original: &str) -> Result<u64> {
    let hash = candidate_hash(original)?;
    let data = disk::bytes(path, rel, None)?;
    if digest(&data) != hash {
        return Err(invalid("damaged collection candidate"));
    }
    if original.starts_with("notes/") {
        let doc: Value = serde_json::from_slice(&data)?;
        super::model::validate_doc(&doc)?;
        if !original.starts_with(&format!("notes/{}/", &digest(string(&doc["id"])?)[..2])) {
            return Err(invalid("misplaced retired original"));
        }
    } else if !original.starts_with("assets/") {
        let v: Value = serde_json::from_slice(&data)?;
        if !v.is_object() && !v.is_array() {
            return Err(invalid("invalid retired metadata"));
        }
    }
    Ok(data.len() as u64)
}

fn walk(path: &Path, dir: &str, plan: &mut Preview) -> Result<()> {
    for entry in fs::read_dir(path.join(dir))? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| invalid("unknown filename"))?;
        let rel = format!("{dir}/{name}");
        let ty = entry.file_type()?;
        if ty.is_dir()
            && ((matches!(dir, "notes" | "assets" | "history" | "capture-v1/blobs")
                && bucket(&name))
                || rel == "capture-v1/blobs")
        {
            walk(path, &rel, plan)?;
        } else if !ty.is_file() || entry.metadata()?.nlink() != 1 {
            return Err(invalid("unexpected entry during collection"));
        } else if !plan.protected.contains_key(&rel)
            && !matches!(
                rel.as_str(),
                "local/state.json"
                    | "local/sync-binding.json"
                    | "local/workspace.json"
                    | "local/p2p_sync.json"
            )
        {
            let size = verify_candidate(path, &rel, &rel)?;
            if dir.starts_with("assets/") {
                plan.attachments.insert(rel, size);
            } else {
                plan.candidates.insert(rel, size);
            }
        }
    }
    Ok(())
}
fn scan(path: &Path, g: &Generation) -> Result<Preview> {
    g.matches(path)?;
    let current = disk::open(path, false)?;
    let mut plan = Preview {
        token: String::new(),
        candidates: BTreeMap::new(),
        attachments: BTreeMap::new(),
        protected: BTreeMap::new(),
    };
    protect(&mut plan, &current, "CURRENT")?;
    if current.seq() > 1 {
        let previous = disk::open(path, true)?;
        if current.pointer["previous"]["root"] != previous.pointer["root"]
            || previous.instance() != current.instance()
            || previous.seq().checked_add(1) != Some(current.seq())
        {
            return Err(invalid("cannot prove previous reachable graph"));
        }
        protect(&mut plan, &previous, "PREVIOUS")?;
    }
    for dir in [
        "manifests",
        "receipts",
        "notes",
        "history",
        "assets",
        "local",
    ] {
        if path.join(dir).try_exists()? {
            walk(path, dir, &mut plan)?;
        }
    }
    for entry in fs::read_dir(path)? {
        let name = entry?.file_name();
        if name.as_encoded_bytes().starts_with(b".b03-") {
            return Err(invalid("unresolved temporary file"));
        }
    }
    plan.token = digest(serde_json::to_vec(&(&plan, &current.pointer))?);
    Ok(plan)
}

const RETIRED: &str = ".retired";
fn retire(path: &Path, plan: &Preview, assets: bool, limit: usize) -> Result<()> {
    let selected = plan
        .candidates
        .keys()
        .chain(plan.attachments.keys().filter(|_| assets))
        .take(limit)
        .collect::<Vec<_>>();
    if selected.is_empty() {
        return Ok(());
    }
    let dir = path.join(RETIRED);
    create_private_dir(&dir)?;
    File::open(path)?.sync_all()?;
    let mut parents = BTreeSet::new();
    for name in &selected {
        let file = path.join(name);
        parents.insert(file.parent().unwrap().to_path_buf());
        let target = dir.join(name.replace('/', "@"));
        rustix::fs::renameat_with(
            rustix::fs::CWD,
            &file,
            rustix::fs::CWD,
            &target,
            rustix::fs::RenameFlags::NOREPLACE,
        )
        .map_err(std::io::Error::from)?;
    }
    File::open(&dir)?.sync_all()?;
    for parent in parents {
        File::open(parent)?.sync_all()?;
    }
    disk::fault("retired")?;
    for name in selected {
        fs::remove_file(dir.join(name.replace('/', "@")))?;
    }
    File::open(&dir)?.sync_all()?;
    fs::remove_dir(dir)?;
    File::open(path)?.sync_all()?;
    Ok(())
}

/// Restore the whole interrupted batch first. This also handles the case
/// where the active pointer was externally rolled back while the app was down.
pub(super) fn resume(path: &Path) -> Result<()> {
    let dir = path.join(RETIRED);
    if !dir.try_exists()? {
        return Ok(());
    }
    let _guard = disk::guard(path, true)?;
    let mut moves = vec![];
    for entry in fs::read_dir(&dir)? {
        let name = entry?
            .file_name()
            .into_string()
            .map_err(|_| invalid("unsafe pending deletion"))?;
        let rel = name.replace('@', "/");
        verify_candidate(path, &format!("{RETIRED}/{name}"), &rel)?;
        let mut target = path.to_path_buf();
        for component in Path::new(&rel).parent().unwrap().components() {
            target.push(component);
            if !target.symlink_metadata()?.is_dir() {
                return Err(invalid("unsafe retirement destination"));
            }
        }
        moves.push((dir.join(name), path.join(rel)));
    }
    for (from, to) in moves {
        rustix::fs::renameat_with(
            rustix::fs::CWD,
            &from,
            rustix::fs::CWD,
            &to,
            rustix::fs::RenameFlags::NOREPLACE,
        )
        .map_err(std::io::Error::from)?;
        File::open(to.parent().unwrap())?.sync_all()?;
    }
    File::open(&dir)?.sync_all()?;
    fs::remove_dir(dir)?;
    File::open(path)?.sync_all()?;
    Ok(())
}
/// Protect all paths referenced by `PREVIOUS` using only its verified manifest
/// graph, avoiding re-reading and SHA-256 hashing every note/asset blob during
/// automatic background GC.
fn protect_previous_metadata(path: &Path, current: &Generation, plan: &mut Preview) -> Result<()> {
    let backup = disk::read_json(path, "PREVIOUS", None)?;
    let pointer = match disk::read_json(path, "CURRENT", None) {
        Ok(cur)
            if cur["sequence"] == backup["sequence"]
                && cur["library_id"] == backup["library_id"]
                && cur["previous"].is_object() =>
        {
            cur["previous"].clone()
        }
        _ => backup,
    };
    if current.pointer["previous"]["root"] != pointer["root"] {
        return Err(invalid("cannot prove previous reachable graph"));
    }
    let root = disk::manifest(path, &pointer["root"])?;
    let seq = super::model::number(&root["sequence"])?;
    if pointer["format"] != 1
        || root["format"] != 1
        || pointer.get("required").is_some_and(|a| a != &serde_json::json!([]))
        || root.get("required").is_some_and(|a| a != &serde_json::json!([]))
        || pointer["sequence"] != seq
        || pointer["library_id"] != current.format["library_id"]
        || root["library_id"] != current.format["library_id"]
        || seq.checked_add(1) != Some(current.seq())
    {
        return Err(invalid("cannot prove previous reachable graph"));
    }
    let local = if root["local"]["path"] == "local/state.json" {
        disk::read_json(path, "local/state.json", Some(&root["local"]))?
    } else {
        disk::manifest(path, &root["local"])?
    };
    if string(&local["instance_id"])? != current.instance() {
        return Err(invalid("cannot prove previous reachable graph"));
    }
    let mut mark = |r: &Value| -> Result<()> {
        let name = string(&r["path"])?;
        plan.protected
            .entry(name.into())
            .or_default()
            .push("PREVIOUS".into());
        Ok(())
    };
    mark(&pointer["root"])?;
    let parts = root["parts"]
        .as_object()
        .ok_or_else(|| invalid("missing previous manifest parts"))?;
    for r in parts.values() {
        mark(r)?;
    }
    for r in [&root["local"], &root["report"]] {
        mark(r)?;
    }
    if let Some(journal_ref) = root.get("journal") {
        mark(journal_ref)?;
        let journal = disk::manifest(path, journal_ref)?;
        for r in rows(&journal["pages"])? {
            mark(r)?;
        }
    }
    for (part, r) in parts {
        if part == "history" || part.starts_with("notes-") {
            for row in rows(&disk::manifest(path, r)?)? {
                mark(&row["file"])?;
            }
        }
    }
    for r in rows(&local["resources"]["files"])? {
        mark(r)?;
    }
    Ok(())
}

fn walk_fast(path: &Path, dir: &str, plan: &mut Preview) -> Result<()> {
    for entry in fs::read_dir(path.join(dir))? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| invalid("unknown filename"))?;
        let rel = format!("{dir}/{name}");
        let ty = entry.file_type()?;
        if ty.is_dir()
            && ((matches!(dir, "notes" | "assets" | "history" | "capture-v1/blobs")
                && bucket(&name))
                || rel == "capture-v1/blobs")
        {
            walk_fast(path, &rel, plan)?;
        } else if !ty.is_file() || entry.metadata()?.nlink() != 1 {
            return Err(invalid("unexpected entry during collection"));
        } else if !plan.protected.contains_key(&rel)
            && !matches!(
                rel.as_str(),
                "local/state.json"
                    | "local/sync-binding.json"
                    | "local/workspace.json"
                    | "local/p2p_sync.json"
            )
        {
            // Fast path: verify only filename syntax (no disk read / SHA-256)
            // before unlinking unreferenced garbage.
            candidate_hash(&rel)?;
            let size = entry.metadata()?.len();
            if dir.starts_with("assets/") {
                plan.attachments.insert(rel, size);
            } else {
                plan.candidates.insert(rel, size);
            }
        }
    }
    Ok(())
}

fn scan_automatic(path: &Path, g: &Generation) -> Result<Preview> {
    g.matches(path)?;
    let mut plan = Preview {
        token: String::new(),
        candidates: BTreeMap::new(),
        attachments: BTreeMap::new(),
        protected: BTreeMap::new(),
    };
    protect(&mut plan, g, "CURRENT")?;
    if g.seq() > 1 {
        protect_previous_metadata(path, g, &mut plan)?;
    }
    for dir in [
        "manifests",
        "receipts",
        "notes",
        "history",
        "assets",
        "local",
    ] {
        if path.join(dir).try_exists()? {
            walk_fast(path, dir, &mut plan)?;
        }
    }
    for entry in fs::read_dir(path)? {
        let name = entry?.file_name();
        if name.as_encoded_bytes().starts_with(b".b03-") {
            return Err(invalid("unresolved temporary file"));
        }
    }
    Ok(plan)
}

fn retire_fast(path: &Path, plan: &Preview, assets: bool) -> Result<()> {
    for name in plan
        .candidates
        .keys()
        .chain(plan.attachments.keys().filter(|_| assets))
    {
        match fs::remove_file(path.join(name)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

pub(super) fn automatic(path: &Path, g: &Generation) -> Result<()> {
    let _guard = disk::guard(path, true)?;
    let plan = scan_automatic(path, g)?;
    retire_fast(path, &plan, true)
}
impl Writer {
    pub fn preview(&self) -> Result<Preview> {
        let head = self.head()?;
        let _guard = disk::guard(self.path(), false)?;
        scan(self.path(), &head.now)
    }
    pub fn collect(&self, plan: &Preview, assets: bool) -> Result<()> {
        let head = self.head()?;
        let _guard = disk::guard(self.path(), true)?;
        let fresh = scan(self.path(), &head.now)?;
        if &fresh != plan {
            return Err(invalid("stale collection preview"));
        }
        retire(self.path(), &fresh, assets, usize::MAX).inspect_err(|e| self.media_failure(e))
    }
}
