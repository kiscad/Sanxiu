use super::*;
use gpui_kit::{TestAppContext, VisualTestContext};

pub(crate) struct FixtureDir(pub(super) PathBuf);
impl Drop for FixtureDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
pub(crate) fn setup(
    cx: &mut TestAppContext,
) -> (Entity<WriterWorkspace>, &mut VisualTestContext, FixtureDir) {
    setup_with_middle(cx, "beta".into())
}
fn setup_with_middle(
    cx: &mut TestAppContext,
    middle: String,
) -> (Entity<WriterWorkspace>, &mut VisualTestContext, FixtureDir) {
    setup_platform(cx, middle, gpui_kit::OperatingSystem::Linux)
}

pub(crate) fn setup_platform(
    cx: &mut TestAppContext,
    middle: String,
    os: gpui_kit::OperatingSystem,
) -> (Entity<WriterWorkspace>, &mut VisualTestContext, FixtureDir) {
    cx.set_platform_info(gpui_kit::PlatformInfo {
        os,
        target: gpui_kit::PlatformTarget::Native,
    });
    cx.update(|c| {
        gpui_kit::init(c);
        writer_ui::editor_element::init_editor_keybindings(c);
    });
    let root = std::env::temp_dir().join(format!("writer-review-{}", uuid::Uuid::new_v4()));
    let store = Arc::new(WriterStore::open(&root).unwrap());
    let repo = LibraryRepository::new(store.db_path());
    let backups = BackupManager::new(root.join("backups")).unwrap();
    for name in ["alpha", "beta", "gamma"] {
        store
            .create_sheet(
                SheetSnapshot::new(
                    SheetId(name.into()),
                    GroupId("inbox".into()),
                    if name == "beta" { &middle } else { name },
                ),
                now_secs(),
            )
            .unwrap();
    }
    let (workspace, v) = cx
        .add_window_view(|w, ctx| WriterWorkspace::new(store, repo, backups, root.clone(), w, ctx));
    v.run_until_parked();
    v.update(|w, c| {
        workspace.update(c, |ws, c| {
            ws.open_sheet(ws.sheets[0].id.clone(), c);
            let editor = ws.editor_session.read(c);
            w.focus(&editor.focus_handle.clone(), c);
            ws.editor_session.update(c, |s, c| {
                s.set_selection(Selection::caret(ByteOffset(s.snapshot.len_bytes())));
                c.notify();
            });
        });
    });
    v.run_until_parked();
    (workspace, v, FixtureDir(root))
}
#[gpui_kit::test]
fn stream_real_workspace_next(cx: &mut TestAppContext) {
    let (ws, v, _root) = setup(cx);
    v.simulate_keystrokes("right");
    v.run_until_parked();
    v.update(|_, c| {
        let ws = ws.read(c);
        assert_eq!(ws.active_sheet_id.as_ref(), Some(&ws.sheets[1].id));
        assert_eq!(ws.editor_session.read(c).selection.head, ByteOffset(0));
    });
}

#[gpui_kit::test]
fn merge_active_first_then_type(cx: &mut TestAppContext) {
    let (ws, v, _root) = setup(cx);
    let (sid, merged) = v.update(|_, c| {
        ws.update(c, |ws, c| {
            let ids: Vec<_> = ws.sheets[0..2].iter().map(|e| e.id.clone()).collect();
            assert_eq!(Some(&ids[0]), ws.active_sheet_id.as_ref());
            ws.selected_sheets = ids.clone();
            ws.merge_selected_sheets(c);
            let merged = ws.store.load_sheet(&ids[0]).unwrap().text_string();
            assert_eq!(merged, format!("{}\n\n{}", ids[0].0, ids[1].0));
            (ids[0].clone(), merged)
        })
    });
    v.run_until_parked();
    v.simulate_keystrokes("home x");
    v.run_until_parked();
    v.update(|_, c| {
        let ws = ws.read(c);
        let view = ws.editor_session.read(c).snapshot.text_string();
        let disk = ws.store.load_sheet(&sid).unwrap().text_string();
        assert_eq!((view, disk), (format!("x{merged}"), format!("x{merged}")));
    });
}

#[gpui_kit::test]
fn split_must_refresh_peer_and_stream(cx: &mut TestAppContext) {
    let (ws, v, _root) = setup(cx);
    v.update(|_, c| {
        ws.update(c, |ws, c| {
            ws.toggle_split_editor(c);
            ws.editor_session.update(c, |s, c| {
                s.set_selection(Selection::caret(ByteOffset(2)));
                c.notify()
            });
            ws.split_active_sheet(c);
        })
    });
    v.run_until_parked();
    v.update(|_, c| {
        let ws = ws.read(c);
        let left = ws.editor_session.read(c);
        let right = ws.secondary_session.as_ref().unwrap().read(c);
        let stream = &ws.editor_view.read(c).stream_sheets;
        assert_eq!(left.snapshot.len_bytes(), 2);
        assert_eq!(
            (right.snapshot.text_string(), stream.len()),
            (left.snapshot.text_string(), ws.sheets.len())
        );
    });
}

#[gpui_kit::test]
fn dashboard_toggle_favorite_targets_displayed_sheet(cx: &mut TestAppContext) {
    let (ws, v, _root) = setup(cx);
    v.update(|_, c| {
        ws.update(c, |ws, c| {
            ws.open_sheet_in_secondary(ws.sheets[1].id.clone(), c);
            ws.active_editor_pane = EditorPaneSide::Secondary;
            ws.show_dashboard = true;
            c.notify();
        })
    });
    v.run_until_parked();
    v.update(|_, c| {
        ws.update(c, |ws, c| {
            let dashboard_target = ws
                .target_editor_session(ws.active_editor_pane)
                .read(c)
                .snapshot
                .id
                .clone();
            assert_ne!(Some(&dashboard_target), ws.active_sheet_id.as_ref());
            ws.handle_dashboard_action(DashboardAction::ToggleFavorite, c);
            let primary = ws
                .store
                .load_sheet(ws.active_sheet_id.as_ref().unwrap())
                .unwrap();
            let secondary = ws.store.load_sheet(&dashboard_target).unwrap();
            assert_eq!((primary.favorite, secondary.favorite), (false, true));
        })
    });
}

