//! Generation reader. All references are checked against a derived path before use.
//! Readers register before opening CURRENT, including during the first generation.
mod publish;
use super::{
    Result, State,
    format::{canonical, checksum, digest},
    invalid,
    model::{hashes, number, rows, string, validate_doc},
    operations,
    receipts::Ledger,
};
use crate::{markdown::open_source, schema::StoreError};
pub(super) use publish::{create, create_in_existing, fork, write};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, TryLockError},
    io::Read,
    os::unix::fs::MetadataExt,
    path::Path,
    sync::Arc,
};

#[derive(Clone)]
pub(super) struct Generation {
    pub format: Value,
    pub pointer: Value,
    pub root: Value,
    pub local: Value,
    pub state: Arc<State>,
    pub versions: BTreeMap<String, Arc<Value>>,
    pub ledger: Ledger,
    pub journal: Value,
}
impl Generation {
    pub fn seq(&self) -> u64 {
        self.root["sequence"].as_u64().unwrap()
    }
    pub fn instance(&self) -> &str {
        self.local["instance_id"].as_str().unwrap()
    }
    pub fn logical(&self) -> &str {
        self.root["logical_sha256"].as_str().unwrap()
    }
    fn fingerprint(&self) -> Result<String> {
        let mut notes = Vec::new();
        for (id, row) in &self.state.notes {
            let mut logical = row.clone();
            logical["file"] = self.state.docs[id]["content_sha256"].clone();
            notes.push(logical);
        }
        let mut history = self.state.history.clone();
        for row in &mut history {
            let hash = self.versions[string(&row["id"])?]["content_sha256"].clone();
            row["file"] = hash;
        }
        checksum(
            &mut json!({"notes":notes,"history":history,"directory":self.state.directory,
            "relations":self.state.relations,"media":self.state.media}),
        )
    }
    pub fn matches(&self, path: &Path) -> Result<()> {
        if read_json(path, "FORMAT", None)? != self.format
            || read_json(path, "CURRENT", None)? != self.pointer
        {
            return Err(invalid("library identity or generation changed on disk"));
        }
        Ok(())
    }
}

