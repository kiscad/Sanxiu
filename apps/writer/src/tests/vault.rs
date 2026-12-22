// Vault bootstrap uses process environment. Run each case in its own temporary
// profile so parallel tests never change the developer's preference pointer.
fn run_isolated(name: &str) -> bool {
    if std::env::var_os("WRITER_VAULT_TEST_CHILD").is_some() {
        return false;
    }
    // Vault switches return canonical paths, including /private/var on macOS.
    let tmp = std::env::temp_dir().canonicalize().unwrap();
    let root = super::interaction::FixtureDir(tmp.join(uuid::Uuid::new_v4().to_string()));
    fs::create_dir(&root.0).unwrap();
    let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
    cmd.args([
        "--exact",
        &format!("tests::vault::{name}"),
        "--test-threads=1",
    ])
    .env("WRITER_VAULT_TEST_CHILD", "1")
    .env("SANXIU_PROFILE", "daily")
    .env("WRITER_REVIEW_ROOT", &root.0)
    .env_remove("WRITER_DATA_DIR");
    for (k, d) in [
        ("HOME", "home"),
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_DATA_HOME", "data"),
        ("XDG_CACHE_HOME", "cache"),
        ("XDG_STATE_HOME", "state"),
    ] {
        fs::create_dir(root.0.join(d)).unwrap();
        cmd.env(k, root.0.join(d));
    }
    let out = cmd.output().unwrap();
    let log = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && log.contains("1 passed"),
        "{log}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    true
}
use super::*;
use gpui_kit::TestAppContext;
use std::{fs, path::Path};
use writer_store::writer_queue::FaultInjector;

fn setup() -> (
    PathBuf,
    PathBuf,
    Arc<WriterStore>,
    LibraryRepository,
    BackupManager,
) {
    let root = PathBuf::from(
        std::env::var_os("WRITER_REVIEW_ROOT")
            .expect("use isolated mktemp -d for WRITER_REVIEW_ROOT"),
    );
    assert!(root.is_absolute() && root.is_dir() && root.parent().is_some());
    for (key, subdir) in [
        ("HOME", "home"),
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_DATA_HOME", "data"),
        ("XDG_STATE_HOME", "state"),
        ("XDG_CACHE_HOME", "cache"),
    ] {
        assert_eq!(
            PathBuf::from(std::env::var_os(key).expect("set isolated HOME and XDG_*")),
            root.join(subdir)
        );
    }
    assert!(std::env::var_os("WRITER_DATA_DIR").is_none());
    let test = root.join(uuid::Uuid::new_v4().to_string());
    let a = test.join("a");
    let b = test.join("b");
    for (dir, src) in [(&a, "Alpha"), (&b, "Bravo")] {
        let store = WriterStore::open(dir).unwrap();
        store
            .create_sheet(SheetSnapshot::new(sid(), GroupId("inbox".into()), src), 1)
            .unwrap();
    }
    let store = Arc::new(WriterStore::open(&a).unwrap());
    let repo = LibraryRepository::new(store.db_path());
    let backups = BackupManager::new(a.join("backups")).unwrap();
    (a, b, store, repo, backups)
}
fn sid() -> SheetId {
    SheetId("same-id".into())
}
fn switch(s: &mut WriterWorkspace, to: &Path, w: &mut Window, cx: &mut Context<WriterWorkspace>) {
    s.vault_path_input.update(cx, |input, cx| {
        input.set_value(to.display().to_string(), w, cx)
    });
    s.switch_vault_directory(w, cx);
}
fn edit(s: &mut WriterWorkspace, text: &str, cx: &mut Context<WriterWorkspace>) {
    s.editor_session.update(cx, |ed, cx| {
        assert!(ed.insert_text_plain(text, "probe"));
        cx.notify()
    });
}
fn body(store: &WriterStore) -> String {
    store.load_sheet(&sid()).unwrap().text_string()
}

