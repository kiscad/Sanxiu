//! Key recording owns only the preferences overlay. Successful changes are
//! persisted before the installed map becomes visible to any editor.
use super::*;
use gpui_kit::{
    Div, Global, PathPromptOptions, Role, ScrollHandle, Stateful, component::input::InputEvent,
};
use writer_core::KeybindingRegistry;

pub(super) struct Location {
    path: PathBuf,
    problem: Option<String>,
}
impl Global for Location {}

pub(super) fn load(path: PathBuf, cx: &mut App) {
    let mac = cx.platform_info().is_mac();
    let mut problem = None;
    let map = match path.try_exists() {
        Ok(false) => KeybindingRegistry::for_platform(mac),
        Ok(true) => settings::read(&path, mac).unwrap_or_else(|e| {
            problem = Some(e);
            KeybindingRegistry::for_platform(mac)
        }),
        Err(e) => {
            problem = Some(e.to_string());
            KeybindingRegistry::for_platform(mac)
        }
    };
    cx.set_global(Location { path, problem });
    cx.set_global(keys::Keymap(map));
}

enum Transfer {
    Cancelled,
    Imported(KeybindingRegistry),
    Exported,
}

pub(crate) struct Panel {
    pub(super) query: Entity<InputState>,
    pub(super) recording: Option<Cmd>,
    pub(super) selected: usize,
    pub(super) pending: Option<KeybindingRegistry>,
    pub(super) notice: String,
    scroll: ScrollHandle,
    serial: u64,
}

impl Panel {
    pub(crate) fn new(w: &mut Window, cx: &mut Context<WriterWorkspace>) -> Self {
        let query = cx.new(|cx| InputState::new(w, cx));
        cx.subscribe(&query, |s, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                s.shortcuts.selected = 0;
                s.shortcuts.scroll.scroll_to_item(0);
                cx.notify();
            }
        })
        .detach();
        Self {
            query,
            recording: None,
            selected: 0,
            pending: None,
            notice: String::new(),
            scroll: ScrollHandle::new(),
            serial: 0,
        }
    }
    pub(crate) fn cancel(&mut self) {
        self.serial += 1;
        self.recording = None;
        self.pending = None;
        self.notice.clear();
    }
}

// Explain the attempted key in platform notation without changing the map.
// Full validation also runs on installation, including for imported maps.
fn recording_problem(cmd: Cmd, chord: &str, chinese: bool, cx: &App) -> Option<String> {
    let mac = cx.platform_info().is_mac();
    let key = keys::display(chord, mac);
    if !settings::valid_chord(chord, mac) {
        return Some(if chinese {
            format!("{key} 无效或被系统保留，请换一个组合键。")
        } else {
            format!("{key} is unsupported or reserved. Try another shortcut.")
        });
    }
    let owner = keys::current(cx)
        .command(chord)
        .filter(|owner| *owner != cmd)?;
    let action = owner.label(chinese);
    Some(if chinese {
        format!("{key} 已用于「{action}」，请换一个组合键。")
    } else {
        format!("{key} is already assigned to {action}. Try another shortcut.")
    })
}

impl WriterWorkspace {
    pub(crate) fn open_shortcut_settings(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.shortcuts.cancel();
        self.shortcuts.query.update(cx, |f, cx| {
            f.set_placeholder(
                self.ui.text("Search commands or keys", "搜索命令或快捷键"),
                w,
                cx,
            );
            f.set_value("", w, cx);
        });
        w.focus(&self.shortcuts.query.read(cx).focus_handle(cx), cx);
        cx.notify();
    }

    fn install_shortcuts(
        &mut self,
        map: KeybindingRegistry,
        replace: bool,
        cx: &mut Context<Self>,
    ) {
        let save = || -> Result<(), String> {
            let source = cx
                .try_global::<Location>()
                .ok_or("Settings unavailable · 无可用的配置目录")?;
            if !replace && source.problem.is_some() {
                return Err("Repair the file or reset first · 请先修复配置文件或重置".into());
            }
            settings::write(&source.path, &map, cx.platform_info().is_mac(), false)
        };
        match save() {
            Ok(()) => {
                cx.global_mut::<Location>().problem = None;
                cx.set_global(keys::Keymap(map));
                mac::refresh(self.ui.chinese, cx);
                self.shortcuts.cancel();
                self.shortcuts.notice = self
                    .ui
                    .text("Shortcuts saved on this computer", "快捷键已保存到本机")
                    .into();
                cx.refresh_windows();
            }
            Err(e) => self.shortcuts.notice = e,
        }
        cx.notify();
    }

    fn record_shortcut(&mut self, cmd: Cmd, w: &mut Window, cx: &mut Context<Self>) {
        self.shortcuts.cancel();
        self.shortcuts.recording = Some(cmd);
        w.focus(&self.shell_focus, cx);
        cx.notify();
    }

