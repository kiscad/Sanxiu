//! Note destinations are based on the durable sheet ID. A creation timestamp
//! distinguishes legacy IDs reused in independently initialized libraries.
//! Neither machine-local identity nor a title participates in resolution.
use crate::{
    library::{LibraryRepository, SheetSummary},
    schema::StoreError,
    sync_privacy::{LocalDeepLink, parse_deep_link},
};
use rusqlite::{Connection, OptionalExtension};
use std::collections::HashSet;
use writer_core::{InlineObject, ObjectKind, SheetId, xl::markdown_destinations};

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct NoteLink {
    pub id: SheetId,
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
    pub fn for_sheet(row: &SheetSummary) -> Self {
        Self {
            id: row.id.clone(),
            created: Some(row.created_at),
        }
    }
    pub fn matches(&self, row: &SheetSummary) -> bool {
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

fn collect(source: &str, objects: &[InlineObject]) -> Vec<NoteLink> {
    let mut links = Vec::new();
    let mut insert = |raw: &str| {
        if let Some(link) = NoteLink::parse(raw) {
            links.push(link);
        }
    };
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
    let mut seen = HashSet::new();
    links.retain(|l| seen.insert(l.clone()));
    links
}

fn active(db: &Connection, id: &SheetId) -> Result<Option<(i64, String)>, StoreError> {
    Ok(db
        .query_row(
            "SELECT s.created_at,substr(c.source,1,256) FROM sheets s JOIN checkpoints c
           ON c.sheet_id=s.id AND c.rev=s.checkpoint_rev WHERE s.id=?1 AND s.deleted=0",
            [&id.0],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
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
    pub fn resolve_note_link(&self, target: &NoteLink) -> Result<SheetSummary, StoreError> {
        let row = self.sheet_summary(&target.id)?;
        if !target.matches(&row) {
            return Err(StoreError::NotFound("note identity mismatch".into()));
        }
        Ok(row)
    }

    /// Read all relations in one consistent SQLite snapshot. Only current
    /// checkpoints can produce backlinks. The substring predicate is only a
    /// prefilter; Markdown and structured objects decide each real edge.
    pub fn note_relations(&self, id: &SheetId) -> Result<Relations, StoreError> {
        let db = self.open_conn()?;
        let tx = db.unchecked_transaction()?;
        let (created, _) = active(&tx, id)?.ok_or_else(|| StoreError::NotFound(id.0.clone()))?;
        let mut query=tx.prepare(
            "SELECT s.id,s.created_at,c.source,c.objects_json FROM sheets s JOIN checkpoints c
                ON c.sheet_id=s.id AND c.rev=s.checkpoint_rev WHERE s.deleted=0 AND
                (s.id=?1 OR instr(c.source,?2)>0 OR instr(c.objects_json,?2)>0) ORDER BY s.updated_at DESC,s.id")?;
        let needle = format!("writer-local://sheet/{}", id.0);
        let mut rows = query.query([&id.0, &needle])?;
        let mut result = Relations::default();
        while let Some(row) = rows.next()? {
            let sid = SheetId(row.get(0)?);
            let source: String = row.get(2)?;
            let objects: Vec<InlineObject> = serde_json::from_str(&row.get::<_, String>(3)?)?;
            let links = collect(&source, &objects);
            if &sid == id {
                for link in links {
                    let title = active(&tx, &link.id)?
                        .filter(|(t, _)| link.created.is_none_or(|n| &n == t))
                        .map(|(_, src)| title(&src));
                    result.outgoing.push(Destination { link, title });
                }
            } else if links
                .iter()
                .any(|l| &l.id == id && l.created.is_none_or(|t| t == created))
            {
                result.incoming.push(Destination {
                    link: NoteLink {
                        id: sid,
                        created: Some(row.get(1)?),
                    },
                    title: Some(title(&source)),
                });
            }
        }
        Ok(result)
    }
}