#[gpui_kit::test]
fn normal_separate_notifications_keep_writes_scoped(cx: &mut TestAppContext) {
    if run_isolated("normal_separate_notifications_keep_writes_scoped") {
        return;
    }
    cx.update(gpui_kit::init);
    let (a, b, store, repo, backups) = setup();
    let (ws, v) =
        cx.add_window_view(|w, c| WriterWorkspace::new(store, repo, backups, a.clone(), w, c));
    v.update(|_, c| ws.update(c, |s, c| edit(s, "X", c)));
    v.update(|w, c| ws.update(c, |s, c| switch(s, &b, w, c)));
    v.update(|_, c| ws.update(c, |s, c| edit(s, "Y", c)));
    v.update(|_, c| assert_eq!(body(&ws.read(c).store), "YBravo"));
    v.update(|w, c| ws.update(c, |s, c| switch(s, &a, w, c)));
    v.update(|_, c| assert_eq!(body(&ws.read(c).store), "XAlpha"));
}
#[gpui_kit::test]
fn same_update_pending_transaction_must_not_cross_vault(cx: &mut TestAppContext) {
    if run_isolated("same_update_pending_transaction_must_not_cross_vault") {
        return;
    }
    cx.update(gpui_kit::init);
    let (a, b, store, repo, backups) = setup();
    let (ws, v) = cx.add_window_view(|w, c| {
        WriterWorkspace::new(store.clone(), repo, backups, a.clone(), w, c)
    });
    // A constructed ordering: a pending EditorSession transaction and switch in one event.
    v.update(|w, c| {
        ws.update(c, |s, c| {
            edit(s, "X", c);
            switch(s, &b, w, c);
        })
    });
    v.run_until_parked();
    v.update(|_, c| {
        let s = ws.read(c);
        let a = body(&store);
        let b = body(&s.store);
        eprintln!(
            "single GPUI update: A={a}, B={b}, shown={}",
            s.editor_session.read(c).snapshot.text_string()
        );
        assert_eq!((a, b), ("XAlpha".into(), "Bravo".into()));
    });
}
#[gpui_kit::test]
fn old_debounce_must_not_save_into_new_vault(cx: &mut TestAppContext) {
    if run_isolated("old_debounce_must_not_save_into_new_vault") {
        return;
    }
    cx.update(gpui_kit::init);
    let (a, b, store, repo, backups) = setup();
    let (ws, v) = cx.add_window_view(|w, c| {
        WriterWorkspace::new(store.clone(), repo, backups, a.clone(), w, c)
    });
    v.update(|_, c| ws.update(c, |s, c| edit(s, "XY", c)));
    v.run_until_parked();
    v.update(|w, c| ws.update(c, |s, c| switch(s, &b, w, c)));
    let before = v.update(|_, c| ws.read(c).repo.load_workspace_state().unwrap().caret_byte);
    v.executor()
        .advance_clock(std::time::Duration::from_millis(251));
    v.run_until_parked();
    let (after, shown) = v.update(|_, c| {
        let s = ws.read(c);
        (
            s.repo.load_workspace_state().unwrap().caret_byte,
            s.editor_session.read(c).selection.head.0,
        )
    });
    eprintln!("B caret on disk: {before} -> {after}; shown={shown}");
    assert_eq!(after, shown);
}
#[gpui_kit::test]
fn restore_workspace_state_in_destination(cx: &mut TestAppContext) {
    if run_isolated("restore_workspace_state_in_destination") {
        return;
    }
    cx.update(gpui_kit::init);
    let (a, b, store, repo, backups) = setup();
    let saved = WorkspaceState {
        active_group_id: GroupId("inbox".into()),
        active_sheet_id: Some(sid()),
        caret_byte: 3,
        show_library: false,
        show_sheet_list: false,
    };
    LibraryRepository::new(b.join("library.sqlite"))
        .save_workspace_state(&saved)
        .unwrap();
    let (ws, v) = cx.add_window_view(|w, c| {
        WriterWorkspace::new(store.clone(), repo, backups, a.clone(), w, c)
    });
    v.update(|w, c| ws.update(c, |s, c| switch(s, &b, w, c)));
    v.update(|_, c| {
        let s = ws.read(c);
        assert_eq!(s.repo.load_workspace_state().unwrap(), saved);
    });
}
#[gpui_kit::test]
fn failed_edit_must_not_disappear_on_vault_switch(cx: &mut TestAppContext) {
    if run_isolated("failed_edit_must_not_disappear_on_vault_switch") {
        return;
    }
    cx.update(gpui_kit::init);
    let (a, b, store, repo, backups) = setup();
    let (ws, v) = cx.add_window_view(|w, c| {
        WriterWorkspace::new(store.clone(), repo, backups, a.clone(), w, c)
    });
    store.set_faults(FaultInjector {
        simulate_disk_full: true,
        ..Default::default()
    });
    v.update(|_, c| ws.update(c, |s, c| edit(s, "X", c)));
    assert_eq!(body(&store), "Alpha");
    store.set_faults(FaultInjector::default());
    v.update(|w, c| ws.update(c, |s, c| switch(s, &b, w, c)));
    v.update(|w, c| ws.update(c, |s, c| switch(s, &a, w, c)));
    v.update(|_, c| {
        let s = ws.read(c);
        eprintln!("after A->B->A: save error={:?}", s.save_error);
        assert_eq!(s.editor_session.read(c).snapshot.text_string(), "XAlpha");
    });
}
#[gpui_kit::test]
fn external_folder_and_filter_must_not_survive_swapping_vault(cx: &mut TestAppContext) {
    if run_isolated("external_folder_and_filter_must_not_survive_swapping_vault") {
        return;
    }
    cx.update(gpui_kit::init);
    let (a, b, store, repo, backups) = setup();
    fs::write(a.join("only-a.md"), "A private test text").unwrap();
    let (ws, v) = cx.add_window_view(|w, c| {
        WriterWorkspace::new(store.clone(), repo, backups, a.clone(), w, c)
    });
    v.update(|w, c| {
        ws.update(c, |s, c| {
            s.external_folder_input
                .update(c, |i, c| i.set_value(a.display().to_string(), w, c));
            s.mount_external_folder(c);
            assert_eq!(s.external_files.len(), 1);
            s.sheet_filter_input
                .update(c, |i, c| i.set_value("Alpha", w, c));
            s.show_sheet_filter = true;
            switch(s, &b, w, c);
            eprintln!(
                "B filter {:?} mount from A={} files {:?}",
                s.sheet_filter_input.read(c).value(),
                s.external_mount_path.as_ref() == Some(&a),
                s.external_files
            );
            assert!(
                s.external_mount.is_none()
                    && s.external_files.is_empty()
                    && s.sheet_filter_input.read(c).value().is_empty()
            );
        })
    });
}
#[gpui_kit::test]
fn new_split_must_inherit_vault_preferences(cx: &mut TestAppContext) {
    if run_isolated("new_split_must_inherit_vault_preferences") {
        return;
    }
    cx.update(gpui_kit::init);
    let (a, _b, store, repo, backups) = setup();
    WriterPreferences {
        font_size_px: 23.,
        continuous_mode: false,
        show_math_image_preview: false,
        ..Default::default()
    }
    .save_to_vault(&a)
    .unwrap();
    let (ws, v) = cx.add_window_view(|w, c| {
        WriterWorkspace::new(store.clone(), repo, backups, a.clone(), w, c)
    });
    v.update(|_, c| {
        ws.update(c, |s, c| {
            s.toggle_split_editor(c);
            let p = s.editor_view.read(c);
            let q = s.secondary_view.as_ref().unwrap().read(c);
            assert_eq!(
                (p.font_size_px, p.continuous_mode, p.show_math_image_preview),
                (q.font_size_px, q.continuous_mode, q.show_math_image_preview)
            );
        })
    });
}
#[gpui_kit::test]
fn unsupported_preferences_must_not_be_overwritten(cx: &mut TestAppContext) {
    if run_isolated("unsupported_preferences_must_not_be_overwritten") {
        return;
    }
    cx.update(gpui_kit::init);
    let (a, b, store, repo, backups) = setup();
    let path = b.join("preferences.json");
    fs::write(
        &path,
        r#"{"schema_version":99,"future_field":"keep","theme":"dark"}"#,
    )
    .unwrap();
    let (ws, v) = cx.add_window_view(|w, c| {
        WriterWorkspace::new(store.clone(), repo, backups, a.clone(), w, c)
    });
    v.update(|w, c| {
        ws.update(c, |s, c| {
            switch(s, &b, w, c);
            s.prefs.font_size_px = 19.;
            s.apply_preferences_to_ui(true, c);
        })
    });
    let json = fs::read_to_string(&path).unwrap();
    eprintln!(
        "schema 99 after changing font: retained version={}, retained future_field={}",
        json.contains("99"),
        json.contains("future_field")
    );
    assert!(json.contains("future_field"));
}
#[gpui_kit::test]
fn bootstrap_pointer_failure_must_be_visible(cx: &mut TestAppContext) {
    if run_isolated("bootstrap_pointer_failure_must_be_visible") {
        return;
    }
    cx.update(gpui_kit::init);
    let (a, b, store, repo, backups) = setup();
    let path =
        PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").unwrap()).join("ulysses-rust/vault.json");
    let lock = path.with_extension("old");
    let prev = path.exists();
    if prev {
        fs::rename(&path, &lock).unwrap();
    }
    fs::create_dir_all(&path).unwrap();
    let (ws, v) = cx.add_window_view(|w, c| {
        WriterWorkspace::new(store.clone(), repo, backups, a.clone(), w, c)
    });
    v.update(|w, c| ws.update(c, |s, c| switch(s, &b, w, c)));
    let notice = v.update(|_, c| ws.read(c).prefs_notice.clone());
    let mismatch = resolve_active_vault_dir() != b;
    fs::remove_dir(&path).unwrap();
    if prev {
        fs::rename(lock, path).unwrap();
    }
    eprintln!("bootstrap pointer mismatch={mismatch}, notice={notice}");
    assert!(!mismatch || notice.to_lowercase().contains("fail"));
}

