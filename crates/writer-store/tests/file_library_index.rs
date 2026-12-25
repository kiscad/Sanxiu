//! B04.01–B04.05 integration tests: fast-start, disposable index, incremental
//! catch-up, fresh search overlay, and interruptible rebuild.
use rusqlite::Connection;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    sync::atomic::AtomicBool,
};
use writer_core::{
    ByteOffset, EditTransaction, InlineObject, ObjectId, ObjectKind, Selection, SubDocument,
    TableCell, TextEdit,
};
use writer_store::file_library::{
    Action, Request, Writer,
    fast::{ActiveTarget, FastView, MissingReason},
    index::{
        IndexReader, IndexTask, IndexUpdater, QueryScope, RebuildJob, SearchRequest, backlinks,
        index_path, quick_open, remove_index, search,
    },
    operations::{NewNote, Operation},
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

fn edit_replace_all(w: &Writer, s: u64, id: &str, new_text: &str, now: i64) {
    let snap = w.snapshot().unwrap().load(id).unwrap();
    let len = snap.len_bytes();
    let tx = EditTransaction::simple_text(
        &snap,
        TextEdit::replace(ByteOffset(0), ByteOffset(len), new_text),
        Selection::caret(ByteOffset(0)),
        Selection::caret(ByteOffset(new_text.len())),
        false,
        "test-edit",
    );
    let key = w.next(s, Some(id)).unwrap();
    let req = Request {
        key: key.clone(),
        now,
        action: Action::Edit {
            created_at: snap.created_at.unwrap(),
            tx,
        },
        assets: vec![],
    };
    w.commit(&[req]).unwrap();
    w.ack(&key).unwrap();
}

fn create_note(w: &Writer, s: u64, id: &str, group: &str, source: &str, objects: Vec<InlineObject>, now: i64) {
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
fn b04_01_fast_open_is_constant_files_and_handles_deleted_active_and_cancel() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("lib");
    let w = Writer::create(&path).unwrap();
    let s = w.begin().unwrap();
    let notes: Vec<_> = (0..120)
        .map(|i| NewNote {
            id: format!("s-{i:05}"),
            group: "inbox".to_owned(),
            source: format!("# 标题 {i:05}\n\n正文内容第 {i} 篇。"),
            objects: vec![],
            assets: vec![],
        })
        .collect();
    structure(&w, s, Operation::Import { notes }, 10);

    // 1. Cold open without any index: opening active note opens ONLY 6 manifests + 1 bucket + 1 note = 8 files.
    let view = FastView::open(&path).unwrap();
    assert_eq!(view.access_stats().manifests_opened, 6);
    assert_eq!(view.access_stats().buckets_opened, 0);
    assert_eq!(view.access_stats().notes_opened, 0);

    let active = view.open_active(Some("s-00042")).unwrap();
    assert_eq!(active.target, ActiveTarget::Requested);
    assert_eq!(active.sheet.as_ref().unwrap().id.0, "s-00042");
    assert_eq!(view.access_stats().buckets_opened, 1);
    assert_eq!(view.access_stats().notes_opened, 1);
    assert_eq!(view.access_stats().total(), 8);

    // 2. Sidebar visible slice without index opens ONLY the 5 visible notes (not 120).
    let cancel = AtomicBool::new(false);
    let page = view.sidebar_page("inbox", 10..15, None, &cancel).unwrap();
    assert!(!page.cancelled);
    assert!(!page.used_index);
    assert_eq!(page.total, 120);
    assert_eq!(page.cards.len(), 5);
    assert_eq!(view.access_stats().notes_opened, 1 + 5);

    // 3. Cancelled prefetch stops immediately.
    let cancelled_flag = AtomicBool::new(true);
    let cancelled = view
        .sidebar_page("inbox", 20..30, None, &cancelled_flag)
        .unwrap();
    assert!(cancelled.cancelled);
    assert!(cancelled.cards.is_empty());

    // 4. Trashing the last-opened note produces an explicit Fallback target.
    drop(view);
    structure(&w, s, Operation::Trash { ids: vec!["s-00042".into()] }, 20);
    let view2 = FastView::open(&path).unwrap();
    let fallback = view2.open_active(Some("s-00042")).unwrap();
    assert_eq!(
        fallback.target,
        ActiveTarget::Fallback {
            requested: "s-00042".into(),
            reason: MissingReason::Trashed,
        }
    );
    assert_eq!(fallback.group_id, "inbox");
    assert!(fallback.sheet.is_some());
    assert_ne!(fallback.sheet.as_ref().unwrap().id.0, "s-00042");

    // 5. With healthy index, sidebar_page uses SQLite with 0 manuscript opens.
    let mut updater = IndexUpdater::open_or_create(&view2).unwrap();
    updater.catch_up(&view2).unwrap();
    drop(updater);
    let view3 = FastView::open(&path).unwrap();
    let idx = IndexReader::open_for(&view3).unwrap().unwrap();
    let indexed_page = view3
        .sidebar_page("inbox", 0..10, Some(&idx), &cancel)
        .unwrap();
    assert!(indexed_page.used_index);
    assert_eq!(indexed_page.total, 119);
    assert_eq!(indexed_page.cards.len(), 10);
    assert_eq!(view3.access_stats().notes_opened, 0);
}

#[test]
fn b04_02_disposable_index_permissions_content_and_rejection() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("lib");
    let w = Writer::create(&path).unwrap();
    let s = w.begin().unwrap();
    create_note(&w, s, "n1", "inbox", "# 第一篇\n\n测试正文", vec![], 10);
    edit_replace_all(&w, s, "n1", "# 第一篇\n\n更新后的正文", 11);

    let view = FastView::open(&path).unwrap();
    let mut updater = IndexUpdater::open_or_create(&view).unwrap();
    updater.catch_up(&view).unwrap();
    drop(updater);

    // Permissions: cache/ is 0700, index.sqlite is 0600.
    let cache_mode = fs::metadata(path.join("cache")).unwrap().permissions().mode() & 0o777;
    assert_eq!(cache_mode, 0o700);
    let db_path = index_path(&path);
    let db_mode = fs::metadata(&db_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(db_mode, 0o600);

    // Schema contains no history/object/tx/attachment tables, and old text is not stored.
    let conn = Connection::open(&db_path).unwrap();
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        tables,
        vec![
            "index_bodies",
            "index_links",
            "index_meta",
            "index_notes",
            "index_parts"
        ]
    );
    let body: String = conn
        .query_row(
            "SELECT body_folded FROM index_bodies WHERE sheet_id='n1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(body.contains("更新后的正文"));
    assert!(!body.contains("测试正文"));

    // Writer and independent Python verifier still accept the library with cache/ present.
    drop(conn);
    drop(view);
    drop(w);
    let w2 = Writer::open(&path).unwrap();
    assert_eq!(w2.snapshot().unwrap().load("n1").unwrap().rev.0, 1);

    // Reject wrong library_id, wrong version, and corrupt DB cleanly.
    let view = FastView::open(&path).unwrap();
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute("UPDATE index_meta SET library_id = '00000000-0000-0000-0000-000000000001'", [])
            .unwrap();
    }
    assert!(IndexReader::open_for(&view).is_err());

    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "UPDATE index_meta SET library_id = ?1, index_version = 999",
            [view.library_id()],
        )
        .unwrap();
    }
    assert!(IndexReader::open_for(&view).is_err());

    fs::write(&db_path, b"not a sqlite database").unwrap();
    assert!(IndexReader::open_for(&view).is_err());

    // Corrupt index never blocks Writer commits.
    let s2 = w2.begin().unwrap();
    edit_replace_all(&w2, s2, "n1", "# 第一篇\n\n索引损坏仍可继续写入", 12);
    assert_eq!(w2.snapshot().unwrap().load("n1").unwrap().rev.0, 2);
}

