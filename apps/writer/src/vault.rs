//! Vault lifecycle and effective preferences. A switch replaces the whole set of
//! UI entities, so prior filters, mounts and input handlers cannot follow along.
use super::*;

fn configure_view(v: &mut EditorView, p: &WriterPreferences, prev: Option<&WriterPreferences>) {
    v.dark_theme = p.theme == ThemeMode::Dark;
    v.high_contrast = p.high_contrast;
    v.font_size_px = p.font_size_px;
    v.line_height = p.line_height;
    v.editor_width_px = p.editor_width_px;
    v.font_latin = Some(p.font_latin.clone());
    v.font_cjk = Some(p.font_cjk.clone());
    v.font_code = Some(p.font_code.clone());
    v.code_ligatures = p.code_ligatures;
    if prev.is_none_or(|old| old.continuous_mode != p.continuous_mode) {
        v.continuous_mode = p.continuous_mode;
    }
    v.show_math_image_preview = p.show_math_image_preview;
}

impl WriterWorkspace {
    pub(super) fn apply_to_secondary(&mut self, cx: &mut Context<Self>) {
        if let Some(v) = &self.secondary_view {
            v.update(cx, |v, cx| {
                v.hide_chrome = self.hidden_restore_stack.is_some();
                v.chinese = self.ui.chinese;
                configure_view(v, &self.prefs, None);
                cx.notify();
            });
        }
        self.apply_input_preferences(cx);
    }
    fn apply_input_preferences(&self, cx: &mut Context<Self>) {
        for sess in std::iter::once(&self.editor_session).chain(&self.secondary_session) {
            sess.update(cx, |s, _| {
                s.set_input_preferences(
                    self.prefs.tab_width as usize,
                    self.prefs.smart_list_continuation,
                    self.prefs.auto_pair_brackets,
                );
                s.read_only = self.store.is_read_only()
                    || (sess == &self.editor_session && self.active_sheet_id.is_none());
            });
        }
    }
    pub(super) fn apply_preferences_to_ui(&mut self, persist: bool, cx: &mut Context<Self>) {
        self.prefs = self.prefs.clone().clamped();
        let old = self.applied_prefs.as_ref();
        if persist {
            let result = if self.store.is_read_only() {
                Err(std::io::Error::other("Read-only vault"))
            } else {
                self.prefs.save_to_vault(&self.data_root)
            };
            if let Err(err) = result {
                self.prefs_notice = format!("Failed to save preferences · {err}");
                self.status_banner = self.prefs_notice.clone();
                if let Some(prev) = old {
                    self.prefs = prev.clone();
                }
                cx.notify();
                return;
            }
            self.prefs_notice = self
                .ui
                .text("Saved in this vault", "已保存在当前文库")
                .into();
        }
        let p = &self.prefs;
        fonts::load(cx, [&p.font_latin, &p.font_cjk, &p.font_code]);
        self.ui.chinese = p.chinese.unwrap_or(self.ui.chinese);
        self.ui.contrast = p.high_contrast;
        self.dark_theme = p.theme == ThemeMode::Dark;
        if old.is_none_or(|before| before.default_export_format != p.default_export_format) {
            self.export_format = delivery::FORMATS
                .into_iter()
                .find(|format| format.preference_key() == p.default_export_format)
                .unwrap_or(ExportFormatKind::Markdown);
        }
        for v in std::iter::once(&self.editor_view).chain(&self.secondary_view) {
            v.update(cx, |v, cx| {
                configure_view(v, p, old);
                v.chinese = self.ui.chinese;
                cx.notify();
            });
        }
        self.apply_input_preferences(cx);
        let refresh = old.is_some_and(|prev| prev.continuous_mode != p.continuous_mode);
        self.applied_prefs = Some(p.clone());
        if refresh {
            self.sync_continuous_stream(cx);
        }
        cx.notify();
    }