#[cfg(test)]
thread_local! {static ARMED:std::cell::RefCell<String>=const{std::cell::RefCell::new(String::new())};}
#[cfg(test)]
pub(super) fn arm_test_fault(phase: &str) {
    ARMED.with(|s| phase.clone_into(&mut s.borrow_mut()));
}
pub(super) fn fault(phase: &str) -> Result<()> {
    #[cfg(test)]
    {
        if ARMED.with(|s| s.borrow().as_str() == phase) {
            match std::env::var("B03_MODE").as_deref() {
                Ok("crash") => std::process::exit(87),
                Ok("full") => {
                    return Err(std::io::Error::from(std::io::ErrorKind::StorageFull).into());
                }
                _ => {}
            }
            return Err(std::io::Error::other(format!("I/O failure at {phase}")).into());
        }
        crate::space::fault(phase)?;
    }
    let _ = phase;
    Ok(())
}
pub(super) fn guard(path: &Path, exclusive: bool) -> Result<File> {
    let dir = path.join("manifests");
    if !dir.symlink_metadata()?.is_dir() {
        return Err(invalid("unsafe manifest directory"));
    }
    let file = File::open(&dir)?;
    if exclusive {
        file.try_lock()
    } else {
        file.try_lock_shared()
    }
    .map_err(|e| match e {
        TryLockError::WouldBlock => StoreError::VaultBusy,
        TryLockError::Error(e) => e.into(),
    })?;
    super::same_dir(&file, &dir)?;
    Ok(file)
}
pub(super) fn hash_of(reference: &Value) -> Result<&str> {
    let hash = string(&reference["sha256"])?;
    if !crate::assets::valid_hash(hash) || hash.to_ascii_lowercase() != hash {
        return Err(invalid("invalid object digest"));
    }
    Ok(hash)
}
pub(super) fn bytes(path: &Path, name: &str, reference: Option<&Value>) -> Result<Vec<u8>> {
    let file = open_source(path, Path::new(name))?;
    let meta = file.metadata()?;
    let max = if name.starts_with("assets/") || name.starts_with("capture-v1/") {
        1 << 30
    } else {
        64 << 20
    };
    if meta.nlink() != 1
        || meta.len() > max
        || reference.is_some_and(|r| r["path"] != name || r["byte_len"] != meta.len())
    {
        return Err(invalid("unsafe file, wrong path or size"));
    }
    let mut data = Vec::new();
    file.take(meta.len() + 1).read_to_end(&mut data)?;
    if meta.len() != data.len() as u64 || reference.is_some_and(|r| r["sha256"] != digest(&data)) {
        return Err(invalid("damaged or replaced library object"));
    }
    Ok(data)
}
pub(super) fn read_json(path: &Path, name: &str, reference: Option<&Value>) -> Result<Value> {
    let data = bytes(path, name, reference)?;
    let mut value: Value = serde_json::from_slice(&data)?;
    if canonical(&mut value)? != data {
        return Err(invalid("noncanonical or ambiguous JSON"));
    }
    Ok(value)
}
pub(super) fn manifest(path: &Path, r: &Value) -> Result<Value> {
    read_json(path, &format!("manifests/{}.json", hash_of(r)?), Some(r))
}
pub(super) fn resource_path(r: &Value) -> Result<String> {
    let hash = hash_of(r)?;
    let prefix = match string(&r["path"])? {
        "capture-v1/catalog.sqlite" => return Ok("capture-v1/catalog.sqlite".into()),
        s if s.starts_with("capture-v1/blobs/") => "capture-v1/blobs",
        _ => "assets",
    };
    Ok(format!("{prefix}/{}/{hash}", &hash[..2]))
}
pub(super) fn note(path: &Path, row: &Value, history: bool) -> Result<Arc<Value>> {
    let (section, id, rev) = if history {
        ("history", "sheet_id", "rev")
    } else {
        ("notes", "id", "head_rev")
    };
    let r = &row["file"];
    let bucket = &digest(string(&row[id])?)[..2];
    let mut doc = read_json(
        path,
        &format!("{section}/{bucket}/{}.note.json", hash_of(r)?),
        Some(r),
    )?;
    validate_doc(&doc)?;
    let hash = doc
        .as_object_mut()
        .unwrap()
        .remove("content_sha256")
        .ok_or_else(|| invalid("missing document digest"))?;
    if hash != checksum(&mut doc)? || doc["id"] != row[id] || doc["revision"] != row[rev] {
        return Err(invalid("wrong original identity or checksum"));
    }
    doc["content_sha256"] = hash;
    Ok(Arc::new(doc))
}