#[gpui_kit::test]
fn quick_open_never_reuses_a_page_across_vaults(cx: &mut TestAppContext) {
    if run_isolated("quick_open_never_reuses_a_page_across_vaults") {
        return;
    }
    cx.update(gpui_kit::init);
    let (a, b, store, repo, backups) = setup();
    let (ws, v) =
        cx.add_window_view(|w, c| WriterWorkspace::new(store, repo, backups, a.clone(), w, c));
    v.run_until_parked();
    for (path, expected) in [(&a, "Alpha"), (&b, "Bravo")] {
        if path == &b {
            v.update(|w, c| ws.update(c, |s, c| switch(s, &b, w, c)));
            v.run_until_parked();
        }
        v.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-o"
        } else {
            "ctrl-o"
        });
        v.run_until_parked();
        v.update(|w, c| {
            ws.update(c, |s, c| {
                assert_eq!(s.data_root, *path);
                let rows = s.quick_results("", w, c);
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].0.title, expected);
                assert_eq!(rows[0].0.sheet_id, sid());
            })
        });
        v.simulate_keystrokes("escape");
        v.run_until_parked();
    }
}

#[gpui_kit::test]
fn switching_to_a_retired_snapshot_does_not_recreate_it(cx: &mut TestAppContext) {
    if run_isolated("switching_to_a_retired_snapshot_does_not_recreate_it") {
        return;
    }
    cx.update(gpui_kit::init);
    let (a, _, store, repo, backups) = setup();
    let old = backups.create_backup(&store, 1, false).unwrap();
    backups.create_backup(&store, 2, false).unwrap();
    let path = a.join("backups").join(old.id);
    assert!(!path.exists());
    let (ws, v) =
        cx.add_window_view(|w, c| WriterWorkspace::new(store, repo, backups, a.clone(), w, c));
    v.update(|w, c| ws.update(c, |s, c| switch(s, &path, w, c)));
    v.run_until_parked();
    v.update(|_, c| {
        let s = ws.read(c);
        assert_eq!(s.data_root, a);
        assert!(s.prefs_notice.contains("Restore this backup"));
        assert!(!path.exists());
        assert_eq!(body(&s.store), "Alpha");
    });
}

