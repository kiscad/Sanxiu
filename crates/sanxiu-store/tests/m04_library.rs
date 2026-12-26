use tempfile::TempDir;
use sanxiu_core::{
    ByteOffset, EditTransaction, FilterCombinator, FilterCondition, FilterDefinition, GroupId,
    Selection, SheetId, SheetSnapshot, SortMode, TextEdit, TextFieldScope, project_multi_selection,
};
use sanxiu_store::{library::LibraryRepository, schema::StoreError, writer_queue::WriterStore};

#[test]
fn new_drafts_precede_reordered_and_restored_sheets_without_renumbering() {
    let dir = TempDir::new().unwrap();
    let store = WriterStore::open(dir.path()).unwrap();
    let repo = LibraryRepository::new(store.db_path());
    let group = GroupId("inbox".into());
    let sheet = |name: &str| SheetSnapshot::new(SheetId(name.into()), group.clone(), name);
    let rows = || repo.list_sheets_in_group(&group).unwrap();
    for name in ["a", "b"] {
        store.create_sheet(sheet(name), 5).unwrap();
    }
    repo.reorder_sheets(&group, &[sheet("b").id, sheet("a").id])
        .unwrap();
    let original = rows();
    let draft = sheet("draft");
    store.create_sheet_at_start(draft.clone(), 5).unwrap();
    repo.trash_sheet(&draft.id, 6).unwrap();
    // Simultaneous creation and even a backwards clock must not break order.
    store.create_sheet_at_start(sheet("newer"), 4).unwrap();
    repo.restore_trashed_sheet(&draft.id, 7).unwrap();
    let current = rows();
    assert_eq!(current[0].id.0, "newer");
    assert_eq!(current[1].id, draft.id);
    assert_eq!(&current[2..], &original);
}

/// T09: On F1 layout (旅行 -> N1, 东岸 -> N2, 其他 -> N3), create a persistent "城市" filter
/// under 旅行 (matches N1 & N2, excludes N3), move filter into 东岸 (matches only N2),
/// then add AND "雨" condition (matches empty). Deleting filter does not delete sheets.
#[test]
fn t09_persistent_filter_scoping_move_and_short_cjk_search() {
    let dir = TempDir::new().unwrap();
    let store = WriterStore::open(dir.path()).unwrap();
    let repo = LibraryRepository::new(store.db_path());

    let travel = GroupId("travel".into());
    let east = GroupId("east".into());
    let other = GroupId("other".into());
    repo.create_group(travel.clone(), "旅行", None).unwrap();
    repo.create_group(east.clone(), "东岸", Some(travel.clone()))
        .unwrap();
    repo.create_group(other.clone(), "其他", None).unwrap();

    let now = 1_700_800_000i64;
    let n1_id = SheetId("N1".into());
    let n2_id = SheetId("N2".into());
    let n3_id = SheetId("N3".into());
    store
        .create_sheet(
            SheetSnapshot::new(n1_id.clone(), travel.clone(), "雨中写信"),
            now - 8 * 86_400,
        )
        .unwrap();
    store
        .create_sheet(SheetSnapshot::new(n2_id.clone(), east.clone(), "海风"), now)
        .unwrap();
    store
        .create_sheet(SheetSnapshot::new(n3_id.clone(), other.clone(), "雨"), now)
        .unwrap();

    repo.add_keyword_to_sheet("notes", &n1_id, "雨", "#3b82f6")
        .unwrap();
    repo.add_keyword_to_sheet("notes", &n1_id, "城市", "#10b981")
        .unwrap();
    repo.add_keyword_to_sheet("notes", &n2_id, "城市", "#10b981")
        .unwrap();

    // 1. Filter under 旅行 for keyword "城市" -> N1 and N2 (N3 excluded)
    let mut filter = FilterDefinition::new(
        "flt-city",
        "城市过滤",
        Some(travel.clone()),
        FilterCombinator::All,
        vec![FilterCondition::KeywordMatches {
            keywords: vec!["城市".into()],
            match_all: false,
            negated: false,
        }],
    );
    repo.save_filter(&filter).unwrap();
    let res1 = repo.evaluate_filter(&filter, now).unwrap();
    let ids1: Vec<_> = res1.iter().map(|s| s.id.0.as_str()).collect();
    assert_eq!(ids1, vec!["N1", "N2"]);

    // 2. Move filter into 东岸 -> only N2
    filter.parent_group_id = Some(east.clone());
    repo.save_filter(&filter).unwrap();
    let res2 = repo.evaluate_filter(&filter, now).unwrap();
    assert_eq!(res2.len(), 1);
    assert_eq!(res2[0].id, n2_id);

    // 3. Add AND condition text contains "雨" -> empty
    filter.conditions.push(FilterCondition::TextContains {
        needle: "雨".into(),
        field: TextFieldScope::Any,
        negated: false,
    });
    let res3 = repo.evaluate_filter(&filter, now).unwrap();
    assert!(res3.is_empty());

    // 4. Delete filter -> sheets remain untouched
    repo.delete_filter("flt-city").unwrap();
    assert_eq!(repo.list_sheets_in_group(&east).unwrap().len(), 1);
}

