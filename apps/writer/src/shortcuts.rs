//! One command path for the toolbar, keyboard, shortcut help and menus.
use super::*;
use gpui_kit::App;

mod palette;
mod panel;
pub(super) use palette::Palette;
mod settings;
pub(super) use panel::Panel;

pub(super) fn init(cx: &mut App) {
    if let Some(config) = writer_store::profile::Profile::current().config_dir() {
        panel::load(config.join("shortcuts.json"), cx);
    }
}

impl WriterWorkspace {
    pub(super) fn command_label(&self, cmd: Cmd, cx: &App) -> String {
        let name = cmd.label(self.ui.chinese);
        let key = keys::label(cmd, cx);
        if key.is_empty() {
            name.to_owned()
        } else {
            format!("{name} · {key}")
        }
    }

    fn matching_commands(&self, query: &Entity<InputState>, cx: &App) -> Vec<Cmd> {
        let query = query.read(cx).value().trim().to_lowercase();
        Cmd::ALL
            .iter()
            .copied()
            .filter(|cmd| {
                let terms = format!(
                    "{} {} {} {} {}",
                    cmd.label(false),
                    cmd.label(true),
                    cmd.id(),
                    keys::label(*cmd, cx),
                    palette::keywords(*cmd)
                )
                .to_lowercase();
                query.split_whitespace().all(|word| terms.contains(word))
            })
            .collect()
    }

    pub(super) fn run_command(&mut self, cmd: Cmd, w: &mut Window, cx: &mut Context<Self>) {
        use Cmd::*;
        if self.waiting_for_save
            || self.overlay != OverlayMode::None
            || self.has_child(cx)
            || self.sync.blocking()
        {
            return;
        }
        if self.store.is_read_only()
            && matches!(
                cmd,
                Save | New | NewGroup | Trash | SplitNote | Pin | InsertNoteLink
            )
        {
            return;
        }
        match cmd {
            New => self.after_save(w, cx, Self::create_new_sheet),
            NewGroup => self.create_new_group(None, w, cx),
            Save if self.command_target().is_some() => self.after_save(w, cx, |s, _, cx| {
                s.status_banner = s.ui.text("Saved", "已保存").into();
                cx.notify();
            }),
            Save => return,
            SplitNote => self.after_save(w, cx, |s, _, cx| s.split_active_sheet(cx)),
            Trash if self.ui.list_focus.is_focused(w) => {
                if !self.list.pending {
                    let ids = self.selected_sheets.clone();
                    self.after_save(w, cx, move |s, _, cx| s.trash_ids(ids, cx));
                }
            }
            Trash => self.after_save(w, cx, |s, w, cx| {
                s.trash_active_sheet(cx);
                s.focus_editor(w, cx);
            }),
            Pin => {
                if self.ui.list_focus.is_focused(w)
                    && let Some(id) = self.list.lead.as_ref().or(self.active_sheet_id.as_ref())
                    && let Some(row) = self.sheets.iter().find(|r| &r.id == id)
                {
                    self.request_pin(id.clone(), !row.pinned, w, cx);
                }
            }
            Undo | Redo | Bold | Emphasis | Link => {
                let session = self.target_editor_session(self.active_editor_pane);
                if session.read(cx).focus_handle.is_focused(w) {
                    session.update(cx, |s, cx| {
                        keys::apply_editor(cmd, s);
                        cx.notify();
                    });
                }
            }
            Library => self.show_pane(Pane::Library, true, w, cx),
            List => self.show_pane(Pane::Sheets, true, w, cx),
            Editor => {
                self.active_editor_pane = EditorPaneSide::Primary;
                self.focus_editor(w, cx);
            }
            Back => self.navigate_history(-1, cx),
            Forward => self.navigate_history(1, cx),
            Filter => {
                self.show_pane(Pane::Sheets, false, w, cx);
                self.show_sheet_filter = true;
                w.focus(&self.sheet_filter_input.read(cx).focus_handle(cx), cx);
            }
            Palette => self.open_palette(w, cx),
            Quick => {
                self.enter_overlay(OverlayMode::QuickOpen, w, cx);
                self.quick_open_selected = 0;
                w.focus(&self.quick_open_input.read(cx).focus_handle(cx), cx);
            }
            Find | Replace => {
                self.enter_overlay(OverlayMode::FindReplace, w, cx);
                self.find_hit_index = None;
                if cmd == Replace {
                    self.find_show_replace = true;
                }
                w.focus(&self.find_input.read(cx).focus_handle(cx), cx);
            }
            Previous | Next => self.jump_to_find_hit(if cmd == Previous { -1 } else { 1 }, cx),
            Split => self.after_save(w, cx, |s, w, cx| {
                s.toggle_split_editor(cx);
                s.focus_editor(w, cx);
            }),
            Export => self.after_save(w, cx, Self::open_export),
            Sync => self.open_sync(w, cx),
            Backups => self.after_save(w, cx, Self::open_backups),
            MarkdownFolder => self.after_save(w, cx, Self::open_markdown_folder),
            Recent => self.after_save(w, cx, Self::open_recent),
            InsertNoteLink => self.after_save(w, cx, Self::start_note_link),
            NoteRelations => self.after_save(w, cx, Self::open_note_relations),
            FileLinks => self.after_save(w, cx, Self::open_file_links),
            AssetCenter => self.after_save(w, cx, Self::open_asset_center),
            Dashboard => self.show_pane(Pane::Dashboard, true, w, cx),
            Outline | Elements | Annotations => {
                self.show_pane(Pane::Dashboard, false, w, cx);
                self.dashboard.reveal(match cmd {
                    Outline => SidebarSection::Outline,
                    Elements => SidebarSection::Elements,
                    _ => SidebarSection::Annotations,
                });
            }
            Prefs => self.open_preferences_dialog(w, cx),
            Shortcuts => {
                self.prefs_tab = PrefsTab::Shortcuts;
                self.open_preferences_dialog(w, cx);
            }
            Hide => self.toggle_hide_interface(w, cx),
            Close => self.close_window(w, cx),
            Theme => {
                self.prefs.theme = if self.prefs.theme == ThemeMode::Dark {
                    ThemeMode::Light
                } else {
                    ThemeMode::Dark
                };
                self.apply_preferences_to_ui(true, cx);
                self.status_banner = if self.dark_theme {
                    self.ui.text("Switched to Dark theme", "已切换至深色主题")
                } else {
                    self.ui.text("Switched to Light theme", "已切换至浅色主题")
                }
                .into();
            }
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests;
