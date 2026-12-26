//! Snapshot and transaction boundaries for portable Markdown folder exchange.
//! Backed directly by Plan B (`file_library`).
use crate::{
    assets::{self, PendingAsset},
    file_library::{
        fast::FastView,
        operations::{NewNote, Operation},
    },
    library::{LibraryRepository, derive_clean_title_and_preview},
    schema::StoreError,
    writer_queue::WriterStore,
};
use std::{
    collections::{BTreeSet, HashMap},
    fs::File,
    path::{Component, Path},
};
use sanxiu_core::{GroupId, SheetId, SheetSnapshot};

#[derive(Clone, Debug)]
pub struct Folder {
    pub id: GroupId,
    pub parent: Option<GroupId>,
    pub name: String,
}

pub struct Note {
    pub sheet: SheetSnapshot,
    pub title: String,
    pub created: i64,
    /// Includes independent attachments which have no inline token.
    pub attachments: Vec<String>,
}

pub struct Snapshot {
    pub groups: Vec<Folder>,
    pub notes: Vec<Note>,
    pub assets: HashMap<String, String>,
}

impl LibraryRepository {
    /// One pinned Plan B snapshot covers names, parent relationships, link identity,
    /// and note contents, including project nodes and archived notes.
    pub fn markdown_snapshot(&self) -> Result<Snapshot, StoreError> {
        let snap = self.snapshot()?;
        let state = snap.state();
        let mut groups: Vec<(i64, Folder)> = state.directory["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|n| n["deleted"] == 0)
            .filter_map(|n| {
                Some((
                    n["manual_order"].as_i64().unwrap_or(0),
                    Folder {
                        id: GroupId(n["id"].as_str()?.to_owned()),
                        parent: n["parent_id"].as_str().map(|s| GroupId(s.to_owned())),
                        name: n["name"].as_str().unwrap_or_default().to_owned(),
                    },
                ))
            })
            .collect();
        groups.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.id.0.cmp(&b.1.id.0)));
        let groups = groups.into_iter().map(|(_, f)| f).collect();

        let mut attachments: HashMap<String, Vec<String>> = HashMap::new();
        for r in state.media["asset_refs"].as_array().into_iter().flatten() {
            if r["owner_kind"] == "sheet"
                && r["role"] != "history"
                && let (Some(oid), Some(hash)) = (r["owner_id"].as_str(), r["sha256"].as_str())
            {
                attachments
                    .entry(oid.to_owned())
                    .or_default()
                    .push(hash.to_owned());
            }
        }

        let mut note_rows: Vec<_> = state
            .notes
            .values()
            .filter(|r| r["deleted"] == 0)
            .collect();
        note_rows.sort_by(|a, b| {
            a["group_id"]
                .as_str()
                .cmp(&b["group_id"].as_str())
                .then_with(|| {
                    a["manual_order"]
                        .as_i64()
                        .cmp(&b["manual_order"].as_i64())
                })
                .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
        });
        let mut notes = Vec::with_capacity(note_rows.len());
        for row in note_rows {
            let Some(id) = row["id"].as_str() else {
                continue;
            };
            let doc = state
                .docs
                .get(id)
                .ok_or_else(|| StoreError::NotFound(id.to_owned()))?;
            let sheet = FastView::snapshot_from_doc(row, doc)?;
            let (title, _) = derive_clean_title_and_preview(&sheet);
            notes.push(Note {
                attachments: attachments.remove(id).unwrap_or_default(),
                sheet,
                created: row["created_at"].as_i64().unwrap_or(0),
                title,
            });
        }

        let assets = state.media["assets"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| {
                Some((
                    a["sha256"].as_str()?.to_owned(),
                    a["original_name"].as_str().unwrap_or_default().to_owned(),
                ))
            })
            .collect();

        Ok(Snapshot {
            groups,
            notes,
            assets,
        })
    }

    /// Deleted targets also reserve their IDs.
    pub fn markdown_origins(&self) -> Result<HashMap<SheetId, (i64, bool)>, StoreError> {
        let view = self.view()?;
        let mut out = HashMap::new();
        for row in view.all_note_rows()? {
            if let Some(id) = row["id"].as_str()
                && id.starts_with("md-")
            {
                out.insert(
                    SheetId(id.to_owned()),
                    (row["created_at"].as_i64().unwrap_or(0), row["deleted"] != 0),
                );
            }
        }
        Ok(out)
    }
}

