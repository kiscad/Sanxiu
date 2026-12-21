//! One explicit handoff at a time. Presentation settings and the active
//! caret are independently selectable both when sending and when receiving.
use super::*;
use gpui_kit::Div;
use protocol::appearance::{Entry, Fields, Position, Record, Request, Response};

#[derive(Default)]
pub(super) struct Picker {
    selected: Fields,
    recent: Vec<Entry>,
}
#[derive(Clone, Copy)]
pub(super) enum Edit {
    Theme,
    Typography,
    Position,
    Send,
    Receive,
    Apply(usize),
    Clear,
}
impl Panel {
    pub(crate) fn clear_preference_selection(&mut self) {
        self.appearance = Default::default();
    }
}

impl WriterWorkspace {
    pub(super) fn finish_preferences(&mut self, reply: Response) {
        self.sync.clear_preference_selection();
        self.sync.message = match reply {
            Response::Sent(code) => format!(
                "{} · {code}",
                self.ui.text(
                    "Sent · compare this code on the other device",
                    "已发送 · 请在另一台设备核对短码"
                )
            ),
            Response::Recent(rows) => {
                let msg = if rows.is_empty() {
                    self.ui.text("No preference records", "暂无偏好记录")
                } else {
                    self.ui.text(
                        "Choose fields and confirm a matching code",
                        "请勾选接收项，核对短码后确认应用",
                    )
                };
                self.sync.appearance.recent = rows;
                msg.into()
            }
        };
    }

    fn capture_preference_record(&self, fields: Fields, cx: &Context<Self>) -> Result<Record> {
        let position = if fields.resume {
            let session = self.target_editor_session(self.active_editor_pane).read(cx);
            let row = self.repo.sheet_summary(&session.snapshot.id).map_err(err)?;
            Some(Position::capture(
                &session.snapshot,
                row.created_at,
                session.selection.head.0,
            ))
        } else {
            None
        };
        Record::capture(&self.prefs, fields, position, now_secs())
    }

    fn resolve_position(&self, position: &Position) -> Result<SheetId> {
        let unavailable =
            "Note missing or changed. Sync notes first · 目标笔记缺失或内容已变化，请先同步笔记";
        let mut ids = self
            .repo
            .list_all_sheet_summaries()
            .map_err(err)?
            .into_iter()
            .filter(|row| position.identifies(&row.id.0, row.created_at));
        let target = ids.next().ok_or(unavailable)?;
        if ids.next().is_some()
            || !position.matches(&self.store.load_sheet(&target.id).map_err(err)?)
        {
            return Err(unavailable.into());
        }
        Ok(target.id)
    }
    fn accept_preference_record(
        &mut self,
        record: &Record,
        fields: Fields,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let fields = intersection(fields, record.fields());
        if fields == Fields::default()
            || self.store.is_read_only()
            || self.has_child(cx)
            || !self.saved(cx)
        {
            return Err(
                "Finish edits and choose matching fields · 请完成编辑并选择可接收的项目".into(),
            );
        }
        let position = record
            .resume
            .as_ref()
            .filter(|_| fields.resume)
            .map(|pos| self.resolve_position(pos).map(|id| (id, pos)))
            .transpose()?;
        let mut next = self.prefs.clone();
        let fallback = record.update(&mut next, fields);
        if next != self.prefs {
            next.save_to_vault(&self.data_root).map_err(err)?;
            self.prefs = next;
            self.apply_preferences_to_ui(false, cx);
        }
        if let Some((id, pos)) = position {
            self.open_sheet(id.clone(), cx);
            if self.active_sheet_id.as_ref() != Some(&id)
                || !pos.matches(&self.editor_session.read(cx).snapshot)
            {
                return Err("Cannot restore position · 无法恢复位置".into());
            }
            self.editor_session.update(cx, |session, cx| {
                session.set_selection(Selection::caret(ByteOffset(pos.byte)));
                cx.notify();
            });
            self.remember_anchor(cx);
            self.save_state(cx);
        }
        self.sync.clear_preference_selection();
        self.sync.message = if fallback {
            self.ui.text(
                "Applied with local font defaults",
                "已应用，缺少的字体已回退到本机默认字体",
            )
        } else {
            self.ui
                .text("Selected preferences applied", "已应用选中的偏好")
        }
        .into();
        self.sync.warning = false;
        Ok(())
    }