    pub(crate) fn shortcut_key(
        &mut self,
        ev: &KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.overlay != OverlayMode::PreferencesDialog || self.prefs_tab != PrefsTab::Shortcuts {
            return false;
        }
        let key = ev.keystroke.key.as_str();
        if self.shortcuts.query.read(cx).is_composing() {
            return false;
        }
        let unmodified = !ev.keystroke.modifiers.modified();
        if self.shortcuts.pending.is_some() {
            if !ev.is_held && unmodified {
                match key {
                    "enter" => self.apply_shortcut_import(cx),
                    "escape" => {
                        self.shortcuts.cancel();
                        cx.notify();
                    }
                    _ => {}
                }
            }
            return true;
        }
        if let Some(cmd) = self.shortcuts.recording {
            if ev.is_held {
                return true;
            }
            let chord = match key {
                "escape" if unmodified => {
                    self.shortcuts.cancel();
                    cx.notify();
                    return true;
                }
                "backspace" if unmodified => cmd.default_key(cx.platform_info().is_mac()).into(),
                "delete" if unmodified => String::new(),
                _ => match keys::chord(ev, cx) {
                    Some(chord) => chord,
                    None => {
                        self.shortcuts.notice = self
                            .ui
                            .text(
                                "Use the primary key with a letter, number or punctuation",
                                "请按主修饰键加字母、数字或标点",
                            )
                            .into();
                        cx.notify();
                        return true;
                    }
                },
            };
            if let Some(message) = recording_problem(cmd, &chord, self.ui.chinese, cx) {
                self.shortcuts.notice = message;
                cx.notify();
                return true;
            }
            let mut map = keys::current(cx).clone();
            map.rebind(cmd.id(), &chord);
            self.install_shortcuts(map, false, cx);
            if self.shortcuts.recording.is_none() {
                w.focus(&self.shortcuts.query.read(cx).focus_handle(cx), cx);
            }
            return true;
        }
        if !self.shortcuts.query.read(cx).focus_handle(cx).is_focused(w) || !unmodified {
            return false;
        }
        let rows = self.matching_commands(&self.shortcuts.query, cx);
        if rows.is_empty() {
            return false;
        }
        let index = self.shortcuts.selected.min(rows.len() - 1);
        match key {
            "up" => self.shortcuts.selected = (index + rows.len() - 1) % rows.len(),
            "down" => self.shortcuts.selected = (index + 1) % rows.len(),
            "enter" => self.record_shortcut(rows[index], w, cx),
            _ => return false,
        }
        self.shortcuts
            .scroll
            .scroll_to_item(self.shortcuts.selected);
        cx.notify();
        true
    }

    fn apply_shortcut_import(&mut self, cx: &mut Context<Self>) {
        if let Some(map) = self.shortcuts.pending.take() {
            self.install_shortcuts(map, true, cx);
        }
    }

