//! B04.06–B04.08 integration tests: navigation & async query freshness guards,
//! read-note v3 JSON & Final Markdown compatibility, and original/pack/Markdown exchange.
use std::fs;
use writer_core::{
    ByteOffset, InlineObject, ObjectId, ObjectKind, SubDocument, TableCell,
};
use writer_store::file_library::{
    Action, Request, Writer,
    exchange::{
        FINAL_MARKDOWN_LOSS_NOTICE, PRIVATE_ORIGINAL_NOTICE, export_markdown_final,
        export_markdown_library, export_portable_pack, locate_original,
        preview_markdown_library_export,
    },
    fast::FastView,
    index::{QueryScope, SearchRequest, index_path},
    navigation::{LinkResolution, Navigator, note_relations, resolve_link},
    operations::Operation,
    read_note::read_note,
};

fn structure(w: &Writer, s: u64, op: Operation, now: i64) {
    let key = w.next(s, None).unwrap();
    let req = Request {
        key: key.clone(),
        now,
        action: Action::Structure {
            base: w.snapshot().unwrap().seq(),
            op,
        },
        assets: vec![],
    };
    w.commit(&[req]).unwrap();
    w.ack(&key).unwrap();
}

fn create_note(
    w: &Writer,
    s: u64,
    id: &str,
    group: &str,
    source: &str,
    objects: Vec<InlineObject>,
    now: i64,
) {
    structure(
        w,
        s,
        Operation::Create {
            id: id.into(),
            group: group.into(),
            source: source.into(),
            objects,
        },
        now,
    );
}

#[test]
fn b04_06_navigation_guards_links_and_history() {
    let tmp = tempfile::tempdir().unwrap();
    let path_a = tmp.path().join("lib-a");
    let path_b = tmp.path().join("lib-b");

    let wa = Writer::create(&path_a).unwrap();
    let sa = wa.begin().unwrap();
    create_note(&wa, sa, "n1", "inbox", "# 第一篇\n\n正文 A", vec![], 100);
    create_note(
        &wa,
        sa,
        "n2",
        "inbox",
        "# 第二篇\n\n链接 [一](writer-local://sheet/n1?created=100)\n```\nwriter-local://sheet/fake\n```",
        vec![],
        200,
    );
    let wb = Writer::create(&path_b).unwrap();
    let sb = wb.begin().unwrap();
    create_note(&wb, sb, "b1", "inbox", "# 另一个库\n\n正文 B", vec![], 300);

    let view_a = FastView::open(&path_a).unwrap();
    let view_b = FastView::open(&path_b).unwrap();

    // 1. Async query freshness guard: rapid typing supersedes earlier request.
    let mut nav = Navigator::new(&view_a);
    let ctx1 = nav.begin_query(&view_a, None, 1, QueryScope::All);
    let ctx2 = nav.begin_query(&view_a, None, 1, QueryScope::All);
    let res1 = Navigator::run_query(&view_a, None, ctx1, &SearchRequest::new("第一", QueryScope::All, 10)).unwrap();
    let res2 = Navigator::run_query(&view_a, None, ctx2, &SearchRequest::new("第二", QueryScope::All, 10)).unwrap();
    assert!(nav.accept_query(res1).is_none());
    assert_eq!(nav.accept_query(res2).unwrap().hits[0].sheet_id, "n2");

    // 2. Closing a split pane rejects late results for that pane.
    nav.open_pane(2);
    let ctx_p2 = nav.begin_query(&view_a, None, 2, QueryScope::All);
    let res_p2 = Navigator::run_query(&view_a, None, ctx_p2, &SearchRequest::new("第一", QueryScope::All, 10)).unwrap();
    nav.close_pane(2);
    assert!(nav.accept_query(res_p2).is_none());

    // 3. Switching libraries rejects late results from previous instance.
    let ctx_old_lib = nav.begin_query(&view_a, None, 1, QueryScope::All);
    let res_old_lib = Navigator::run_query(&view_a, None, ctx_old_lib, &SearchRequest::new("第一", QueryScope::All, 10)).unwrap();
    nav.bind_view(&view_b);
    assert!(nav.accept_query(res_old_lib).is_none());
    nav.bind_view(&view_a);

    // 4. History back/forward & continue_writing skips trashed note.
    nav.visit("n1");
    nav.visit("n2");
    assert_eq!(nav.back(), Some("n1"));
    assert_eq!(nav.forward(), Some("n2"));
    assert_eq!(nav.continue_writing(&view_a).unwrap().as_deref(), Some("n2"));

    // 5. Link resolution: active, legacy (no ?created=), created mismatch, code-block literal ignored.
    assert_eq!(
        resolve_link(&view_a, "writer-local://sheet/n1?created=100").unwrap(),
        LinkResolution::Active { sheet_id: "n1".into(), created_at: 100 }
    );
    assert_eq!(
        resolve_link(&view_a, "writer-local://sheet/n1").unwrap(),
        LinkResolution::Active { sheet_id: "n1".into(), created_at: 100 }
    );
    assert_eq!(
        resolve_link(&view_a, "writer-local://sheet/n1?created=999").unwrap(),
        LinkResolution::CreatedMismatch { sheet_id: "n1".into(), expected: 999, actual: 100 }
    );
    let (out, inc) = note_relations(&view_a, None, "n2").unwrap();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].id.0, "n1");
    assert!(inc.is_empty());
    let (_, inc_n1) = note_relations(&view_a, None, "n1").unwrap();
    assert_eq!(inc_n1, vec!["n2"]);

    // Trash n2 -> link reports Trashed & continue_writing falls back to n1.
    drop(view_a);
    structure(&wa, sa, Operation::Trash { ids: vec!["n2".into()] }, 400);
    let view_a2 = FastView::open(&path_a).unwrap();
    assert_eq!(
        resolve_link(&view_a2, "writer-local://sheet/n2").unwrap(),
        LinkResolution::Trashed { sheet_id: "n2".into() }
    );
    assert_eq!(nav.continue_writing(&view_a2).unwrap().as_deref(), Some("n1"));
}

