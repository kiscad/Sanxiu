use super::super::{Attachment, Source, format::Output, output_parent, stage};
use super::*;
use crate::{profile::create_private_dir, space::publish_directory};
use std::{
    io::{self, Write},
    os::unix::fs::DirBuilderExt,
    path::PathBuf,
};
use uuid::Uuid;

fn destination(target: &Path) -> Result<(PathBuf, PathBuf)> {
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()?;
    let path = parent.join(
        target
            .file_name()
            .ok_or_else(|| invalid("choose a new directory"))?,
    );
    output_parent(&parent, &path, Source::Vault)?;
    crate::backup::reject_snapshot_as_vault(&path)?;
    if path.try_exists()? {
        return Err(invalid("destination already exists"));
    }
    Ok((parent, path))
}
pub(in super::super) fn create(path: &Path) -> Result<()> {
    let (parent, path) = destination(path)?;
    let tmp = stage(&parent)?;
    populate_new(tmp.path())?;
    open(tmp.path(), false)?;
    publish_directory(tmp, &path)
}

/// Initialize a fresh Plan B library inside an existing empty directory (or one
/// containing only `backups/` / `preferences.json`).
pub(in super::super) fn create_in_existing(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    crate::backup::reject_snapshot_as_vault(path)?;
    let meta = path.symlink_metadata()?;
    if !meta.is_dir() {
        return Err(invalid("expected a library directory"));
    }
    if meta.mode() & 0o077 != 0 {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let name = entry.file_name();
        let allowed = matches!(
            name.to_str(),
            Some("backups" | "preferences.json" | "staging")
        );
        if !allowed {
            return Err(invalid("cannot initialize library in non-empty directory"));
        }
    }
    populate_new(path)?;
    open(path, false)?;
    Ok(())
}

fn populate_new(dir: &Path) -> Result<()> {
    let mut out = Output::new(dir)?;
    out.section("directory",json!({"spaces":[{"id":"notes","kind":"local","name":"Notes","sort_order":0},
        {"id":"projects","kind":"project_root","name":"Projects","sort_order":1}],
        "nodes":[{"id":"inbox","kind":"group","space_id":"notes","parent_id":null,"name":"Inbox","manual_order":0,"archived":0,"deleted":0,"sort_mode":"manual","order_key":1}],"trash":[]}))?;
    out.section("relations",json!({"keywords":[],"sheet_keywords":[],"sheet_goals":[],"sheet_pins":[],"glue_members":[],"filters":[]}))?;
    out.section("media", json!({"assets":[],"asset_refs":[]}))?;
    let id = Uuid::new_v4();
    let sync_origin_id = Uuid::new_v4();
    create_private_dir(&dir.join("assets"))?;
    out.finish(json!({"instance_id":id,"sync_origin_id":sync_origin_id,"workspace_state":[],"resources":{"instance_id":id,"asset_count":0,"files":[],"capture_image_count":0,"capture_present":false,"capture_counts":null,"pending":[],"external_review":[],"name_conflicts":[]}}),
        json!({"format":1,"origin":"new","counts":{"sheets":0,"versions":0}}))?;
    Ok(())
}