fn verify_media(g: &Generation) -> Result<()> {
    let s = &g.state;
    let mut assets = BTreeMap::new();
    for row in rows(&s.media["assets"])? {
        let hash = hash_of(row)?;
        if assets.insert(hash, number(&row["byte_len"])?).is_some() {
            return Err(invalid("duplicate asset"));
        }
    }
    let inventory = &g.local["resources"];
    let mut paths = BTreeSet::new();
    let mut images = 0;
    let mut catalog = false;
    for r in rows(&inventory["files"])? {
        let name = resource_path(r)?;
        if r["path"] != name || !paths.insert(name.clone()) {
            return Err(invalid("invalid resource path"));
        }
        if name.starts_with("assets/") {
            if assets.remove(hash_of(r)?) != Some(number(&r["byte_len"])?) {
                return Err(invalid("asset inventory mismatch"));
            }
        } else if name.ends_with("catalog.sqlite") {
            catalog = true
        } else {
            images += 1
        }
    }
    if !assets.is_empty()
        || inventory["asset_count"] != rows(&s.media["assets"])?.len()
        || inventory["capture_image_count"] != images
        || inventory["capture_present"] != catalog
        || (!catalog && images != 0)
    {
        return Err(invalid("incomplete asset inventory"));
    }
    let mut current: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    let mut all = BTreeSet::new();
    for r in rows(&s.media["asset_refs"])? {
        let id = string(&r["owner_id"])?;
        let hash = hash_of(r)?;
        if r["owner_kind"] != "sheet"
            || string(&r["role"])?.is_empty()
            || !s.notes.contains_key(id)
            || !paths.contains(&format!("assets/{}/{hash}", &hash[..2]))
        {
            return Err(invalid("inconsistent asset owner"));
        }
        all.insert((id, hash));
        if r["role"] != "history" {
            current.entry(id).or_default().insert(hash.to_owned());
        }
    }
    for (id, doc) in &s.docs {
        let mut bound = current.remove(&**id).unwrap_or_default();
        for h in hashes(&doc["unbound"])? {
            bound.remove(&h);
        }
        if hashes(&doc["bound"])? != bound {
            return Err(invalid("changed note permissions"));
        }
    }
    for doc in g.versions.values() {
        let id = string(&doc["id"])?;
        if !s
            .notes
            .get(id)
            .is_some_and(|r| r["created_at"] == doc["created_at"])
            || hashes(&doc["bound"])?
                .iter()
                .any(|h| !all.contains(&(id, h.as_str())))
        {
            return Err(invalid("incomplete version owner or asset history"));
        }
    }
    Ok(())
}

pub(super) fn layout(path: &Path) -> Result<()> {
    for d in ["", "manifests", "notes", "history", "local"] {
        if !path.join(d).symlink_metadata()?.is_dir() {
            return Err(invalid("missing or unsafe library directory"));
        }
    }
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let name = entry.file_name();
        let ft = entry.file_type()?;
        match name.to_str() {
            Some(
                "FORMAT"
                | "CURRENT"
                | "PREVIOUS"
                | "preferences.json"
                | "preferences.dev.json"
                | ".DS_Store",
            ) if ft.is_file() => {}
            Some(
                "assets" | "history" | "notes" | "local" | "receipts" | "capture-v1" | "manifests"
                | "library.sqlite" | ".retired" | "cache" | "backups" | "staging",
            ) if ft.is_dir() => {}
            Some(n)
                if (n.starts_with(".b03-")
                    || n.starts_with(".preferences-")
                    || n.starts_with(".sanxiu-"))
                    && ft.is_file() => {}
            Some(n)
                if (n.starts_with(".capture-detached-")
                    || n.starts_with(".new-capture-")
                    || n.starts_with(".capture-stage-"))
                    && ft.is_dir() => {}
            _ => {
                return Err(StoreError::IntegrityFailed(format!(
                    "unrecognized or mixed library directory: {}",
                    name.to_string_lossy()
                )));
            }
        }
    }
    Ok(())
}