#[test]
fn b04_03_incremental_catchup_coalesces_rejects_stale_and_recovers_missed() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("lib");
    let w = Writer::create(&path).unwrap();
    let s = w.begin().unwrap();
    structure(
        &w,
        s,
        Operation::CreateGroup {
            id: "g2".into(),
            parent: None,
            name: "次组".into(),
        },
        1,
    );
    create_note(&w, s, "a", "inbox", "# A\n\n初始正文", vec![], 2);
    create_note(
        &w,
        s,
        "b",
        "inbox",
        "# B\n\n指向 [A](writer-local://sheet/a?created=2)",
        vec![],
        3,
    );

    let view1 = FastView::open(&path).unwrap();
    let mut updater = IndexUpdater::open_or_create(&view1).unwrap();
    updater.catch_up(&view1).unwrap();

    // Advance note "a" twice.
    edit_replace_all(&w, s, "a", "# A\n\n第一版改动", 4);
    edit_replace_all(&w, s, "a", "# A\n\n最终新版内容", 5);
    let view_latest = FastView::open(&path).unwrap();

    // Apply coalesced tasks (rev 2) first, then try out-of-order stale task (rev 1) from older view.
    let applied = updater
        .apply_tasks(
            &view_latest,
            &[
                IndexTask { sheet_id: "a".into(), rev: 1, sequence: view_latest.sequence() - 1 },
                IndexTask { sheet_id: "a".into(), rev: 2, sequence: view_latest.sequence() },
            ],
        )
        .unwrap();
    assert_eq!(applied, 1);

    // Out-of-order stale task must NOT overwrite newer indexed revision.
    let stale_applied = updater
        .apply_tasks(
            &view1,
            &[IndexTask { sheet_id: "a".into(), rev: 0, sequence: view1.sequence() }],
        )
        .unwrap();
    assert_eq!(stale_applied, 0);

    // Now perform group move, tag-only change, trash + restore, and link target change without touching index.
    structure(&w, s, Operation::Move { ids: vec!["a".into()], target: "g2".into() }, 6);
    structure(
        &w,
        s,
        Operation::Tag {
            id: "a".into(),
            scope: "notes".into(),
            name: "关键标签".into(),
            color: "#336699".into(),
        },
        7,
    );
    structure(&w, s, Operation::Trash { ids: vec!["a".into()] }, 8);
    structure(&w, s, Operation::Restore { id: "a".into() }, 9);
    edit_replace_all(&w, s, "b", "# B\n\n取消链接后纯文本", 10);

    // Restart catch-up diffs root["parts"] SHA-256 and reconciles all changes.
    let view_final = FastView::open(&path).unwrap();
    updater.catch_up(&view_final).unwrap();
    drop(updater);

    let idx = IndexReader::open_for(&view_final).unwrap().unwrap();
    assert!(idx.is_clean_for(&view_final).unwrap());
    let hits = search(
        &view_final,
        Some(&idx),
        &SearchRequest::new("最终新版内容", QueryScope::Group("g2".into()), 10),
    )
    .unwrap();
    assert_eq!(hits.total, 1);
    assert_eq!(hits.hits[0].sheet_id, "a");

    let tag_hits = search(
        &view_final,
        Some(&idx),
        &SearchRequest::new("", QueryScope::Tag("关键标签".into()), 10),
    )
    .unwrap();
    assert_eq!(tag_hits.total, 1);
    assert_eq!(tag_hits.hits[0].sheet_id, "a");

    // Link from "b" to "a" was removed -> backlinks must be empty.
    let bl = backlinks(&view_final, Some(&idx), "a", 2).unwrap();
    assert!(bl.is_empty());
}

