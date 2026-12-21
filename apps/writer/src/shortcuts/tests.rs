use super::*;
use crate::tests::interaction::{setup, setup_platform};
use gpui_kit::{EntityInputHandler, OperatingSystem, TestAppContext};

#[gpui_kit::test]
fn mac_commands_respect_text_motions_and_system_shortcuts(cx: &mut TestAppContext) {
    let (ws, v, _root) = setup_platform(cx, "beta".into(), OperatingSystem::Mac);
    v.update(|_, cx| {
        assert_eq!(keys::label(Cmd::New, cx), "⌘N");
        assert_eq!(keys::label(Cmd::Sync, cx), "⇧⌘S");
        assert_eq!(keys::label(Cmd::Export, cx), "⌘6");
        assert_eq!(keys::label(Cmd::Replace, cx), "⌥⌘F");
    });
    v.simulate_keystrokes("cmd-left");
    v.run_until_parked();
    v.update(|_, cx| {
        assert_eq!(
            ws.read(cx).editor_session.read(cx).selection.head,
            ByteOffset(0)
        )
    });
    v.simulate_keystrokes("cmd-right cmd-backspace");
    v.run_until_parked();
    v.update(|_, cx| {
        let s = ws.read(cx);
        assert!(s.repo.list_trashed_sheets().unwrap().is_empty());
        assert!(s.editor_session.read(cx).snapshot.text_string().is_empty());
    });
    v.simulate_keystrokes("cmd-z cmd-s");
    v.run_until_parked();
    v.update(|_, cx| {
        let s = ws.read(cx);
        assert_eq!(s.editor_session.read(cx).snapshot.text_string(), "alpha");
        assert_eq!(s.status_banner, s.ui.text("Saved", "已保存"));
    });
    v.simulate_keystrokes("cmd-h cmd-shift-3");
    v.run_until_parked();
    v.update(|_, cx| assert_eq!(ws.read(cx).overlay, OverlayMode::None));
    v.simulate_keystrokes("cmd-alt-f");
    v.run_until_parked();
    v.update(|_, cx| {
        assert_eq!(ws.read(cx).overlay, OverlayMode::FindReplace);
        assert!(ws.read(cx).find_show_replace);
    });
}

#[gpui_kit::test]
fn mapped_commands_share_the_help_labels_and_do_not_interrupt_ime(cx: &mut TestAppContext) {
    let (ws, v, _root) = setup(cx);
    v.update(|w, cx| {
        let mut map = keys::current(cx).clone();
        assert!(map.rebind(Cmd::Quick.id(), "Ctrl+J").is_empty());
        cx.set_global(keys::Keymap(map));
        let s = ws.read(cx);
        assert!(s.command_label(Cmd::Quick, cx).ends_with("Ctrl+J"));
        let session = s.editor_session.clone();
        session.update(cx, |s, cx| {
            s.replace_and_mark_text_in_range(None, "拼音", None, w, cx)
        });
    });
    v.simulate_keystrokes("ctrl-j ctrl-n ctrl-backspace");
    v.run_until_parked();
    v.update(|_, cx| {
        let s = ws.read(cx);
        assert_eq!(s.overlay, OverlayMode::None);
        assert_eq!(s.sheets.len(), 3);
        assert!(s.editor_session.read(cx).ime_state.is_some());
    });
    v.simulate_keystrokes("escape ctrl-o");
    v.run_until_parked();
    v.update(|_, cx| assert_eq!(ws.read(cx).overlay, OverlayMode::None));
    v.simulate_keystrokes("ctrl-j");
    v.run_until_parked();
    v.update(|_, cx| assert_eq!(ws.read(cx).overlay, OverlayMode::QuickOpen));
    v.simulate_keystrokes("escape ctrl-/");
    v.run_until_parked();
    v.update(|_, cx| {
        assert_eq!(ws.read(cx).overlay, OverlayMode::PreferencesDialog);
        assert_eq!(ws.read(cx).prefs_tab, PrefsTab::Shortcuts);
    });
    v.simulate_keystrokes("escape ctrl-6");
    v.run_until_parked();
    v.update(|_, cx| assert_eq!(ws.read(cx).overlay, OverlayMode::ExportDialog));
}

