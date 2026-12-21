//! Choices are scoped to one review. Indexing by the immutable sheet ID keeps
//! them stable when names collide, notes move, or the list is re-rendered.
use super::{Connection, MergeConflict, StoreError};
use rusqlite::OptionalExtension;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum NoteChoice {
    #[default]
    KeepBoth,
    Local,
    Remote,
}

#[derive(Clone, Default, Eq, PartialEq)]
pub struct NoteChoices {
    pub default: NoteChoice,
    pub overrides: BTreeMap<String, NoteChoice>,
}

impl NoteChoices {
    pub fn get(&self, id: &str) -> NoteChoice {
        self.overrides.get(id).copied().unwrap_or(self.default)
    }
}

impl std::fmt::Debug for NoteChoices {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NoteChoices")
            .field("default", &self.default)
            .field("overrides", &self.overrides.len())
            .finish()
    }
}

/// In-memory only. Show a bounded sample of entries unique to each side,
/// including digest prefixes so same-name attachments remain distinguishable.
#[derive(Clone, Default, Eq, PartialEq)]
pub struct ConflictDetails {
    pub group: String,
    pub markup: String,
    pub favorite: bool,
    pub material: bool,
    pub pinned: bool,
    pub goal: Option<(i64, String)>,
    pub version_count: usize,
    pub tags: Vec<String>,
    pub attachments: Vec<String>,
}

fn details(
    db: &Connection,
    id: &str,
    src: &str,
    other: &str,
) -> Result<ConflictDetails, StoreError> {
    let Some(mut out) = db
        .prepare_cached(&format!(
            "SELECT substr(n.name,1,60)||' · '||substr(s.group_id,1,10), substr(s.markup,1,24),
           s.favorite, s.material, p.sheet_id IS NOT NULL, g.words, g.direction,
           (SELECT count(*) FROM {src}.versions v WHERE v.sheet_id=s.id)
         FROM {src}.sheets s JOIN {src}.nodes n ON n.id=s.group_id
         LEFT JOIN {src}.sheet_pins p ON p.sheet_id=s.id
         LEFT JOIN {src}.sheet_goals g ON g.sheet_id=s.id WHERE s.id=?1"
        ))?
        .query_row([id], |r| {
            Ok(ConflictDetails {
                group: r.get(0)?,
                markup: r.get(1)?,
                favorite: r.get(2)?,
                material: r.get(3)?,
                pinned: r.get(4)?,
                goal: r
                    .get::<_, Option<i64>>(5)?
                    .map(|words| r.get(6).map(|dir| (words, dir)))
                    .transpose()?,
                version_count: r.get(7)?,
                ..Default::default()
            })
        })
        .optional()?
    else {
        return Ok(ConflictDetails::default());
    };
    let sample = |sql: String| -> Result<Vec<String>, StoreError> {
        let mut items = db
            .prepare_cached(&sql)?
            .query_map([id], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        if items.len() > 4 {
            items[4] = "…".into();
        }
        Ok(items)
    };
    out.tags = sample(format!(
        "SELECT substr(k.name,1,60) FROM {src}.sheet_keywords s JOIN {src}.keywords k ON s.keyword_id=k.id
         WHERE s.sheet_id=?1 AND NOT EXISTS (
           SELECT 1 FROM {other}.sheet_keywords t WHERE t.sheet_id=?1 AND t.keyword_id=k.id)
         ORDER BY k.name,k.id LIMIT 5"
    ))?;
    out.attachments = sample(format!(
        "SELECT substr(a.original_name,1,60)||' · '||substr(a.sha256,1,10)||' ('||substr(r.role,1,24)||')'
         FROM {src}.asset_refs r JOIN {src}.assets a ON a.sha256=r.sha256
         WHERE r.owner_kind='sheet' AND r.owner_id=?1 AND NOT EXISTS (
            SELECT 1 FROM {other}.asset_refs t WHERE t.owner_kind='sheet' AND t.owner_id=?1
                AND t.sha256=r.sha256 AND t.role=r.role)
         ORDER BY a.sha256,r.role LIMIT 5"
    ))?;
    Ok(out)
}

pub(super) fn populate(db: &Connection, conflicts: &mut [MergeConflict]) -> Result<(), StoreError> {
    for c in conflicts {
        c.local_details = details(db, &c.sheet_id, "ours", "theirs")?;
        c.remote_details = details(db, &c.sheet_id, "theirs", "ours")?;
    }
    Ok(())
}