#[gpui_kit::test]
fn sidebar_sections_follow_the_note_and_shortcuts(cx: &mut TestAppContext) {
    let source = "# 学习\n## 学习\n::复习::\n![示例](example.png)\n";
    let (ws, v, _root) = setup_with_middle(cx, source.into());
    v.simulate_resize(size(px(1360.), px(840.)));
    v.simulate_keystrokes("ctrl-4");
    v.run_until_parked();
    for section in ["note-Outline", "note-Tags", "note-aggregate"] {
        assert!(v.debug_bounds(section).is_some(), "{section}");
    }
    for section in ["note-Annotations", "note-Elements"] {
        assert!(v.debug_bounds(section).is_none(), "{section}");
    }
    v.update(|_, c| {
        ws.update(c, |s, c| s.open_sheet(SheetId("beta".into()), c));
    });
    v.run_until_parked();
    for (section, entry, keys, anchor) in [
        ("note-Outline", "note-Outline-1", "ctrl-shift-3", "学习"),
        (
            "note-Annotations",
            "note-Annotations-0",
            "ctrl-shift-5",
            "::复习",
        ),
        ("note-Elements", "note-Elements-0", "ctrl-shift-4", "!["),
    ] {
        let header = v.debug_bounds(section).expect(section);
        v.simulate_click(header.center(), Default::default());
        v.run_until_parked();
        assert!(v.debug_bounds(entry).is_none(), "{entry}");
        v.simulate_keystrokes(keys);
        v.run_until_parked();
        let link = v.debug_bounds(entry).expect(entry);
        v.simulate_click(link.center(), Default::default());
        v.run_until_parked();
        v.update(|_, c| {
            let editor = ws.read(c).editor_session.read(c);
            assert_eq!(
                editor.selection.head,
                ByteOffset(source.rfind(anchor).unwrap()),
                "{entry}"
            );
        });
    }
    let add = v.debug_bounds("dash-add-kw").unwrap();
    v.simulate_click(add.center(), Default::default());
    v.run_until_parked();
    v.simulate_input("电路");
    v.simulate_keystrokes("enter");
    v.run_until_parked();
    v.update(|_, c| {
        let repo = &ws.read(c).repo;
        assert_eq!(
            repo.keywords_for_sheet(&SheetId("beta".into())).unwrap(),
            ["电路"]
        );
    });
    let tags = v.debug_bounds("note-Tags").unwrap();
    v.simulate_click(tags.center(), Default::default());
    v.run_until_parked();
    assert!(v.debug_bounds("dash-add-kw").is_none());
    v.simulate_keystrokes("ctrl-4 ctrl-shift-2 ctrl-shift-6");
    v.run_until_parked();
    assert!(v.debug_bounds("dashboard-pane").is_none());
}

#[gpui_kit::test]
fn quick_open_keyboard_activation(cx: &mut TestAppContext) {
    let (ws, v, _root) = setup(cx);
    v.simulate_keystrokes("ctrl-o");
    v.run_until_parked();
    v.simulate_input("beta");
    v.run_until_parked();
    v.simulate_keystrokes("enter");
    v.run_until_parked();
    v.update(|_, c| {
        let ws = ws.read(c);
        let query = ws.quick_open_input.read(c).value().to_string();
        let text = ws.editor_session.read(c).snapshot.text_string();
        assert_eq!(
            (query, ws.overlay, text),
            ("beta".into(), OverlayMode::None, "beta".into())
        );
    });
}
#[gpui_kit::test]
fn export_does_not_type_into_body(cx: &mut TestAppContext) {
    let (ws, v, _root) = setup(cx);
    v.simulate_keystrokes("ctrl-6");
    v.run_until_parked();
    let text = v.update(|_, c| {
        let ws = ws.read(c);
        assert_eq!(ws.overlay, OverlayMode::ExportDialog);
        ws.editor_session.read(c).snapshot.text_string()
    });
    v.simulate_input("hello");
    v.run_until_parked();
    v.update(|_, c| {
        let ws = ws.read(c);
        assert_eq!(ws.editor_session.read(c).snapshot.text_string(), text);
    });
}
#[gpui_kit::test]
fn trash_in_secondary(cx: &mut TestAppContext) {
    let (ws, v, _root) = setup(cx);
    v.update(|window, c| {
        ws.update(c, |ws, c| {
            ws.open_sheet_in_secondary(ws.sheets[1].id.clone(), c);
            ws.active_editor_pane = EditorPaneSide::Secondary;
            let sec = ws.secondary_session.as_ref().unwrap();
            window.focus(&sec.read(c).focus_handle.clone(), c);
        });
    });
    v.run_until_parked();
    v.simulate_keystrokes("ctrl-backspace");
    v.run_until_parked();
    v.update(|_, c| {
        let ws = ws.read(c);
        let trashed = ws.repo.list_trashed_sheets().unwrap();
        let trashed_ids: Vec<_> = trashed.iter().map(|r| r.id.0.clone()).collect();
        assert!(
            !trashed_ids.contains(&"alpha".into()),
            "Trashed {trashed_ids:?} while editing beta"
        );
    });
}
#[gpui_kit::test]
fn trash_view_must_clear_active_sheet(cx: &mut TestAppContext) {
    let (ws, v, _root) = setup(cx);
    v.update(|_, c| {
        ws.update(c, |ws, c| {
            ws.select_library_view(LibraryFilterView::Trash, c)
        })
    });
    v.run_until_parked();
    v.update(|_, c| {
        let ws = ws.read(c);
        assert_eq!(
            (
                ws.sheets.len(),
                ws.editor_session.read(c).snapshot.text_string(),
                ws.active_sheet_id.clone()
            ),
            (0, String::new(), None)
        );
    });
}
#[gpui_kit::test]
fn split_uses_focused_primary_after_ctrl_3(cx: &mut TestAppContext) {
    let (ws, v, _root) = setup(cx);
    v.update(|window, c| {
        ws.update(c, |ws, c| {
            ws.open_sheet_in_secondary(ws.sheets[1].id.clone(), c);
            ws.active_editor_pane = EditorPaneSide::Secondary;
            let sec = ws.secondary_session.as_ref().unwrap();
            window.focus(&sec.read(c).focus_handle.clone(), c);
        });
    });
    v.run_until_parked();
    v.simulate_keystrokes("ctrl-3");
    v.run_until_parked();
    v.update(|w, c| assert!(ws.read(c).editor_session.read(c).focus_handle.is_focused(w)));
    v.simulate_keystrokes("home right ctrl-shift-b");
    v.run_until_parked();
    v.update(|_, c| {
        let ws = ws.read(c);
        let primary = ws
            .store
            .load_sheet(&ws.sheets.iter().find(|s| s.id.0 == "alpha").unwrap().id)
            .unwrap();
        let secondary = ws
            .store
            .load_sheet(&ws.sheets.iter().find(|s| s.id.0 == "beta").unwrap().id)
            .unwrap();
        assert_eq!(
            (primary.text_string(), secondary.text_string()),
            ("a".into(), "beta".into())
        );
    });
}
#[gpui_kit::test]
fn find_keyboard_activation(cx: &mut TestAppContext) {
    let (ws, v, _root) = setup(cx);
    v.simulate_keystrokes("home ctrl-f");
    v.run_until_parked();
    v.simulate_input("a");
    v.run_until_parked();
    v.simulate_keystrokes("enter");
    v.run_until_parked();
    v.update(|_, c| {
        let ws = ws.read(c);
        let query = ws.find_input.read(c).value().to_string();
        let selected = ws.editor_session.read(c).selected_text();
        assert_eq!(
            (query, ws.overlay, selected, ws.find_hit_index),
            ("a".into(), OverlayMode::FindReplace, "a".into(), Some(0))
        );
    });
}