#[gpui_kit::test]
fn occupied_destination_preserves_source_and_its_lease(cx: &mut TestAppContext) {
    if run_isolated("occupied_destination_preserves_source_and_its_lease") {
        return;
    }
    cx.update(gpui_kit::init);
    let (a, b, store, repo, backups) = setup();
    let owner = WriterStore::open_exclusive(&b).unwrap();
    let (ws, v) =
        cx.add_window_view(|w, c| WriterWorkspace::new(store, repo, backups, a.clone(), w, c));
    v.update(|w, c| {
        ws.update(c, |s, c| {
            switch(s, &b, w, c);
            assert_eq!(s.data_root, a);
            assert!(s.prefs_notice.contains("already open"));
            assert!(WriterStore::open_exclusive(&a).is_err());
            edit(s, "X", c);
        })
    });
    v.run_until_parked();
    v.update(|_, c| assert_eq!(body(&ws.read(c).store), "XAlpha"));
    assert_eq!(body(&owner), "Bravo");
    drop(owner);
    v.update(|w, c| ws.update(c, |s, c| switch(s, &b, w, c)));
    v.update(|_, c| assert_eq!(body(&ws.read(c).store), "Bravo"));
    assert_eq!(body(&WriterStore::open_exclusive(&a).unwrap()), "XAlpha");
}