pub(in super::super) fn fork(source: &Path, g: &Generation, dest: &Path) -> Result<()> {
    let (parent, path) = destination(dest)?;
    let tmp = stage(&parent)?;
    let mut out = Output::new(tmp.path())?;
    let id = Uuid::new_v4();
    let mut local = g.local.clone();
    local["instance_id"] = json!(id);
    local["resources"]["instance_id"] = json!(id);
    create_private_dir(&tmp.path().join("assets"))?;
    for r in rows(&g.local["resources"]["files"])? {
        let rel = resource_path(r)?;
        let data = bytes(source, &rel, Some(r))?;
        let target = tmp.path().join(rel);
        create_private_dir(target.parent().unwrap())?;
        let mut f = File::options().create_new(true).write(true).open(&target)?;
        f.write_all(&data)?;
        f.sync_all()?;
        for dir in target
            .parent()
            .unwrap()
            .ancestors()
            .take_while(|dir| dir.starts_with(tmp.path()))
        {
            File::open(dir)?.sync_all()?;
        }
    }
    if local["resources"]["capture_present"] == true {
        let capture = tmp.path().join("capture-v1");
        crate::capture::verify(&capture)?;
        crate::capture::rebind(&capture, &id.to_string())?;
        crate::capture::verify(&capture)?;
        let catalog = capture.join("catalog.sqlite");
        File::open(&catalog)?.sync_all()?;
        File::open(&capture)?.sync_all()?;
        let data = fs::read(catalog)?;
        for r in local["resources"]["files"].as_array_mut().unwrap() {
            if r["path"] == "capture-v1/catalog.sqlite" {
                r["sha256"] = json!(digest(&data));
                r["byte_len"] = json!(data.len());
            }
        }
    }
    let s = &g.state;
    for (name, v) in [
        ("directory", &s.directory),
        ("relations", &s.relations),
        ("media", &s.media),
    ] {
        out.section(name, v.clone())?;
    }
    for (row, doc, history) in s
        .notes
        .iter()
        .map(|(id, row)| (row, &s.docs[id], false))
        .chain(
            s.history
                .iter()
                .map(|row| (row, &g.versions[row["id"].as_str().unwrap()], true)),
        )
    {
        let mut doc = (**doc).clone();
        doc.as_object_mut().unwrap().remove("content_sha256");
        out.document(row.clone(), doc, history)?;
    }
    out.finish(local,json!({"format":1,"origin":"fork","source":g.pointer["root"],"counts":{"sheets":s.notes.len(),"versions":s.history.len()}}))?;
    if open(tmp.path(), false)?.logical() != g.logical() {
        return Err(invalid("recovery verification failed"));
    }
    publish_directory(tmp, &path)
}