#[gpui_kit::test]
fn preferences_must_not_write_behind_dialog(cx: &mut TestAppContext) {
    let (ws, v, _root) = setup(cx);
    v.update(|w, c| ws.update(c, |s, c| s.open_preferences_dialog(w, c)));
    v.run_until_parked();
    v.simulate_keystrokes("z y");
    v.run_until_parked();
    v.update(|_, c| {
        let ws = ws.read(c);
        assert_eq!(ws.overlay, OverlayMode::PreferencesDialog);
        assert_eq!(ws.editor_session.read(c).snapshot.text_string(), "alpha");
        assert_eq!(
            ws.store
                .load_sheet(&SheetId("alpha".into()))
                .unwrap()
                .text_string(),
            "alpha"
        );
    });
}

#[gpui_kit::test]
fn preferences_cannot_trash_the_open_document(cx: &mut TestAppContext) {
    let (ws, v, _root) = setup(cx);
    v.update(|w, c| ws.update(c, |s, c| s.open_preferences_dialog(w, c)));
    v.run_until_parked();
    v.simulate_keystrokes("ctrl-backspace");
    v.run_until_parked();
    v.update(|_, c| assert!(ws.read(c).repo.list_trashed_sheets().unwrap().is_empty()));
}

// Regression for the 1360x840 one-line-card layout. Recalibrate the click if that layout changes.
#[gpui_kit::test]
fn shift_range_must_use_visible_ids(cx: &mut TestAppContext) {
    let (ws, v, _root) = setup_with_middle(cx, "hidden".into());
    v.simulate_resize(size(px(1360.), px(840.)));
    v.update(|w, c| {
        ws.update(c, |s, c| {
            s.show_sheet_filter = true;
            // alpha and gamma match. beta does not.
            s.sheet_filter_input
                .update(c, |input, c| input.set_value("a".to_string(), w, c));
            assert_eq!(s.sheets[1].title, "hidden");
            assert_eq!(s.sheets[1].id.0, "beta");
            c.notify();
        })
    });
    v.run_until_parked();
    let bounds = v
        .debug_bounds("sheet-gamma")
        .expect("second visible row must be gamma");
    assert!(
        bounds.contains(&gpui_kit::point(px(309.), px(179.))),
        "second row {bounds:?}"
    );
    v.simulate_click(
        gpui_kit::point(px(309.), px(179.)),
        gpui_kit::Modifiers {
            shift: true,
            ..Default::default()
        },
    );
    v.run_until_parked();
    v.update(|_, c| {
        let ws = ws.read(c);
        assert!(
            ws.selected_sheets.iter().any(|s| s.0 == "gamma"),
            "check second-row click coordinates: {:?}",
            ws.selected_sheets
        );
        assert_eq!(
            ws.build_current_export_preview().0.plan.included_ids,
            vec![SheetId("alpha".into()), SheetId("gamma".into())]
        );
    });
}

#[gpui_kit::test]
fn workspace_boundary_round_trip_100(cx: &mut TestAppContext) {
    let (ws, v, _root) = setup(cx);
    for _ in 0..100 {
        for (key, id, byte) in [("right", "beta", 0), ("left", "alpha", 5)] {
            v.simulate_keystrokes(key);
            v.run_until_parked();
            v.update(|_, cx| {
                let s = ws.read(cx);
                assert_eq!(s.active_sheet_id.as_ref().unwrap().0, id);
                assert_eq!(s.editor_session.read(cx).selection.head, ByteOffset(byte));
            });
        }
    }
    v.simulate_input("终");
    v.run_until_parked();
    v.update(|_, cx| {
        let s = ws.read(cx);
        let snap = s.store.load_sheet(&SheetId("alpha".into())).unwrap();
        assert_eq!(snap.text_string(), "alpha终");
        assert_eq!(snap.rev.0, 1);
    });
}

#[gpui_kit::test]
fn compact_writing_mode_roundtrip(cx: &mut TestAppContext) {
    let (ws, v, _root) = setup(cx);
    for (w, h) in [(1360., 840.), (1024., 768.), (880., 620.), (640., 480.)] {
        v.simulate_resize(size(px(w), px(h)));
        v.run_until_parked();
        let badge = v.debug_bounds("sanxiu-brand").expect("app icon");
        assert_eq!(badge.size, size(px(26.), px(26.)));
        assert_eq!(badge.left(), px(10.));
        assert!(badge.right() <= v.debug_bounds("btn-library").unwrap().left());
        for id in ["btn-win-close", "btn-win-max", "btn-more", "btn-new-sheet"] {
            let b = v
                .debug_bounds(id)
                .expect("toolbar action must stay on screen");
            assert!(
                b.left() >= px(0.) && b.right() <= px(w) && b.size.width >= px(30.),
                "{id} at {b:?}"
            );
        }
        for id in ["btn-backups", "btn-preferences", "btn-export"] {
            assert!(
                v.debug_bounds(id).is_none(),
                "unexpected action {id} on the title bar"
            );
        }
        v.simulate_keystrokes("ctrl-.");
        v.run_until_parked();
        v.update(|_, cx| {
            let s = ws.read(cx);
            assert!(!s.show_toolbar && !s.show_sheet_list && !s.show_library);
            assert!(s.editor_view.read(cx).hide_chrome);
        });
        v.simulate_keystrokes("escape");
        v.run_until_parked();
        v.update(|_, cx| {
            let s = ws.read(cx);
            assert!(s.show_toolbar && s.show_sheet_list && s.show_library);
            assert!(!s.editor_view.read(cx).hide_chrome);
            assert_eq!(s.editor_session.read(cx).selection.head, ByteOffset(5));
        });
    }
}