#[test]
fn b04_07_read_note_v3_json_final_filtering_without_index() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("lib");
    let w = Writer::create(&path).unwrap();
    let s = w.begin().unwrap();

    // Note with private annotation, line comment, deleted span, table (truth + placeholder), and footnote.
    let source = "# 公开标题\n%% 行级私密注释\n正文保留||已删文字||。\n(ann)(tbl)(fn)";
    let ann_start = source.find("(ann)").unwrap();
    let tbl_start = source.find("(tbl)").unwrap();
    let fn_start = source.find("(fn)").unwrap();
    let objects = vec![
        InlineObject {
            id: ObjectId("ann-1".into()),
            start: ByteOffset(ann_start),
            end: ByteOffset(ann_start + 5),
            kind: ObjectKind::Annotation {
                note: SubDocument {
                    source: "绝密批注不可外发".into(),
                    objects: vec![],
                },
            },
        },
        InlineObject {
            id: ObjectId("tbl-1".into()),
            start: ByteOffset(tbl_start),
            end: ByteOffset(tbl_start + 5),
            kind: ObjectKind::Table {
                caption: "公开表".into(),
                rows: vec![vec![
                    TableCell::value("实值单元格"),
                    TableCell::placeholder("占位不可外发"),
                ]],
            },
        },
        InlineObject {
            id: ObjectId("fn-1".into()),
            start: ByteOffset(fn_start),
            end: ByteOffset(fn_start + 4),
            kind: ObjectKind::Footnote {
                body: SubDocument {
                    source: "公开脚注内容".into(),
                    objects: vec![],
                },
            },
        },
    ];
    create_note(&w, s, "pub1", "inbox", source, objects, 10);
    create_note(&w, s, "glued2", "inbox", "# 粘连相邻稿\n\n不应随 pub1 外发", vec![], 11);
    structure(&w, s, Operation::Glue { ids: vec!["pub1".into(), "glued2".into()] }, 12);

    // No index exists at all.
    assert!(!index_path(&path).exists());

    let doc1 = read_note(&path, "pub1").unwrap();
    assert_eq!(doc1.format_version, 3);
    assert_eq!(doc1.kind, "note");
    assert_eq!(doc1.id, "pub1");
    assert_eq!(doc1.revision, 0);
    assert_eq!(doc1.title, "公开标题");
    assert!(doc1.tags.is_empty());
    assert!(doc1.markdown.contains("正文保留"));
    assert!(doc1.markdown.contains("实值单元格"));
    assert!(doc1.markdown.contains("公开脚注内容"));
    assert!(!doc1.markdown.contains("行级私密注释"));
    assert!(!doc1.markdown.contains("已删文字"));
    assert!(!doc1.markdown.contains("绝密批注不可外发"));
    assert!(!doc1.markdown.contains("占位不可外发"));
    assert!(!doc1.markdown.contains("粘连相邻稿"));

    // Tag-only change updates tags WITHOUT advancing content revision.
    structure(
        &w,
        s,
        Operation::Tag {
            id: "pub1".into(),
            scope: "notes".into(),
            name: "已审".into(),
            color: "#112233".into(),
        },
        13,
    );
    let doc2 = read_note(&path, "pub1").unwrap();
    assert_eq!(doc2.revision, 0);
    assert_eq!(doc2.tags, vec!["已审"]);
    assert_eq!(doc2.markdown, doc1.markdown);

    // Trashed note is refused; nonexistent library is refused without creating anything.
    structure(&w, s, Operation::Trash { ids: vec!["glued2".into()] }, 14);
    assert!(read_note(&path, "glued2").is_err());
    let missing_lib = tmp.path().join("does-not-exist");
    assert!(read_note(&missing_lib, "pub1").is_err());
    assert!(!missing_lib.exists());
}