/// T10: Project Templates drag-in/out always copies, project duplication creates independent IDs,
/// archiving a project rejects all writes (commit/split) while remaining readable/exportable,
/// and group cycle moves are rejected.
#[test]
fn t10_projects_templates_copy_duplication_and_archive_readonly() {
    let dir = TempDir::new().unwrap();
    let store = WriterStore::open(dir.path()).unwrap();
    let repo = LibraryRepository::new(store.db_path());

    let proj = repo
        .create_project(GroupId("P".into()), "海岛手记")
        .unwrap();
    let now = 1_700_800_000i64;

    // Seed template T in Extras/Templates
    let tmpl_id = SheetId("T".into());
    store
        .create_sheet(
            SheetSnapshot::new(
                tmpl_id.clone(),
                proj.templates_group_id.clone(),
                "# 章节模板\n待写",
            ),
            now,
        )
        .unwrap();

    // Dragging template T into main group COPIES it; original T remains in Templates
    let copied_id = repo
        .transfer_sheet_between_groups(&tmpl_id, &proj.main_group_id, now + 1)
        .unwrap();
    assert_ne!(copied_id, tmpl_id);
    assert_eq!(
        repo.list_sheets_in_group(&proj.templates_group_id)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        repo.list_sheets_in_group(&proj.main_group_id)
            .unwrap()
            .len(),
        1
    );

    // Duplicate project P -> new project has fresh sheet IDs
    let (dup_proj_id, id_map) = repo
        .duplicate_project(&proj.project_id, "海岛手记 副本", now + 2)
        .unwrap();
    assert_ne!(dup_proj_id, proj.project_id);
    assert!(id_map.contains_key(&copied_id));
    assert_ne!(id_map.get(&copied_id).unwrap(), &copied_id);

    // Archive original project P -> all writes to sheets inside P MUST be rejected with ReadOnly
    repo.set_node_archived(&proj.project_id, true).unwrap();
    let blocked_tx = EditTransaction::simple_text(
        &store.load_sheet(&copied_id).unwrap(),
        TextEdit::insert(ByteOffset(0), "非法写入"),
        Selection::caret(ByteOffset(0)),
        Selection::caret(ByteOffset(12)),
        false,
        "blocked write on archived project",
    );
    assert!(matches!(
        store.commit_transaction(copied_id.clone(), blocked_tx, now + 3),
        Err(StoreError::ReadOnly)
    ));
    assert!(matches!(
        store.split_sheet(&copied_id, 0, true, now + 4),
        Err(StoreError::ReadOnly)
    ));

    // Archived project sheets remain readable for export/search
    assert_eq!(
        store.load_sheet(&copied_id).unwrap().text_string(),
        "# 章节模板\n待写"
    );

    // Group move cycle prevention (L08): moving project into its own main_group_id fails
    assert!(
        repo.move_group(&proj.project_id, Some(&proj.main_group_id))
            .is_err()
    );

    // Group sort mode persistence (L02) + 51-sheet multi-select view cap (L07)
    repo.set_group_sort_mode(&proj.main_group_id, SortMode::CreatedAt { reversed: true })
        .unwrap();
    let fifty_one: Vec<SheetId> = (1..=51).map(|i| SheetId(format!("s-{i}"))).collect();
    let multi = project_multi_selection(&fifty_one);
    assert_eq!(multi.visible_ids.len(), 50);
    assert_eq!(multi.full_ids.len(), 51);
}

#[test]
fn group_rename_subgroup_delete_and_sheet_duplicate() {
    let dir = TempDir::new().unwrap();
    let store = WriterStore::open(dir.path()).unwrap();
    let repo = LibraryRepository::new(store.db_path());

    let parent_id = GroupId("g-parent".into());
    let child_id = GroupId("g-child".into());
    repo.create_group(parent_id.clone(), "Drafts", None)
        .unwrap();
    repo.create_group(child_id.clone(), "Sub 1", Some(parent_id.clone()))
        .unwrap();

    // Rename parent & child
    repo.rename_group(&parent_id, "Essays").unwrap();
    repo.rename_group(&child_id, "2026").unwrap();
    assert!(repo.rename_group(&parent_id, "   ").is_err());

    let groups = repo.list_groups().unwrap();
    assert!(
        groups
            .iter()
            .any(|g| g.id == parent_id && g.name == "Essays")
    );
    assert!(
        groups.iter().any(|g| g.id == child_id
            && g.name == "2026"
            && g.parent_id == Some(parent_id.clone()))
    );

    // Seed sheet in subgroup & duplicate it
    let sid = SheetId("s-sub".into());
    store
        .create_sheet(
            SheetSnapshot::new(sid.clone(), child_id.clone(), "# 2026 Note\nBody"),
            1_700_000_000,
        )
        .unwrap();
    let dup_id = repo.duplicate_sheet(&sid, 1_700_000_010).unwrap();
    assert_ne!(dup_id, sid);
    assert_eq!(repo.list_sheets_in_group(&child_id).unwrap().len(), 2);

    // Built-in inbox cannot be deleted
    assert!(matches!(
        repo.delete_group(&GroupId("inbox".into()), 1_700_000_020),
        Err(StoreError::ReadOnly)
    ));

    // Deleting parent deletes subgroup & moves both sheets to Trash
    repo.delete_group(&parent_id, 1_700_000_030).unwrap();
    assert_eq!(repo.list_trashed_sheets().unwrap().len(), 2);
}
