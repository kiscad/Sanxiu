//! M04 Multi-view & UI state controller: Split Editor synchronization (UI03),
//! Hide Interface restore stack (UI01), Multi-select (L07), and Navigation History (UI02).

use crate::editor_session::EditorSession;
use gpui_kit::{AppContext, Context, Entity};
use writer_core::{SheetId, SheetSnapshot};

/// Saved pane visibility snapshot used by `Ctrl+.` Hide Interface (UI01).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InterfaceVisibility {
    pub show_library: bool,
    pub show_sheet_list: bool,
    pub show_toolbar: bool,
    pub split_open: bool,
}

impl Default for InterfaceVisibility {
    fn default() -> Self {
        Self {
            show_library: true,
            show_sheet_list: true,
            show_toolbar: true,
            split_open: false,
        }
    }
}

/// Coordinates primary and optional secondary `EditorSession` (UI03 Split View)
/// so two views of the SAME sheet stay text-synchronized while keeping independent carets (T18).
pub struct SplitViewCoordinator {
    pub primary: Entity<EditorSession>,
    pub secondary: Option<Entity<EditorSession>>,
    pub active_is_secondary: bool,
    pub dark_theme: bool,
    pub hidden_restore_stack: Option<InterfaceVisibility>,
    pub visibility: InterfaceVisibility,
    pub nav_history: Vec<SheetId>,
    pub nav_index: usize,
}

impl SplitViewCoordinator {
    pub fn new(primary: Entity<EditorSession>, initial_sheet: SheetId) -> Self {
        Self {
            primary,
            secondary: None,
            active_is_secondary: false,
            dark_theme: false,
            hidden_restore_stack: None,
            visibility: InterfaceVisibility::default(),
            nav_history: vec![initial_sheet],
            nav_index: 0,
        }
    }

    /// Open a secondary editor pane showing `snapshot` with an independent selection/caret.
    pub fn open_secondary(
        &mut self,
        snapshot: SheetSnapshot,
        cx: &mut Context<Self>,
    ) -> Entity<EditorSession> {
        let sec = cx.new(|cx| EditorSession::new(snapshot, cx));
        self.secondary = Some(sec.clone());
        self.visibility.split_open = true;
        sec
    }

    pub fn close_secondary(&mut self) {
        self.secondary = None;
        self.active_is_secondary = false;
        self.visibility.split_open = false;
    }

    /// Propagate a new snapshot revision to the peer editor if both panes display the same sheet,
    /// preserving the peer's independent selection clamped to valid grapheme boundaries (T18).
    pub fn sync_peer_if_same_sheet(
        &self,
        from_secondary: bool,
        updated: &SheetSnapshot,
        cx: &mut Context<Self>,
    ) {
        let peer = if from_secondary {
            Some(self.primary.clone())
        } else {
            self.secondary.clone()
        };
        if let Some(peer_entity) = peer {
            peer_entity.update(cx, |sess, cx| {
                if sess.snapshot.id == updated.id && sess.snapshot.rev < updated.rev {
                    let prev_sel = sess.selection;
                    sess.snapshot = updated.clone();
                    sess.set_selection(prev_sel);
                    cx.notify();
                }
            });
        }
    }

    /// UI01: Toggle Hide Interface (`Ctrl+.`), saving and restoring exact pane visibility stack.
    pub fn toggle_hide_interface(&mut self) {
        if let Some(saved) = self.hidden_restore_stack.take() {
            self.visibility = saved;
        } else {
            self.hidden_restore_stack = Some(self.visibility);
            self.visibility = InterfaceVisibility {
                show_library: false,
                show_sheet_list: false,
                show_toolbar: false,
                split_open: self.visibility.split_open,
            };
        }
    }

    /// UI02: Record navigation to a sheet (separate from undo history).
    pub fn push_nav(&mut self, sheet_id: SheetId) {
        if self.nav_history.get(self.nav_index) == Some(&sheet_id) {
            return;
        }
        self.nav_history.truncate(self.nav_index + 1);
        self.nav_history.push(sheet_id);
        self.nav_index = self.nav_history.len() - 1;
    }

    pub fn nav_back(&mut self) -> Option<SheetId> {
        if self.nav_index > 0 {
            self.nav_index -= 1;
            self.nav_history.get(self.nav_index).cloned()
        } else {
            None
        }
    }

    pub fn nav_forward(&mut self) -> Option<SheetId> {
        if self.nav_index + 1 < self.nav_history.len() {
            self.nav_index += 1;
            self.nav_history.get(self.nav_index).cloned()
        } else {
            None
        }
    }
}