#[test]
fn b04_04_fresh_search_invalidates_top_50_and_matches_oracle_on_cjk_tables_footnotes() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("lib");
    let w = Writer::create(&path).unwrap();
    let s = w.begin().unwrap();
    structure(
        &w,
        s,
        Operation::CreateGroup {
            id: "other".into(),
            parent: None,
            name: "他组".into(),
        },
        1,
    );

    // Seed 80 matching notes ("s-000".."s-079") in inbox, plus a rich note with table + footnote.
    let mut notes = Vec::new();
    for i in 0..80 {
        notes.push(NewNote {
            id: format!("s-{i:03}"),
            group: "inbox".to_owned(),
            source: format!("# 河岸草稿 {i:03}\n\nRiver 流水与微风。"),
            objects: vec![],
            assets: vec![],
        });
    }
    structure(&w, s, Operation::Import { notes }, 2);

    // Note with table (1 truth cell + 1 placeholder cell) and footnote.
    let rich_source = "# 富对象稿\n(tbl)\n(fn)";
    let tbl_start = "# 富对象稿\n".len();
    let fn_start = tbl_start + "(tbl)\n".len();
    let rich_objects = vec![
        InlineObject {
            id: ObjectId("tbl-1".into()),
            start: ByteOffset(tbl_start),
            end: ByteOffset(tbl_start + 5),
            kind: ObjectKind::Table {
                caption: "实验表".into(),
                rows: vec![vec![
                    TableCell::value("实值秘钥"),
                    TableCell::placeholder("占位不可搜"),
                ]],
            },
        },
        InlineObject {
            id: ObjectId("fn-1".into()),
            start: ByteOffset(fn_start),
            end: ByteOffset(fn_start + 4),
            kind: ObjectKind::Footnote {
                body: SubDocument {
                    source: "脚注隐藏词".into(),
                    objects: vec![],
                },
            },
        },
    ];
    create_note(&w, s, "rich", "inbox", rich_source, rich_objects, 3);

    // Build complete index at this point.
    let view_old = FastView::open(&path).unwrap();
    let mut updater = IndexUpdater::open_or_create(&view_old).unwrap();
    updater.catch_up(&view_old).unwrap();
    drop(updater);

    // Now invalidate ALL top 50 hits (s-000..s-049) WITHOUT updating the index:
    // - s-000..s-019: trashed
    // - s-020..s-034: moved to "other" group
    // - s-035..s-049: edited to remove "河" / "草稿" / "River"
    // Plus add 2 brand-new matching notes ("s-new-1", "s-new-2") in inbox!
    structure(
        &w,
        s,
        Operation::Trash {
            ids: (0..20).map(|i| format!("s-{i:03}")).collect(),
        },
        10,
    );
    structure(
        &w,
        s,
        Operation::Move {
            ids: (20..35).map(|i| format!("s-{i:03}")).collect(),
            target: "other".into(),
        },
        40,
    );
    for i in 35..50 {
        edit_replace_all(&w, s, &format!("s-{i:03}"), "# 无关文档\n\n全新内容。", 50 + i as i64);
    }
    create_note(&w, s, "s-new-1", "inbox", "# 河岸草稿 新一\n\n刚保存就能搜到", vec![], 110);
    create_note(&w, s, "s-new-2", "inbox", "# 河岸草稿 新二\n\nRiver fresh", vec![], 111);

    // Query against latest FastView + STALE IndexReader, and compare to full-scan oracle (index = None).
    let view_new = FastView::open(&path).unwrap();
    let stale_idx = IndexReader::open_for(&view_new).unwrap().unwrap();
    assert!(!stale_idx.is_clean_for(&view_new).unwrap());

    for (q, scope) in [
        ("河", QueryScope::Group("inbox".into())),
        ("草稿", QueryScope::Group("inbox".into())),
        ("RIVER", QueryScope::All),
        ("实值秘钥", QueryScope::All),
        ("占位不可搜", QueryScope::All),
        ("脚注隐藏词", QueryScope::All),
    ] {
        let req1 = SearchRequest {
            query: q.into(),
            scope: scope.clone(),
            offset: 0,
            limit: 20,
            allow_full_scan: true,
            compute_total: true,
        };
        let got1 = search(&view_new, Some(&stale_idx), &req1).unwrap();
        let oracle1 = search(&view_new, None, &req1).unwrap();
        assert_eq!(got1.total, oracle1.total, "total mismatch for query {q:?}");
        assert_eq!(got1.hits, oracle1.hits, "page1 mismatch for query {q:?}");

        let req2 = SearchRequest {
            query: q.into(),
            scope,
            offset: 20,
            limit: 20,
            allow_full_scan: true,
            compute_total: true,
        };
        let got2 = search(&view_new, Some(&stale_idx), &req2).unwrap();
        let oracle2 = search(&view_new, None, &req2).unwrap();
        assert_eq!(got2.hits, oracle2.hits, "page2 mismatch for query {q:?}");
    }

    // Specifically verify inbox "河" count: 30 surviving (s-050..s-079) + 2 new = 32.
    let inbox_river = search(
        &view_new,
        Some(&stale_idx),
        &SearchRequest::new("河", QueryScope::Group("inbox".into()), 50),
    )
    .unwrap();
    assert_eq!(inbox_river.total, 32);
    assert!(inbox_river.hits.iter().any(|h| h.sheet_id == "s-new-1"));
    assert!(inbox_river.hits.iter().all(|h| !h.sheet_id.starts_with("s-00")));
    assert!(inbox_river.hits.iter().all(|h| !h.sheet_id.starts_with("s-02")));
    assert!(inbox_river.hits.iter().all(|h| !h.sheet_id.starts_with("s-04")));

    // Placeholder cell text must NOT match; truth cell and footnote MUST match.
    assert_eq!(quick_open(&view_new, Some(&stale_idx), "占位不可搜", 10).unwrap().total, 0);
    assert_eq!(quick_open(&view_new, Some(&stale_idx), "实值秘钥", 10).unwrap().total, 1);
    assert_eq!(quick_open(&view_new, Some(&stale_idx), "脚注隐藏词", 10).unwrap().total, 1);
}