    pub(super) fn preference_action(&mut self, edit: Edit, w: &mut Window, cx: &mut Context<Self>) {
        if self.sync.inputs(cx) != self.sync.settings
            || self.sync.settings.base().is_none()
            || self.sync.review.is_some()
            || (self.sync.settings.ssh && self.sync.settings.endpoint.trim().starts_with("age+"))
            || self.store.is_read_only()
        {
            return;
        }
        let p = &mut self.sync.appearance;
        let fields = p.selected;
        match edit {
            Edit::Theme => p.selected.theme = !fields.theme,
            Edit::Typography => p.selected.typeface = !fields.typeface,
            Edit::Position => p.selected.resume = !fields.resume,
            Edit::Clear => self.sync.reset(),
            Edit::Receive => self.start_job(Job::Preferences(Request::List), false, w, cx),
            Edit::Send => {
                if fields == Fields::default() || self.has_child(cx) || !self.saved(cx) {
                    return;
                }
                match self.capture_preference_record(fields, cx) {
                    Ok(r) => self.start_job(Job::Preferences(Request::Send(r)), false, w, cx),
                    Err(e) => self.sync_error(e, cx),
                }
            }
            Edit::Apply(index) => {
                let Some(record) = p.recent.get(index).map(|e| e.record.clone()) else {
                    return;
                };
                let current =
                    Settings::path(&self.data_root).and_then(|path| Settings::load(&path));
                if !current.is_ok_and(|cfg| cfg == self.sync.settings) {
                    self.sync_error("Sync settings changed · 同步设置已改变".into(), cx);
                    return;
                }
                if let Err(e) = self.accept_preference_record(&record, fields, cx) {
                    self.sync.message = e;
                    self.sync.warning = true;
                }
            }
        }
        cx.notify();
    }

