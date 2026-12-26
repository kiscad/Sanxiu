//! Note destinations are based on the durable sheet ID. A creation timestamp
//! distinguishes legacy IDs reused in independently initialized libraries.
//! Neither machine-local identity nor a title participates in resolution.
use crate::{
    file_library::fast::FastView,
    library::{LibraryRepository, NoteSummary},
    schema::StoreError,
};
use std::collections::HashSet;
use sanxiu_core::{InlineObject, ObjectKind, NoteId, xl::markdown_destinations};

/// Parse and validate local deep-links (`writer-local://sheet/<id>` or `writer-local://group/<id>`).
/// Strictly rejects arbitrary external URLs or write-triggering web links.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalDeepLink {
    Sheet(NoteId),
    Group(sanxiu_core::FolderId),
}

pub fn parse_deep_link(uri: &str) -> Option<LocalDeepLink> {
    let rest = uri
        .strip_prefix("sanxiu://")
        .or_else(|| uri.strip_prefix("writer-local://"))?;
    if let Some(sid) = rest
        .strip_prefix("note/")
        .or_else(|| rest.strip_prefix("sheet/"))
        && !sid.is_empty()
        && !sid.contains('/')
        && !sid.contains('?')
    {
        return Some(LocalDeepLink::Sheet(NoteId(sid.to_string())));
    }
    if let Some(gid) = rest
        .strip_prefix("folder/")
        .or_else(|| rest.strip_prefix("group/"))
        && !gid.is_empty()
        && !gid.contains('/')
        && !gid.contains('?')
    {
        return Some(LocalDeepLink::Group(sanxiu_core::FolderId(gid.to_string())));
    }
    None
}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct NoteLink {
    pub id: NoteId,
    pub created: Option<i64>,
}
impl NoteLink {
    pub fn parse(raw: &str) -> Option<Self> {
        let (target, created) = if let Some((uri, created)) = raw.split_once("?created=") {
            (uri, Some(created.parse::<i64>().ok()?))
        } else {
            (raw, None)
        };
        let LocalDeepLink::Sheet(id) = parse_deep_link(target)? else {
            return None;
        };
        if !id
            .0
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
        {
            return None;
        }
        Some(Self { id, created })
    }
    pub fn uri(&self) -> String {
        let mut uri = format!("writer-local://sheet/{}", self.id.0);
        if let Some(created) = self.created {
            uri.push_str(&format!("?created={created}"));
        }
        uri
    }
    pub fn for_sheet(row: &NoteSummary) -> Self {
        Self {
            id: row.id.clone(),
            created: Some(row.created_at),
        }
    }
    pub fn matches(&self, row: &NoteSummary) -> bool {
        self.id == row.id && self.created.is_none_or(|t| t == row.created_at)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Destination {
    pub link: NoteLink,
    pub title: Option<String>,
}
#[derive(Debug, Default)]
pub struct Relations {
    pub outgoing: Vec<Destination>,
    pub incoming: Vec<Destination>,
}

fn visit_links(source: &str, objects: &[InlineObject], mut insert: impl FnMut(&str)) {
    let mut stack = vec![(source, objects)];
    while let Some((body, objects)) = stack.pop() {
        for r in markdown_destinations(body) {
            insert(&body[r]);
        }
        for obj in objects {
            match &obj.kind {
                ObjectKind::Link { url: Some(url), .. } => insert(url),
                ObjectKind::Annotation { note: body } | ObjectKind::Footnote { body } => {
                    stack.push((&body.source, &body.objects))
                }
                ObjectKind::Table { rows, .. } => {
                    for cell in rows.iter().flatten().filter(|c| !c.is_placeholder) {
                        stack.push((&cell.text, &[]));
                    }
                }
                _ => {}
            }
        }
    }
}

pub fn collect(source: &str, objects: &[InlineObject]) -> Vec<NoteLink> {
    let mut links = Vec::new();
    let mut insert = |raw: &str| {
        if let Some(link) = NoteLink::parse(raw) {
            links.push(link);
        }
    };
    visit_links(source, objects, &mut insert);
    let mut seen = HashSet::new();
    links.retain(|l| seen.insert(l.clone()));
    links
}

fn title(source: &str) -> String {
    source
        .lines()
        .find(|s| !s.trim().is_empty())
        .unwrap_or("")
        .trim()
        .trim_start_matches('#')
        .trim()
        .to_owned()
}

impl LibraryRepository {
    /// Inspect saved, live notes on demand from Plan B originals.
    pub fn citation_backlinks(
        &self,
        anchor_ids: &HashSet<String>,
    ) -> Result<Vec<Destination>, StoreError> {
        if anchor_ids.is_empty() {
            return Ok(vec![]);
        }
        const PREFIX: &str = "writer-local://citation/";
        let view = self.view()?;
        let mut rows = view.all_note_rows()?;
        rows.sort_by(|a, b| {
            b["updated_at"]
                .as_i64()
                .cmp(&a["updated_at"].as_i64())
                .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
        });
        let mut hits = Vec::new();
        for row in rows {
            if row["deleted"] != 0 {
                continue;
            }
            let doc = view.load_note_doc(&row)?;
            let snap = FastView::snapshot_from_doc(&row, &doc)?;
            let body = snap.text_string();
            let mut matches = false;
            visit_links(&body, &snap.objects, |url| {
                matches |= url
                    .strip_prefix(PREFIX)
                    .is_some_and(|id| anchor_ids.contains(id))
            });
            if matches {
                hits.push(Destination {
                    link: NoteLink {
                        id: snap.id,
                        created: Some(row["created_at"].as_i64().unwrap_or(0)),
                    },
                    title: Some(title(&body)),
                });
            }
        }
        Ok(hits)
    }

    pub fn resolve_note_link(&self, target: &NoteLink) -> Result<NoteSummary, StoreError> {
        let row = self.sheet_summary(&target.id)?;
        if !target.matches(&row) {
            return Err(StoreError::NotFound("note identity mismatch".into()));
        }
        Ok(row)
    }

    /// Read all relations in one consistent Plan B snapshot.
    pub fn note_relations(&self, id: &NoteId) -> Result<Relations, StoreError> {
        let view = self.view()?;
        let target_row = view
            .note_row(&id.0)?
            .ok_or_else(|| StoreError::NotFound(id.0.clone()))?;
        if target_row["deleted"] != 0 {
            return Err(StoreError::NotFound(id.0.clone()));
        }
        let created = target_row["created_at"].as_i64().unwrap_or(0);
        let mut rows = view.all_note_rows()?;
        rows.sort_by(|a, b| {
            b["updated_at"]
                .as_i64()
                .cmp(&a["updated_at"].as_i64())
                .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
        });
        let mut result = Relations::default();
        for row in &rows {
            if row["deleted"] != 0 {
                continue;
            }
            let Some(sid_str) = row["id"].as_str() else {
                continue;
            };
            let doc = view.load_note_doc(row)?;
            let snap = FastView::snapshot_from_doc(row, &doc)?;
            let source = snap.text_string();
            let links = collect(&source, &snap.objects);
            if sid_str == id.0 {
                for link in links {
                    let link_title = if let Some(dest_row) = view.note_row(&link.id.0)?
                        && dest_row["deleted"] == 0
                        && link
                            .created
                            .is_none_or(|t| t == dest_row["created_at"].as_i64().unwrap_or(0))
                    {
                        let dest_doc = view.load_note_doc(&dest_row)?;
                        let dest_snap = FastView::snapshot_from_doc(&dest_row, &dest_doc)?;
                        Some(title(&dest_snap.text_string()))
                    } else {
                        None
                    };
                    result.outgoing.push(Destination {
                        link,
                        title: link_title,
                    });
                }
            } else if links
                .iter()
                .any(|l| &l.id == id && l.created.is_none_or(|t| t == created))
            {
                result.incoming.push(Destination {
                    link: NoteLink {
                        id: NoteId(sid_str.to_owned()),
                        created: Some(row["created_at"].as_i64().unwrap_or(0)),
                    },
                    title: Some(title(&source)),
                });
            }
        }
        Ok(result)
    }
}
