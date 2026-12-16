use super::*;
use gpui_kit::TestAppContext;
use writer_store::writer_queue::FaultInjector;

struct TempRoot(PathBuf);

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn with_workspace(
    cx: &mut TestAppContext,
    callback: impl FnOnce(&mut WriterWorkspace, &mut Window, &mut Context<WriterWorkspace>),
) {
    cx.update(gpui_kit::init);
    let root = std::env::temp_dir().join(format!("review_writer_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&root).unwrap();
    let _guard = TempRoot(root.clone());
    let store = Arc::new(WriterStore::open(&root).unwrap());
    let repo = LibraryRepository::new(store.db_path());
    let backups = BackupManager::new(root.join("backup")).unwrap();
    store
        .create_sheet(
            SheetSnapshot::new(
                SheetId("left".into()),
                GroupId("inbox".into()),
                "# Left\n\n**one**\n\n    indent",
            ),
            1,
        )
        .unwrap();
    store
        .create_sheet(
            SheetSnapshot::new(
                SheetId("right".into()),
                GroupId("inbox".into()),
                "# Right\n\ntwo",
            ),
            2,
        )
        .unwrap();
    let (workspace, vcx) = cx.add_window_view(|window, cx| {
        WriterWorkspace::new(store, repo, backups, root.clone(), window, cx)
    });
    vcx.run_until_parked();
    vcx.update(|window, app| {
        workspace.update(app, |ws, cx| {
            ws.open_sheet(SheetId("left".into()), cx);
            callback(ws, window, cx);
        })
    });
    drop(workspace);
}

#[gpui_kit::test]
fn plain_export_cannot_keep_format_markers(cx: &mut TestAppContext) {
    with_workspace(cx, |ws, _, _| {
        ws.export_format = ExportFormatKind::PlainText;
        let (ir, txt, _) = ws.build_current_export_preview();
        assert_eq!(txt, ir.plain_text);
    });
}

#[gpui_kit::test]
fn secondary_export_target(cx: &mut TestAppContext) {
    with_workspace(cx, |ws, _, cx| {
        let id = SheetId("right".into());
        ws.open_sheet_in_secondary(id.clone(), cx);
        ws.active_editor_pane = EditorPaneSide::Secondary;
        let (ir, txt, _) = ws.build_current_export_preview();
        assert_eq!(ir.plan.included_ids, vec![id], "{txt:?}");
    });
}

#[gpui_kit::test]
fn project_seed_is_atomic(cx: &mut TestAppContext) {
    with_workspace(cx, |ws, window, cx| {
        ws.open_new_project_dialog(window, cx);
        ws.store.set_faults(FaultInjector {
            simulate_disk_full: true,
            ..Default::default()
        });
        ws.confirm_create_project(cx);
        assert!(
            ws.repo.list_projects().unwrap().is_empty(),
            "{} | projects {} | sheets in project main {}",
            ws.status_banner,
            ws.projects.len(),
            ws.sheets.len()
        );
    });
}

#[gpui_kit::test]
fn external_import_requires_fresh_snapshot(cx: &mut TestAppContext) {
    with_workspace(cx, |ws, window, cx| {
        let path = ws.data_root.join("external");
        std::fs::create_dir(&path).unwrap();
        let file = path.join("f.md");
        std::fs::write(&file, "Original").unwrap();
        ws.open_external_folder_dialog(window, cx);
        ws.external_folder_input.update(cx, |i, cx| {
            i.set_value(path.display().to_string(), window, cx)
        });
        ws.mount_external_folder(cx);
        std::fs::write(&file, "After").unwrap();
        ws.import_external_file_as_sheet("f.md".into(), cx);
        assert_eq!(
            ws.editor_session.read(cx).snapshot.text_string(),
            "After",
            "{}",
            ws.status_banner
        );
    });
}
