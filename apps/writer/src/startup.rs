//! Open no writer until the user resolves competing vaults. An explicit CLI
//! target is handled separately. Inspect old libraries via read-only connections.
use super::*;
use writer_store::{backup::OpenBackup, schema::StoreError};

#[derive(Default)]
struct Opening(bool);
impl gpui_kit::Global for Opening {}

/// One window owns a vault at a time. Re-read the active vault after the
/// previous window closed, since the user may have switched libraries.
pub(super) fn reopen(cx: &mut gpui_kit::App) {
    open_or_activate(cx, || {
        writer_store::preferences::ambiguous_vaults()
            .map_or_else(|| vec![data_dir()], |(a, b)| vec![a, b])
    })
}

pub(crate) fn opening(cx: &mut gpui_kit::App) -> bool {
    cx.default_global::<Opening>().0
}

pub(crate) fn open_or_activate(cx: &mut gpui_kit::App, vaults: impl FnOnce() -> Vec<PathBuf>) {
    if let Some(window) = cx.windows().first() {
        let _ = window.update(cx, |_, w, cx| {
            cx.activate(true);
            w.activate_window();
        });
        return;
    }
    if cx.default_global::<Opening>().0 {
        return;
    }
    cx.global_mut::<Opening>().0 = true;
    let paths = vaults();
    let bounds = Bounds::centered(None, size(px(1360.), px(840.)), cx);
    let options = WindowOptions {
        app_id: Some(brand::app_id().into()),
        icon: Some(brand::window_icon()),
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        ..Default::default()
    };
    let opened = gpui_kit::open_window(options, cx, move |window, cx| {
        window.set_window_title(brand::window_name(true));
        cx.new(|cx| startup::Startup::new(paths, window, cx))
    });
    cx.spawn(async move |cx| {
        let result = opened.await;
        cx.update(|cx| cx.global_mut::<Opening>().0 = false);
        if let Err(error) = result {
            tracing::error!("could not open the workspace: {error}");
        }
    })
    .detach();
}

struct Candidate {
    path: PathBuf,
    details: String,
    shared: bool,
}

pub(super) struct Startup {
    choices: Vec<Candidate>,
    error: String,
    busy: bool,
    focus: FocusHandle,
    workspace: Option<Entity<WriterWorkspace>>,
    preview: Option<Preview>,
}

