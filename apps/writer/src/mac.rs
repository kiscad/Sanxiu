//! Native menu actions share the main command registry. Only fixed system
//! actions are bound through GPUI, so editing a shortcut won't leave a second
//! stale key equivalent installed in the native menu.
use super::*;
use gpui_kit::{Action, App, KeyBinding, Menu, MenuItem, OsAction, actions, component::input};

actions!(
    sanxiu_mac,
    [
        Quit,
        RequestQuit,
        ShowWindow,
        HideApp,
        HideOthers,
        Minimize,
        Zoom,
        Diagnostics
    ]
);

#[derive(Clone, Debug, PartialEq, Action)]
#[action(namespace = sanxiu_mac, no_json)]
pub(super) struct Invoke(pub Cmd);

pub(super) fn init(cx: &mut App) {
    if !cx.platform_info().is_mac() {
        return;
    }
    cx.bind_keys([
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-h", HideApp, None),
        KeyBinding::new("cmd-alt-h", HideOthers, None),
        KeyBinding::new("cmd-m", Minimize, None),
    ]);
    cx.on_action(|_: &ShowWindow, cx| cx.defer(startup::reopen))
        .on_action(|_: &HideApp, cx| cx.hide())
        .on_action(|_: &HideOthers, cx| cx.hide_other_apps())
        .on_action(|_: &Minimize, cx| {
            cx.defer(|cx| {
                if let Some(window) = cx.active_window() {
                    let _ = window.update(cx, |_, w, _| w.minimize_window());
                }
            })
        })
        .on_action(|_: &Zoom, cx| {
            cx.defer(|cx| {
                if let Some(window) = cx.active_window() {
                    let _ = window.update(cx, |_, w, _| w.zoom_window());
                }
            })
        })
        .on_action(|_: &Quit, cx| {
            cx.defer(|cx| {
                // A minimized window still owns an editor. Never terminate it through
                // the no-window shortcut or a fixed quit timeout.
                if let Some(window) = cx.windows().first() {
                    let _ = window.update(cx, |_, w, cx| {
                        w.activate_window();
                        w.dispatch_action(Box::new(RequestQuit), cx);
                    });
                } else if !startup::opening(cx) {
                    cx.quit();
                }
            })
        });
    refresh(false, cx);
}

pub(super) fn refresh(chinese: bool, cx: &App) {
    if !cx.platform_info().is_mac() {
        return;
    }
    let t = |en: &'static str, zh: &'static str| if chinese { zh } else { en };
    let command = |cmd: Cmd| {
        let label = cmd.label(chinese);
        let key = keys::label(cmd, cx);
        let title = if key.is_empty() {
            label.to_owned()
        } else {
            format!("{label}   {key}")
        };
        MenuItem::action(title, Invoke(cmd))
    };
    let sep = MenuItem::separator;
    cx.set_menus([
        Menu::new(brand::window_name(false)).items([
            command(Cmd::Prefs),
            sep(),
            MenuItem::action(t("Hide Sanxiu", "隐藏散修"), HideApp),
            MenuItem::action(t("Hide Others", "隐藏其他应用"), HideOthers),
            sep(),
            MenuItem::action(t("Quit Sanxiu", "退出散修"), Quit),
        ]),
        Menu::new(t("File", "文件")).items([
            command(Cmd::New),
            command(Cmd::NewGroup),
            command(Cmd::Quick),
            command(Cmd::Recent),
            sep(),
            command(Cmd::Save),
            command(Cmd::SplitNote),
            command(Cmd::MarkdownFolder),
            command(Cmd::Export),
            sep(),
            command(Cmd::Sync),
            command(Cmd::Backups),
            command(Cmd::AssetCenter),
            command(Cmd::FileLinks),
            sep(),
            command(Cmd::Close),
        ]),
        Menu::new(t("Edit", "编辑")).items([
            command(Cmd::Undo),
            command(Cmd::Redo),
            sep(),
            MenuItem::os_action(t("Cut", "剪切"), input::Cut, OsAction::Cut),
            MenuItem::os_action(t("Copy", "拷贝"), input::Copy, OsAction::Copy),
            MenuItem::os_action(t("Paste", "粘贴"), input::Paste, OsAction::Paste),
            MenuItem::os_action(
                t("Select All", "全选"),
                input::SelectAll,
                OsAction::SelectAll,
            ),
            sep(),
            command(Cmd::Bold),
            command(Cmd::Emphasis),
            command(Cmd::Link),
            command(Cmd::InsertNoteLink),
            sep(),
            command(Cmd::Find),
            command(Cmd::Replace),
            command(Cmd::Previous),
            command(Cmd::Next),
        ]),
        Menu::new(t("View", "视图")).items([
            command(Cmd::Palette),
            command(Cmd::Back),
            command(Cmd::Forward),
            sep(),
            command(Cmd::Library),
            command(Cmd::List),
            command(Cmd::Editor),
            command(Cmd::Dashboard),
            command(Cmd::Outline),
            command(Cmd::NoteRelations),
            sep(),
            command(Cmd::Split),
            command(Cmd::Hide),
            command(Cmd::Theme),
        ]),
        Menu::new(t("Window", "窗口")).items([
            MenuItem::action(t("Minimize", "最小化"), Minimize),
            MenuItem::action(t("Zoom", "缩放"), Zoom),
            MenuItem::action(t("Show Sanxiu", "显示散修"), ShowWindow),
        ]),
        Menu::new(t("Help", "帮助")).items([
            command(Cmd::Shortcuts),
            MenuItem::action(t("Diagnostics   F12", "诊断信息   F12"), Diagnostics),
        ]),
    ]);
}

impl WriterWorkspace {
    pub(super) fn mac_close_key(
        &mut self,
        event: &KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !cx.platform_info().is_mac() || keys::command(event, cx) != Some(Cmd::Close) {
            return false;
        }
        if !event.is_held {
            self.close_window(w, cx);
        }
        true
    }

    pub(super) fn menu_command(&mut self, action: &Invoke, w: &mut Window, cx: &mut Context<Self>) {
        if action.0 == Cmd::Close {
            self.close_window(w, cx);
            return;
        }
        if matches!(action.0, Cmd::Undo | Cmd::Redo)
            && !self
                .target_editor_session(self.active_editor_pane)
                .read(cx)
                .focus_handle
                .is_focused(w)
        {
            if action.0 == Cmd::Undo {
                w.dispatch_action(Box::new(input::Undo), cx);
            } else {
                w.dispatch_action(Box::new(input::Redo), cx);
            }
            return;
        }
        self.run_command(action.0, w, cx);
    }
}

#[cfg(test)]
mod tests;
