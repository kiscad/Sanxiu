use super::*;
use gpui_kit::TestAppContext;
struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn setup() -> (Scratch, Arc<WriterStore>, LibraryRepository, BackupManager) {
    let dir = Scratch(std::env::temp_dir().join(format!("ur3-{}", uuid::Uuid::new_v4())));
    std::fs::create_dir(&dir.0).unwrap();
    let store = Arc::new(WriterStore::open(&dir.0).unwrap());
    let repo = LibraryRepository::new(store.db_path());
    let backups = BackupManager::new(dir.0.join("backups")).unwrap();
    for (i, (g, id, text)) in [
        ("inbox", "a", "aa"),
        ("inbox", "b", "bb"),
        ("other", "c", "cc"),
    ]
    .into_iter()
    .enumerate()
    {
        store
            .create_sheet(
                SheetSnapshot::new(SheetId(id.into()), GroupId(g.into()), text),
                i as i64,
            )
            .unwrap();
    }
    (dir, store, repo, backups)
}
#[gpui_kit::test]
fn merge_then_type_xy(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let (dir, store, repo, backups) = setup();
    let (ws, vcx) = cx.add_window_view(|w, c| {
        WriterWorkspace::new(store.clone(), repo, backups, dir.0.clone(), w, c)
    });
    let a = SheetId("a".into());
    vcx.update(|_, cx| {
        ws.update(cx, |s, cx| {
            assert_eq!(s.active_sheet_id, Some(a.clone()));
            s.selected_sheets.push(SheetId("b".into()));
            s.merge_selected_sheets(cx);
            eprintln!(
                "merge: selected {:?}, disk {:?}, memory {:?}",
                s.selected_sheets,
                store.load_sheet(&a).unwrap().text_string(),
                s.editor_session.read(cx).snapshot.text_string()
            );
        })
    });
    vcx.update(|_, cx| {
        ws.update(cx, |s, cx| {
            s.editor_session.update(cx, |sess, cx| {
                assert!(sess.insert_text_plain("X", "probe"));
                cx.notify();
            })
        })
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        ws.update(cx, |s, cx| {
            s.editor_session.update(cx, |sess, cx| {
                assert!(sess.insert_text_plain("Y", "probe"));
                cx.notify();
            })
        })
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        ws.update(cx, |s, cx| {
            eprintln!(
                "after typing: memory {:?} disk {:?} surface error {:?}",
                s.editor_session.read(cx).snapshot.text_string(),
                store.load_sheet(&a).unwrap().text_string(),
                s.save_error
            );
            assert_eq!(store.load_sheet(&a).unwrap().text_string(), "XYaa\n\nbb");
        })
    });
}

#[gpui_kit::test]
fn merge_three_across_groups_must_be_atomic(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let (dir, store, repo, backups) = setup();
    let (ws, vcx) = cx.add_window_view(|w, c| {
        WriterWorkspace::new(store.clone(), repo, backups, dir.0.clone(), w, c)
    });
    vcx.update(|_, cx| {
        ws.update(cx, |s, cx| {
            s.select_library_view(LibraryFilterView::All, cx);
            s.selected_sheets = ["a", "b", "c"].map(|x| SheetId(x.into())).to_vec();
            s.merge_selected_sheets(cx);
            eprintln!(
                "{}; remaining active {:?}",
                s.status_banner,
                s.repo
                    .list_all_sheet_summaries()
                    .unwrap()
                    .iter()
                    .map(|x| &x.id)
                    .collect::<Vec<_>>()
            );
            assert_eq!(
                store
                    .load_sheet(&SheetId("a".into()))
                    .unwrap()
                    .text_string(),
                "aa"
            );
        })
    });
}
#[gpui_kit::test]
fn deleting_group_must_clear_active_editor(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let (dir, store, repo, backups) = setup();
    let (ws, vcx) = cx.add_window_view(|w, c| {
        WriterWorkspace::new(store.clone(), repo, backups, dir.0.clone(), w, c)
    });
    vcx.update(|_, cx| {
        ws.update(cx, |s, cx| {
            let g = GroupId("other".into());
            s.select_library_view(LibraryFilterView::Group(g.clone()), cx);
            s.delete_group_node(g, cx);
            eprintln!(
                "group {:?} active {:?} body {:?}",
                s.active_group_id,
                s.active_sheet_id,
                s.editor_session.read(cx).snapshot.text_string()
            );
            assert_ne!(s.active_sheet_id, Some(SheetId("c".into())));
        })
    });
}
#[gpui_kit::test]
fn glue_two_different_sheets(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let (dir, store, repo, backups) = setup();
    let (ws, vcx) = cx.add_window_view(|w, c| {
        WriterWorkspace::new(store.clone(), repo, backups, dir.0.clone(), w, c)
    });
    vcx.update(|_, cx| {
        ws.update(cx, |s, cx| {
            s.selected_sheets.push(SheetId("b".into()));
            s.glue_selected_sheets(cx);
            eprintln!("{}", s.status_banner);
            assert_eq!(s.repo.list_all_glued_chains().unwrap().len(), 1);
        })
    });
}