#[gpui_kit::test]
fn language_contrast_and_keyboard_navigation(cx: &mut TestAppContext) {
    let (ws, v, root) = setup(cx);
    let chinese = v.update(|_, cx| ws.read(cx).ui.chinese);
    for keys in ["f10 up up up enter", "f10 up up enter"] {
        v.simulate_keystrokes(keys);
        v.run_until_parked();
    }
    let stored = WriterPreferences::try_load_from_vault(&root.0).unwrap();
    assert_eq!(stored.chinese, Some(!chinese));
    assert!(stored.high_contrast);
    v.simulate_keystrokes("ctrl-enter down enter");
    v.run_until_parked();
    v.update(|w, cx| {
        let s = ws.read(cx);
        assert_eq!(s.active_sheet_id.as_ref().unwrap().0, "beta");
        assert!(s.editor_session.read(cx).focus_handle.is_focused(w));
    });
}

#[gpui_kit::test]
fn receipt_diagnostics_omit_body(cx: &mut TestAppContext) {
    let (ws, v, root) = setup(cx);
    v.update(|_, cx| {
        ws.update(cx, |s, cx| {
            s.editor_session.update(cx, |ed, cx| {
                for input in ["PRIVATE", "-NOTE", "-END"] {
                    assert!(ed.insert_text_plain(input, "edit"));
                }
                cx.notify();
            });
            assert!(s.saved(cx));
            let log = s.diagnostics_text(cx);
            assert!(log.starts_with(&crate::build_info::version()));
            assert_eq!(log.matches("Committed").count(), 3);
            assert_eq!(log.matches("Queued").count(), 3);
            for data in [
                "alpha",
                "PRIVATE",
                "-NOTE",
                "-END",
                root.0.to_str().unwrap(),
            ] {
                assert!(!log.contains(data));
            }
            let disk = s.store.load_sheet(&SheetId("alpha".into())).unwrap();
            assert_eq!(disk.text_string(), "alphaPRIVATE-NOTE-END");
            assert_eq!(disk.rev.0, 3);
        })
    });
}

#[gpui_kit::test]
fn failed_batch_retries_without_skipping_or_duplicating(cx: &mut TestAppContext) {
    use writer_store::writer_queue::FaultInjector;
    let (ws, v, _root) = setup(cx);
    for after_commit in [false, true] {
        v.update(|_, cx| {
            ws.update(cx, |s, cx| {
                s.store.set_faults(FaultInjector {
                    simulate_disk_full: !after_commit,
                    fail_after_commit_before_ack: after_commit,
                    ..Default::default()
                });
                s.editor_session.update(cx, |ed, cx| {
                    for x in ["X", "Y", "Z"] {
                        assert!(ed.insert_text_plain(x, "text"));
                    }
                    cx.notify();
                });
                assert!(!s.saved(cx));
                let id = SheetId("alpha".into());
                assert!(s.save_error.is_some());
                assert!(
                    s.saves
                        .drafts
                        .get(&id)
                        .unwrap()
                        .text_string()
                        .ends_with("XYZ")
                );
                s.store.set_faults(Default::default());
                s.retry_saves(cx);
                assert!(s.saved(cx), "{:?}", s.save_error);
                s.retry_saves(cx);
                let snap = s.store.load_sheet(&id).unwrap();
                assert_eq!(snap.rev.0, if after_commit { 6 } else { 3 });
                assert_eq!(
                    snap.text_string(),
                    if after_commit {
                        "alphaXYZXYZ"
                    } else {
                        "alphaXYZ"
                    }
                );
                assert!(s.saves.drafts.is_empty());
            })
        });
    }
}

#[gpui_kit::test]
fn create_paste_first_key_and_reopen(cx: &mut TestAppContext) {
    let (ws, v, root) = setup(cx);
    v.simulate_keystrokes("ctrl-enter ctrl-n");
    v.run_until_parked();
    v.simulate_input("早晨");
    v.run_until_parked();
    let id = v.update(|w, cx| {
        ws.update(cx, |s, cx| {
            assert!(s.editor_session.read(cx).focus_handle.is_focused(w));
            assert!(s.saved(cx));
            let id = s.command_target().unwrap();
            assert_eq!(s.sheets[0].id, id);
            assert_eq!(s.sheets[1].id.0, "alpha");
            assert_eq!(s.selected_sheets, std::slice::from_ref(&id));
            id
        })
    });
    let s = WriterStore::open(&root.0).unwrap();
    assert_eq!(s.load_sheet(&id).unwrap().text_string(), "早晨");
    let rows = LibraryRepository::new(s.db_path())
        .list_sheets_in_group(&GroupId("inbox".into()))
        .unwrap();
    assert_eq!(rows[0].id, id);
}

#[gpui_kit::test]
fn new_sheet_uses_the_target_groups_own_sort_mode(cx: &mut TestAppContext) {
    let (ws, v, _root) = setup(cx);
    let group = GroupId("chapter".into());
    v.update(|w, cx| {
        ws.update(cx, |s, cx| {
            s.repo.create_group(group.clone(), "Chapter", None).unwrap();
            s.store
                .create_sheet(
                    SheetSnapshot::new(SheetId("old".into()), group.clone(), "Apple"),
                    now_secs(),
                )
                .unwrap();
            let title = SortMode::Title { reversed: false };
            s.repo.set_group_sort_mode(&group, title).unwrap();
            s.create_sheet_in_group(Some(group.clone()), w, cx);
            assert_eq!(s.active_group_id, group);
            assert_eq!(s.sort_mode, title);
        });
    });
    v.simulate_input("Zebra");
    v.run_until_parked();
    v.update(|_, cx| {
        ws.update(cx, |s, cx| {
            assert!(s.saved(cx));
            let new_id = s.command_target().unwrap();
            s.refresh_lists();
            assert_eq!(s.sheets[0].title, "Apple");
            assert_eq!(s.sheets[1].id, new_id);
            s.repo
                .set_group_sort_mode(&group, SortMode::Manual)
                .unwrap();
            s.refresh_lists();
            assert_eq!(s.sheets[0].id, new_id);
            assert_eq!(s.sheets[1].title, "Apple");
        });
    });
}

