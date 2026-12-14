//! M04 library rules: sorting (L02), 50-sheet multi-select view cap (L07),
//! and customizable keybinding registry with conflict detection (Section 6.2).

use crate::model::{ActionId, SheetId};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// L07: Maximum sheets rendered simultaneously in editor/dashboard preview when multi-selecting.
pub const MULTI_SELECT_VIEW_CAP: usize = 50;

/// L02: Sheet sort modes within a group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SortMode {
    #[default]
    Manual,
    Title {
        reversed: bool,
    },
    CreatedAt {
        reversed: bool,
    },
    UpdatedAt {
        reversed: bool,
    },
}

impl SortMode {
    /// Glue lines and manual reordering are only active in `SortMode::Manual` (L02, L06).
    pub fn allows_manual_reorder(self) -> bool {
        matches!(self, Self::Manual)
    }

    pub fn shows_glue_lines(self) -> bool {
        matches!(self, Self::Manual)
    }

    pub fn as_db_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Title { reversed: false } => "title_asc",
            Self::Title { reversed: true } => "title_desc",
            Self::CreatedAt { reversed: false } => "created_asc",
            Self::CreatedAt { reversed: true } => "created_desc",
            Self::UpdatedAt { reversed: false } => "updated_asc",
            Self::UpdatedAt { reversed: true } => "updated_desc",
        }
    }

    pub fn from_db_str(s: &str) -> Self {
        match s {
            "title_asc" => Self::Title { reversed: false },
            "title_desc" => Self::Title { reversed: true },
            "created_asc" => Self::CreatedAt { reversed: false },
            "created_desc" => Self::CreatedAt { reversed: true },
            "updated_asc" => Self::UpdatedAt { reversed: false },
            "updated_desc" => Self::UpdatedAt { reversed: true },
            _ => Self::Manual,
        }
    }
}

/// L07: Result of projecting a multi-sheet selection for the editor preview vs full batch ops.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultiSelectProjection {
    pub total_selected: usize,
    pub visible_ids: Vec<SheetId>,
    pub full_ids: Vec<SheetId>,
    pub banner: Option<String>,
}

pub fn project_multi_selection(selected: &[SheetId]) -> MultiSelectProjection {
    let total_selected = selected.len();
    let visible_ids: Vec<SheetId> = selected
        .iter()
        .take(MULTI_SELECT_VIEW_CAP)
        .cloned()
        .collect();
    let banner = if total_selected > MULTI_SELECT_VIEW_CAP {
        Some(format!(
            "正在查看 {} / {}",
            MULTI_SELECT_VIEW_CAP, total_selected
        ))
    } else {
        None
    };
    MultiSelectProjection {
        total_selected,
        visible_ids,
        full_ids: selected.to_vec(),
        banner,
    }
}

/// Customizable Linux keybinding registry with conflict detection and JSON import/export.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeybindingRegistry {
    pub bindings: HashMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeybindingConflict {
    pub chord: String,
    pub actions: Vec<String>,
}

impl Default for KeybindingRegistry {
    fn default() -> Self {
        let mut bindings = HashMap::new();
        bindings.insert("sheet.new".into(), "Ctrl+N".into());
        bindings.insert("sheet.split".into(), "Ctrl+Shift+B".into());
        bindings.insert("sheet.create_version".into(), "Ctrl+S".into());
        bindings.insert("pane.library".into(), "Ctrl+1".into());
        bindings.insert("pane.sheet_list".into(), "Ctrl+2".into());
        bindings.insert("pane.editor".into(), "Ctrl+3".into());
        bindings.insert("view.split_editor".into(), "Ctrl+Alt+3".into());
        bindings.insert("view.hide_interface".into(), "Ctrl+.".into());
        bindings.insert("view.toggle_theme".into(), "Ctrl+Alt+L".into());
        bindings.insert("search.quick_open".into(), "Ctrl+O".into());
        bindings.insert("search.find".into(), "Ctrl+F".into());
        bindings.insert("export.preview".into(), "Ctrl+Shift+P".into());
        bindings.insert("edit.undo".into(), "Ctrl+Z".into());
        bindings.insert("edit.redo".into(), "Ctrl+Shift+Z".into());
        bindings.insert("format.bold".into(), "Ctrl+B".into());
        bindings.insert("format.emphasis".into(), "Ctrl+I".into());
        Self { bindings }
    }
}

impl KeybindingRegistry {
    /// Rebind an action to `chord` and return any conflicting actions sharing the same chord.
    pub fn rebind(&mut self, action_id: &str, chord: &str) -> Vec<KeybindingConflict> {
        self.bindings
            .insert(action_id.to_string(), chord.to_string());
        self.detect_conflicts()
    }

    pub fn detect_conflicts(&self) -> Vec<KeybindingConflict> {
        let mut by_chord: HashMap<String, Vec<String>> = HashMap::new();
        for (action, chord) in &self.bindings {
            by_chord
                .entry(chord.to_lowercase())
                .or_default()
                .push(action.clone());
        }
        let mut conflicts = Vec::new();
        for (chord, mut actions) in by_chord {
            if actions.len() > 1 {
                actions.sort();
                conflicts.push(KeybindingConflict { chord, actions });
            }
        }
        conflicts.sort_by(|a, b| a.chord.cmp(&b.chord));
        conflicts
    }

    pub fn action_id_name(id: ActionId) -> &'static str {
        match id {
            ActionId::SheetNew => "sheet.new",
            ActionId::SheetSplit => "sheet.split",
            ActionId::SheetGlue => "sheet.glue",
            ActionId::SheetUnglue => "sheet.unglue",
            ActionId::SheetMerge => "sheet.merge",
            ActionId::SheetCreateVersion => "sheet.create_version",
            ActionId::EditUndo => "edit.undo",
            ActionId::EditRedo => "edit.redo",
            ActionId::ObjectOpenFootnote => "object.open_footnote",
            ActionId::ObjectClosePopover => "object.close_popover",
            ActionId::ExportPreview => "export.preview",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_select_caps_preview_at_50_but_retains_all_51() {
        let ids: Vec<SheetId> = (1..=51).map(|i| SheetId(format!("s-{i:02}"))).collect();
        let proj = project_multi_selection(&ids);
        assert_eq!(proj.visible_ids.len(), 50);
        assert_eq!(proj.full_ids.len(), 51);
        assert_eq!(proj.banner.as_deref(), Some("正在查看 50 / 51"));
    }

    #[test]
    fn keybinding_registry_detects_conflicts_cleanly() {
        let mut reg = KeybindingRegistry::default();
        assert!(reg.detect_conflicts().is_empty());
        let conflicts = reg.rebind("sheet.split", "Ctrl+N");
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].actions, vec!["sheet.new", "sheet.split"]);
    }
}