    pub(super) fn open_preferences_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm_shared_vault = None;
        self.prefs_scroll.set_offset(Default::default());
        self.enter_overlay(OverlayMode::PreferencesDialog, window, cx);
        if self.prefs_tab == PrefsTab::Shortcuts {
            self.open_shortcut_settings(window, cx);
        }
        self.vault_path_input.update(cx, |v, cx| {
            v.set_value(self.data_root.display().to_string(), window, cx)
        });
        self.prefs_notice = WriterPreferences::try_load_from_vault(&self.data_root)
            .err()
            .map(|e| format!("Settings unavailable · {e}"))
            .unwrap_or_default();
        self.open_font_picker = None;
        cx.notify();
    }

    pub(super) fn switch_vault_directory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.vault_path_input.read(cx).value().trim().to_string();
        let path = match raw.strip_prefix("~/") {
            Some(rest) => std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default()
                .join(rest),
            None => PathBuf::from(&raw),
        };
        self.switch_to_path(path, window, cx);
    }

    pub(super) fn switch_to_path(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.saved(cx) || self.has_child(cx) || self.backup_busy || self.sync.busy() {
            self.prefs_notice =
                "Finish edits, backups and synchronization before switching vaults".into();
            cx.notify();
            return;
        }
        if path.is_absolute()
            && path
                .canonicalize()
                .is_ok_and(|p| self.data_root.canonicalize().is_ok_and(|root| p == root))
        {
            self.save_state(cx);
            self.prefs_notice = match save_active_vault_dir(&path) {
                Ok(()) => self
                    .ui
                    .text("This vault is already open", "当前文库已打开")
                    .to_owned(),
                Err(e) => format!("Failed to save default vault · {e}"),
            };
            cx.notify();
            return;
        }
        let confirmed = self.confirm_shared_vault.take();
        if path.is_absolute()
            && writer_store::profile::needs_confirmation(&path)
            && confirmed.as_ref() != Some(&path)
        {
            self.confirm_shared_vault = Some(path);
            self.prefs_notice = self
                .ui
                .text(
                    "Other users may access this directory. Select Use vault again to continue.",
                    "其他用户可能访问此目录。再次点击「使用此文库」继续。",
                )
                .into();
            cx.notify();
            return;
        }
        if !path.is_absolute() {
            self.prefs_notice = self
                .ui
                .text("Enter an absolute vault path", "请输入文库绝对路径")
                .into();
            cx.notify();
            return;
        }
        self.save_state(cx);
        self.finish_switch(path, window, cx);
    }

    pub(crate) fn open_destination(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prepare = || -> Result<_, String> {
            if !path.is_absolute() {
                return Err("Enter an absolute vault path".to_string());
            }
            writer_store::profile::create_private_dir(&path).map_err(|e| e.to_string())?;
            let path = path.canonicalize().map_err(|e| e.to_string())?;
            WriterPreferences::try_load_from_vault(&path).map_err(|e| e.to_string())?;
            let store = Arc::new(WriterStore::open_exclusive(&path).map_err(|e| e.to_string())?);
            let repo = LibraryRepository::new(store.db_path());
            let backups = BackupManager::for_vault(path.join("backups"), store.is_read_only())
                .map_err(|e| e.to_string())?;
            let saved = repo.load_workspace_state().map_err(|e| e.to_string())?;
            repo.list_groups().map_err(|e| e.to_string())?;
            if let Some(id) = saved.active_sheet_id
                && repo.sheet_summary(&id).is_ok()
            {
                store.load_sheet(&id).map_err(|e| e.to_string())?;
            }
            Ok((store, repo, backups, path))
        };
        let (store, repo, backups, path) = match prepare() {
            Ok(open) => open,
            Err(e) => {
                self.prefs_notice = format!("Failed to open vault · {e}");
                cx.notify();
                return;
            }
        };
        {
            self.save_state(cx);
        }
        if let Err(e) = save_active_vault_dir(&path) {
            self.prefs_notice = format!("Failed to save default vault · {e}");
            self.status_banner = self.prefs_notice.clone();
            cx.notify();
            return;
        }
        let generation = self.generation + 1;
        self.delivery.cancel();
        self.sidebar_sync_task = None;
        let in_preferences = self.overlay == OverlayMode::PreferencesDialog;
        let mut next = Self::new(store, repo, backups, path, window, cx);
        next.generation = generation;
        next.sync_continuous_stream(cx);
        if in_preferences {
            next.open_preferences_dialog(window, cx);
        }
        next.prefs_notice = "Active vault switched".into();
        next.status_banner = next.prefs_notice.clone();
        *self = next;
        self.trace_command(diagnostics::Action::Switch, cx);
        cx.notify();
    }
}