#[gpui_kit::test]
fn browse_repository_export_restore_then_open_verified_vault(cx: &mut TestAppContext) {
    if run_isolated("browse_repository_export_restore_then_open_verified_vault") {
        return;
    }
    use writer_store::drive::VaultBundle;
    cx.update(gpui_kit::init);
    let (a, b, store, repo, backups) = setup();
    let root = a.parent().unwrap();
    let source = root.join("repository");
    fs::create_dir(&source).unwrap();
    let original = WriterStore::open(&b).unwrap();
    let scratch = root.join("scratch");
    let m = VaultBundle::create(&original, &scratch, 17).unwrap();
    let name = format!(
        "01-0123456789abcdef-0-{}-{}-11-1.bundle",
        m.digest, m.sha256
    );
    fs::rename(&scratch, source.join(name)).unwrap();
    let (ws, v) =
        cx.add_window_view(|w, c| WriterWorkspace::new(store, repo, backups, a.clone(), w, c));
    v.update(|w, c| ws.update(c, |s, c| s.open_backups(w, c)));
    v.simulate_keystrokes("r d");
    v.simulate_path_prompt_response(|options| {
        assert!(options.directories && !options.files && !options.multiple);
        Some(vec![source.clone()])
    });
    v.run_until_parked();
    v.simulate_keystrokes("v");
    v.run_until_parked();
    v.update(|_, c| {
        let s = ws.read(c);
        assert!(
            s.status_banner.contains("verified") || s.status_banner.contains("校验通过"),
            "{}",
            s.status_banner
        );
    });
    v.simulate_keystrokes("down e");
    let exported = root.join("独立包.bundle");
    v.simulate_new_path_selection(|_| Some(exported.clone()));
    v.run_until_parked();
    assert!(exported.is_file());
    fs::remove_dir_all(source).unwrap();
    v.simulate_keystrokes("f");
    v.simulate_path_prompt_response(|options| {
        assert!(options.files && !options.directories);
        Some(vec![exported])
    });
    v.run_until_parked();
    v.simulate_keystrokes("down r");
    v.simulate_new_path_selection(|_| None);
    v.run_until_parked();
    v.simulate_keystrokes("r");
    v.simulate_new_path_selection(|_| Some(a.clone()));
    v.run_until_parked();
    v.update(|_, c| {
        let s = ws.read(c);
        assert!(
            s.status_banner.contains("empty") || s.status_banner.contains("不会被覆盖"),
            "{}",
            s.status_banner
        );
        assert_eq!(body(&s.store), "Alpha");
    });
    let target = root.join("recovered");
    v.simulate_keystrokes("r");
    v.simulate_new_path_selection(|_| Some(target.clone()));
    v.run_until_parked();
    v.update(|_, c| {
        let s = ws.read(c);
        assert_eq!(s.data_root, a);
        assert!(
            target.join("library.sqlite").is_file(),
            "{}",
            s.status_banner
        );
    });
    v.simulate_keystrokes("o");
    v.run_until_parked();
    v.update(|_, c| {
        let s = ws.read(c);
        assert_eq!(s.data_root, target, "{}", s.status_banner);
        assert_eq!(body(&s.store), "Bravo");
        assert_eq!(VaultBundle::logical_digest(&s.store).unwrap(), m.digest);
        assert_eq!(body(&WriterStore::open(&a).unwrap()), "Alpha");
    });
}

