//! B04.01: Fast-start, lazy generation view.
//! Opens only FORMAT, CURRENT, root, local, directory, and relations at startup,
//! loading note buckets and individual manuscripts strictly on demand.
use super::{
    Result,
    disk,
    format::digest,
    index::IndexReader,
    invalid,
    model::{hashes, number, rows, string},
};
use crate::{
    library::derive_clean_title_and_preview,
    schema::StoreError,
};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use sanxiu_core::{GroupId, Revision, SheetId, SheetSnapshot};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct AccessStats {
    pub manifests_opened: usize,
    pub buckets_opened: usize,
    pub notes_opened: usize,
}
impl AccessStats {
    pub fn total(self) -> usize {
        self.manifests_opened + self.buckets_opened + self.notes_opened
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MissingReason {
    Trashed,
    Missing,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActiveTarget {
    Requested,
    DefaultFirst,
    Fallback {
        requested: String,
        reason: MissingReason,
    },
    Empty,
}

#[derive(Clone, Debug)]
pub struct ActiveOpen {
    pub target: ActiveTarget,
    pub group_id: String,
    pub sheet: Option<SheetSnapshot>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SheetCard {
    pub id: String,
    pub group_id: String,
    pub title: String,
    pub preview: String,
    pub rev: u64,
    pub created_at: i64,
    pub updated_at: i64,
    pub favorite: bool,
    pub material: bool,
    pub pinned: bool,
    pub word_count: usize,
    pub char_count: usize,
    pub tags: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SidebarPage {
    pub cards: Vec<SheetCard>,
    pub total: usize,
    pub cancelled: bool,
    pub used_index: bool,
}

pub struct FastView {
    path: PathBuf,
    _guard: Arc<File>,
    library_id: String,
    instance_id: String,
    root_sha256: String,
    sequence: u64,
    logical_sha256: String,
    root: Value,
    local: Value,
    directory: Value,
    relations: Value,
    buckets: Mutex<BTreeMap<String, Vec<Value>>>,
    stats: Mutex<AccessStats>,
}

impl FastView {
    /// Pin the current generation and load only the 6 small startup files:
    /// FORMAT, CURRENT, root, local, directory, and relations.
    pub fn open(path: &Path) -> Result<Self> {
        let path = path.canonicalize()?;
        disk::layout(&path)?;
        let guard = Arc::new(disk::guard(&path, false)?);
        let format = disk::read_json(&path, "FORMAT", None)?;
        let library_id = string(&format["library_id"])?.to_owned();
        if format["kind"] != "sanxiu-library"
            || format["format"] != 1
            || format["min_reader"] != 1
            || format["required"] != json!([])
            || uuid::Uuid::parse_str(&library_id).map_or(true, |u| u.is_nil())
        {
            return Err(invalid("unsupported file library"));
        }
        let pointer = disk::read_json(&path, "CURRENT", None)?;
        let root_sha256 = disk::hash_of(&pointer["root"])?.to_owned();
        let root = disk::manifest(&path, &pointer["root"])?;
        let sequence = number(&root["sequence"])?;
        for v in [&pointer, &root] {
            if v["format"] != 1
                || v["library_id"] != format["library_id"]
                || v["sequence"] != sequence
                || sequence == 0
                || v.get("required").is_some_and(|a| a != &json!([]))
            {
                return Err(invalid("inconsistent generation"));
            }
        }
        let local = if root["local"]["path"] == "local/state.json" {
            disk::read_json(&path, "local/state.json", Some(&root["local"]))?
        } else {
            disk::manifest(&path, &root["local"])?
        };
        let instance_id = string(&local["instance_id"])?.to_owned();
        if uuid::Uuid::parse_str(&instance_id).map_or(true, |u| u.is_nil())
            || instance_id == library_id
        {
            return Err(invalid("invalid instance identity"));
        }
        let parts = root["parts"]
            .as_object()
            .ok_or_else(|| invalid("missing root parts"))?;
        let directory = disk::manifest(&path, parts.get("directory").ok_or_else(|| invalid("missing directory part"))?)?;
        let relations = disk::manifest(&path, parts.get("relations").ok_or_else(|| invalid("missing relations part"))?)?;
        let logical_sha256 = string(&root["logical_sha256"])?.to_owned();

        Ok(Self {
            path,
            _guard: guard,
            library_id,
            instance_id,
            root_sha256,
            sequence,
            logical_sha256,
            root,
            local,
            directory,
            relations,
            buckets: Mutex::new(BTreeMap::new()),
            stats: Mutex::new(AccessStats {
                manifests_opened: 6,
                buckets_opened: 0,
                notes_opened: 0,
            }),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn library_id(&self) -> &str {
        &self.library_id
    }
    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }
    pub fn root_sha256(&self) -> &str {
        &self.root_sha256
    }
    pub fn sequence(&self) -> u64 {
        self.sequence
    }
    pub fn logical_sha256(&self) -> &str {
        &self.logical_sha256
    }
    pub fn directory(&self) -> &Value {
        &self.directory
    }
    pub fn relations(&self) -> &Value {
        &self.relations
    }
    pub fn local(&self) -> &Value {
        &self.local
    }
    pub fn parts(&self) -> &Map<String, Value> {
        self.root["parts"].as_object().unwrap()
    }
    pub fn part_sha256(&self, name: &str) -> Option<&str> {
        self.parts().get(name)?.get("sha256")?.as_str()
    }
    pub fn bucket_names(&self) -> Vec<String> {
        self.parts()
            .keys()
            .filter_map(|k| k.strip_prefix("notes-").map(str::to_owned))
            .collect()
    }
    pub fn access_stats(&self) -> AccessStats {
        *self.stats.lock().unwrap()
    }

    /// Load and cache a single `notes-<bucket>` manifest part on demand.
    pub fn bucket_rows(&self, bucket: &str) -> Result<Vec<Value>> {
        if let Some(cached) = self.buckets.lock().unwrap().get(bucket) {
            return Ok(cached.clone());
        }
        let key = format!("notes-{bucket}");
        let Some(reference) = self.parts().get(&key) else {
            return Ok(Vec::new());
        };
        let list = rows(&disk::manifest(&self.path, reference)?)?.clone();
        self.stats.lock().unwrap().buckets_opened += 1;
        self.buckets
            .lock()
            .unwrap()
            .insert(bucket.to_owned(), list.clone());
        Ok(list)
    }

    /// Load all note metadata rows across all buckets in this pinned generation.
    pub fn all_note_rows(&self) -> Result<Vec<Value>> {
        let mut all = Vec::new();
        for bucket in self.bucket_names() {
            all.extend(self.bucket_rows(&bucket)?);
        }
        Ok(all)
    }

    /// Look up a single note's metadata row by opening at most one bucket part.
    pub fn note_row(&self, id: &str) -> Result<Option<Value>> {
        let bucket = &digest(id)[..2];
        let list = self.bucket_rows(bucket)?;
        Ok(list.into_iter().find(|r| r["id"] == id))
    }

    /// Read and verify a single manuscript file from disk.
    pub fn load_note_doc(&self, row: &Value) -> Result<Arc<Value>> {
        let doc = disk::note(&self.path, row, false)?;
        self.stats.lock().unwrap().notes_opened += 1;
        Ok(doc)
    }

    /// Convert a verified metadata row + document JSON into a `SheetSnapshot`.
    pub fn snapshot_from_doc(row: &Value, doc: &Value) -> Result<SheetSnapshot> {
        let id = string(&row["id"])?;
        let group_id = string(&row["group_id"])?;
        let source = string(&doc["source"])?;
        let mut sheet = SheetSnapshot::new(SheetId(id.into()), GroupId(group_id.into()), source);
        sheet.created_at = Some(
            doc["created_at"]
                .as_i64()
                .ok_or_else(|| invalid("missing creation date"))?,
        );
        sheet.markup = string(&doc["markup"])?.into();
        sheet.rev = Revision(number(&doc["revision"])?);
        sheet.material = row["material"] == 1;
        sheet.favorite = row["favorite"] == 1;
        sheet.objects = serde_json::from_value(doc["objects"].clone())?;
        sheet.bound_assets = Arc::new(hashes(&doc["bound"])?);
        Ok(sheet)
    }

    /// Load an active (non-deleted) note by ID. Opens at most 1 bucket and 1 note file.
    pub fn load_note(&self, id: &str) -> Result<SheetSnapshot> {
        let row = self
            .note_row(id)?
            .ok_or_else(|| StoreError::NotFound(id.into()))?;
        if row["deleted"] != 0 {
            return Err(StoreError::NotFound(id.into()));
        }
        let doc = self.load_note_doc(&row)?;
        Self::snapshot_from_doc(&row, &doc)
    }

    /// Return the last active sheet ID recorded in `local["workspace_state"]`, if any.
    pub fn last_active_sheet_id(&self) -> Option<String> {
        for item in self.local["workspace_state"].as_array()? {
            if item["key"] == "active_sheet_id"
                && let Some(id) = item["value"].as_str().filter(|s| !s.is_empty())
            {
                return Some(id.to_owned());
            }
        }
        None
    }

    /// Open the initial editable note for fast startup without scanning the library.
    /// If `preferred_id` (or workspace's last active sheet) is active, opens ONLY
    /// 1 bucket + 1 note file (8 files total including startup manifests).
    pub fn open_active(&self, preferred_id: Option<&str>) -> Result<ActiveOpen> {
        let requested = preferred_id
            .map(str::to_owned)
            .or_else(|| self.last_active_sheet_id());
        let active_groups = self.active_group_ids();

        if let Some(ref id) = requested {
            if let Some(row) = self.note_row(id)? {
                let group_id = string(&row["group_id"])?.to_owned();
                if row["deleted"] == 0 && active_groups.contains(&group_id) {
                    let doc = self.load_note_doc(&row)?;
                    let sheet = Self::snapshot_from_doc(&row, &doc)?;
                    return Ok(ActiveOpen {
                        target: ActiveTarget::Requested,
                        group_id,
                        sheet: Some(sheet),
                    });
                }
                let reason = if row["deleted"] != 0 {
                    MissingReason::Trashed
                } else {
                    MissingReason::Missing
                };
                let fallback_group = if active_groups.contains(&group_id) {
                    group_id
                } else {
                    "inbox".to_owned()
                };
                let sheet = self.first_active_in_group(&fallback_group)?;
                return Ok(ActiveOpen {
                    target: ActiveTarget::Fallback {
                        requested: id.clone(),
                        reason,
                    },
                    group_id: fallback_group,
                    sheet,
                });
            }
            let sheet = self.first_active_in_group("inbox")?;
            return Ok(ActiveOpen {
                target: ActiveTarget::Fallback {
                    requested: id.clone(),
                    reason: MissingReason::Missing,
                },
                group_id: "inbox".to_owned(),
                sheet,
            });
        }

        if let Some(sheet) = self.first_active_in_group("inbox")? {
            return Ok(ActiveOpen {
                target: ActiveTarget::DefaultFirst,
                group_id: "inbox".to_owned(),
                sheet: Some(sheet),
            });
        }
        for group_id in &active_groups {
            if group_id == "inbox" {
                continue;
            }
            if let Some(sheet) = self.first_active_in_group(group_id)? {
                return Ok(ActiveOpen {
                    target: ActiveTarget::DefaultFirst,
                    group_id: group_id.clone(),
                    sheet: Some(sheet),
                });
            }
        }
        Ok(ActiveOpen {
            target: ActiveTarget::Empty,
            group_id: "inbox".to_owned(),
            sheet: None,
        })
    }

    fn first_active_in_group(&self, group_id: &str) -> Result<Option<SheetSnapshot>> {
        let mut best: Option<Value> = None;
        for bucket in self.bucket_names() {
            for row in self.bucket_rows(&bucket)? {
                if row["deleted"] == 0 && row["group_id"] == group_id {
                    let take = match &best {
                        None => true,
                        Some(cur) => manual_order_key(&row) < manual_order_key(cur),
                    };
                    if take {
                        best = Some(row);
                    }
                }
            }
        }
        match best {
            Some(row) => {
                let doc = self.load_note_doc(&row)?;
                Ok(Some(Self::snapshot_from_doc(&row, &doc)?))
            }
            None => Ok(None),
        }
    }

    pub fn active_group_ids(&self) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        if let Some(nodes) = self.directory["nodes"].as_array() {
            for n in nodes {
                if n["deleted"] == 0
                    && let Some(id) = n["id"].as_str()
                {
                    out.insert(id.to_owned());
                }
            }
        }
        out
    }

    pub fn group_paths(&self) -> BTreeMap<String, String> {
        let mut nodes = BTreeMap::<String, (Option<String>, String)>::new();
        if let Some(list) = self.directory["nodes"].as_array() {
            for n in list {
                if n["deleted"] == 0
                    && let (Some(id), Some(name)) = (n["id"].as_str(), n["name"].as_str())
                {
                    let parent = n["parent_id"].as_str().map(str::to_owned);
                    nodes.insert(id.to_owned(), (parent, name.to_owned()));
                }
            }
        }
        let mut out = BTreeMap::new();
        for id in nodes.keys() {
            let mut parts = Vec::new();
            let mut cur = Some(id.as_str());
            let mut depth = 0;
            while let Some(nid) = cur {
                if depth > 64 {
                    break;
                }
                depth += 1;
                if let Some((parent, name)) = nodes.get(nid) {
                    parts.push(name.as_str());
                    cur = parent.as_deref();
                } else {
                    break;
                }
            }
            parts.reverse();
            out.insert(id.clone(), parts.join(" / "));
        }
        out
    }

    pub fn group_sort_mode(&self, group_id: &str) -> String {
        self.directory["nodes"]
            .as_array()
            .and_then(|nodes| nodes.iter().find(|n| n["id"] == group_id))
            .and_then(|n| n["sort_mode"].as_str())
            .unwrap_or("manual")
            .to_owned()
    }

    pub fn note_tags_map(&self) -> BTreeMap<String, Vec<String>> {
        let mut kw_names = BTreeMap::<String, String>::new();
        if let Some(list) = self.relations["keywords"].as_array() {
            for kw in list {
                if let (Some(id), Some(name)) = (kw["id"].as_str(), kw["name"].as_str()) {
                    kw_names.insert(id.to_owned(), name.to_owned());
                }
            }
        }
        let mut out = BTreeMap::<String, Vec<String>>::new();
        if let Some(links) = self.relations["sheet_keywords"].as_array() {
            for link in links {
                if let (Some(sid), Some(kid)) =
                    (link["sheet_id"].as_str(), link["keyword_id"].as_str())
                    && let Some(name) = kw_names.get(kid)
                {
                    out.entry(sid.to_owned()).or_default().push(name.clone());
                }
            }
        }
        for tags in out.values_mut() {
            tags.sort();
            tags.dedup();
        }
        out
    }

    pub fn pinned_in_group(&self, group_id: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        if let Some(pins) = self.relations["sheet_pins"].as_array() {
            for p in pins {
                if p["group_id"] == group_id
                    && let Some(sid) = p["sheet_id"].as_str()
                {
                    out.insert(sid.to_owned());
                }
            }
        }
        out
    }

    /// Load a visible slice of sidebar cards for `group_id`.
    /// Uses `index` when healthy and clean for zero-note-open speed; otherwise falls
    /// back to on-demand manifest/note reading, opening `.note.json` ONLY for the
    /// requested visible `range` and honoring `cancel` between every item.
    pub fn sidebar_page(
        &self,
        group_id: &str,
        range: Range<usize>,
        index: Option<&IndexReader>,
        cancel: &AtomicBool,
    ) -> Result<SidebarPage> {
        if cancel.load(Ordering::Relaxed) {
            return Ok(SidebarPage {
                cards: Vec::new(),
                total: 0,
                cancelled: true,
                used_index: false,
            });
        }
        let sort_mode = self.group_sort_mode(group_id);
        let pinned = self.pinned_in_group(group_id);
        let tags_map = self.note_tags_map();

        if let Some(idx) = index
            && idx.is_clean_for(self)?
        {
            let (cards, total) = idx.sidebar_page(
                group_id,
                &sort_mode,
                &pinned,
                &tags_map,
                range.clone(),
            )?;
            return Ok(SidebarPage {
                cards,
                total,
                cancelled: false,
                used_index: true,
            });
        }

        let mut rows_in_group = Vec::new();
        for bucket in self.bucket_names() {
            if cancel.load(Ordering::Relaxed) {
                return Ok(SidebarPage {
                    cards: Vec::new(),
                    total: 0,
                    cancelled: true,
                    used_index: false,
                });
            }
            for row in self.bucket_rows(&bucket)? {
                if row["deleted"] == 0 && row["group_id"] == group_id {
                    rows_in_group.push(row);
                }
            }
        }
        let total = rows_in_group.len();
        if matches!(sort_mode.as_str(), "title_asc" | "title_desc" | "title") {
            let mut all_cards = Vec::with_capacity(total);
            for row in &rows_in_group {
                if cancel.load(Ordering::Relaxed) {
                    return Ok(SidebarPage {
                        cards: Vec::new(),
                        total,
                        cancelled: true,
                        used_index: false,
                    });
                }
                let doc = self.load_note_doc(row)?;
                let sheet = Self::snapshot_from_doc(row, &doc)?;
                let (title, preview) = derive_clean_title_and_preview(&sheet);
                let text = sheet.text_string();
                let id = sheet.id.0;
                all_cards.push(SheetCard {
                    pinned: pinned.contains(&id),
                    tags: tags_map.get(&id).cloned().unwrap_or_default(),
                    id,
                    group_id: group_id.to_owned(),
                    title,
                    preview,
                    rev: sheet.rev.0,
                    created_at: sheet.created_at.unwrap_or(0),
                    updated_at: row["updated_at"].as_i64().unwrap_or(0),
                    favorite: sheet.favorite,
                    material: sheet.material,
                    word_count: text.split_whitespace().count(),
                    char_count: text.chars().count(),
                });
            }
            all_cards.sort_by(|a, b| {
                b.pinned.cmp(&a.pinned).then_with(|| match sort_mode.as_str() {
                    "title_desc" => b
                        .title
                        .to_lowercase()
                        .cmp(&a.title.to_lowercase())
                        .then_with(|| a.id.cmp(&b.id)),
                    _ => a
                        .title
                        .to_lowercase()
                        .cmp(&b.title.to_lowercase())
                        .then_with(|| a.id.cmp(&b.id)),
                })
            });
            let start = range.start.min(total);
            let end = range.end.min(total);
            let cards = all_cards.drain(start..end).collect();
            return Ok(SidebarPage {
                cards,
                total,
                cancelled: false,
                used_index: false,
            });
        }
        rows_in_group.sort_by(|a, b| {
            let ap = pinned.contains(a["id"].as_str().unwrap_or(""));
            let bp = pinned.contains(b["id"].as_str().unwrap_or(""));
            bp.cmp(&ap).then_with(|| match sort_mode.as_str() {
                "updated_desc" | "updated" => b["updated_at"]
                    .as_i64()
                    .cmp(&a["updated_at"].as_i64())
                    .then_with(|| manual_order_key(a).cmp(&manual_order_key(b))),
                "updated_asc" => a["updated_at"]
                    .as_i64()
                    .cmp(&b["updated_at"].as_i64())
                    .then_with(|| manual_order_key(a).cmp(&manual_order_key(b))),
                "created_desc" | "created" => b["created_at"]
                    .as_i64()
                    .cmp(&a["created_at"].as_i64())
                    .then_with(|| manual_order_key(a).cmp(&manual_order_key(b))),
                "created_asc" => a["created_at"]
                    .as_i64()
                    .cmp(&b["created_at"].as_i64())
                    .then_with(|| manual_order_key(a).cmp(&manual_order_key(b))),
                _ => manual_order_key(a).cmp(&manual_order_key(b)),
            })
        });

        let start = range.start.min(total);
        let end = range.end.min(total);
        let mut cards = Vec::with_capacity(end.saturating_sub(start));
        for row in &rows_in_group[start..end] {
            if cancel.load(Ordering::Relaxed) {
                return Ok(SidebarPage {
                    cards: Vec::new(),
                    total,
                    cancelled: true,
                    used_index: false,
                });
            }
            let doc = self.load_note_doc(row)?;
            let sheet = Self::snapshot_from_doc(row, &doc)?;
            let (title, preview) = derive_clean_title_and_preview(&sheet);
            let text = sheet.text_string();
            let id = sheet.id.0;
            cards.push(SheetCard {
                pinned: pinned.contains(&id),
                tags: tags_map.get(&id).cloned().unwrap_or_default(),
                id,
                group_id: group_id.to_owned(),
                title,
                preview,
                rev: sheet.rev.0,
                created_at: sheet.created_at.unwrap_or(0),
                updated_at: row["updated_at"].as_i64().unwrap_or(0),
                favorite: sheet.favorite,
                material: sheet.material,
                word_count: text.split_whitespace().count(),
                char_count: text.chars().count(),
            });
        }
        Ok(SidebarPage {
            cards,
            total,
            cancelled: false,
            used_index: false,
        })
    }
}

pub(super) fn manual_order_key(row: &Value) -> (i64, i64, i64, String) {
    (
        row["manual_order"].as_i64().unwrap_or(0),
        row["created_at"].as_i64().unwrap_or(0),
        row["order_key"].as_i64().unwrap_or(0),
        row["id"].as_str().unwrap_or("").to_owned(),
    )
}