#[gpui_kit::test]
fn shortcut_editor_records_conflicts_resets_and_round_trips_through_pickers(
    cx: &mut TestAppContext,
) {
    let (ws, v, _vault) = setup(cx);
    let temp = tempfile::tempdir().unwrap();
    let local = temp.path().join("profile/keys.json");
    let exported = temp.path().join("export.json");
    v.update(|_, cx| {
        panel::load(local.clone(), cx);
        ws.update(cx, |s, _| s.ui.chinese = false);
    });
    v.simulate_keystrokes("ctrl-/");
    v.run_until_parked();
    v.simulate_input("快速打开");
    v.run_until_parked();
    assert!(v.debug_bounds("key-search.quick_open").is_some());
    assert!(v.debug_bounds("key-search.find").is_none());
    v.simulate_keystrokes("enter ctrl-s");
    v.run_until_parked();
    v.update(|_, cx| {
        assert_eq!(
            ws.read(cx).shortcuts.notice,
            "Ctrl+S is already assigned to Save. Try another shortcut."
        );
        assert_eq!(ws.read(cx).shortcuts.recording, Some(Cmd::Quick));
        assert_eq!(keys::label(Cmd::Save, cx), "Ctrl+S");
        assert!(!local.exists());
    });
    v.simulate_keystrokes("ctrl-j");
    v.run_until_parked();
    v.update(|_, cx| {
        assert_eq!(keys::label(Cmd::Quick, cx), "Ctrl+J");
        assert_eq!(settings::read(&local, false).unwrap(), *keys::current(cx));
    });
    let click = |v: &mut gpui_kit::VisualTestContext, id: &'static str| {
        let bounds = v.debug_bounds(id).expect(id);
        v.simulate_click(bounds.center(), Default::default());
        v.run_until_parked();
    };
    click(v, "keys-export");
    assert!(v.did_prompt_for_new_path());
    v.simulate_new_path_selection(|_| Some(exported.clone()));
    v.run_until_parked();
    assert_eq!(
        std::fs::read(&local).unwrap(),
        std::fs::read(&exported).unwrap()
    );
    click(v, "keys-reset");
    v.simulate_keystrokes("enter");
    v.run_until_parked();
    v.update(|_, cx| assert_eq!(keys::label(Cmd::Quick, cx), "Ctrl+O"));
    click(v, "keys-import");
    assert!(v.did_prompt_for_paths());
    v.simulate_path_prompt_response(|_| Some(vec![exported]));
    v.run_until_parked();
    v.update(|_, cx| {
        assert!(ws.read(cx).shortcuts.pending.is_some());
        assert_eq!(keys::label(Cmd::Quick, cx), "Ctrl+O");
    });
    v.simulate_keystrokes("enter");
    v.run_until_parked();
    v.update(|w, cx| {
        let s = ws.read(cx);
        assert_eq!(
            keys::label(Cmd::Quick, cx),
            "Ctrl+J",
            "pending={} focused={:?} notice={}",
            s.shortcuts.pending.is_some(),
            w.focused(cx).is_some(),
            s.shortcuts.notice
        );
    });
    v.simulate_keystrokes("escape");
    v.run_until_parked();
    v.update(|w, cx| {
        assert_eq!(
            ws.read(cx).overlay,
            OverlayMode::None,
            "focus={:?}",
            w.focused(cx).is_some()
        )
    });
    v.simulate_keystrokes("ctrl-j");
    v.run_until_parked();
    v.update(|_, cx| {
        assert_eq!(ws.read(cx).overlay, OverlayMode::QuickOpen);
        assert_eq!(keys::label(Cmd::Quick, cx), "Ctrl+J");
        assert_eq!(
            ws.read(cx).editor_session.read(cx).snapshot.text_string(),
            "alpha"
        );
    });
}

#[gpui_kit::test]
fn mac_recording_reserves_system_chords_and_never_reaches_child_editors(cx: &mut TestAppContext) {
    let (ws, v, _vault) = setup_platform(cx, "beta".into(), OperatingSystem::Mac);
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("mac/shortcuts.json");
    v.update(|_, cx| {
        panel::load(path.clone(), cx);
        ws.update(cx, |s, _| s.ui.chinese = true);
    });
    v.simulate_keystrokes("cmd-/");
    v.run_until_parked();
    v.simulate_input("quick");
    v.run_until_parked();
    v.simulate_keystrokes("enter cmd-h");
    v.run_until_parked();
    v.update(|_, cx| {
        assert_eq!(
            ws.read(cx).shortcuts.notice,
            "⌘H 无效或被系统保留，请换一个组合键。"
        );
        assert_eq!(keys::label(Cmd::Quick, cx), "⌘O");
        assert!(!path.exists());
    });
    v.simulate_keystrokes("cmd-s");
    v.run_until_parked();
    v.update(|_, cx| {
        assert_eq!(
            ws.read(cx).shortcuts.notice,
            "⌘S 已用于「保存」，请换一个组合键。"
        );
        assert_eq!(keys::label(Cmd::Quick, cx), "⌘O");
        assert!(!path.exists());
    });
    v.simulate_keystrokes("cmd-j escape");
    v.run_until_parked();
    v.update(|_, cx| {
        panel::load(path, cx);
        assert_eq!(keys::label(Cmd::Quick, cx), "⌘J");
        let session = ws.read(cx).editor_session.clone();
        session.update(cx, |s, cx| {
            assert!(s.insert_footnote());
            cx.notify();
        });
    });
    v.run_until_parked();
    v.simulate_keystrokes("cmd-j cmd-alt-backspace cmd-n");
    v.run_until_parked();
    v.update(|_, cx| {
        let s = ws.read(cx);
        assert_eq!(s.overlay, OverlayMode::None);
        assert_eq!(s.sheets.len(), 3);
        assert!(s.editor_session.read(cx).child_active());
        assert!(s.repo.list_trashed_sheets().unwrap().is_empty());
    });
}

