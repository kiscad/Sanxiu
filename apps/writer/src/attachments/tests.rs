use super::*;
use gpui_kit::{Image, ImageFormat, TestAppContext};
use writer_store::drive::{MAX_BUNDLE_BYTES, VaultBundle};

fn screenshot() -> Image {
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgba8(3, 3)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    Image::from_bytes(ImageFormat::Png, bytes.into_inner())
}

#[gpui_kit::test]
fn screenshots_mixed_paste_undo_redo_reopen_and_offline_handoff(cx: &mut TestAppContext) {
    let (workspace, view, _root) = crate::tests::interaction::setup(cx);
    let (id, original) = view.update(|_, app| {
        let s = workspace.read(app);
        let editor = s.editor_session.read(app);
        (editor.snapshot.id.clone(), editor.snapshot.text_string())
    });
    view.update(|_, app| app.write_to_clipboard(ClipboardItem::new_image(&screenshot())));
    view.simulate_keystrokes("ctrl-v");
    view.run_until_parked();
    let saved = view.update(|_, app| {
        let s = workspace.read(app);
        let text = s.store.load_sheet(&id).unwrap().text_string();
        assert!(
            text.starts_with(&format!("{original}\n![Screenshot](asset://")),
            "{text} / {}",
            s.status_banner
        );
        assert!(text.ends_with(".png)\n"));
        assert_eq!(s.store.verify_integrity().unwrap(), 1);
        text
    });
    view.simulate_keystrokes("ctrl-z");
    view.run_until_parked();
    view.update(|_, app| {
        let s = workspace.read(app);
        assert_eq!(s.store.load_sheet(&id).unwrap().text_string(), original);
        assert_eq!(s.store.verify_integrity().unwrap(), 1);
    });
    view.simulate_keystrokes("ctrl-shift-z");
    view.run_until_parked();
    view.update(|_, app| {
        let s = workspace.read(app);
        assert_eq!(s.store.load_sheet(&id).unwrap().text_string(), saved);
        app.write_to_clipboard(ClipboardItem {
            entries: vec![
                "甲".to_owned().into(),
                screenshot().into(),
                "乙".to_owned().into(),
            ],
        });
    });
    view.simulate_keystrokes("ctrl-a ctrl-v");
    view.run_until_parked();
    view.update(|_, app| {
        let s = workspace.read(app);
        let text = s.store.load_sheet(&id).unwrap().text_string();
        assert!(
            text.starts_with("甲\n![Screenshot](asset://") && text.ends_with(".png)\n乙"),
            "{text}"
        );
        let reopened = WriterStore::open(&s.data_root).unwrap();
        assert_eq!(reopened.load_sheet(&id).unwrap().text_string(), text);
        let archive = s.data_root.join("handoff");
        VaultBundle::create(&s.store, &archive, 10).unwrap();
        let other =
            VaultBundle::restore(&archive, s.data_root.join("offline"), MAX_BUNDLE_BYTES).unwrap();
        assert_eq!(other.verify_integrity().unwrap(), 1);
        assert_eq!(other.load_sheet(&id).unwrap().text_string(), text);
        app.write_to_clipboard(ClipboardItem::new_string("无格式文本".into()));
    });
    view.simulate_keystrokes("ctrl-a ctrl-v");
    view.run_until_parked();
    view.update(|_, app| {
        assert_eq!(
            workspace
                .read(app)
                .store
                .load_sheet(&id)
                .unwrap()
                .text_string(),
            "无格式文本"
        )
    });
}

#[gpui_kit::test]
fn malformed_screenshot_cannot_replace_a_selection(cx: &mut TestAppContext) {
    let (workspace, view, _root) = crate::tests::interaction::setup(cx);
    let original = view.update(|_, app| {
        app.write_to_clipboard(ClipboardItem::new_image(&Image::from_bytes(
            ImageFormat::Png,
            b"not png".to_vec(),
        )));
        workspace
            .read(app)
            .editor_session
            .read(app)
            .snapshot
            .text_string()
    });
    view.simulate_keystrokes("ctrl-a ctrl-v");
    view.run_until_parked();
    view.update(|_, app| {
        let s = workspace.read(app);
        assert_eq!(s.editor_session.read(app).snapshot.text_string(), original);
        assert_eq!(s.store.verify_integrity().unwrap(), 0);
    });
}