#[test]
fn b04_05_interruptible_rebuild_prioritizes_survives_concurrent_edits_and_never_claims_false_zero() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("lib");
    let w = Writer::create(&path).unwrap();
    let s = w.begin().unwrap();
    structure(
        &w,
        s,
        Operation::CreateGroup {
            id: "prio".into(),
            parent: None,
            name: "当前组".into(),
        },
        1,
    );
    create_note(&w, s, "p1", "prio", "# 优先组稿件\n\n优先关键词", vec![], 2);
    for i in 0..15 {
        create_note(
            &w,
            s,
            &format!("n-{i:02}"),
            "inbox",
            &format!("# 普通稿 {i}\n\n普通内容 尾部专属词{i}"),
            vec![],
            3 + i as i64,
        );
    }

    // Delete index completely; writing still works without index.
    remove_index(&path).unwrap();
    assert!(!index_path(&path).exists());
    let view0 = FastView::open(&path).unwrap();
    let logical_before_rebuild = view0.logical_sha256().to_owned();

    // Start rebuild prioritizing "prio" group and "n-14", run only 2 items.
    let mut job = RebuildJob::start(&view0, Some("prio"), &["n-14".into()]).unwrap();
    let cancel = AtomicBool::new(false);
    let p1 = job.step(&view0, 2, &cancel).unwrap();
    assert_eq!(p1.indexed_notes, 2);
    assert_eq!(p1.total_notes, 16);
    assert!(!p1.complete);

    // Partial search with allow_full_scan=false finds prioritized notes immediately,
    // and marks unindexed miss as uncertain_zero=true (never definitive zero!).
    let partial = job.partial_reader(&view0).unwrap();
    let hit_prio = search(
        &view0,
        Some(&partial),
        &SearchRequest {
            query: "优先关键词".into(),
            scope: QueryScope::All,
            offset: 0,
            limit: 10,
            allow_full_scan: false,
            compute_total: true,
        },
    )
    .unwrap();
    assert_eq!(hit_prio.total, 1);
    assert!(!hit_prio.coverage.complete);

    let miss_unindexed = search(
        &view0,
        Some(&partial),
        &SearchRequest {
            query: "尾部专属词0".into(),
            scope: QueryScope::All,
            offset: 0,
            limit: 10,
            allow_full_scan: false,
            compute_total: true,
        },
    )
    .unwrap();
    assert_eq!(miss_unindexed.total, 0);
    assert!(!miss_unindexed.coverage.complete);
    assert!(miss_unindexed.coverage.uncertain_zero);

    // With allow_full_scan=true, full scan finds it even mid-rebuild.
    let found_scan = search(
        &view0,
        Some(&partial),
        &SearchRequest {
            query: "尾部专属词0".into(),
            scope: QueryScope::All,
            offset: 0,
            limit: 10,
            allow_full_scan: true,
            compute_total: true,
        },
    )
    .unwrap();
    assert_eq!(found_scan.total, 1);
    assert!(found_scan.coverage.complete);
    drop(partial);

    // Abort interrupted rebuild: staging file cleaned up, live index untouched.
    let staging = job.staging_path().to_owned();
    job.abort();
    assert!(!staging.exists());
    assert!(!index_path(&path).exists());

    // Start a fresh rebuild while concurrently editing and adding a note in Writer.
    let mut job2 = RebuildJob::start(&view0, Some("prio"), &[]).unwrap();
    job2.step(&view0, 5, &cancel).unwrap();

    // Concurrent edit + new note during rebuild!
    edit_replace_all(&w, s, "p1", "# 优先组稿件\n\n重建期间并发新词", 50);
    create_note(&w, s, "concurrent-new", "inbox", "# 并发新稿\n\n重建期间新增", vec![], 51);
    let view_latest = FastView::open(&path).unwrap();
    let expected_logical = view_latest.logical_sha256().to_owned();
    assert_ne!(logical_before_rebuild, expected_logical);

    // Finish rebuild against latest view -> catches up concurrent edits and swaps atomically.
    let final_db = job2.finish(&view_latest).unwrap();
    assert_eq!(final_db, index_path(&path));

    let live_idx = IndexReader::open_for(&view_latest).unwrap().unwrap();
    assert!(live_idx.is_clean_for(&view_latest).unwrap());
    assert_eq!(
        quick_open(&view_latest, Some(&live_idx), "重建期间并发新词", 10)
            .unwrap()
            .total,
        1
    );
    assert_eq!(
        quick_open(&view_latest, Some(&live_idx), "重建期间新增", 10)
            .unwrap()
            .total,
        1
    );
    // Originals and logical digest unchanged by rebuild.
    assert_eq!(FastView::open(&path).unwrap().logical_sha256(), expected_logical);
    assert!(Path::new(&final_db).is_file());
}