fn ensure(path: &Path, parent: &Path) -> Result<()> {
    let mut dir = path.to_owned();
    for part in parent.components() {
        dir.push(part);
        match dir.symlink_metadata() {
            Ok(m) if m.is_dir() => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                fs::DirBuilder::new().mode(0o700).create(&dir)?;
                File::open(dir.parent().unwrap())?.sync_all()?;
            }
            _ => return Err(invalid("unsafe object directory")),
        }
    }
    Ok(())
}
fn put(path: &Path, section: &str, data: &[u8]) -> Result<Value> {
    let hash = digest(data);
    let name = match section {
        "assets" => format!("assets/{}/{hash}", &hash[..2]),
        "receipts" | "manifests" => format!("{section}/{hash}.json"),
        s if s.starts_with("history/") => format!("{s}/{hash}.note.json"),
        _ => format!("notes/{section}/{hash}.note.json"),
    };
    let limit = if section == "assets" {
        1 << 30
    } else {
        64 << 20
    };
    if data.len() > limit {
        return Err(invalid("object too large"));
    }
    let reference = json!({"path":name,"byte_len":data.len(),"sha256":hash});
    let parent = Path::new(&name).parent().unwrap();
    ensure(path, parent)?;
    let target = path.join(&name);
    if target.try_exists()? {
        if bytes(path, &name, Some(&reference))? != data {
            return Err(invalid("immutable destination differs"));
        }
    } else {
        let dir = path.join(parent);
        let mut f = tempfile::Builder::new().prefix(".b03-").tempfile_in(&dir)?;
        f.write_all(data)?;
        f.as_file().sync_all()?;
        f.persist_noclobber(&target).map_err(|e| e.error)?;
        File::open(dir)?.sync_all()?;
    }
    Ok(reference)
}
fn part(path: &Path, v: &Value) -> Result<Value> {
    put(path, "manifests", &canonical(&mut v.clone())?)
}
fn replace(path: &Path, name: &str, pointer: &Value) -> Result<()> {
    let mut tmp = tempfile::Builder::new().prefix(".b03-").tempfile_in(path)?;
    tmp.write_all(&canonical(&mut pointer.clone())?)?;
    tmp.as_file().sync_all()?;
    if name == "CURRENT" {
        fault("current-ready")?;
    }
    tmp.persist(path.join(name)).map_err(|e| e.error)?;
    if name == "CURRENT" {
        fault("current-rename")?;
    }
    File::open(path)?.sync_all()?;
    Ok(())
}
fn content(
    path: &Path,
    old: &Generation,
    g: &mut Generation,
    assets: &[&Attachment],
) -> Result<()> {
    let state = Arc::make_mut(&mut g.state);
    for a in assets {
        let reference = put(path, "assets", &a.bytes)?;
        let files = g.local["resources"]["files"].as_array_mut().unwrap();
        if !files.contains(&reference) {
            files.push(reference);
        }
    }
    g.local["resources"]["asset_count"] = json!(rows(&state.media["assets"])?.len());
    if g.local != old.local {
        g.root["local"] = part(path, &g.local)?;
    }
    fault("resources")?;
    let mut changed = BTreeSet::new();
    for id in old.state.notes.keys() {
        if !state.notes.contains_key(id) {
            changed.insert(digest(id)[..2].to_owned());
        }
    }
    for (id, row) in &mut state.notes {
        let doc = state
            .docs
            .get_mut(id)
            .ok_or_else(|| invalid("missing candidate original"))?;
        let bucket = digest(id)[..2].to_owned();
        if old
            .state
            .docs
            .get(id)
            .is_none_or(|prev| !Arc::ptr_eq(prev, doc) && prev != doc)
        {
            let d = Arc::make_mut(doc);
            d.as_object_mut().unwrap().remove("content_sha256");
            validate_doc(d)?;
            d["content_sha256"] = json!(checksum(d)?);
            row["file"] = put(path, &bucket, &canonical(d)?)?;
        }
        if old.state.notes.get(id) != Some(row) {
            changed.insert(bucket);
        }
    }
    if state.history != old.state.history {
        for row in &mut state.history {
            let vid = string(&row["id"])?.to_owned();
            if row["file"].is_null() {
                let doc = g
                    .versions
                    .get_mut(&vid)
                    .ok_or_else(|| invalid("missing candidate version"))?;
                let d = Arc::make_mut(doc);
                d.as_object_mut().unwrap().remove("content_sha256");
                validate_doc(d)?;
                d["content_sha256"] = json!(checksum(d)?);
                let bucket = digest(string(&row["sheet_id"])?)[..2].to_owned();
                row["file"] = put(path, &format!("history/{bucket}"), &canonical(d)?)?;
            }
        }
        g.root["parts"]["history"] = part(path, &json!(state.history))?;
    }
    fault("originals")?;
    for (key, now, prev) in [
        ("directory", &state.directory, &old.state.directory),
        ("relations", &state.relations, &old.state.relations),
        ("media", &state.media, &old.state.media),
    ] {
        if now != prev {
            g.root["parts"][key] = part(path, now)?;
        }
    }
    if !changed.is_empty() {
        let mut buckets: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for (id, row) in &state.notes {
            let bucket = digest(id)[..2].to_owned();
            if changed.contains(&bucket) {
                buckets.entry(bucket).or_default().push(row);
            }
        }
        for bucket in &changed {
            let key = format!("notes-{bucket}");
            if let Some(rows) = buckets.get(bucket) {
                g.root["parts"][key] = part(path, &json!(rows))?;
            } else if let Some(obj) = g.root["parts"].as_object_mut() {
                obj.remove(&key);
            }
        }
    }
    verify_media(g)?;
    fault("parts")?;
    g.root["logical_sha256"] = json!(g.fingerprint()?);
    g.root["sequence"] = json!(old.seq() + 1);
    g.pointer["sequence"] = g.root["sequence"].clone();
    let mut previous = old.pointer.clone();
    previous.as_object_mut().unwrap().remove("previous");
    g.pointer["previous"] = previous;
    Ok(())
}
pub(in super::super) fn write(
    path: &Path,
    old: &Generation,
    g: &mut Generation,
    changes: Option<&[&Attachment]>,
) -> Result<()> {
    old.matches(path)?;
    if let Some(items) = changes {
        content(path, old, g, items)?;
    }
    g.journal = g.ledger.save(|data| put(path, "receipts", data))?;
    g.root["journal"] = part(path, &g.journal)?;
    fault("receipts")?;
    g.pointer["root"] = part(path, &g.root)?;
    fault("root")?;
    old.matches(path)?;
    if changes.is_some() {
        replace(path, "PREVIOUS", &g.pointer["previous"])?;
        fault("previous")?;
    }
    replace(path, "CURRENT", &g.pointer)?;
    fault("directory-sync")?;
    fault("before-notify")
}