    fn choose_shortcuts(&mut self, importing: bool, w: &mut Window, cx: &mut Context<Self>) {
        w.focus(&self.shell_focus, cx);
        self.shortcuts.cancel();
        let serial = self.shortcuts.serial;
        let mac = cx.platform_info().is_mac();
        let map = keys::current(cx).clone();
        let open = importing.then(|| {
            cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some(self.ui.text("Import shortcuts", "导入快捷键").into()),
            })
        });
        let save = (!importing).then(|| {
            cx.prompt_for_new_path(
                &std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(std::env::temp_dir),
                Some("sanxiu-shortcuts.json"),
            )
        });
        cx.spawn(async move |this, cx| {
            let result: Result<Transfer, String> = async {
                let path = if let Some(open) = open {
                    open.await
                        .map_err(|e| e.to_string())?
                        .map_err(|e| e.to_string())?
                        .and_then(|v| v.into_iter().next())
                } else if let Some(save) = save {
                    save.await
                        .map_err(|e| e.to_string())?
                        .map_err(|e| e.to_string())?
                } else {
                    return Ok(Transfer::Cancelled);
                };
                let Some(path) = path else {
                    return Ok(Transfer::Cancelled);
                };
                if !this
                    .update(cx, |s, _| s.shortcuts.serial == serial)
                    .unwrap_or(false)
                {
                    return Ok(Transfer::Cancelled);
                }
                cx.background_spawn(async move {
                    if importing {
                        settings::read(&path, mac).map(Transfer::Imported)
                    } else {
                        settings::write(&path, &map, mac, true).map(|_| Transfer::Exported)
                    }
                })
                .await
            }
            .await;
            let _ = this.update(cx, |s, cx| {
                if s.shortcuts.serial != serial {
                    return;
                }
                match result {
                    Ok(Transfer::Cancelled) => return,
                    Ok(Transfer::Imported(map)) => s.shortcuts.pending = Some(map),
                    Ok(Transfer::Exported) => {
                        s.shortcuts.notice = s.ui.text("Shortcuts exported", "已导出快捷键").into()
                    }
                    Err(e) => s.shortcuts.notice = e,
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn shortcut_help(&self, w: &Window, cx: &Context<Self>) -> Div {
        let theme = self.theme();
        let panel = &self.shortcuts;
        let rows = self.matching_commands(&panel.query, cx);
        let button = |id: &'static str, label: &'static str| -> Stateful<Div> {
            div()
                .id(id)
                .debug_selector(move || id.into())
                .role(Role::Button)
                .aria_label(label)
                .px(px(7.))
                .py(px(4.))
                .rounded(px(5.))
                .bg(theme.bg_button)
                .cursor_pointer()
                .hover(|d| d.bg(theme.bg_button_hover))
                .tab_index(0)
                .focus(|d| {
                    d.bg(theme.active_selection_bg)
                        .text_color(theme.active_selection_fg)
                })
                .child(label)
        };
        let mut body = div().flex().flex_col().gap(px(6.)).flex_shrink_0();
        if let Some(reason) = cx.try_global::<Location>().and_then(|l| l.problem.as_ref()) {
            body = body.child(format!(
                "{} · {reason}",
                self.ui.text("Defaults in use", "已使用默认快捷键")
            ));
        }
        if !panel.notice.is_empty() {
            body = body.child(div().text_color(theme.accent).child(panel.notice.clone()));
        }
        let mut controls = div().flex().gap(px(5.)).flex_wrap();
        if panel.pending.is_some() {
            return body
                .child(self.ui.text(
                    "Replace this computer’s shortcuts?",
                    "替换这台电脑上的快捷键？",
                ))
                .child(
                    controls
                        .child(
                            button("keys-apply", self.ui.text("Apply", "应用")).on_click(
                                cx.listener(|s, _, w, cx| {
                                    w.focus(&s.shell_focus, cx);
                                    s.apply_shortcut_import(cx)
                                }),
                            ),
                        )
                        .child(
                            button("keys-cancel", self.ui.text("Cancel", "取消")).on_click(
                                cx.listener(|s, _, w, cx| {
                                    w.focus(&s.shell_focus, cx);
                                    s.shortcuts.cancel();
                                    cx.notify();
                                }),
                            ),
                        ),
                );
        }
        if let Some(cmd) = panel.recording {
            return body
                .child(self.command_label(cmd, cx))
                .child(self.ui.text(
                    "Press a shortcut · Backspace resets · Delete clears · Esc cancels",
                    "按下组合键 · 退格恢复默认 · Delete 清除 · Esc 取消",
                ))
                .child(
                    button("keys-cancel", self.ui.text("Cancel", "取消")).on_click(cx.listener(
                        |s, _, w, cx| {
                            w.focus(&s.shell_focus, cx);
                            s.shortcuts.cancel();
                            cx.notify();
                        },
                    )),
                );
        }
        for (id, label, importing) in [
            (
                "keys-import",
                self.ui.text("Import JSON", "导入 JSON"),
                true,
            ),
            (
                "keys-export",
                self.ui.text("Export JSON", "导出 JSON"),
                false,
            ),
        ] {
            controls = controls
                .child(button(id, label).on_click(
                    cx.listener(move |s, _, w, cx| s.choose_shortcuts(importing, w, cx)),
                ));
        }
        controls = controls.child(
            button("keys-reset", self.ui.text("Restore defaults", "全部重置")).on_click(
                cx.listener(|s, _, w, cx| {
                    s.shortcuts.cancel();
                    s.shortcuts.pending = Some(KeybindingRegistry::for_platform(
                        cx.platform_info().is_mac(),
                    ));
                    w.focus(&s.shell_focus, cx);
                    cx.notify();
                }),
            ),
        );
        let mut list = div()
            .id("keys-list")
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .track_scroll(&panel.scroll)
            .max_h(px(
                (f32::from(w.viewport_size().height) - 340.).clamp(85., 320.)
            ));
        if rows.is_empty() {
            list = list.child(self.ui.text("No commands found", "未找到命令"));
        }
        for (i, cmd) in rows.into_iter().enumerate() {
            let selected = panel.selected == i;
            let key = keys::label(cmd, cx);
            list = list.child(
                div()
                    .id(("keys-row", i))
                    .debug_selector(move || format!("key-{}", cmd.id()))
                    .role(Role::Button)
                    .aria_label(self.command_label(cmd, cx))
                    .flex()
                    .items_center()
                    .justify_between()
                    .flex_shrink_0()
                    .gap(px(6.))
                    .px(px(8.))
                    .py(px(6.))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .tab_index(0)
                    .focus(|d| {
                        d.bg(theme.active_selection_bg)
                            .text_color(theme.active_selection_fg)
                    })
                    .when(selected, |d| d.bg(theme.bg_button))
                    .hover(|d| d.bg(theme.bg_button_hover))
                    .child(cmd.label(self.ui.chinese))
                    .child(if key.is_empty() {
                        "—".to_owned()
                    } else {
                        key
                    })
                    .on_click(cx.listener(move |s, _, w, cx| {
                        s.shortcuts.selected = i;
                        s.record_shortcut(cmd, w, cx);
                    })),
            );
        }
        body.child(controls)
            .child(Input::new(&panel.query))
            .child(div().text_color(theme.fg_muted).child(self.ui.text(
                "↑↓ to select · Enter to record · saved locally",
                "方向键选择 · 回车录入 · 仅保存在本机",
            )))
            .child(list)
    }
}