pub struct Import {
    /// Ordered parents first. Reuse an earlier import's folder only if its
    /// original name and placement still match.
    pub groups: Vec<Folder>,
    pub notes: Vec<SheetSnapshot>,
    pub skipped: Vec<(SheetId, i64)>,
    pub created: i64,
}

impl WriterStore {
    pub fn import_markdown(
        &self,
        batch: Import,
        pending: HashMap<String, PendingAsset>,
    ) -> Result<(), StoreError> {
        for asset in pending.values() {
            asset.check_vault(self.assets())?;
        }
        let snap = self.writer().snapshot()?;
        for (id, created) in &batch.skipped {
            let ok = snap.state().notes.get(&id.0).is_some_and(|r| {
                r["deleted"] == 0 && r["created_at"].as_i64() == Some(*created)
            });
            if !ok {
                return Err(StoreError::IntegrityFailed(
                    "import target changed, preview again".into(),
                ));
            }
        }
        // Ensure/create folders first.
        for folder in &batch.groups {
            let existing = snap.state().directory["nodes"]
                .as_array()
                .and_then(|arr| arr.iter().find(|n| n["id"] == folder.id.0.as_str()));
            if let Some(node) = existing {
                let parent_ok =
                    node["parent_id"].as_str() == folder.parent.as_ref().map(|p| p.0.as_str());
                if !parent_ok
                    || node["name"].as_str() != Some(folder.name.as_str())
                    || node["kind"] != "group"
                    || node["space_id"] != "notes"
                    || node["deleted"] != 0
                {
                    return Err(StoreError::IntegrityFailed(
                        "import folder moved or renamed, choose copies".into(),
                    ));
                }
            } else {
                self.commit_operation(
                    Operation::CreateGroup {
                        id: folder.id.0.clone(),
                        parent: folder.parent.as_ref().map(|p| p.0.clone()),
                        name: folder.name.clone(),
                    },
                    batch.created,
                    Vec::new(),
                )?;
            }
        }
        if batch.notes.is_empty() {
            return Ok(());
        }
        let mut new_notes = Vec::with_capacity(batch.notes.len());
        let mut needed_hashes = BTreeSet::new();
        for sheet in batch.notes {
            let refs = assets::referenced_hashes(&sheet);
            let mut note_assets = Vec::with_capacity(refs.len());
            for hash in refs {
                if !pending.contains_key(&hash) {
                    return Err(StoreError::IntegrityFailed(format!(
                        "unresolved imported attachment {hash}"
                    )));
                }
                needed_hashes.insert(hash.clone());
                note_assets.push(hash);
            }
            new_notes.push(NewNote {
                id: sheet.id.0.clone(),
                group: sheet.group_id.0.clone(),
                source: sheet.text_string(),
                objects: sheet.objects,
                assets: note_assets,
            });
        }
        let mut attachments = Vec::with_capacity(needed_hashes.len());
        for hash in needed_hashes {
            attachments.push(pending[&hash].to_attachment()?);
        }
        self.commit_operation(
            Operation::Import { notes: new_notes },
            batch.created,
            attachments,
        )?;
        Ok(())
    }
}

/// Resolve an untrusted, normalized relative name one component at a time.
/// NOFOLLOW on the final file alone would still allow a swapped parent.
pub fn open_source(root: &Path, rel: &Path) -> std::io::Result<File> {
    use rustix::fs::{Mode, OFlags, open, openat};
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let mut dir = open(root, flags | OFlags::DIRECTORY, Mode::empty())?;
    let mut parts = rel.components().peekable();
    while let Some(part) = parts.next() {
        let Component::Normal(name) = part else { break };
        if parts.peek().is_some() {
            dir = openat(&dir, name, flags | OFlags::DIRECTORY, Mode::empty())?;
        } else {
            let file = File::from(openat(&dir, name, flags, Mode::empty())?);
            if file.metadata()?.is_file() {
                return Ok(file);
            }
        }
    }
    Err(std::io::Error::other("unsafe source path"))
}