pub(super) fn mark_failed(path: &Path) -> Result<()> {
    // A failed flush can leave convincingly readable bytes in cache. Never
    // retry a write in this handle or re-open a marked source for editing.
    use std::os::unix::fs::OpenOptionsExt;
    let dir = path.join("local");
    if !dir.symlink_metadata()?.is_dir() {
        return Err(invalid("unsafe failure marker directory"));
    }
    File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(dir.join("FAILED"))?
        .sync_all()?;
    File::open(dir)?.sync_all()?;
    Ok(())
}
pub(super) fn open(path: &Path, previous: bool) -> Result<Generation> {
    layout(path)?;
    let format = read_json(path, "FORMAT", None)?;
    if format["kind"] != "sanxiu-library"
        || format["format"] != 1
        || format["min_reader"] != 1
        || format["min_writer"] != 1
        || format["required"] != json!([])
        || uuid::Uuid::parse_str(string(&format["library_id"])?).map_or(true, |u| u.is_nil())
    {
        return Err(invalid("unsupported file library"));
    }
    let pointer = if previous {
        let backup = read_json(path, "PREVIOUS", None)?;
        // PREVIOUS may have been staged just before a crash replacing CURRENT.
        // The old CURRENT pins its own predecessor across that interval.
        match read_json(path, "CURRENT", None) {
            Ok(cur)
                if cur["sequence"] == backup["sequence"]
                    && cur["library_id"] == backup["library_id"]
                    && cur["previous"].is_object() =>
            {
                cur["previous"].clone()
            }
            _ => backup,
        }
    } else {
        read_json(path, "CURRENT", None)?
    };
    let root = manifest(path, &pointer["root"])?;
    let seq = number(&root["sequence"])?;
    for v in [&pointer, &root] {
        if v["format"] != 1
            || v["library_id"] != format["library_id"]
            || v["sequence"] != seq
            || seq == 0
            || v.get("required").is_some_and(|a| a != &json!([]))
        {
            return Err(invalid("inconsistent generation"));
        }
    }
    let local = if root["local"]["path"] == "local/state.json" {
        read_json(path, "local/state.json", Some(&root["local"]))?
    } else {
        manifest(path, &root["local"])?
    };
    read_json(path, "local/migration.json", Some(&root["report"]))?;
    let instance = string(&local["instance_id"])?;
    if uuid::Uuid::parse_str(instance).map_or(true, |u| u.is_nil())
        || local["instance_id"] == format["library_id"]
        || local["resources"]["instance_id"] != instance
        || !local["workspace_state"].is_array()
    {
        return Err(invalid("invalid instance identity"));
    }
    let (ledger, journal) = if let Some(reference) = root.get("journal") {
        let header = manifest(path, reference)?;
        if number(&header["last_sequence"])? != if seq == 1 { 0 } else { seq } {
            return Err(invalid("wrong receipt generation"));
        }
        let ledger = Ledger::load(instance, &header, |r| {
            bytes(path, &format!("receipts/{}.json", hash_of(r)?), Some(r))
        })?;
        (ledger, header)
    } else if seq == 1 {
        (Ledger::new(instance), Value::Null)
    } else {
        return Err(invalid("missing receipts"));
    };
    let parts = &root["parts"];
    let mut state = State {
        directory: manifest(path, &parts["directory"])?,
        relations: manifest(path, &parts["relations"])?,
        media: manifest(path, &parts["media"])?,
        history: rows(&manifest(path, &parts["history"])?)?.clone(),
        notes: BTreeMap::new(),
        docs: BTreeMap::new(),
    };
    for (part, r) in parts.as_object().ok_or_else(|| invalid("missing parts"))? {
        if matches!(
            part.as_str(),
            "directory" | "relations" | "media" | "history"
        ) {
            continue;
        }
        let bucket = part
            .strip_prefix("notes-")
            .filter(|b| b.len() == 2)
            .ok_or_else(|| invalid("unknown manifest part"))?;
        for row in rows(&manifest(path, r)?)? {
            let id = string(&row["id"])?;
            if &digest(id)[..2] != bucket || state.notes.insert(id.into(), row.clone()).is_some() {
                return Err(invalid("duplicate or misplaced original"));
            }
            state.docs.insert(id.into(), note(path, row, false)?);
        }
    }
    let mut versions = BTreeMap::new();
    for row in &state.history {
        if versions
            .insert(string(&row["id"])?.to_owned(), note(path, row, true)?)
            .is_some()
        {
            return Err(invalid("duplicate version"));
        }
    }
    operations::validate(&state)?;
    let g = Generation {
        format,
        pointer,
        root,
        local,
        state: Arc::new(state),
        versions,
        ledger,
        journal,
    };
    verify_media(&g)?;
    for r in rows(&g.local["resources"]["files"])? {
        bytes(path, &resource_path(r)?, Some(r))?;
    }
    if g.fingerprint()? != g.root["logical_sha256"] {
        return Err(invalid("logical digest mismatch"));
    }
    Ok(g)
}
