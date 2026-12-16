//! List syntax is omitted in sheet summaries, retained in the searchable body.
use writer_core::{
    ByteOffset, GroupId, InlineObject, ObjectId, ObjectKind, SheetId, SheetSnapshot,
};
use writer_store::{
    library::{LibraryRepository, SearchScope},
    writer_queue::WriterStore,
};

#[test]
fn outline_summary_strips_prefixes_without_changing_source_or_search() {
    let dir = tempfile::tempdir().unwrap();
    let store = WriterStore::open(dir.path()).unwrap();
    let repo = LibraryRepository::new(store.db_path());
    let group = GroupId("inbox".into());
    for (name, source, title, preview) in [
        (
            "tasks",
            "- [ ] \n- [x] 写作\n  12. [-] **起草**\n\t* [ ] 校对++内评++",
            "写作",
            "起草 校对",
        ),
        (
            "heading",
            "# 总览\n1. [ ] 第一项\n  * 第二项",
            "总览",
            "第一项 第二项",
        ),
        ("empty", "- \n  * [x] \n  2. ", "Untitled", ""),
        (
            "list-code",
            "- [ ] ```rust\n  fn demo() {}\n  ```\n- 检查",
            "fn demo() {}",
            "检查",
        ),
        (
            "snippet",
            "# 示例\n```\n- [x] literal\n```\n2.0",
            "示例",
            "- [x] literal 2.0",
        ),
    ] {
        let id = SheetId(name.into());
        let sheet = SheetSnapshot::new(id.clone(), group.clone(), source);
        store.create_sheet(sheet, 1).unwrap();
        let row = repo.sheet_summary(&id).unwrap();
        assert_eq!(row.title, title);
        assert_eq!(row.preview, preview);
        assert_eq!(store.load_sheet(&id).unwrap().text_string(), source);
    }
    let hits = repo.search_sheets("- [x] 写作", SearchScope::All).unwrap();
    assert!(hits.contains_key(&SheetId("tasks".into())));
    assert!(
        repo.search_sheets("[x]", SearchScope::Title)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn summary_keeps_real_link_markers_at_list_start() {
    let dir = tempfile::tempdir().unwrap();
    let store = WriterStore::open(dir.path()).unwrap();
    let repo = LibraryRepository::new(store.db_path());
    let id = SheetId("links".into());
    let src = "- [x] 链接\n\t1. [x] 普通任务";
    let mut sheet = SheetSnapshot::new(id.clone(), GroupId("inbox".into()), src);
    sheet.objects.push(InlineObject {
        id: ObjectId("x".into()),
        start: ByteOffset(2),
        end: ByteOffset(5),
        kind: ObjectKind::Link {
            target_heading: None,
            url: Some("https://example.org".into()),
            fallback_label: "x".into(),
        },
    });
    store.create_sheet(sheet.clone(), 1).unwrap();
    let row = repo.sheet_summary(&id).unwrap();
    assert_eq!(row.title, "[x] 链接");
    assert_eq!(row.preview, "普通任务");
    assert_eq!(store.load_sheet(&id).unwrap().objects, sheet.objects);
}

#[test]
fn empty_note_title_can_be_localized_without_renaming_literal_untitled() {
    let dir = tempfile::tempdir().unwrap();
    let store = WriterStore::open(dir.path()).unwrap();
    let repo = LibraryRepository::new(store.db_path());
    for (name, source, expected) in [("blank", "", ""), ("literal", "# Untitled", "Untitled")] {
        let id = SheetId(name.into());
        store
            .create_sheet(
                SheetSnapshot::new(id.clone(), GroupId("inbox".into()), source),
                1,
            )
            .unwrap();
        assert_eq!(repo.sheet_summary(&id).unwrap().title, expected);
        assert_eq!(
            repo.quick_open("", 10)
                .unwrap()
                .iter()
                .find(|r| r.sheet_id == id)
                .unwrap()
                .title,
            expected
        );
        assert_eq!(store.load_sheet(&id).unwrap().text_string(), source);
    }
}
