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
        let editor = s.editor_session.read(app);
        let rows = links::scan(&editor.snapshot, &s.data_root, &s.store);
        assert!(
            rows.iter()
                .any(|r| r.kind == links::Kind::Asset && r.found == Some(true))
        );
        assert_eq!(s.store.verify_integrity().unwrap(), 1);
        text
    });
    view.simulate_keystrokes("ctrl-z");
    view.run_until_parked();
    view.update(|_, app| {
        workspace.update(app, |s, cx| assert!(s.saved(cx)));
        let s = workspace.read(app);
        assert_eq!(s.store.load_sheet(&id).unwrap().text_string(), original);
        assert!(s.editor_session.read(app).snapshot.bound_assets.is_empty());
        assert_eq!(s.store.verify_integrity().unwrap(), 1);
    });
    view.simulate_keystrokes("ctrl-shift-z");
    view.run_until_parked();
    view.update(|_, app| {
        workspace.update(app, |s, cx| assert!(s.saved(cx)));
        let s = workspace.read(app);
        assert_eq!(s.store.load_sheet(&id).unwrap().text_string(), saved);
        assert_eq!(s.editor_session.read(app).snapshot.bound_assets.len(), 1);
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
        let reopened = LibraryRepository::read_only(s.store.db_path());
        assert_eq!(
            reopened.load_for_export(&[id.clone()]).unwrap()[0].text_string(),
            text
        );
        let scratch = tempfile::tempdir().unwrap();
        let archive = scratch.path().join("handoff");
        VaultBundle::create(&s.store, &archive, 10).unwrap();
        let other =
            VaultBundle::restore(&archive, scratch.path().join("offline"), MAX_BUNDLE_BYTES)
                .unwrap();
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

fn drop_event(paths: Vec<PathBuf>) -> writer_ui::editor_session::DroppedFiles {
    writer_ui::editor_session::DroppedFiles { paths, block: 0 }
}

#[gpui_kit::test]
fn drop_images_and_files_validates_individually_and_undoes_as_one(cx: &mut TestAppContext) {
    let (workspace, view, _root) = crate::tests::interaction::setup(cx);
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("猫 [1].png");
    std::fs::write(&image, &screenshot().bytes).unwrap();
    let other = dir.path().join("same.png");
    std::fs::copy(&image, &other).unwrap();
    let broken = dir.path().join("broken.png");
    std::fs::write(&broken, b"bad").unwrap();
    let file = dir.path().join("note.md");
    std::fs::write(&file, b"test").unwrap();
    let paths = vec![
        image.clone(),
        image,
        other,
        broken,
        dir.path().join("gone.txt"),
        dir.path().to_path_buf(),
        file,
    ];
    let (id, original) = view.update(|_, app| {
        workspace.update(app, |s, cx| {
            let e = s.editor_session.clone();
            let original = e.read(cx).snapshot.text_string();
            let id = e.read(cx).snapshot.id.clone();
            e.update(cx, |_, cx| cx.emit(drop_event(paths)));
            (id, original)
        })
    });
    view.run_until_parked();
    view.simulate_keystrokes("enter");
    view.run_until_parked();
    view.update(|_, app| {
        let s = workspace.read(app);
        let lines = &s.attachments.drop_files.as_ref().unwrap().lines;
        assert_eq!(lines.len(), 7, "{lines:?}");
        assert!(lines[1].contains("Duplicate") && lines[2].contains("Duplicate"));
        for name in ["broken.png", "gone.txt", "Skip folders"] {
            assert!(lines.iter().any(|l| l.contains(name)), "{lines:?}");
        }
        let text = s.store.load_sheet(&id).unwrap().text_string();
        assert!(text.starts_with("![猫 _1_.png](asset://"), "{text:?}");
        assert!(
            text.contains(".png)\n[note.md](asset://")
                && text.ends_with(&format!(".md)\n{original}"))
        );
        assert_eq!(s.store.verify_integrity().unwrap(), 2);
    });
    view.simulate_keystrokes("escape ctrl-z");
    view.run_until_parked();
    view.update(|_, app| {
        let s = workspace.read(app);
        assert_eq!(s.store.load_sheet(&id).unwrap().text_string(), original);
        assert_eq!(s.store.verify_integrity().unwrap(), 2);
    });
}

#[gpui_kit::test]
fn drop_requires_choice_cancel_before_commit_and_link_never_copies(cx: &mut TestAppContext) {
    let (workspace, view, _root) = crate::tests::interaction::setup(cx);
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("my (note).txt");
    std::fs::write(&file, b"secret").unwrap();
    let event = drop_event(vec![file.clone()]);
    let original = view.update(|_, app| {
        workspace.update(app, |s, cx| {
            let original = s.editor_session.read(cx).snapshot.text_string();
            s.request_drop(s.editor_session.clone(), &event, cx);
            assert!(!s.importing_attachments());
            s.start_drop(true, cx);
            s.cancel_drop(cx);
            original
        })
    });
    view.run_until_parked();
    view.update(|_, app| {
        workspace.update(app, |s, cx| {
            assert_eq!(s.editor_session.read(cx).snapshot.text_string(), original);
            s.request_drop(s.editor_session.clone(), &event, cx);
        })
    });
    view.simulate_keystrokes("l");
    view.run_until_parked();
    view.update(|_, app| {
        let s = workspace.read(app);
        let text = s.editor_session.read(app).snapshot.text_string();
        assert!(
            text.contains("](file:///") && text.contains("my%20%28note%29.txt)"),
            "{text}"
        );
        assert_eq!(s.store.verify_integrity().unwrap(), 0);
    });
}

#[test]
fn link_scan_is_scoped_to_the_current_vault_and_does_not_fetch_urls() {
    use links::{Kind, classify, scan};
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let store = WriterStore::open(a.path()).unwrap();
    let stray = store.assets().write_blob(b"unrelated").unwrap();
    let literal = SheetSnapshot::new(
        SheetId("missing".into()),
        GroupId("inbox".into()),
        &format!("![not mine](asset://{}.png)", stray.0),
    );
    store.create_sheet(literal.clone(), 1).unwrap();
    let saved = store.load_sheet(&literal.id).unwrap();
    assert_eq!(scan(&saved, a.path(), &store)[0].found, Some(false));
    std::fs::write(a.path().join("local note.txt"), b"text").unwrap();
    let mut sheet = SheetSnapshot::new(
        SheetId("one".into()),
        GroupId("inbox".into()),
        "[r](local%20note.txt) [web](https://invalid.example/) ![abs](file://invalid-host/share)\n`[code](no)`",
    );
    let link = InlineObject {
        id: ObjectId::generate(),
        start: ByteOffset(0),
        end: ByteOffset(1),
        kind: ObjectKind::Link {
            target_heading: None,
            url: Some("writer-local://somewhere".into()),
            fallback_label: "here".into(),
        },
    };
    let a_links = scan(&sheet, a.path(), &store);
    let b_links = scan(&sheet, b.path(), &store);
    assert_eq!(a_links.len(), 3);
    assert!(
        a_links
            .iter()
            .any(|r| r.kind == Kind::Relative && r.found == Some(true))
    );
    assert!(
        b_links
            .iter()
            .any(|r| r.kind == Kind::Relative && r.found == Some(false))
    );
    assert!(
        a_links
            .iter()
            .any(|r| r.kind == Kind::Web && r.found.is_none())
    );
    assert_eq!(
        classify("file://remote/share", a.path()),
        (Kind::Absolute, None)
    );
    assert_eq!(classify("%2Fother", a.path()), (Kind::Relative, None));
    sheet.objects.push(link);
    assert!(
        scan(&sheet, a.path(), &store)
            .iter()
            .any(|r| r.kind == Kind::Internal && r.found.is_none())
    );
}

#[gpui_kit::test]
fn link_relocation_via_picker_then_copy_preserves_text_and_undo(cx: &mut TestAppContext) {
    let (workspace, view, _root) = crate::tests::interaction::setup(cx);
    let dir = tempfile::tempdir().unwrap();
    let moved = dir.path().join("moved file.txt");
    std::fs::write(&moved, b"example").unwrap();
    view.update(|_, app| {
        app.write_to_clipboard(ClipboardItem::new_string(
            "甲 [标题](<gone.txt> \"提示\") 乙".into(),
        ))
    });
    view.simulate_keystrokes("ctrl-a ctrl-v");
    view.run_until_parked();
    view.update(|w, app| workspace.update(app, |s, cx| s.open_file_links(w, cx)));
    view.run_until_parked();
    view.update(|_, app| {
        workspace.update(app, |s, cx| {
            let p = s.attachments.links.as_ref().unwrap();
            assert_eq!(p.rows.len(), 1);
            assert_eq!(p.rows[0].found, Some(false));
            s.repair_file_link(0, false, cx);
        })
    });
    view.simulate_path_prompt_response(|options| {
        assert!(options.files && !options.directories && !options.multiple);
        Some(vec![moved.clone()])
    });
    view.run_until_parked();
    let relocated = view.update(|w, app| {
        workspace.update(app, |s, cx| {
            let text = s.editor_session.read(cx).snapshot.text_string();
            assert!(text.contains("moved%20file.txt> \"提示\") 乙"), "{text}");
            assert_eq!(s.store.verify_integrity().unwrap(), 0);
            s.open_file_links(w, cx);
            text
        })
    });
    view.run_until_parked();
    view.update(|_, app| workspace.update(app, |s, cx| s.repair_file_link(0, true, cx)));
    view.run_until_parked();
    view.update(|_, app| {
        let s = workspace.read(app);
        let text = s.editor_session.read(app).snapshot.text_string();
        assert!(
            text.starts_with("甲 [标题](<asset://") && text.ends_with(".txt> \"提示\") 乙"),
            "{text}"
        );
        assert_eq!(s.store.verify_integrity().unwrap(), 1);
    });
    view.simulate_keystrokes("ctrl-z");
    view.run_until_parked();
    view.update(|_, app| {
        assert_eq!(
            workspace
                .read(app)
                .editor_session
                .read(app)
                .snapshot
                .text_string(),
            relocated
        )
    });
}

#[gpui_kit::test]
fn attachment_center_checks_previews_cancels_and_locates(cx: &mut TestAppContext) {
    let (workspace, view, _root) = crate::tests::interaction::setup(cx);
    view.update(|_, app| app.write_to_clipboard(ClipboardItem::new_image(&screenshot())));
    view.simulate_keystrokes("ctrl-v");
    view.run_until_parked();
    let (id, hash, saved_bytes, orphan) = view.update(|_, app| {
        let s = workspace.read(app);
        let hash = s.store.asset_inventory(false).unwrap()[0].hash.clone();
        let path = s.store.assets().path_for(&hash);
        let saved_bytes = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        let orphan = s.store.assets().write_blob(b"loose").unwrap().0;
        (s.active_sheet_id.clone().unwrap(), hash, saved_bytes, orphan)
    });
    view.simulate_keystrokes("f10 up up up up enter");
    view.run_until_parked();
    let click = |v: &mut gpui_kit::VisualTestContext, name: &'static str| {
        let bounds = v.debug_bounds(name).expect(name);
        v.simulate_click(bounds.center(), Default::default());
        v.run_until_parked();
    };
    click(view, "assets-verify");
    view.update(|_, app| {
        assert_eq!(
            workspace
                .read(app)
                .attachments
                .catalog
                .as_ref()
                .unwrap()
                .rows[0]
                .verified,
            Some(false)
        );
        let path = workspace.read(app).store.assets().path_for(&hash);
        std::fs::write(path, &saved_bytes).unwrap();
    });
    click(view, "assets-verify");
    view.update(|_, app| {
        assert!(
            workspace
                .read(app)
                .store
                .assets()
                .verify_blob(&hash)
                .unwrap()
        )
    });
    click(view, "assets-preview");
    view.update(|_, app| {
        assert_eq!(
            workspace
                .read(app)
                .attachments
                .catalog
                .as_ref()
                .unwrap()
                .preview
                .as_ref()
                .unwrap()
                .plan
                .files
                .len(),
            1
        )
    });
    view.simulate_keystrokes("escape");
    view.run_until_parked();
    view.update(|_, app| {
        assert!(
            workspace
                .read(app)
                .store
                .assets()
                .verify_blob(&orphan)
                .unwrap()
        )
    });
    click(view, "assets-preview");
    click(view, "assets-clean");
    view.update(|_, app| {
        let s = workspace.read(app);
        assert!(!s.store.assets().verify_blob(&orphan).unwrap());
        assert_eq!(s.store.verify_integrity().unwrap(), 1);
    });
    click(view, "asset-locate-0-0");
    view.update(|_, app| {
        let s = workspace.read(app);
        assert!(s.attachments.catalog.is_none());
        assert_eq!(s.active_sheet_id.as_ref(), Some(&id));
        let e = s.editor_session.read(app);
        assert!(e.snapshot.text_string()[e.selection.head.0..].starts_with("asset://"));
    });
}

#[gpui_kit::test]
fn old_animation_previews_require_confirmation_and_leave_originals_intact(cx: &mut TestAppContext) {
    let (workspace, view, _root) = crate::tests::interaction::setup(cx);
    let bytes = crate::dotlottie_cleanup::test_archive();
    let (source, loose) = view.update(|w, app| {
        workspace.update(app, |s, cx| {
            let assets = s.store.assets();
            let hash = assets.write_blob(&bytes).unwrap().0;
            let source = assets.path_for(&hash);
            let loose = assets.write_blob(b"unrelated attachment").unwrap().0;
            let loose = assets.path_for(&loose);
            writer_io::dotlottie::ensure_dotlottie_preview(&source).unwrap();
            s.open_asset_center(w, cx);
            (source, loose)
        })
    });
    view.run_until_parked();
    let click = |v: &mut gpui_kit::VisualTestContext, name: &'static str| {
        let bounds = v.debug_bounds(name).expect(name);
        v.simulate_click(bounds.center(), Default::default());
        v.run_until_parked();
    };
    click(view, "assets-dotlottie-preview");
    assert!(view.debug_bounds("assets-clean").is_none());
    let files = view.update(|_, app| {
        let panel = workspace.read(app).attachments.catalog.as_ref().unwrap();
        panel.preview.as_ref().unwrap().plan.files.clone()
    });
    assert_eq!(files.len(), 27);
    view.simulate_keystrokes("escape");
    view.run_until_parked();
    assert!(files.iter().all(|f| f.path.is_file()));
    click(view, "assets-dotlottie-preview");
    click(view, "assets-dotlottie-clean");
    view.update(|_, app| {
        let panel = workspace.read(app).attachments.catalog.as_ref().unwrap();
        assert!(panel.preview.is_none());
        assert!(panel.message.contains("27"), "{}", panel.message);
    });
    assert!(files.iter().all(|f| !f.path.exists()));
    assert_eq!(std::fs::read(source).unwrap(), bytes);
    assert!(loose.is_file());
    click(view, "assets-dotlottie-preview");
    assert!(view.debug_bounds("assets-dotlottie-clean").is_none());
}