    pub(super) fn preference_handoff(&self, cx: &Context<Self>) -> Div {
        let t = |en, zh| self.ui.text(en, zh);
        let mut panel = div()
            .flex()
            .flex_col()
            .gap(px(7.))
            .text_xs()
            .child(t("Selected preferences · manual only", "偏好交接 · 仅手动"));
        if self.sync.settings.ssh && self.sync.settings.endpoint.trim().starts_with("age+") {
            return panel.child(t(
                "Not available with encrypted repositories",
                "加密仓库暂不支持偏好交接",
            ));
        }
        let p = &self.sync.appearance;
        let f = p.selected;
        let control = |id, label, edit, active| {
            self.sync_button(id, label, Action::Preferences(edit), active, cx)
        };
        let mut row = div()
            .flex()
            .flex_wrap()
            .gap(px(6.))
            .child(control(
                "prefs-theme",
                t("Theme", "主题"),
                Edit::Theme,
                f.theme,
            ))
            .child(control(
                "prefs-type",
                t("Typography", "排版"),
                Edit::Typography,
                f.typeface,
            ))
            .child(control(
                "prefs-resume",
                t("Current caret", "当前续写位置"),
                Edit::Position,
                f.resume,
            ));
        if p.recent.is_empty() {
            if f != Fields::default() {
                row = row.child(control(
                    "prefs-send",
                    t("Send selected", "发送已选项"),
                    Edit::Send,
                    false,
                ));
            }
            row = row.child(control(
                "prefs-receive",
                t("List recent", "查看近期记录"),
                Edit::Receive,
                false,
            ));
            panel = panel.child(t(
                "Off by default. Sent records stay on the server. Font files and note text are excluded.",
                "默认关闭，发送的记录会保留在仓库中。不传字体文件和笔记正文。",
            ));
        } else {
            panel = panel.child(t(
                "Compare codes before applying. Times are hints only. Missing fonts use local defaults.",
                "请先核对短码，时间仅供参考。缺少的字体将使用本机默认字体。",
            ));
        }
        if f != Fields::default() || !p.recent.is_empty() {
            row = row.child(control(
                "prefs-clear",
                t("Clear", "清除选择"),
                Edit::Clear,
                false,
            ));
        }
        panel = panel.child(row);
        for (i, e) in p.recent.iter().enumerate() {
            let has = e.record.fields();
            let mut labels = Vec::new();
            if has.theme {
                labels.push(t("Theme", "主题"));
            }
            if has.typeface {
                labels.push(t("Typography", "排版"));
            }
            if has.resume {
                labels.push(t("Caret", "续写位置"));
            }
            let mut line = div()
                .flex()
                .gap(px(8.))
                .items_center()
                .child(div().flex_1().child(format!(
                    "{} · {} · {}",
                    history::timestamp(e.record.when),
                    e.code,
                    labels.join(" / ")
                )));
            if intersection(f, has) != Fields::default() {
                line = line.child(self.sync_button(
                    format!("prefs-apply-{i}"),
                    t("Apply selected", "应用所选项"),
                    Action::Preferences(Edit::Apply(i)),
                    false,
                    cx,
                ));
            }
            panel = panel.child(line);
        }
        panel
    }
}
fn intersection(a: Fields, b: Fields) -> Fields {
    Fields {
        theme: a.theme && b.theme,
        typeface: a.typeface && b.typeface,
        resume: a.resume && b.resume,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::TestAppContext;

    #[gpui_kit::test]
    fn receive_requires_selection_checks_content_and_never_changes_note_digest(
        cx: &mut TestAppContext,
    ) {
        if std::env::var_os("SANXIU_TEST_PREF_CHILD").is_none() {
            let root = tempfile::tempdir().unwrap();
            let run=std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact","sync::appearance::tests::receive_requires_selection_checks_content_and_never_changes_note_digest","--test-threads=1"])
                .env("SANXIU_TEST_PREF_CHILD","1")
                .env("HOME",root.path()).env("XDG_CONFIG_HOME",root.path().join("config"))
                .env("XDG_DATA_HOME",root.path().join("data")).env("XDG_CACHE_HOME",root.path().join("cache"))
                .env("XDG_STATE_HOME",root.path().join("state")).env_remove("WRITER_DATA_DIR").output().unwrap();
            assert!(
                run.status.success() && String::from_utf8_lossy(&run.stdout).contains("1 passed"),
                "{run:?}"
            );
            return;
        }
        let (ws, v, _root) = crate::tests::interaction::setup(cx);
        v.update(|w, app| {
            ws.update(app, |s, cx| {
                let mut settings = Settings {
                    ssh: true,
                    endpoint: "fixture:/tmp/test-only".into(),
                    channel: "testing".into(),
                    disable_on_return: true,
                    ..Default::default()
                };
                let digest = writer_store::drive::VaultBundle::logical_digest(&s.store).unwrap();
                settings.bases.insert(
                    settings.key(),
                    protocol::Base {
                        revision: "1".repeat(32),
                        source: None,
                        digest: digest.clone(),
                        when: 123,
                    },
                );
                settings
                    .save(&Settings::path(&s.data_root).unwrap())
                    .unwrap();
                s.sync.settings = settings;
                s.sync.restore_inputs(w, cx);
                s.open_sync(w, cx);
                assert_eq!(s.sync.appearance.selected, Fields::default());
                let id = SheetId("gamma".into());
                let note = s.store.load_sheet(&id).unwrap();
                let created = s.repo.sheet_summary(&id).unwrap().created_at;
                let selection = Fields {
                    theme: true,
                    resume: true,
                    ..Default::default()
                };
                let prefs = WriterPreferences {
                    theme: ThemeMode::Dark,
                    high_contrast: true,
                    font_size_px: 24.,
                    ..Default::default()
                };
                let supplied = Record::capture(
                    &prefs,
                    selection,
                    Some(Position::capture(&note, created, 2)),
                    99,
                )
                .unwrap();
                let stale = Record::capture(
                    &prefs,
                    selection,
                    Some(Position::capture(&note, created + 1, 2)),
                    100,
                )
                .unwrap();
                s.finish_preferences(Response::Recent(vec![
                    Entry {
                        code: "000000000000".into(),
                        record: stale,
                    },
                    Entry {
                        code: "111111111111".into(),
                        record: supplied,
                    },
                ]));
                let prev = s.prefs.clone();
                let old_id = s.active_sheet_id.clone();
                s.sync_action(Action::Preferences(Edit::Apply(1)), w, cx);
                assert_eq!(s.prefs, prev);
                for edit in [Edit::Theme, Edit::Position, Edit::Apply(0)] {
                    s.sync_action(Action::Preferences(edit), w, cx);
                }
                assert_eq!(s.prefs, prev);
                assert_eq!(s.active_sheet_id, old_id);
                s.sync_action(Action::Preferences(Edit::Apply(1)), w, cx);
                assert_eq!(s.prefs.theme, ThemeMode::Dark);
                assert!(s.ui.contrast);
                assert_eq!(s.prefs.font_size_px, prev.font_size_px);
                assert_eq!(s.editor_session.read(cx).selection.head.0, 2);
                assert_eq!(s.active_sheet_id.as_ref(), Some(&id));
                assert_eq!(s.sync.appearance.selected, Fields::default());
                assert_eq!(
                    WriterPreferences::try_load_from_vault(&s.data_root).unwrap(),
                    s.prefs
                );
                assert_eq!(
                    writer_store::drive::VaultBundle::logical_digest(&s.store).unwrap(),
                    digest
                );
            })
        });
        v.run_until_parked();
        v.update(|w, app| {
            ws.update(app, |s, cx| {
                s.sync_action(Action::Preferences(Edit::Typography), w, cx)
            })
        });
        v.simulate_keystrokes("escape");
        v.run_until_parked();
        v.update(|_, app| {
            let s = ws.read(app);
            assert_eq!(s.overlay, OverlayMode::None);
            assert_eq!(s.sync.appearance.selected, Fields::default());
        });
    }
}