#[gpui_kit::test]
fn compact_panels_and_edge_reveal_are_reachable(cx: &mut TestAppContext) {
    let (ws, v, _root) = setup(cx);
    v.simulate_resize(size(px(640.), px(480.)));
    v.run_until_parked();
    for (keys, selector) in [
        ("ctrl-1", "library-pane"),
        ("ctrl-2", "sheets-pane"),
        ("ctrl-4", "dashboard-pane"),
        ("ctrl-enter", "sheets-pane"),
        ("ctrl-enter", "library-pane"),
        ("enter", "sheets-pane"),
    ] {
        v.simulate_keystrokes(keys);
        v.run_until_parked();
        let b = v.debug_bounds(selector).expect(selector);
        assert!(
            b.left() >= px(0.) && b.right() <= px(640.) && b.size.width >= px(150.),
            "{selector} at {b:?}"
        );
    }
    v.simulate_keystrokes("enter ctrl-.");
    v.run_until_parked();
    v.simulate_mouse_move(gpui_kit::point(px(200.), px(2.)), None, Default::default());
    v.run_until_parked();
    assert!(v.debug_bounds("btn-win-close").is_some());
    v.simulate_mouse_move(gpui_kit::point(px(200.), px(90.)), None, Default::default());
    v.run_until_parked();
    v.update(|_, cx| assert!(!ws.read(cx).ui.peek));
    v.simulate_keystrokes("escape");
    v.simulate_resize(size(px(1360.), px(840.)));
    v.run_until_parked();
    for pane in ["library-pane", "sheets-pane", "dashboard-pane"] {
        assert!(v.debug_bounds(pane).is_some(), "{pane}");
    }
}

#[gpui_kit::test]
fn crossing_selected_stream_keeps_scope_and_anchor(cx: &mut TestAppContext) {
    let (ws, v, _root) = setup(cx);
    let ids = vec![SheetId("alpha".into()), SheetId("gamma".into())];
    v.update(|_, cx| {
        ws.update(cx, |s, cx| {
            s.selected_sheets = ids.clone();
            s.sync_continuous_stream(cx);
            cx.notify();
        })
    });
    v.run_until_parked();
    v.simulate_keystrokes("right");
    v.run_until_parked();
    v.update(|_, cx| {
        let s = ws.read(cx);
        assert_eq!(s.active_sheet_id.as_ref(), Some(&ids[1]));
        assert_eq!(s.list.anchor.as_ref(), Some(&ids[0]));
        assert_eq!(s.build_current_export_preview().0.plan.included_ids, ids);
    });
}

#[gpui_kit::test]
fn receipt_before_sidebar_refresh_can_merge_edited_first_row(cx: &mut TestAppContext) {
    let (ws, v, _root) = setup(cx);
    v.update(|_, cx| {
        ws.update(cx, |s, cx| {
            let ids = vec![SheetId("alpha".into()), SheetId("beta".into())];
            s.editor_session.update(cx, |ed, cx| {
                assert!(ed.insert_text_plain("X", "edit"));
                cx.notify();
            });
            s.open_sheet(ids[1].clone(), cx);
            s.selected_sheets = ids.clone();
            s.merge_selected_sheets(cx);
            assert_eq!(
                s.store.load_sheet(&ids[0]).unwrap().text_string(),
                "alphaX\n\nbeta"
            );
        })
    });
}

#[gpui_kit::test]
fn cancel_save_wait_restores_modal_focus_without_executing_action(cx: &mut TestAppContext) {
    let (ws, v, _root) = setup(cx);
    v.update(|w, cx| {
        ws.update(cx, |s, cx| {
            s.open_preferences_dialog(w, cx);
            let f = s.vault_path_input.read(cx).focus_handle(cx);
            w.focus(&f, cx);
            s.close_window(w, cx);
            assert!(s.waiting_for_save);
            let event = gpui_kit::KeyDownEvent {
                keystroke: gpui_kit::Keystroke::parse("escape").unwrap(),
                is_held: false,
                prefer_character_input: false,
            };
            s.handle_shell_key_down(&event, w, cx);
            assert!(!s.waiting_for_save);
            assert!(f.is_focused(w));
        })
    });
    v.run_until_parked();
    v.update(|_, cx| assert!(ws.read(cx).overlay == OverlayMode::PreferencesDialog));
}

#[gpui_kit::test]
fn changing_preferences_by_keyboard_cannot_steal_editor_input(cx: &mut TestAppContext) {
    let (ws, v, _root) = setup(cx);
    v.simulate_resize(size(px(640.), px(480.)));
    v.simulate_keystrokes("ctrl-, ctrl-tab ctrl-tab");
    v.run_until_parked();
    v.update(|_, cx| assert!(ws.read(cx).prefs_tab == PrefsTab::Markdown));
    for _ in 0..16 {
        v.simulate_keystrokes("tab");
        v.run_until_parked();
        v.update(|w, cx| {
            let s = ws.read(cx);
            assert!(!s.editor_session.read(cx).focus_handle.is_focused(w));
            assert!(s.overlay == OverlayMode::PreferencesDialog);
        });
    }
    v.simulate_keystrokes("ctrl-shift-tab escape");
    v.simulate_input("稿");
    v.run_until_parked();
    v.update(|_, cx| {
        let s = ws.read(cx);
        assert!(s.prefs_tab == PrefsTab::FontsTheme);
        assert_eq!(s.editor_session.read(cx).snapshot.text_string(), "alpha稿");
    });
}

#[gpui_kit::test]
fn repeated_shift_arrows_extend_and_contract_the_visible_range(cx: &mut TestAppContext) {
    let (ws, v, _root) = setup(cx);
    v.simulate_keystrokes("ctrl-enter shift-down shift-down");
    v.run_until_parked();
    v.update(|_, cx| assert_eq!(ws.read(cx).selected_sheets.len(), 3));
    v.simulate_keystrokes("shift-up");
    v.run_until_parked();
    v.update(|_, cx| {
        assert_eq!(
            ws.read(cx).selected_sheets,
            vec![SheetId("alpha".into()), SheetId("beta".into())]
        )
    });
    v.simulate_keystrokes("down enter");
    v.run_until_parked();
    v.update(|_, cx| assert_eq!(ws.read(cx).command_target(), Some(SheetId("gamma".into()))));
}

