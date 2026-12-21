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
