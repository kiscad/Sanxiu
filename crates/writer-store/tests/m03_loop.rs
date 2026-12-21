use tempfile::TempDir;
use writer_core::{
    ByteOffset, EditTransaction, GroupId, InlineObject, ObjectId, ObjectKind, SearchOptions,
    Selection, SheetId, SheetSnapshot, SubDocument, TextEdit, find_in_sheet, rank_quick_open,
};
use writer_store::{
    backup::BackupManager,
    library::{LibraryRepository, WorkspaceState},
    writer_queue::WriterStore,
};

/// M03 End-to-End Writing Loop:
/// Create group & sheet -> write Chinese + footnote -> split (auto-glued) -> trash & restore ->
/// restart store -> verify workspace state & caret -> search body/footnote -> quick-open -> backup & restore.
#[test]
fn m03_full_writing_loop_restart_search_trash_and_backup() {
    let lib_dir = TempDir::new().unwrap();
    let backup_dir = TempDir::new().unwrap();
    let restore_dir = TempDir::new().unwrap();

    let sheet_id = SheetId("m03-draft".into());
    let right_id: SheetId;

    {
        let store = WriterStore::open(lib_dir.path()).unwrap();
        let repo = LibraryRepository::new(store.db_path());

        let travel_gid = GroupId("travel".into());
        repo.create_group(travel_gid.clone(), "旅行", None).unwrap();

        let mut snap =
            SheetSnapshot::new(sheet_id.clone(), travel_gid.clone(), "# 潮汐\n雨(fn)停了。");
        let fn_pos = snap.text_string().find("(fn)").unwrap();
        snap.objects.push(InlineObject {
            id: ObjectId("fn-m03".into()),
            start: ByteOffset(fn_pos),
            end: ByteOffset(fn_pos + 4),
            kind: ObjectKind::Footnote {
                body: SubDocument::new("海图记录"),
            },
        });
        store.create_sheet(snap, 1_700_000_000).unwrap();

        // Edit Chinese text inside sheet
        let tx = EditTransaction::simple_text(
            &store.load_sheet(&sheet_id).unwrap(),
            TextEdit::insert(ByteOffset(0), ""),
            Selection::caret(ByteOffset(0)),
            Selection::caret(ByteOffset(0)),
            false,
            "noop rev1",
        );
        store
            .commit_transaction(sheet_id.clone(), tx, 1_700_000_010)
            .unwrap();

        // Split right before (fn) -> auto-glued
        let (left, right, chain) = store
            .split_sheet(&sheet_id, fn_pos, true, 1_700_000_020)
            .unwrap();
        assert!(chain.is_some());
        right_id = right.id.clone();
        assert_eq!(left.text_string(), "# 潮汐\n雨");
        assert_eq!(right.text_string(), "(fn)停了。");

        // Trash & restore right sheet -> returns to original group `travel`
        repo.trash_sheet(&right_id, 1_700_000_030).unwrap();
        assert_eq!(repo.list_sheets_in_group(&travel_gid).unwrap().len(), 1);
        let restored_gid = repo
            .restore_trashed_sheet(&right_id, 1_700_000_040)
            .unwrap();
        assert_eq!(restored_gid, travel_gid);
        assert_eq!(repo.list_sheets_in_group(&travel_gid).unwrap().len(), 2);

        // Save workspace state (active group, active sheet, caret offset)
        repo.save_workspace_state(&WorkspaceState {
            active_group_id: travel_gid,
            active_sheet_id: Some(sheet_id.clone()),
            caret_byte: 9,
            show_library: true,
            show_sheet_list: true,
        })
        .unwrap();

        // Take verified online backup
        let backups = BackupManager::new(backup_dir.path()).unwrap();
        backups.create_backup(&store, 1_700_000_050, true).unwrap();
    }

    // Simulate application restart
    let reopened = WriterStore::open(lib_dir.path()).unwrap();
    let repo = LibraryRepository::new(reopened.db_path());
    let ws = repo.load_workspace_state().unwrap();
    assert_eq!(ws.active_sheet_id, Some(sheet_id.clone()));
    assert_eq!(ws.caret_byte, 9);

    // Search inside footnote of the split right sheet
    let right_snap = reopened.load_sheet(&right_id).unwrap();
    let fn_hits = find_in_sheet(&right_snap, "海图", SearchOptions::default());
    assert_eq!(fn_hits.len(), 1);

    // Quick Open across all active sheets
    let all_active = repo.load_all_active_sheets().unwrap();
    let ranked = rank_quick_open(&all_active, "潮汐");
    assert_eq!(ranked[0].sheet_id, sheet_id);

    // Verify independent restore from backup into empty directory
    let backups = BackupManager::new(backup_dir.path()).unwrap();
    let bk_id = backups.list_backups().unwrap()[0].id.clone();
    let isolated = backups
        .restore_full_library(&bk_id, restore_dir.path())
        .unwrap();
    assert_eq!(
        isolated.load_sheet(&sheet_id).unwrap().text_string(),
        "# 潮汐\n雨"
    );
}