#[gpui_kit::test]
fn writing_filter_glue_split_export_restore_and_reopen(cx: &mut TestAppContext) {
    let (ws, v, root) = setup(cx);
    v.simulate_resize(size(px(1360.), px(840.)));
    v.simulate_keystrokes("ctrl-n");
    v.run_until_parked();
    let long = format!(
        "# 山谷手记\n{}\n",
        "沿途的溪水流向江边，远山笼罩在雾中。".repeat(96)
    );
    v.update(|_, cx| {
        ws.read(cx).editor_session.clone().update(cx, |ed, cx| {
            assert!(ed.insert_text_plain(&long, "Long paragraph"));
            cx.notify();
        })
    });
    v.run_until_parked();
    let first = v.update(|_, cx| {
        ws.update(cx, |s, cx| {
            s.editor_session.update(cx, |ed, cx| {
                assert!(ed.insert_footnote());
                cx.notify();
            });
            s.command_target().unwrap()
        })
    });
    v.simulate_input("小溪旁++内部评价++");
    v.simulate_keystrokes("ctrl-enter enter");
    v.simulate_keystrokes("/");
    v.update(|_, cx| assert!(ws.read(cx).editor_session.read(cx).slash_menu.is_some()));
    // Table is the first entry in the intentionally compact slash picker.
    v.simulate_keystrokes("enter");
    v.update(|_, cx| assert!(ws.read(cx).editor_session.read(cx).active_table.is_some()));
    v.simulate_input("第一格");
    v.simulate_keystrokes("tab");
    v.simulate_input("第二格");
    v.simulate_keystrokes("ctrl-enter");
    v.run_until_parked();
    v.update(|w, cx| {
        ws.update(cx, |s, cx| {
            assert!(s.saved(cx));
            assert_eq!(s.store.load_sheet(&first).unwrap().objects.len(), 2);
            s.toggle_split_editor(cx);
            s.active_editor_pane = EditorPaneSide::Secondary;
            s.focus_editor(w, cx);
        })
    });
    v.simulate_keystrokes("ctrl-home");
    v.simulate_input("序言");
    v.simulate_keystrokes("enter");
    v.run_until_parked();
    v.update(|w, cx| {
        ws.update(cx, |s, cx| {
            assert!(s.saved(cx));
            assert!(
                s.editor_session
                    .read(cx)
                    .snapshot
                    .text_string()
                    .starts_with("序言")
            );
            assert_eq!(
                s.editor_session.read(cx).snapshot.rev,
                s.secondary_session.as_ref().unwrap().read(cx).snapshot.rev
            );
            s.toggle_split_editor(cx);
            s.create_new_sheet(w, cx);
        })
    });
    v.simulate_input("山谷续章");
    v.run_until_parked();
    let second = v.update(|_, cx| {
        ws.update(cx, |s, cx| {
            assert!(s.saved(cx));
            s.command_target().unwrap()
        })
    });
    v.simulate_keystrokes("ctrl-l");
    v.simulate_input("山谷");
    v.run_until_parked();
    v.simulate_keystrokes("enter up shift-down");
    v.run_until_parked();
    let target = root.0.join("restored");
    let expected = v.update(|_, cx| {
        ws.update(cx, |s, cx| {
            assert_eq!(s.list.visible.len(), 2);
            // The newer draft starts the group. Glue follows visible order.
            assert_eq!(s.selected_sheets, vec![second.clone(), first.clone()]);
            s.glue_selected_sheets(cx);
            s.sheet_filter_off();
            s.open_sheet(first.clone(), cx);
            s.editor_session.update(cx, |ed, cx| {
                ed.set_selection(Selection::caret(ByteOffset("序言\n".len())));
                cx.notify();
            });
            s.split_active_sheet(cx);
            let chains = s.repo.list_all_glued_chains().unwrap();
            assert_eq!(chains.len(), 1);
            assert_eq!(chains[0].len(), 3);
            assert_eq!(chains[0][0], second);
            assert_eq!(chains[0][1], first);
            let (ir, text, _) = s.build_current_export_preview();
            assert_eq!(ir.plan.included_ids, chains[0]);
            for phrase in ["序言", "山谷手记", "小溪旁", "第一格", "第二格", "山谷续章"]
            {
                assert!(text.contains(phrase), "missing {phrase}");
            }
            assert!(!text.contains("内部评价"));
            let backup = s.backups.create_backup(&s.store, now_secs(), true).unwrap();
            let restored = s.backups.restore_full_library(&backup.id, &target).unwrap();
            let tail = restored.load_sheet(&chains[0][2]).unwrap();
            assert_eq!(tail.objects.len(), 2);
            assert!(tail.objects.iter().any(
                |o| matches!(&o.kind,ObjectKind::Footnote{body} if body.source.contains("内部评价"))
            ));
            chains[0].clone()
        })
    });
    let reopened = WriterStore::open(&target).unwrap();
    let repo = LibraryRepository::new(reopened.db_path());
    assert_eq!(
        repo.list_all_glued_chains().unwrap(),
        vec![expected.clone()]
    );
    assert_eq!(
        delivery::export_cli(&repo, first).unwrap(),
        delivery::export_cli(&repo, second).unwrap()
    );
    assert_eq!(reopened.load_sheet(&expected[2]).unwrap().objects.len(), 2);
}

#[gpui_kit::test]
fn manual_edit_reads_one_summary_and_no_neighbor_documents(cx: &mut TestAppContext) {
    let (ws, v, _root) = setup(cx);
    let before = v.update(|_, cx| ws.read(cx).repo.read_stats());
    v.simulate_keystrokes("x y");
    v.run_until_parked();
    v.update(|_, cx| ws.update(cx, |s, cx| assert!(s.saved(cx))));
    v.run_until_parked();
    v.executor()
        .advance_clock(std::time::Duration::from_millis(251));
    v.run_until_parked();
    v.update(|_, cx| {
        let s = ws.read(cx);
        let after = s.repo.read_stats();
        assert_eq!(s.sheets[0].head_rev, 2);
        assert_eq!(after.summary_queries, before.summary_queries + 1);
        assert_eq!(after.summary_rows, before.summary_rows + 1);
        assert_eq!(after.sheet_batches, before.sheet_batches);
        assert_eq!(after.sheet_bytes, before.sheet_bytes);
        assert_eq!(after.quick_queries, before.quick_queries);
        assert_eq!(after.search_queries, before.search_queries);
    });
}