impl Startup {
    pub(super) fn new(paths: Vec<PathBuf>, w: &mut Window, cx: &mut Context<Self>) -> Self {
        let choices = paths
            .into_iter()
            .map(|path| {
                let db = path.join("library.sqlite");
                let shared = writer_store::profile::needs_confirmation(&path);
                // Even a read-only SQLite connection can create WAL sidecars.
                // Leave every snapshot untouched until OpenBackup verifies it.
                let count = if !shared
                    && db.symlink_metadata().is_ok_and(|m| m.is_file())
                    && writer_store::backup::reject_snapshot_as_vault(&path).is_ok()
                {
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
                        format!("{n} notes including Trash · modified {age} min ago")
                    }
                    _ => String::new(),
                };
                Candidate {
                    path,
                    details,
                    shared,
                }
            })
            .collect();
        let mut s = Self {
            choices,
            error: String::new(),
            busy: false,
            focus: cx.focus_handle(),
            workspace: None,
            preview: None,
        };
        w.focus(&s.focus, cx);
        if s.choices.len() == 1 && !s.choices[0].shared {
            s.choose(0, w, cx);
        }
        s
    }
    fn navigate(&mut self, offset: isize, cx: &mut Context<Self>) {
        if let Some(p) = &mut self.preview {
            p.select(p.selected.saturating_add_signed(offset));
            cx.notify();
        }
    }

    fn choose(&mut self, i: usize, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(candidate) = self.choices.get(i) else {
            return;
        };
        let path = candidate.path.clone();
        let selected = self.preview.take().map_or(0, |p| p.selected);
        let store = match WriterStore::open_exclusive(&path) {
            Ok(store) => Arc::new(store),
            Err(StoreError::BackupSnapshot) => {
                self.busy = true;
                self.error = "Verifying backup… · 正在校验备份…".into();
                let job = cx.background_spawn(async move {
                    let backup = OpenBackup::open(&path)?;
                    let db = backup.path().join("library.sqlite");
                    Ok::<_, StoreError>(Preview::open(i, db, selected, Some(Arc::new(backup))))
                });
                cx.spawn(async move |this, cx| {
                    let result = job.await;
                    let _ = this.update(cx, |s, cx| {
                        s.busy = false;
                        match result {
                            Ok(p) => {
                                s.error.clear();
                                s.preview = Some(p);
                            }
                            Err(e) => {
                                s.error = format!("Backup verification failed · 备份校验失败 · {e}")
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
                w.set_window_title("Sanxiu · Read only · 备份只读预览");
                w.focus(&self.focus, cx);
                cx.notify();
                return;
            }
            Err(StoreError::VaultBusy) => {
                self.preview = Some(Preview::open(
                    i,
                    path.join("library.sqlite"),
                    selected,
                    None,
                ));
                w.set_window_title("Sanxiu · Read only · 已打开文库的只读预览");
                w.focus(&self.focus, cx);
                cx.notify();
                return;
            }
            Err(e) => {
                self.error = format!("Could not open library · {e}");
                cx.notify();
                return;
            }
        };
        let open = || -> Result<_, String> {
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
                w.set_window_title(brand::window_name(true));
                self.workspace =
                    Some(cx.new(|cx| WriterWorkspace::new(store, repo, backups, path, w, cx)));
            }
            Err(e) => self.error = format!("Could not open library · {e}"),
        }
        cx.notify();
    }

    fn restore_backup(&mut self, cx: &mut Context<Self>) {
        let Some(backup) = self.preview.as_ref().and_then(|p| p.backup.clone()) else {
            return;
        };
        if self.busy {
            return;
        }
        let source = backup.path();
        let parent = source.ancestors().nth(3).unwrap_or(&source);
        let picked = cx.prompt_for_new_path(parent, Some("Sanxiu-Recovered"));
        self.busy = true;
        self.error = "Restoring… · 正在恢复…".into();
        let job = cx.background_spawn(async move {
            match picked.await {
                Ok(Ok(Some(path))) => match backup.restore_to_new(&path) {
                    Ok(()) => format!("Restored · 已恢复到 {}", path.display()),
                    Err(e) => format!("Restore failed · 恢复失败 · {e}"),
                },
                Ok(Ok(None)) => String::new(),
                _ => "Cannot select a destination · 无法选择目标位置".into(),
            }
        });
        cx.spawn(async move |this, cx| {
            let message = job.await;
            let _ = this.update(cx, |s, cx| {
                s.busy = false;
                s.error = message;
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
impl Render for Startup {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(ws) = &self.workspace {
            return ws.clone().into_any_element();
        }
        let theme = WriterTheme::for_mode(false);
        if let Some(preview) = &self.preview {
            let i = preview.candidate;
            return div()
                .id("busy-preview")
                .track_focus(&self.focus)
                .on_action(|_: &mac::RequestQuit, w, cx| {
                    w.remove_window();
                    cx.quit();
                })
                .on_action(|action: &mac::Invoke, w, _| {
                    if action.0 == Cmd::Close {
                        w.remove_window();
                    }
                })
                .size_full()
                .flex()
                .flex_col()
                .p(px(18.))
                .gap(px(12.))
                .bg(theme.bg_library)
                .text_color(theme.fg_primary)
                .child(if preview.backup.is_some() {
                    "Read-only backup · 备份只读，请恢复到新目录后再编辑。"
                } else {
                    "Read only · 此文库已在其他窗口打开。这里只显示已保存的内容。"
                })
                .when(!self.error.is_empty(), |el| el.child(self.error.clone()))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(15.))
                        .child(
                            div()
                                .id("prev")
                                .cursor_pointer()
                                .child("← Previous · 上一篇")
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|s, _, _, cx| s.navigate(-1, cx)),
                                ),
                        )
                        .child(
                            div()
                                .id("next")
                                .cursor_pointer()
                                .child("Next · 下一篇 →")
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|s, _, _, cx| s.navigate(1, cx)),
                                ),
                        )
                        .when(preview.backup.is_some() && !self.busy, |row| {
                            row.child(
                                div()
                                    .id("restore-backup")
                                    .cursor_pointer()
                                    .child("R · Restore to new folder… · 恢复到新目录…")
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|s, _, _, cx| s.restore_backup(cx)),
                                    ),
                            )
                        })
                        .when(preview.backup.is_none(), |row| {
                            row.child(
                                div()
                                    .id("retry")
                                    .cursor_pointer()
                                    .child("Enter · 重新打开")
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |s, _, w, cx| s.choose(i, w, cx)),
                                    ),
                            )
                        })
                        .child(
                            div()
                                .id("close")
                                .cursor_pointer()
                                .child("Esc · 关闭预览")
                                .on_mouse_down(MouseButton::Left, |_, w, _| w.remove_window()),
                        ),
                )
                .child(format!(
                    "{} / {}   {}",
                    (preview.selected + 1).min(preview.notes.len()),
                    preview.notes.len(),
                    preview.title
                ))
                .child(
                    div()
                        .id(("preview-body", preview.selected))
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .bg(theme.bg_popover)
                        .p(px(14.))
                        .child(preview.body.clone()),
                )
                .on_key_down(cx.listener(move |s, ev: &KeyDownEvent, w, cx| {
                    match ev.keystroke.key.as_str() {
                        "left" => s.navigate(-1, cx),
                        "right" => s.navigate(1, cx),
                        "r" => s.restore_backup(cx),
                        "enter" if s.preview.as_ref().is_some_and(|p| p.backup.is_none()) => {
                            s.choose(i, w, cx)
                        }
                        "escape" => w.remove_window(),
                        _ if keys::command(ev, cx) == Some(Cmd::Close) => w.remove_window(),
                        _ => {}
                    }
                }))
                .into_any_element();
        }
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
                    .child(brand::window_name(true)),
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
                        if entry.shared {
                            "Other users may have access. Select to continue.\n目录可能对其他用户开放，选择后继续。"
                        } else {
                            &entry.details
                        }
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
            .on_action(|_: &mac::RequestQuit, w, cx| {
                w.remove_window();
                cx.quit();
            })
            .on_action(|action: &mac::Invoke, w, _| {
                if action.0 == Cmd::Close {
                    w.remove_window();
                }
            })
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
                    _ if keys::command(ev, cx) == Some(Cmd::Close) => w.remove_window(),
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

// No editing workspace, sync timer, saved layout or writable SQLite connection
// is constructed for a duplicate launch or a backup. Only a duplicate
// launch can retry opening a writer, which acquires a new lease first.
struct Preview {
    candidate: usize,
    backup: Option<Arc<OpenBackup>>,
    db: PathBuf,
    notes: Vec<SheetId>,
    selected: usize,
    title: String,
    body: String,
}

impl Preview {
    fn open(
        candidate: usize,
        db: PathBuf,
        selected: usize,
        backup: Option<Arc<OpenBackup>>,
    ) -> Self {
        let mut preview = Self {
            candidate,
            backup,
            db,
            notes: Vec::new(),
            selected: 0,
            title: String::new(),
            body: String::new(),
        };
        match writer_store::documents::preview_ids(&preview.db) {
            Ok(notes) => {
                preview.notes = notes;
                preview.select(selected);
            }
            Err(e) => preview.body = format!("Preview unavailable · 预览暂不可用，请重试 · {e}"),
        }
        preview
    }

    fn select(&mut self, index: usize) {
        self.selected = index.min(self.notes.len().saturating_sub(1));
        if let Some(id) = self.notes.get(self.selected) {
            let result = if let Some(backup) = &self.backup {
                writer_store::documents::preview_backup(backup, id)
            } else {
                writer_store::documents::read_document(&self.db, id)
                    .map(|doc| (doc.title, doc.markdown))
            };
            (self.title, self.body) = result
                .unwrap_or_else(|e| (String::new(), format!("Cannot read note · 无法预览 · {e}")));
        } else if self.body.is_empty() {
            self.body = "No saved notes · 暂无已保存的笔记".into();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::TestAppContext;

    #[test]
    fn legacy_backup_previews_use_the_current_final_copy_without_upgrading() {
        let tmp = tempfile::tempdir().unwrap();
        let store = WriterStore::open(tmp.path().join("vault")).unwrap();
        let id = SheetId("legacy".into());
        let source = "# [Example](https://host/a_b) ++private_data++\n_正文 ||private_data||_";
        store
            .create_sheet(
                SheetSnapshot::new(id.clone(), GroupId("inbox".into()), source),
                1,
            )
            .unwrap();
        let backups = BackupManager::new(tmp.path().join("backups")).unwrap();
        let conn = rusqlite::Connection::open(store.db_path()).unwrap();
        conn.execute(
            "UPDATE note_documents SET format_version=2,markdown=?1",
            [source],
        )
        .unwrap();
        conn.execute("UPDATE sheet_index SET title=?1", [source])
            .unwrap();
        for schema in [2, 1] {
            if schema == 1 {
                conn.execute_batch(
                    "DROP TRIGGER remove_trashed_note_document;
                     DROP TABLE note_documents;
                     DROP TABLE sheet_index;
                     UPDATE schema_meta SET value='1' WHERE key='schema_version';",
                )
                .unwrap();
            }
            let manifest = backups.create_backup(&store, 1, true).unwrap();
            let path = tmp.path().join("backups").join(&manifest.id);
            let db = path.join("library.sqlite");
            assert!(writer_store::documents::read_document(&db, &id).is_err());
            let backup = OpenBackup::open(&path).unwrap();
            let preview = Preview::open(0, db, 0, Some(Arc::new(backup)));
            assert_eq!(preview.body, "# [Example](https://host/a_b) \n_正文 _");
            assert_eq!(preview.title, "[Example](https://host/a_b)");
            assert_eq!(backups.verify_backup(&manifest.id).unwrap(), manifest);
        }
    }

    #[gpui_kit::test]
    fn backup_launch_only_previews_and_can_restore_to_a_fresh_folder(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let tmp = tempfile::tempdir().unwrap();
        let vault = tmp.path().join("vault");
        let store = WriterStore::open(&vault).unwrap();
        let id = SheetId("preview".into());
        store
            .create_sheet(
                SheetSnapshot::new(id.clone(), GroupId("inbox".into()), "只读备份"),
                1,
            )
            .unwrap();
        let backups = BackupManager::new(vault.join("backups")).unwrap();
        let manifest = backups.create_backup(&store, 1, false).unwrap();
        let source = vault.join("backups").join(&manifest.id);
        let (startup, v) = cx.add_window_view(|w, cx| Startup::new(vec![source.clone()], w, cx));
        v.run_until_parked();
        v.update(|_, cx| {
            let view = startup.read(cx);
            assert!(view.workspace.is_none());
            assert!(view.choices[0].details.is_empty());
            let preview = view
                .preview
                .as_ref()
                .unwrap_or_else(|| panic!("{}", view.error));
            assert!(preview.backup.is_some());
            assert!(preview.body.contains("只读备份"), "{}", preview.body);
        });
        backups.create_backup(&store, 2, false).unwrap();
        assert!(source.is_dir());
        v.simulate_keystrokes("enter r");
        v.simulate_new_path_selection(|_| Some(vault.clone()));
        v.run_until_parked();
        v.update(|_, cx| assert!(startup.read(cx).error.contains("恢复失败")));
        let restored = tmp.path().join("new");
        v.simulate_keystrokes("r");
        v.simulate_new_path_selection(|_| Some(restored.clone()));
        v.run_until_parked();
        v.update(|_, cx| {
            let view = startup.read(cx);
            assert!(view.workspace.is_none());
            assert!(view.error.contains("已恢复到"), "{}", view.error);
        });
        let fresh = WriterStore::open_exclusive(&restored).unwrap();
        assert_eq!(fresh.load_sheet(&id).unwrap().text_string(), "只读备份");
        assert_ne!(
            writer_store::drive::VaultBundle::local_id(&restored).unwrap(),
            writer_store::drive::VaultBundle::local_id(&vault).unwrap(),
        );
        assert_eq!(backups.verify_backup(&manifest.id).unwrap(), manifest);
    }
}
