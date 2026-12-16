//! Local, bounded, process-only diagnostics. The API accepts typed metadata,
//! never note text, paths, user input or raw storage errors.
use super::*;
use std::{
    collections::VecDeque,
    hash::{DefaultHasher, Hash, Hasher},
    time::Instant,
};

#[derive(Debug, Clone, Copy)]
pub(super) enum Action {
    Queued,
    Committed,
    Failed,
    Retry,
    Split,
    Merge,
    Trash,
    Open,
    Export,
    Backup,
    Switch,
}

pub(super) struct Trace {
    start: Instant,
    salt: uuid::Uuid,
    rows: VecDeque<String>,
}
impl Default for Trace {
    fn default() -> Self {
        Self {
            start: Instant::now(),
            salt: uuid::Uuid::new_v4(),
            rows: VecDeque::new(),
        }
    }
}
impl Trace {
    fn token(&self, value: &str) -> u32 {
        let mut hash = DefaultHasher::new();
        self.salt.hash(&mut hash);
        value.hash(&mut hash);
        hash.finish() as u32
    }
    pub(super) fn push(
        &mut self,
        generation: u64,
        pane: EditorPaneSide,
        what: Action,
        id: &SheetId,
        rev: u64,
        tx: Option<&str>,
    ) {
        if self.rows.len() >= 128 {
            self.rows.pop_front();
        }
        let tx = tx.map_or_else(|| "—".into(), |s| format!("{:08x}", self.token(s)));
        self.rows.push_back(format!(
            "+{}ms  V{}  {:?}  {:08x}  r{}  {}  {:?}",
            self.start.elapsed().as_millis(),
            generation,
            pane,
            self.token(&id.0),
            rev,
            tx,
            what
        ));
    }
}
impl WriterWorkspace {
    pub(super) fn trace_command(&mut self, action: Action, cx: &Context<Self>) {
        if let Some(id) = self.command_target() {
            let session = self.target_editor_session(self.active_editor_pane);
            let rev = session.read(cx).snapshot.rev.0;
            self.trace.push(
                self.generation,
                self.active_editor_pane,
                action,
                &id,
                rev,
                None,
            );
        }
    }
    pub(super) fn diagnostics_text(&self, cx: &Context<Self>) -> String {
        let target = self.command_target().map_or_else(
            || "—".into(),
            |id| format!("{:08x}", self.trace.token(&id.0)),
        );
        let stats = self.repo.read_stats();
        let recent = self
            .trace
            .rows
            .iter()
            .rev()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");
        format!(
            "{} {} · schema {}\nV{} · {:?} · {} · {} selected\nPending {} · acknowledgements {} · last revision {:?}\nVisible {} · stream {} · read only {}\nList {} queries / {} results · documents {} batches / {} items / {} bytes\nQuick open {} queries / {} results · filter {} queries / {} results\n\nTime · vault · pane · sheet · revision · transaction · event\n{}",
            self.ui.text(brand::NAME, brand::BILINGUAL_NAME),
            env!("CARGO_PKG_VERSION"),
            writer_store::schema::CURRENT_SCHEMA_VERSION,
            self.generation,
            self.active_editor_pane,
            target,
            self.selected_sheets.len(),
            self.saves.drafts.len(),
            self.saves.committed,
            self.saves.last_rev,
            self.list.visible.len(),
            self.editor_view.read(cx).stream_sheets.len(),
            self.store.is_read_only(),
            stats.summary_queries,
            stats.summary_rows,
            stats.sheet_batches,
            stats.sheet_reads,
            stats.sheet_bytes,
            stats.quick_queries,
            stats.quick_rows,
            stats.search_queries,
            stats.search_rows,
            recent
        )
    }
}