#[gpui_kit::test]
fn editing_away_a_match_never_redirects_the_next_keystroke(cx: &mut TestAppContext) {
    let (ws, v, _root) = setup(cx);
    v.simulate_keystrokes("ctrl-l a");
    v.run_until_parked();
    v.update(|_, cx| {
        let s = ws.read(cx);
        assert!(s.show_sheet_filter);
        assert_eq!(s.list.visible.len(), 3);
    });
    v.simulate_keystrokes("enter enter ctrl-a x");
    v.run_until_parked();
    v.update(|_, cx| ws.update(cx, |s, cx| assert!(s.saved(cx))));
    v.run_until_parked();
    v.executor()
        .advance_clock(std::time::Duration::from_millis(251));
    v.run_until_parked();
    v.simulate_keystrokes("y");
    v.run_until_parked();
    v.update(|_, cx| {
        ws.update(cx, |s, cx| {
            assert!(!s.show_sheet_filter);
            assert!(s.saved(cx));
            assert_eq!(s.command_target(), Some(SheetId("alpha".into())));
            for (name, text) in [("alpha", "xy"), ("beta", "beta"), ("gamma", "gamma")] {
                assert_eq!(
                    s.store
                        .load_sheet(&SheetId(name.into()))
                        .unwrap()
                        .text_string(),
                    text
                );
            }
        })
    });
}

#[gpui_kit::test]
fn quick_open_reuses_completed_pages_only_until_close_or_save(cx: &mut TestAppContext) {
    let (ws, v, _root) = setup(cx);
    v.simulate_keystrokes("ctrl-o");
    v.run_until_parked();
    let reads =
        |v: &mut VisualTestContext| v.update(|_, cx| ws.read(cx).repo.read_stats().quick_queries);
    let before = reads(v);
    // GPUI's input widget binds SelectAll for the host even with a simulated Linux workspace.
    let select_all = if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    };
    for key in ["a", "b", "a"] {
        v.simulate_keystrokes(&format!("{select_all} {key}"));
        v.run_until_parked();
    }
    assert_eq!(reads(v), before + 2);
    v.simulate_keystrokes("escape ctrl-o");
    v.run_until_parked();
    assert_eq!(reads(v), before + 3);
    v.update(|w, cx| {
        ws.update(cx, |s, cx| {
            assert_eq!(s.quick_results("a", w, cx).len(), 3);
            s.editor_session.update(cx, |ed, cx| {
                ed.set_selection(Selection {
                    head: ByteOffset(ed.snapshot.len_bytes()),
                    ..Selection::caret(ByteOffset(0))
                });
                assert!(ed.insert_text_plain("x", "edit"));
                cx.notify();
            });
            assert!(s.saved(cx));
            cx.notify();
        })
    });
    v.run_until_parked();
    assert_eq!(reads(v), before + 4);
    v.update(|w, cx| {
        ws.update(cx, |s, cx| {
            assert_eq!(s.quick_results("a", w, cx).len(), 2);
        })
    });
}

#[gpui_kit::test]
fn group_pins_stay_first_for_every_sort_and_do_not_leak_into_other_views(cx: &mut TestAppContext) {
    let (ws, v, _root) = setup(cx);
    v.update(|window, cx| {
        ws.update(cx, |s, cx| {
            let inbox = GroupId("inbox".into());
            let alpha = SheetId("alpha".into());
            let beta = SheetId("beta".into());
            let gamma = SheetId("gamma".into());
            let group = LibraryFilterView::Group(inbox.clone());
            s.request_pin(gamma.clone(), true, window, cx);
            assert_eq!(s.library_view, group);
            assert_eq!(s.active_sheet_id, Some(alpha.clone()));
            assert_eq!(s.editor_session.read(cx).snapshot.id, alpha);
            assert_eq!(s.sheets[0].id, gamma);
            for reversed in [false, true] {
                for mode in [
                    SortMode::Title { reversed },
                    SortMode::CreatedAt { reversed },
                    SortMode::UpdatedAt { reversed },
                ] {
                    s.repo.set_group_sort_mode(&inbox, mode).unwrap();
                    s.refresh_lists();
                    assert_eq!(s.sheets[0].id, gamma);
                    assert!(s.sheets[0].pinned);
                    if matches!(mode, SortMode::Title { .. }) {
                        assert_eq!(&s.sheets[1].id, if reversed { &beta } else { &alpha });
                    }
                }
            }
            s.library_view = LibraryFilterView::All;
            s.refresh_lists();
            s.sort_mode = SortMode::Title { reversed: false };
            s.resort();
            assert_eq!(s.sheets[0].id, alpha);
            assert_eq!(s.sheets[2].id, gamma);
            s.request_pin(gamma.clone(), false, window, cx);
            assert!(s.repo.sheet_summary(&gamma).unwrap().pinned);
            s.library_view = group;
            s.refresh_lists();
            s.request_pin(gamma.clone(), false, window, cx);
            assert!(!s.repo.sheet_summary(&gamma).unwrap().pinned);
        })
    });
}

#[gpui_kit::test]
fn replacement_detaches_both_editors_and_invalidates_their_history(cx: &mut TestAppContext) {
    let (ws, v, _root) = setup(cx);
    v.update(|w, cx| {
        ws.update(cx, |s, cx| {
            s.toggle_split_editor(cx);
            let primary = s.editor_session.clone();
            let peer = s.secondary_session.as_ref().unwrap().clone();
            primary.update(cx, |ed, cx| {
                assert!(ed.insert_text_plain("x", "edit"));
                cx.notify();
            });
            assert!(s.saved(cx));
            assert_eq!(peer.read(cx).history.undo_len(), 1);
            let generation = s.generation;
            s.reload_replaced_vault(true, w, cx);
            assert_ne!(s.generation, generation);
            assert_ne!(s.editor_session, primary);
            assert_ne!(s.secondary_session.as_ref(), Some(&peer));
            assert_eq!(s.editor_session.read(cx).history.undo_len(), 0);
            // A detached old editor can still notify a queued observer.
            for stale in [primary, peer] {
                stale.update(cx, |ed, cx| {
                    assert!(ed.undo());
                    cx.notify();
                });
                s.observe_edits(stale, cx);
            }
            assert!(s.saved(cx));
            assert_eq!(
                s.store
                    .load_sheet(&SheetId("alpha".into()))
                    .unwrap()
                    .text_string(),
                "alphax"
            );
        })
    });
    v.run_until_parked();
    v.update(|_, cx| {
        assert_eq!(
            ws.read(cx).editor_session.read(cx).snapshot.text_string(),
            "alphax"
        )
    });
}