#[test]
fn b04_08_original_portable_pack_and_markdown_library_exchange() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("lib");
    let w = Writer::create(&path).unwrap();
    let s = w.begin().unwrap();
    create_note(&w, s, "d1", "inbox", "# 同名标题\n\n第一份正文", vec![], 10);
    create_note(&w, s, "d2", "inbox", "# 同名标题\n\n第二份正文", vec![], 11);

    let view = FastView::open(&path).unwrap();

    // 1. Locate lossless original.
    let loc = locate_original(&view, "d1").unwrap();
    assert!(loc.absolute_path.is_file());
    assert_eq!(loc.privacy_notice, PRIVATE_ORIGINAL_NOTICE);

    // 2. Export offline-verifiable portable pack; refuses existing & nested destinations.
    let pack_dir = tmp.path().join("pack-d1");
    let pack = export_portable_pack(&view, "d1", &pack_dir).unwrap();
    assert!(pack.verified_offline);
    assert_eq!(pack.privacy_notice, PRIVATE_ORIGINAL_NOTICE);
    assert!(export_portable_pack(&view, "d1", &pack_dir).is_err());
    assert!(export_portable_pack(&view, "d1", &path.join("nested-pack")).is_err());

    // 3. Single-note Final Markdown matches read_note identically and includes loss notice.
    let md = export_markdown_final(&view, "d1").unwrap();
    assert_eq!(md.document, read_note(&path, "d1").unwrap());
    assert_eq!(md.format_loss_notice, FINAL_MARKDOWN_LOSS_NOTICE);

    // 4. Whole-library Markdown preview (read-only, resolves duplicate-title collisions) + publish.
    let preview = preview_markdown_library_export(&view).unwrap();
    assert_eq!(preview.entries.len(), 2);
    assert_eq!(preview.collisions_resolved, 1);

    let export_dir = tmp.path().join("md-export");
    assert!(!export_dir.exists());
    let count = export_markdown_library(&view, &preview, &export_dir).unwrap();
    assert_eq!(count, 2);
    assert!(export_dir.join("Inbox/同名标题.md").is_file());
    assert!(export_dir.join("Inbox/同名标题-2.md").is_file());
    assert_eq!(
        fs::read_to_string(export_dir.join("Inbox/同名标题.md")).unwrap(),
        md.document.markdown
    );

    // Existing destination refused; stale preview after source change refused.
    assert!(export_markdown_library(&view, &preview, &export_dir).is_err());
    drop(view);
    create_note(&w, s, "d3", "inbox", "# 新增\n\n变化", vec![], 12);
    let view2 = FastView::open(&path).unwrap();
    assert!(export_markdown_library(&view2, &preview, &tmp.path().join("md-export-2")).is_err());
}