#[test]
fn older_palette_chord_assignment_survives_upgrade_and_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("keys.json");
    for mac in [false, true] {
        std::fs::write(
            &path,
            r#"{"version":1,"overrides":{"export.preview":"Ctrl+Shift+P"}}"#,
        )
        .unwrap();
        let map = settings::read(&path, mac).unwrap();
        assert_eq!(map.command("Ctrl+Shift+P"), Some(Cmd::Export));
        assert_eq!(map.key(Cmd::Palette), "");
        settings::write(&path, &map, mac, false).unwrap();
        assert_eq!(settings::read(&path, mac).unwrap(), map);
        std::fs::write(&path,
            r#"{"version":1,"overrides":{"export.preview":"Ctrl+Shift+P","app.command_palette":"Ctrl+Shift+P"}}"#).unwrap();
        assert!(settings::read(&path, mac).is_err());
    }
}

#[gpui_kit::test]
fn palette_explains_disabled_commands_and_keeps_focus_on_no_match(cx: &mut TestAppContext) {
    let (ws, v, _root) = setup(cx);
    v.simulate_keystrokes("ctrl-shift-p");
    v.run_until_parked();
    v.simulate_input("redo");
    v.run_until_parked();
    assert!(v.debug_bounds("palette-edit.redo").is_some());
    v.simulate_keystrokes("enter");
    v.run_until_parked();
    v.update(|_, cx| {
        ws.update(cx, |s, cx| {
            assert_eq!(s.overlay, OverlayMode::Palette);
            assert_eq!(s.palette_rows(cx), vec![Cmd::Redo]);
            assert!(s.palette_reason(Cmd::Redo, cx).is_some());
        })
    });
    v.simulate_input("xyzzy");
    v.simulate_keystrokes("enter down");
    v.run_until_parked();
    v.update(|w, cx| {
        let s = ws.read(cx);
        assert!(s.palette_rows(cx).is_empty());
        assert!(s.palette.query.read(cx).focus_handle(cx).is_focused(w));
    });
    v.simulate_keystrokes("escape");
    v.run_until_parked();
    v.update(|w, cx| {
        assert!(
            ws.read(cx)
                .editor_session
                .read(cx)
                .focus_handle
                .is_focused(w)
        )
    });
}

#[gpui_kit::test]
fn palette_combines_aliases_and_current_bindings_and_restores_the_editor(cx: &mut TestAppContext) {
    let (ws, v, _root) = setup(cx);
    v.update(|_, cx| {
        let mut map = keys::current(cx).clone();
        map.rebind(Cmd::Bold.id(), "Ctrl+J");
        cx.set_global(keys::Keymap(map));
    });
    v.simulate_keystrokes("ctrl-a ctrl-shift-p");
    v.run_until_parked();
    v.simulate_input("加粗 ctrl+j");
    v.run_until_parked();
    v.update(|_, cx| assert_eq!(ws.read(cx).palette_rows(cx), vec![Cmd::Bold]));
    v.simulate_keystrokes("enter");
    v.run_until_parked();
    v.update(|w, cx| {
        let s = ws.read(cx);
        assert_eq!(s.overlay, OverlayMode::None);
        assert!(s.editor_session.read(cx).focus_handle.is_focused(w));
        assert_eq!(
            s.editor_session.read(cx).snapshot.text_string(),
            "**alpha**"
        );
    });
    v.simulate_keystrokes("ctrl-shift-p");
    v.run_until_parked();
    v.simulate_input("epub 导出");
    v.run_until_parked();
    v.simulate_keystrokes("enter");
    v.run_until_parked();
    v.update(|_, cx| assert_eq!(ws.read(cx).overlay, OverlayMode::ExportDialog));
}

#[gpui_kit::test]
fn mac_palette_navigates_with_wraparound_and_never_steals_export(cx: &mut TestAppContext) {
    let (ws, v, _root) = setup_platform(cx, "beta".into(), OperatingSystem::Mac);
    v.simulate_keystrokes("cmd-shift-p up");
    v.run_until_parked();
    v.update(|_, cx| {
        let s = ws.read(cx);
        assert_eq!(keys::label(Cmd::Palette, cx), "⇧⌘P");
        assert_eq!(s.overlay, OverlayMode::Palette);
        assert_eq!(s.palette.selected, s.palette_rows(cx).len() - 1);
    });
    v.simulate_keystrokes("tab down");
    v.run_until_parked();
    v.update(|_, cx| assert_eq!(ws.read(cx).palette.selected, 1));
    v.simulate_keystrokes("cmd-shift-p cmd-6");
    v.run_until_parked();
    v.update(|_, cx| assert_eq!(ws.read(cx).overlay, OverlayMode::ExportDialog));
}
