//! Open no writer until the user resolves competing vaults. An explicit CLI
//! target is handled separately. Inspect old libraries via read-only connections.
use super::*;

struct Candidate {
    path: PathBuf,
    details: String,
}

pub(super) struct Startup {
    choices: Vec<Candidate>,
    error: String,
    focus: FocusHandle,
    workspace: Option<Entity<WriterWorkspace>>,
}

impl Startup {
    pub(super) fn new(paths: Vec<PathBuf>, w: &mut Window, cx: &mut Context<Self>) -> Self {
        let choices = paths
            .into_iter()
            .map(|path| {
                let db = path.join("library.sqlite");
                let count = if db.is_file() {
                    LibraryRepository::new(&db).inspect_sheet_count().ok()
                } else {
                    None
                };
                let minutes = std::fs::metadata(&db)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|m| m.elapsed().ok())
                    .map(|d| d.as_secs() / 60);
                let details = match (count, minutes) {
                    (Some(n), Some(age)) => {
                        format!("{n} sheets including Trash · modified {age} min ago")
                    }
                    _ => String::new(),
                };
                Candidate { path, details }
            })
            .collect();
        let mut s = Self {
            choices,
            error: String::new(),
            focus: cx.focus_handle(),
            workspace: None,
        };
        w.focus(&s.focus, cx);
        if s.choices.len() == 1 {
            s.choose(0, w, cx);
        }
        s
    }
    fn choose(&mut self, i: usize, w: &mut Window, cx: &mut Context<Self>) {
        let Some(candidate) = self.choices.get(i) else {
            return;
        };
        let path = candidate.path.clone();
        let open = || -> Result<_, String> {
            let store = Arc::new(WriterStore::open(&path).map_err(|e| e.to_string())?);
            let repo = LibraryRepository::new(store.db_path());
            repo.list_groups().map_err(|e| e.to_string())?;
            let backups = BackupManager::for_vault(path.join("backups"), store.is_read_only())
                .map_err(|e| e.to_string())?;
            if self.choices.len() > 1 {
                save_active_vault_dir(&path).map_err(|e| e.to_string())?;
            }
            Ok((store, repo, backups))
        };
        match open() {
            Ok((store, repo, backups)) => {
                self.workspace =
                    Some(cx.new(|cx| WriterWorkspace::new(store, repo, backups, path, w, cx)));
            }
            Err(e) => self.error = format!("Could not open library · {e}"),
        }
        cx.notify();
    }
}
impl Render for Startup {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(ws) = &self.workspace {
            return ws.clone().into_any_element();
        }
        let theme = WriterTheme::for_mode(false);
        let mut panel = div()
            .w(px(490.))
            .max_w_full()
            .flex()
            .flex_col()
            .gap(px(12.))
            .p(px(22.))
            .rounded(px(12.))
            .bg(theme.bg_popover)
            .shadow_lg()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(9.))
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .child(brand::logo(36., window, cx))
                    .child(brand::BILINGUAL_NAME),
            )
            .child(if self.choices.len() > 1 {
                "Choose your library · 选择文库"
            } else {
                "Open library · 打开文库"
            })
            .child(
                div()
                    .text_sm()
                    .child("Choose a location to open. The other files will stay in place."),
            );
        for (i, entry) in self.choices.iter().enumerate() {
            panel = panel.child(
                div()
                    .id(("vault", i))
                    .role(gpui_kit::Role::Button)
                    .aria_label(entry.path.display().to_string())
                    .cursor_pointer()
                    .p(px(10.))
                    .rounded(px(7.))
                    .bg(theme.inactive_sheet_bg)
                    .text_sm()
                    .child(format!(
                        "{}   {}\n{}",
                        i + 1,
                        entry.path.display(),
                        entry.details
                    ))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |s, _, w, cx| s.choose(i, w, cx)),
                    ),
            );
        }
        div()
            .id("choose-vault")
            .track_focus(&self.focus)
            .size_full()
            .bg(theme.bg_library)
            .text_color(theme.fg_primary)
            .flex()
            .items_center()
            .justify_center()
            .on_key_down(cx.listener(
                |s, ev: &KeyDownEvent, w, cx| match ev.keystroke.key.as_str() {
                    "1" => s.choose(0, w, cx),
                    "2" => s.choose(1, w, cx),
                    "escape" => w.remove_window(),
                    _ => {}
                },
            ))
            .child(
                panel.child(self.error.clone()).child(
                    div()
                        .id("cancel-vault")
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, |_, w, _| w.remove_window())
                        .child("Cancel · Esc"),
                ),
            )
            .into_any_element()
    }
}