#[gpui_kit::test]
fn recent_is_local_to_the_open_vault_even_with_matching_ids(cx: &mut TestAppContext) {
    if run_isolated("recent_is_local_to_the_open_vault_even_with_matching_ids") {
        return;
    }
    cx.update(gpui_kit::init);
    let (a, b, store, repo, backups) = setup();
    let other = SheetId("only-in-a".into());
    store
        .create_sheet(
            SheetSnapshot::new(other.clone(), GroupId("inbox".into()), "Second"),
            2,
        )
        .unwrap();
    let (ws, v) =
        cx.add_window_view(|w, c| WriterWorkspace::new(store, repo, backups, a.clone(), w, c));
    v.update(|_, c| {
        ws.update(c, |s, c| {
            s.open_sheet(sid(), c);
            s.open_sheet(other.clone(), c);
            s.editor_session
                .update(c, |e, _| e.set_selection(Selection::caret(ByteOffset(3))));
            assert_eq!(s.navigation.recent, [other.clone(), sid()]);
            let pack = a.join("offline");
            writer_store::drive::VaultBundle::create(&s.store, &pack, 20).unwrap();
            let restored = writer_store::drive::VaultBundle::restore(
                &pack,
                a.join("other-device"),
                writer_store::drive::MAX_BUNDLE_BYTES,
            )
            .unwrap();
            let state = LibraryRepository::new(restored.db_path())
                .load_workspace_with_extras()
                .unwrap();
            assert!(state.1.is_none());
        })
    });
    v.update(|w, c| ws.update(c, |s, c| switch(s, &b, w, c)));
    v.update(|_, c| assert_eq!(ws.read(c).navigation.recent, [sid()]));
    v.update(|w, c| ws.update(c, |s, c| switch(s, &a, w, c)));
    v.update(|_, c| {
        let s = ws.read(c);
        assert_eq!(s.navigation.recent, [other, sid()]);
        assert_eq!(s.editor_session.read(c).selection.head, ByteOffset(3));
    });
}

#[gpui_kit::test]
fn pending_handoff_may_cancel_or_switch_without_crossing_vaults(cx: &mut TestAppContext) {
    if run_isolated("pending_handoff_may_cancel_or_switch_without_crossing_vaults") {
        return;
    }
    cx.update(gpui_kit::init);
    let (a, b, store, repo, backups) = setup();
    let (ws, v) = cx.add_window_view(|w, c| {
        WriterWorkspace::new(store.clone(), repo, backups, a.clone(), w, c)
    });
    v.update(|w, c| {
        ws.update(c, |s, c| {
            s.sync.pause_bound_test_vault();
            edit(s, "X", c);
            switch(s, &b, w, c);
            assert_eq!(s.data_root, a);
            assert_eq!(body(&store), "XAlpha");
            assert!(s.sync.waiting_to_leave());
        })
    });
    v.simulate_keystrokes("escape");
    v.update(|w, c| {
        ws.update(c, |s, c| {
            assert!(!s.sync.waiting_to_leave());
            assert_eq!(s.data_root, a);
            edit(s, "Y", c);
            switch(s, &b, w, c);
            assert!(s.sync.waiting_to_leave());
        })
    });
    v.simulate_keystrokes("l");
    v.run_until_parked();
    v.update(|_, c| {
        let s = ws.read(c);
        assert_eq!(s.data_root, b);
        assert!(!s.sync.waiting_to_leave());
        assert_eq!(body(&store), "XYAlpha");
        assert_eq!(body(&s.store), "Bravo");
    });
}
