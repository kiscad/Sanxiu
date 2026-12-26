use super::*;
use crate::tests::interaction::setup_platform;
use gpui_kit::{OperatingSystem, OwnedMenuItem, TestAppContext};

#[gpui_kit::test]
fn native_menus_follow_language_bindings_and_focused_editor(cx: &mut TestAppContext) {
    let (ws, v, _vault) = setup_platform(cx, "beta".into(), OperatingSystem::Mac);
    v.update(|_, cx| {
        init(cx);
        let mut map = keys::current(cx).clone();
        map.rebind(Cmd::Quick.id(), "Ctrl+J");
        cx.set_global(keys::Keymap(map));
        refresh(true, cx);
        let menus = cx.get_menus().unwrap();
        let names: Vec<_> = menus.iter().skip(1).map(|m| m.name.as_ref()).collect();
        assert_eq!(names, ["文件", "编辑", "视图", "窗口", "帮助"]);
        assert!(menus[1].items.iter().any(|item| matches!(item,
            OwnedMenuItem::Action { name, action, .. }
                if name.contains("⌘J") && action.as_any().downcast_ref::<Invoke>() == Some(&Invoke(Cmd::Quick))
        )));
    });
    v.dispatch_action(input::SelectAll);
    v.dispatch_action(input::Copy);
    v.run_until_parked();
    assert_eq!(
        v.read_from_clipboard().unwrap().text().as_deref(),
        Some("alpha")
    );
    v.dispatch_action(Invoke(Cmd::Bold));
    v.run_until_parked();
    v.update(|_, cx| {
        assert_eq!(
            ws.read(cx).editor_session.read(cx).snapshot.text_string(),
            "**alpha**"
        )
    });
    v.dispatch_action(Invoke(Cmd::Undo));
    v.run_until_parked();
    v.update(|_, cx| {
        assert_eq!(
            ws.read(cx).editor_session.read(cx).snapshot.text_string(),
            "alpha"
        )
    });
    v.dispatch_action(Invoke(Cmd::Quick));
    v.run_until_parked();
    v.write_to_clipboard(ClipboardItem::new_string("查找测试".into()));
    v.dispatch_action(input::Paste);
    v.run_until_parked();
    v.update(|_, cx| {
        let s = ws.read(cx);
        assert_eq!(s.overlay, OverlayMode::QuickOpen);
        assert_eq!(&*s.quick_open_input.read(cx).value(), "查找测试");
        assert_eq!(s.editor_session.read(cx).snapshot.text_string(), "alpha");
    });
}

#[gpui_kit::test]
fn mac_red_button_and_reopen_use_one_workspace(cx: &mut TestAppContext) {
    let (ws, v, _vault) = setup_platform(cx, "beta".into(), OperatingSystem::Mac);
    let (store, id) = v.update(|_, cx| {
        init(cx);
        let s = ws.read(cx);
        (s.store.clone(), s.command_target().unwrap())
    });
    v.cx.update(|cx| startup::open_or_activate(cx, || panic!("must focus the existing window")));
    v.run_until_parked();
    assert_eq!(v.cx.windows().len(), 1);
    v.simulate_input("末尾文字");
    assert!(!v.simulate_close());
    v.run_until_parked();
    assert!(v.cx.windows().is_empty());
    assert_eq!(
        store.load_sheet(&id).unwrap().text_string(),
        "alpha末尾文字"
    );
}

#[gpui_kit::test]
fn mac_quit_from_menu_waits_for_a_durable_save(cx: &mut TestAppContext) {
    let (ws, v, _vault) = setup_platform(cx, "beta".into(), OperatingSystem::Mac);
    let (store, id) = v.update(|_, cx| {
        init(cx);
        let s = ws.read(cx);
        (s.store.clone(), s.command_target().unwrap())
    });
    v.simulate_input("离开");
    v.dispatch_action(Quit);
    v.run_until_parked();
    assert!(v.cx.windows().is_empty());
    assert_eq!(store.load_sheet(&id).unwrap().text_string(), "alpha离开");
}

#[gpui_kit::test]
fn dock_reopen_coalesces_launches_and_reads_the_last_saved_note(cx: &mut TestAppContext) {
    let (ws, v, vault) = setup_platform(cx, "beta".into(), OperatingSystem::Mac);
    let (path, id) = v.update(|_, cx| {
        init(cx);
        cx.set_quit_mode(gpui_kit::QuitMode::Explicit);
        let s = ws.read(cx);
        (s.data_root.clone(), s.command_target().unwrap())
    });
    v.simulate_input("末段");
    v.simulate_keystrokes("cmd-w");
    v.run_until_parked();
    assert!(v.cx.windows().is_empty());
    drop(ws);
    v.cx.update(|cx| {
        startup::open_or_activate(cx, || vec![path.clone()]);
        startup::open_or_activate(cx, || panic!("duplicate startup"));
    });
    v.run_until_parked();
    assert_eq!(v.cx.windows().len(), 1);
    v.cx.update(|cx| assert!(!startup::opening(cx)));
    let db = LibraryRepository::read_only(path.join("library.sqlite"));
    let notes = db.load_all_active_sheets().unwrap();
    let restored = notes
        .iter()
        .find(|(snapshot, _)| snapshot.id == id)
        .unwrap();
    assert_eq!(restored.0.text_string(), "alpha末段");
    v.cx.update(|cx| cx.dispatch_action(&Quit));
    v.run_until_parked();
    assert!(v.cx.windows().is_empty());
    drop(vault);
}