#[gpui_kit::test]
fn rejected_same_revision_draft_survives_retry_and_reopens_without_overwriting(
    cx: &mut TestAppContext,
) {
    use writer_store::drive::{MAX_BUNDLE_BYTES, VaultBundle};
    let (ws, v, source) = setup_with_middle(cx, "from Aba".into());
    let scratch = tempfile::tempdir().unwrap();
    let incoming = scratch.path().join("incoming");
    let id = SheetId("beta".into());
    let remote = WriterStore::open(scratch.path().join("remote")).unwrap();
    remote
        .create_sheet(
            SheetSnapshot::new(id.clone(), GroupId("inbox".into()), "from Abc"),
            1,
        )
        .unwrap();
    VaultBundle::create(&remote, &incoming, 2).unwrap();
    v.update(|_, cx| {
        ws.update(cx, |s, cx| {
            s.open_sheet(id.clone(), cx);
            assert_eq!(s.editor_session.read(cx).snapshot.text_string(), "from Aba");
            let another = WriterStore::open(&source.0).unwrap();
            let digest = VaultBundle::logical_digest(&another).unwrap();
            VaultBundle::apply(&another, &incoming, &digest, MAX_BUNDLE_BYTES).unwrap();
            s.editor_session.update(cx, |ed, cx| {
                ed.set_selection(Selection::caret(ByteOffset(8)));
                assert!(ed.insert_text_plain("x", "type"));
                cx.notify();
            });
            assert!(!s.saved(cx));
            assert_eq!(
                s.editor_session.read(cx).snapshot.text_string(),
                "from Abax"
            );
            s.retry_saves(cx);
            assert!(!s.saved(cx));
            assert_eq!(s.store.load_sheet(&id).unwrap().text_string(), "from Abc");
            assert!(
                VaultBundle::create(&s.store, scratch.path().join("must-not-publish"), 3).is_err()
            );
            s.save_copy_at(scratch.path().to_owned(), cx);
        })
    });
    v.run_until_parked();
    v.update(|w, cx| {
        ws.update(cx, |s, cx| {
            assert!(s.saves.recovery.is_some(), "{}", s.status_banner);
            s.open_recovery_copy(w, cx);
        })
    });
    v.run_until_parked();
    let reopened = v.update(|_, cx| {
        ws.update(cx, |s, cx| {
            assert_ne!(s.data_root, source.0, "{}", s.status_banner);
            assert_eq!(
                s.editor_session.read(cx).snapshot.text_string(),
                "from Abax"
            );
            assert!(s.save_error.is_none());
            s.editor_session.update(cx, |ed, cx| {
                ed.set_selection(Selection::caret(ByteOffset(9)));
                assert!(ed.insert_text_plain("续写", "type"));
                cx.notify();
            });
            assert!(s.saved(cx));
            s.data_root.clone()
        })
    });
    assert_eq!(
        WriterStore::open(&reopened)
            .unwrap()
            .load_sheet(&id)
            .unwrap()
            .text_string(),
        "from Abax续写"
    );
    assert_eq!(
        WriterStore::open(&source.0)
            .unwrap()
            .load_sheet(&id)
            .unwrap()
            .text_string(),
        "from Abc"
    );
    assert_eq!(remote.load_sheet(&id).unwrap().text_string(), "from Abc");
}

#[gpui_kit::test]
fn removing_active_favorite_waits_for_the_child_draft(cx: &mut TestAppContext) {
    use gpui_kit::EntityInputHandler;
    let (ws, v, _root) = setup(cx);
    v.simulate_resize(size(px(1360.), px(840.)));
    let text = "保留脚注正文";
    v.update(|w, c| {
        ws.update(c, |ws, c| {
            let id = ws.active_sheet_id.clone().unwrap();
            ws.set_favorite(&id, true, c);
            ws.select_library_view(LibraryFilterView::Favorites, c);
            ws.editor_session.update(c, |s, c| {
                assert!(s.insert_footnote());
                s.replace_text_in_range(None, text, w, c);
            });
        })
    });
    v.run_until_parked();
    let row = v.debug_bounds("sheet-alpha").unwrap().center();
    v.simulate_mouse_down(row, MouseButton::Right, Default::default());
    v.simulate_mouse_up(row, MouseButton::Right, Default::default());
    v.run_until_parked();
    let favorite = v.debug_bounds("ctx-sheet-fav").unwrap();
    v.simulate_click(favorite.center(), Default::default());
    v.run_until_parked();
    v.update(|_, c| {
        ws.update(c, |ws, c| {
            assert!(ws.context_menu.is_none());
            let id = ws.active_sheet_id.clone().unwrap();
            let beta = SheetId("beta".into());
            for count in [1, 2] {
                if count == 2 {
                    ws.set_favorite(&beta, true, c);
                    ws.handle_dashboard_action(DashboardAction::ToggleFavorite, c);
                }
                assert_eq!(ws.sheets.len(), count);
                assert_eq!(ws.active_sheet_id.as_ref(), Some(&id));
                assert!(ws.repo.sheet_summary(&id).unwrap().favorite);
                let s = ws.editor_session.read(c);
                assert!(s.snapshot.favorite);
                assert!(s.child_dirty());
                assert_eq!(s.active_footnote.as_ref().unwrap().draft_body, text);
            }
            ws.set_favorite(&beta, false, c);
            assert_eq!(ws.sheets.len(), 1);
            ws.editor_session.update(c, |s, _| s.close_footnote(true));
            ws.set_favorite(&id, false, c);
            assert!(ws.sheets.is_empty());
            assert!(ws.active_sheet_id.is_none());
            let saved = ws.store.load_sheet(&id).unwrap();
            assert!(!saved.favorite);
            assert!(matches!(&saved.objects[0].kind,
                writer_core::ObjectKind::Footnote {body} if body.source == text));
        })
    });
}
