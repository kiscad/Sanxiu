//! The B01 format and the first immutable B02 generation. No path component
//! comes from a legacy identifier, display name, text or remote manifest.
use super::{Result, invalid};
use crate::profile::create_private_dir;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::Path,
};
use uuid::Uuid;

pub(super) fn digest(bytes: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(super) fn canonical(value: &mut Value) -> Result<Vec<u8>> {
    // Feature unification can enable serde_json/preserve_order in desktop builds.
    value.sort_all_objects();
    Ok(serde_json::to_vec(value)?)
}

pub(super) fn checksum(value: &mut Value) -> Result<String> {
    Ok(digest(canonical(value)?))
}

pub(super) struct Output<'a> {
    pub dir: &'a Path,
    buckets: BTreeMap<String, Vec<Value>>,
    history: Vec<Value>,
    // This contains metadata and logical hashes only, never an extra text copy.
    logical: Value,
    inventory: Value,
}

impl<'a> Output<'a> {
    pub fn new(dir: &'a Path) -> Result<Self> {
        for name in ["manifests", "notes", "history", "local"] {
            create_private_dir(&dir.join(name))?;
        }
        Ok(Self {
            dir,
            buckets: BTreeMap::new(),
            history: vec![],
            logical: json!({"history":[],"notes":[]}),
            inventory: json!({"history":{},"notes":{}}),
        })
    }

    fn write(&self, path: &str, bytes: &[u8], hash: &str) -> Result<Value> {
        if bytes.len() > 64 << 20 {
            return Err(invalid("B01 metadata or note exceeds 64 MiB"));
        }
        let file = self.dir.join(path);
        match File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&file)
        {
            Ok(mut f) => {
                f.write_all(bytes)?;
                f.sync_all()?;
            }
            // Two named versions can legitimately contain the same revision.
            Err(e)
                if e.kind() == std::io::ErrorKind::AlreadyExists
                    && path.starts_with("history/")
                    && fs::read(&file)? == bytes => {}
            Err(e) => return Err(e.into()),
        }
        Ok(json!({"path":path,"byte_len":bytes.len(),"sha256":hash}))
    }

    fn json(&self, path: &str, mut value: Value) -> Result<Value> {
        let data = canonical(&mut value)?;
        self.write(path, &data, &digest(&data))
    }

    fn manifest(&self, mut value: Value) -> Result<Value> {
        let data = canonical(&mut value)?;
        let hash = digest(&data);
        self.write(&format!("manifests/{hash}.json"), &data, &hash)
    }

    pub fn document(&mut self, mut row: Value, mut doc: Value, history: bool) -> Result<()> {
        let section = if history { "history" } else { "notes" };
        let bucket = &digest(
            doc["id"]
                .as_str()
                .ok_or_else(|| invalid("missing note id"))?,
        )[..2];
        doc["content_sha256"] = checksum(&mut doc)?.into();
        let data = canonical(&mut doc)?;
        let hash = digest(&data);
        let path = format!("{section}/{bucket}/{hash}.note.json");
        create_private_dir(&self.dir.join(section).join(bucket))?;
        row["file"] = doc["content_sha256"].take();
        let anonymous = digest(
            row["id"]
                .as_str()
                .ok_or_else(|| invalid("missing row id"))?,
        );
        let fingerprint = checksum(&mut row)?;
        if !self.inventory[section][&anonymous].is_null() {
            return Err(invalid("duplicate note or version"));
        }
        self.inventory[section][anonymous] = fingerprint.into();
        self.logical[section]
            .as_array_mut()
            .unwrap()
            .push(row.clone());
        row["file"] = self.write(&path, &data, &hash)?;
        if history {
            self.history.push(row);
        } else {
            self.buckets
                .entry(format!("notes-{bucket}"))
                .or_default()
                .push(row);
        }
        Ok(())
    }

    pub fn section(&mut self, name: &str, mut tables: Value) -> Result<()> {
        let mut inventory = Map::new();
        for (table, rows) in tables.as_object_mut().unwrap() {
            inventory.insert(table.clone(), checksum(rows)?.into());
        }
        self.inventory[name] = Value::Object(inventory);
        self.logical[name] = tables;
        Ok(())
    }

    pub fn finish(mut self, local: Value, mut report: Value) -> Result<Value> {
        for (table, part) in [("sheets", "notes"), ("versions", "history")] {
            if report["counts"][table] != self.logical[part].as_array().unwrap().len() {
                return Err(invalid("source and exported document counts differ"));
            }
        }
        let id = Uuid::new_v4();
        let logical = checksum(&mut self.logical)?;
        let mut parts = Map::new();
        for key in ["directory", "relations", "media"] {
            let value = self.logical[key].take();
            parts.insert(key.into(), self.manifest(value)?);
        }
        let history = std::mem::take(&mut self.history);
        parts.insert("history".into(), self.manifest(Value::Array(history))?);
        for (key, rows) in std::mem::take(&mut self.buckets) {
            parts.insert(key, self.manifest(Value::Array(rows))?);
        }
        report["logical_sha256"] = logical.clone().into();
        report["inventory"] = self.inventory.take();
        let state = self.json("local/state.json", local)?;
        let receipt = self.json("local/migration.json", report.clone())?;
        let root = self.manifest(json!({
            "format":1,"library_id":id,"sequence":1,"parts":parts,
            "local":state,"report":receipt,"logical_sha256":logical
        }))?;
        self.json(
            "FORMAT",
            json!({
                "format":1,"kind":"sanxiu-library","min_reader":1,"min_writer":1,
                "library_id":id,"required":[]
            }),
        )?;
        for name in ["notes", "history"] {
            for entry in fs::read_dir(self.dir.join(name))? {
                File::open(entry?.path())?.sync_all()?;
            }
        }
        for name in ["notes", "history", "local", "manifests", ""] {
            File::open(self.dir.join(name))?.sync_all()?;
        }
        // Still inside an unpublished private directory. The outer atomic rename
        // happens only after the independent reader verifies this entire graph.
        self.json(
            "CURRENT",
            json!({"format":1,"library_id":id,"sequence":1,"root":root}),
        )?;
        File::open(self.dir)?.sync_all()?;
        Ok(report)
    }
}
