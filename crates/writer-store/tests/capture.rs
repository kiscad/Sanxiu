//! Replays post-extraction, synthetic, redistributable structured inputs.
//! These tests do not establish browser or platform extraction coverage.
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{DynamicImage, ImageFormat};
use rusqlite::Connection;
use std::{fs, io::Cursor, os::unix::fs::symlink};
use tempfile::TempDir;
use writer_core::GroupId;
use writer_store::{
    capture::{self, Anchor, Block, CaptureInput, CaptureStore, Filter, Selection},
    writer_queue::WriterStore,
};
fn fixture() -> (TempDir, WriterStore, CaptureStore) {
    let root = tempfile::tempdir().unwrap();
    let notes = WriterStore::open(root.path()).unwrap();
    assert!(CaptureStore::open_existing(root.path()).unwrap().is_none());
    let db = CaptureStore::open(root.path()).unwrap();
    (root, notes, db)
}
fn image(format: ImageFormat) -> Vec<u8> {
    let mut stream = Cursor::new(Vec::new());
    DynamicImage::new_rgb8(8, 8)
        .write_to(&mut stream, format)
        .unwrap();
    stream.into_inner()
}
fn block(kind: &str, text: &str) -> Block {
    Block {
        kind: kind.into(),
        text: text.into(),
        ..Default::default()
    }
}
fn post(author: &str, id: &str, parent: &str, relation: &str, text: &str) -> Block {
    Block {
        author: author.into(),
        post_id: id.into(),
        parent_id: parent.into(),
        relation: relation.into(),
        published: "2026-12-23".into(),
        url: format!("https://posts.example/{id}"),
        ..block("post", text)
    }
}
fn photo(author: &str, id: &str, n: usize) -> Block {
    let format = [ImageFormat::Png, ImageFormat::WebP, ImageFormat::Jpeg][n % 3];
    Block {
        author: author.into(),
        post_id: id.into(),
        image: STANDARD.encode(image(format)),
        ..block("image", &format!("图 {n}"))
    }
}
fn input(id: &str, platform: &str) -> CaptureInput {
    let url = match platform {
        "x" => format!("https://x.com/alice/status/900{}", &id[1..]),
        "weibo" => format!("https://weibo.com/9988/{id}"),
        "substack" => format!("https://reading.substack.com/p/{id}"),
        _ => format!("https://example.org/{id}"),
    };
    CaptureInput {
        request_id: id.into(),
        url,
        title: format!("摘录 {id}"),
        author: "甲".into(),
        platform: platform.into(),
        scope: "full".into(),
        ..Default::default()
    }
}

fn example(id: &str, platform: &str, case: &str, expected: &str) -> CaptureInput {
    let mut doc = input(id, platform);
    let marker = format!("证据{id} {expected}");
    let mut blocks = vec![if matches!(platform, "x" | "weibo") {
        post("甲", "a", "", "original", "甲先说出观点")
    } else {
        block("paragraph", "文章的开头")
    }];
    let continuation = |text: &str| post("甲", "a2", "a", "continuation", text);
    let code = || block("code", "fn main() {\n\tlet x = 1;\n\n    return;\n}");
    let heading = |level| Block {
        level,
        ..block("heading", &format!("第 {level} 级"))
    };
    match case {
        "single" => blocks[0].text = marker,
        "images" | "grid" => {
            let count = if case == "grid" { 9 } else { 2 };
            blocks.push(block("paragraph", &marker));
            blocks.extend((0..count).map(|n| photo("甲", "a", n)));
        }
        "thread" | "middle" => {
            blocks.push(continuation(&marker));
            blocks.push(post("甲", "a3", "a2", "continuation", "末帖"));
        }
        "quoted" => blocks.extend([post("乙", "b", "a", "quote", &marker), photo("乙", "b", 1)]),
        "reply" => blocks.extend([
            post("乙", "b", "a", "reply", &marker),
            continuation("甲补充"),
        ]),
        "fork" => blocks.extend([
            continuation("分支一"),
            post("甲", "a3", "a", "continuation", &marker),
        ]),
        "unicode" => blocks.push(continuation(&marker)),
        "repeat" => blocks.extend([
            block("paragraph", &marker),
            block("paragraph", &marker),
            block("paragraph", &marker),
        ]),
        "longthread" => {
            for i in 2..=12 {
                blocks.push(post(
                    "甲",
                    &format!("a{i}"),
                    &if i == 2 {
                        "a".into()
                    } else {
                        format!("a{}", i - 1)
                    },
                    "continuation",
                    if i == 12 { &marker } else { "随后补充" },
                ));
            }
        }
        "repost" | "nested" | "shared" | "nestedmedia" => {
            blocks.push(post("乙", "b", "a", "repost", &marker));
            if case != "repost" {
                blocks.push(post("丙", "c", "b", "repost", "我转述乙的看法"));
            }
            if matches!(case, "shared" | "nestedmedia") {
                blocks.extend([photo("甲", "a", 0), photo("丙", "c", 2)]);
            }
        }
        "long" => blocks.extend([
            block("paragraph", &"展开".repeat(500)),
            block("paragraph", &marker),
        ]),
        "mobile" | "share" | "duplicate" => {
            if case == "share" {
                doc.note = "这句是我的话".into();
            }
            if case == "duplicate" {
                blocks.push(post("乙", "b", "", "original", "甲先说出观点"));
            }
            blocks.push(block("paragraph", &marker));
        }
        "heading" | "nestedhead" => {
            blocks.push(heading(2));
            if case == "nestedhead" {
                blocks.push(heading(3));
            }
            blocks.push(block("paragraph", &marker));
        }
        "custom" | "email" | "revision" | "english" | "paragraph" => {
            if case == "custom" {
                doc.url = "https://briefs.example.org/p/issue".into();
            }
            if case == "email" {
                doc.url.clear();
            }
            blocks.push(block("paragraph", &marker));
        }
        "caption" => blocks.extend([photo("甲", "", 0), block("paragraph", &marker)]),
        "footnote" => blocks.push(block("footnote", &marker)),
        "code" => blocks.extend([code(), block("paragraph", &marker)]),
        "htmlcode" => blocks.extend([
            block("code", "let tag = \"<span>text</span>\";"),
            block("paragraph", &marker),
        ]),
        "table" => blocks.extend([
            block("table", "第一列\t第二列\t第三列\n甲\t乙\t丙"),
            photo("甲", "", 0),
            block("paragraph", &marker),
        ]),
        "formula" => blocks.extend([block("formula", "E=mc^2"), block("paragraph", &marker)]),
        "order" => blocks.extend([
            block("paragraph", "左边第二段"),
            block("paragraph", "右边第一段"),
            block("paragraph", &marker),
        ]),
        "list" => blocks.extend([
            Block {
                level: 2,
                ..block("list", "项目")
            },
            block("quote", &marker),
        ]),
        "complex" | "mixed" => blocks.extend([
            heading(3),
            block("paragraph", &"绵延".repeat(1000)),
            code(),
            photo("甲", "", 0),
            block("formula", "a+b=c"),
            block("footnote", &marker),
        ]),
        case => panic!("missing fixture: {case}"),
    }
    doc.blocks = blocks;
    doc
}
fn quote(db: &CaptureStore, id: &str, index: usize, text: &str) -> Anchor {
    db.cite(
        id,
        &[Selection {
            block: index,
            start: 0,
            end: text.len(),
        }],
    )
    .unwrap()
}
#[test]
fn forty_offline_renditions_reopen_search_and_resolve_old_coordinates() {
    let (root, notes, db) = fixture();
    let examples: Vec<[String; 4]> = serde_json::from_str(include_str!(
        "../../../tests/fixtures/capture/store/reading.json"
    ))
    .unwrap();
    assert_eq!(examples.len(), 40);
    let mut saved = vec![];
    for [id, platform, case, expected] in examples {
        let doc = example(&id, &platform, &case, &expected);
        let receipt = db.save(doc.clone()).unwrap();
        assert_eq!(receipt.scope, "full", "{id}");
        let at = doc
            .blocks
            .iter()
            .rposition(|b| b.text.contains(&expected))
            .unwrap();
        let a = quote(&db, &receipt.revision_id, at, &doc.blocks[at].text);
        db.confirm_citation(&a.id).unwrap();
        if matches!(case.as_str(), "mobile" | "revision") {
            let mut later = doc.clone();
            later.request_id.push_str("-next");
            if case == "mobile" {
                later.url = format!("https://m.weibo.cn/status/{id}");
            } else {
                later.blocks[at].text = "改版的新结论".into();
            }
            assert_eq!(db.save(later).unwrap().source_id, receipt.source_id);
        }
        saved.push((doc, receipt, a));
    }
    drop(db);
    drop(notes);
    capture::verify(&root.path().join("capture-v1")).unwrap();
    let db = CaptureStore::open_existing(root.path()).unwrap().unwrap();
    assert_eq!(db.list(&Filter::default()).unwrap().len(), 40);
    for (doc, receipt, a) in saved {
        let marker = format!("证据{}", doc.request_id);
        let hits = db
            .list(&Filter {
                query: marker,
                history: true,
                ..Default::default()
            })
            .unwrap();
        assert!(
            hits.iter()
                .any(|s| s.revision_id == receipt.revision_id && s.hit.is_some()),
            "{}",
            doc.request_id
        );
        let (read, anchor) = db.resolve(&a.id).unwrap();
        assert_eq!(anchor, a);
        assert_eq!(read.summary.scope, "full");
        assert_eq!(read.summary.missing_images, 0);
        assert_eq!(read.summary.platform, doc.platform);
        assert_eq!(read.blocks.len(), doc.blocks.len());
        for (mut got, want) in read.blocks.into_iter().zip(doc.blocks) {
            if want.kind == "image" {
                got.image = STANDARD.encode(fs::read(db.image_path(&got.image).unwrap()).unwrap());
            }
            assert_eq!(got, want, "{}", doc.request_id);
        }
        assert_eq!(
            read.notes,
            if doc.note.is_empty() {
                vec![]
            } else {
                vec![doc.note]
            }
        );
    }
}

#[test]
fn ten_exception_cases_never_claim_more_than_the_saved_content() {
    let (root, _notes, db) = fixture();
    let mut preview = input("E01", "substack");
    preview.scope = "preview".into();
    preview.text = "预览第一段".into();
    assert_eq!(db.save(preview).unwrap().scope, "preview");
    let mut clipped = input("E02", "weibo");
    clipped.gaps.push("长微博未展开".into());
    clipped.text = "标题".into();
    assert_eq!(db.save(clipped).unwrap().scope, "partial");
    let mut absent = input("E03", "x");
    absent
        .blocks
        .push(post("甲", "b", "missing", "continuation", "只拿到了后半句"));
    let r = db.save(absent).unwrap();
    let a = db.get(&r.source_id, None).unwrap();
    assert_eq!(r.scope, "partial");
    assert!(!a.gaps.is_empty());
    assert_ne!(a.blocks[0].relation, "continuation");
    let mut broken = input("E04", "web");
    broken.blocks = vec![
        block("paragraph", "正文"),
        photo("甲", "", 0),
        photo("甲", "", 0),
        Block {
            image: "invalid".into(),
            ..block("image", "缺图")
        },
    ];
    let r = db.save(broken).unwrap();
    assert_eq!((r.saved_images, r.missing_images), (2, 1));
    let mut unknown = input("E05", "x");
    unknown.blocks = vec![
        post("甲", "a", "", "original", "原话"),
        post("", "b", "a", "continuation", "未知作者"),
    ];
    let r = db.save(unknown).unwrap();
    assert_ne!(
        db.get(&r.source_id, None).unwrap().blocks[1].relation,
        "continuation"
    );
    let repeat = example("E06", "web", "repeat", "重复");
    let r = db.save(repeat).unwrap();
    let a = quote(&db, &r.revision_id, 3, "证据E06 重复");
    assert_eq!(db.resolve(&a.id).unwrap().1.ranges[0].block, 3);
    let conn = Connection::open(root.path().join("capture-v1/catalog.sqlite")).unwrap();
    conn.execute("UPDATE anchors SET ranges='[]' WHERE id=?", [&a.id])
        .unwrap();
    assert!(db.resolve(&a.id).is_err());
    conn.execute(
        "UPDATE anchors SET ranges=? WHERE id=?",
        rusqlite::params![serde_json::to_string(&a.ranges).unwrap(), a.id],
    )
    .unwrap();
    let mut script = input("E07", "web");
    script.blocks.push(Block {
        url: "javascript:alert(1)".into(),
        ..block("link", "writer-local://sheet/fake")
    });
    let r = db.save(script).unwrap();
    let a = db.get(&r.source_id, None).unwrap();
    assert!(a.blocks[0].url.is_empty() && !a.blocks[0].text.contains("writer-local:"));
    let mut media = input("E08", "web");
    media.blocks.extend([
        block("paragraph", "保留文字"),
        Block {
            image: STANDARD.encode("<svg><script/></svg>"),
            ..block("image", "unsupported")
        },
    ]);
    let r = db.save(media).unwrap();
    assert_eq!((r.saved_images, r.missing_images), (0, 1));
    let mut secret = input("E09", "web");
    secret.url.push_str("?token=private-value&id=4");
    secret.text = "邮件 https://example.org/unsubscribe/private-value".into();
    db.save(secret).unwrap();
    let bytes = fs::read(root.path().join("capture-v1/catalog.sqlite")).unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("private-value"));
    let mut multi = input("E10", "web");
    multi.blocks = vec![block("paragraph", "文字已存"), block("image", "缺图")];
    let r = db.save(multi.clone()).unwrap();
    assert_eq!(r.missing_images, 1);
    drop(db);
    let db = CaptureStore::open(root.path()).unwrap();
    assert_eq!(db.save(multi.clone()).unwrap(), r);
    let images = [(1, image(ImageFormat::Png))];
    let final_receipt = db.complete_images("E10", &images).unwrap();
    assert_eq!(final_receipt.missing_images, 0);
    assert_eq!(db.receipt("E10").unwrap(), Some(final_receipt.clone()));
    assert_eq!(db.complete_images("E10", &images).unwrap(), final_receipt);
    assert_eq!(db.save(multi).unwrap(), final_receipt);
    assert_eq!(db.revisions(&r.source_id).unwrap().len(), 2);
    db.undo("E10").unwrap();
    assert!(db.complete_images("E10", &images).is_err());
    capture::verify(&root.path().join("capture-v1")).unwrap();
}

#[test]
fn replay_conflicts_concurrent_retries_and_downgrades_leave_one_best_copy() {
    let (root, _notes, db) = fixture();
    let doc = example("P01", "web", "paragraph", "最完整的版本");
    let receipts = std::thread::scope(|s| {
        let tasks = (0..6)
            .map(|_| s.spawn(|| db.save(doc.clone()).unwrap()))
            .collect::<Vec<_>>();
        tasks
            .into_iter()
            .map(|task| task.join().unwrap())
            .collect::<Vec<_>>()
    });
    let first = &receipts[0];
    let source = &first.source_id;
    assert!(receipts.iter().all(|r| r == first));
    let mut conflict = doc.clone();
    conflict.title.push('!');
    assert!(db.save(conflict).is_err());
    let mut duplicate = doc.clone();
    duplicate.request_id = "same-again".into();
    duplicate
        .url
        .push_str("?utm_source=private&fbclid=tracking");
    duplicate.note = "需要再读".into();
    let r = db.save(duplicate).unwrap();
    assert!(r.duplicate);
    assert_eq!(first.revision_id, r.revision_id);
    let mut excerpt = doc.clone();
    excerpt.request_id = "excerpt".into();
    excerpt.scope = "selection".into();
    excerpt.blocks = vec![block("paragraph", "选中的短句")];
    db.save(excerpt).unwrap();
    let mut link = input("P01", "web");
    link.request_id = "link".into();
    db.save(link).unwrap();
    db.add_note("P01", "补一句").unwrap();
    db.add_note("P01", "补一句").unwrap();
    assert_eq!(db.revisions(source).unwrap().len(), 3);
    let article = db.get(source, None).unwrap();
    assert_eq!(article.summary.revision_id, first.revision_id);
    assert_eq!(article.notes, vec!["补一句", "需要再读"]);
    db.undo("same-again").unwrap();
    db.undo("same-again").unwrap();
    assert_eq!(db.get(source, None).unwrap().notes, vec!["补一句"]);
    assert!(db.add_note("same-again", "迟到").is_err());
    assert_eq!(db.list(&Filter::default()).unwrap().len(), 1);
    capture::verify(&root.path().join("capture-v1")).unwrap();
}

#[test]
fn project_and_progress_are_local_and_quotes_reject_broken_graphemes() {
    let (root, notes, db) = fixture();
    let topic = GroupId("study".into());
    notes
        .create_study_project(topic.clone(), "读书", 123)
        .unwrap();
    let mut doc = input("P02", "web");
    doc.title = "Résumé".into();
    doc.blocks = vec![
        block("paragraph", "e\u{301} 🇨🇳 🧑‍🔬 原句"),
        block("code", "  下一行"),
    ];
    let a = db.save(doc.clone()).unwrap();
    let source = &a.source_id;
    assert!(db.set_project(source, "inbox", true).is_err());
    db.set_project(source, &topic.0, true).unwrap();
    assert_eq!(db.get(source, None).unwrap().projects, vec!["study"]);
    let project = Filter {
        project: topic.0.clone(),
        ..Default::default()
    };
    assert_eq!(db.list(&project).unwrap().len(), 1);
    let span = |block, start, end| Selection { block, start, end };
    for end in [1, 2, "e\u{301} 🇨".len(), "e\u{301} 🇨🇳 🧑".len(), 999] {
        assert!(db.mark(&a.revision_id, &[span(0, 0, end)], "").is_err());
        assert!(db.set_progress(source, "reading", 0, end).is_err());
    }
    let at = doc.blocks[0].text.find("原句").unwrap();
    let ranges = [
        span(0, at, at + "原句".len()),
        span(1, 0, doc.blocks[1].text.len()),
    ];
    let mark = db.mark(&a.revision_id, &ranges, "实验需复核").unwrap();
    assert_eq!(mark.quote, "原句\n  下一行");
    db.set_progress(source, "reading", 0, at).unwrap();
    let mut update = doc;
    update.request_id = "changed".into();
    update.blocks = vec![block("paragraph", "改版")];
    let newer = db.save(update).unwrap();
    let before = db.get(source, None).unwrap();
    assert_eq!(before.summary.revision_id, a.revision_id);
    assert_eq!(before.summary.offset, at);
    db.set_progress(source, "read", 0, 0).unwrap();
    assert_eq!(
        db.get(source, None).unwrap().summary.revision_id,
        newer.revision_id
    );
    assert_eq!(db.resolve(&mark.id).unwrap().1, mark);
    for (view, query, n) in [
        ("titles", "RÉSUMÉ", 1),
        ("titles", "复核", 0),
        ("all", "复核", 1),
        ("all", "改版", 1),
    ] {
        assert_eq!(
            db.list(&Filter {
                query: query.into(),
                view: view.into(),
                ..Default::default()
            })
            .unwrap()
            .len(),
            n
        );
    }
    db.remove_mark(&mark.id).unwrap();
    assert!(db.resolve(&mark.id).is_err());
    writer_store::library::LibraryRepository::new(notes.db_path())
        .delete_group(&topic, 456)
        .unwrap();
    assert!(db.list(&project).unwrap().is_empty());
    assert!(db.get(source, None).unwrap().projects.is_empty());
    capture::verify(&root.path().join("capture-v1")).unwrap();
}

#[test]
fn shared_blobs_survive_trash_restore_and_single_purge_and_reject_late_delivery() {
    let (root, _notes, db) = fixture();
    let original = example("P03", "web", "caption", "开头");
    let other = example("P04", "web", "caption", "另一篇");
    let a = db.save(original.clone()).unwrap();
    let b = db.save(other).unwrap();
    let article = db.get(&a.source_id, None).unwrap();
    let path = db.image_path(&article.blocks[1].image).unwrap();
    let cited = quote(&db, &a.revision_id, 0, &article.blocks[0].text);
    db.set_archived(&a.source_id, true).unwrap();
    assert_eq!(db.list(&Filter::default()).unwrap().len(), 1);
    assert_eq!(
        db.list(&Filter {
            view: "archived".into(),
            ..Default::default()
        })
        .unwrap()
        .len(),
        1
    );
    assert!(db.purge(&a.source_id).is_err());
    db.set_trashed(&a.source_id, true).unwrap();
    assert!(db.resolve(&cited.id).is_err());
    assert!(db.complete_images("P03", &[]).is_err());
    db.set_trashed(&a.source_id, false).unwrap();
    assert_eq!(db.resolve(&cited.id).unwrap().1, cited);
    db.set_trashed(&a.source_id, true).unwrap();
    db.purge(&a.source_id).unwrap();
    assert!(path.exists());
    assert!(db.save(original).is_err());
    assert!(db.complete_images("P03", &[]).is_err());
    assert!(db.resolve(&cited.id).is_err());
    db.set_trashed(&b.source_id, true).unwrap();
    db.purge(&b.source_id).unwrap();
    assert!(!path.exists());
    capture::verify(&root.path().join("capture-v1")).unwrap();
}

#[test]
fn read_only_owner_change_symlink_and_tampered_package_fail_closed() {
    let (root, notes, db) = fixture();
    let doc = example("P05", "web", "paragraph", "仅本地");
    let saved = db.save(doc.clone()).unwrap();
    let main = Connection::open(notes.db_path()).unwrap();
    main.execute(
        "UPDATE schema_meta SET value=999 WHERE key='schema_version'",
        [],
    )
    .unwrap();
    assert!(db.rename(&saved.source_id, "变动").is_err());
    assert!(CaptureStore::open(root.path()).is_err());
    main.execute(
        "UPDATE schema_meta SET value=? WHERE key='schema_version'",
        [writer_store::schema::CURRENT_SCHEMA_VERSION],
    )
    .unwrap();
    let alias = uuid::Uuid::new_v4().to_string();
    main.execute(
        "UPDATE schema_meta SET value=? WHERE key='local_id'",
        [alias],
    )
    .unwrap();
    assert!(db.save(doc.clone()).is_err());
    assert!(CaptureStore::open_existing(root.path()).unwrap().is_none());
    let dir = root.path().join("capture-v1");
    assert!(dir.exists());
    let fresh = CaptureStore::open(root.path()).unwrap();
    assert_ne!(fresh.id(), db.id());
    assert!(fresh.list(&Filter::default()).unwrap().is_empty());
    assert!(db.get(&saved.source_id, None).is_err());
    let dbfile = dir.join("catalog.sqlite");
    let renamed = dir.join("separate.sqlite");
    fs::rename(&dbfile, &renamed).unwrap();
    symlink(&renamed, &dbfile).unwrap();
    assert!(fresh.save(doc).is_err());
    fs::remove_file(&dbfile).unwrap();
    fs::rename(&renamed, &dbfile).unwrap();
    Connection::open(dbfile)
        .unwrap()
        .execute_batch("CREATE TRIGGER unexpected AFTER INSERT ON sources BEGIN SELECT 1; END;")
        .unwrap();
    assert!(capture::verify(&dir).is_err());
}

#[test]
fn image_delivery_and_multiline_notes_never_follow_the_wrong_event() {
    let (root, _notes, db) = fixture();
    let mut first = input("P06", "web");
    first.blocks = vec![block("paragraph", "之前版本"), block("image", "欠一张图")];
    let mut second = first.clone();
    second.request_id = "P06b".into();
    second.blocks[0].text = "后续版本".into();
    let a = db.save(first).unwrap();
    let b = db.save(second).unwrap();
    let edition = |r: &str| db.get(&a.source_id, Some(r)).unwrap().summary;
    assert_eq!(edition(&a.revision_id).request_id, "P06");
    assert_eq!(edition(&b.revision_id).request_id, "P06b");
    for invalid in [
        vec![],
        vec![(1, vec![])],
        vec![(1, b"invalid".to_vec())],
        vec![(0, image(ImageFormat::Jpeg))],
    ] {
        assert!(db.complete_images("P06", &invalid).is_err());
    }
    assert_eq!(db.receipt("P06").unwrap(), Some(a.clone()));
    assert_eq!(db.revisions(&a.source_id).unwrap().len(), 2);
    let completed = db
        .complete_images("P06", &[(1, image(ImageFormat::Jpeg))])
        .unwrap();
    assert!(edition(&a.revision_id).request_id.is_empty());
    assert_eq!(edition(&completed.revision_id).request_id, "P06");
    assert_eq!(edition(&b.revision_id).request_id, "P06b");
    assert_eq!(edition(&b.revision_id).missing_images, 1);
    let cited = quote(&db, &b.revision_id, 0, "后续版本");
    db.undo("P06b").unwrap();
    assert!(edition(&b.revision_id).request_id.is_empty());
    assert_eq!(db.resolve(&cited.id).unwrap().1, cited);
    for note in [
        "第一行\r\n第二行",
        "第一行\n第二行",
        "后追",
        "第一行\n第二行",
    ] {
        db.add_note("P06", note).unwrap();
    }
    assert_eq!(
        db.get(&a.source_id, None).unwrap().notes,
        vec!["第一行\n第二行\n后追"]
    );
    capture::verify(&root.path().join("capture-v1")).unwrap();
}

#[test]
fn suggestions_are_optional_reversible_and_preserve_event_and_anchor_identity() {
    let (root, _notes, db) = fixture();
    let mut original = example("P07", "web", "paragraph", "第一篇");
    original.title = "读书笔记".into();
    let mut duplicate = original.clone();
    duplicate.request_id = "P07b".into();
    duplicate.url = "https://another.example/read".into();
    duplicate.author = "乙".into();
    duplicate.blocks[0].text = "其他作者完全不同的内容".into();
    let a = db.save(original).unwrap();
    let b = db.save(duplicate).unwrap();
    let x = &a.source_id;
    let y = &b.source_id;
    assert_ne!(x, y);
    let cited = quote(&db, &a.revision_id, 0, "文章的开头");
    assert!(db.related(x).unwrap().is_empty());
    assert_eq!(db.suggestions(x).unwrap()[0].source_id, *y);
    assert!(db.set_related(x, x, true).is_err());
    assert!(db.set_related(x, "missing", true).is_err());
    db.set_related(x, y, true).unwrap();
    db.set_related(y, x, true).unwrap();
    assert_eq!(db.related(x).unwrap().len(), 1);
    assert_eq!(db.related(y).unwrap()[0].source_id, *x);
    assert!(db.suggestions(x).unwrap().is_empty());
    assert_eq!(db.list(&Filter::default()).unwrap().len(), 2);
    assert_eq!(db.receipt("P07").unwrap().as_ref(), Some(&a));
    assert_eq!(db.receipt("P07b").unwrap().as_ref(), Some(&b));
    assert_eq!(db.resolve(&cited.id).unwrap().1, cited);
    let snapshot = root.path().join("snap");
    assert!(capture::snapshot(root.path(), &snapshot).unwrap());
    capture::verify(&snapshot).unwrap();
    db.set_related(y, x, false).unwrap();
    assert!(db.related(x).unwrap().is_empty());
    assert!(!db.suggestions(y).unwrap().is_empty());
    db.set_related(y, x, true).unwrap();
    db.set_trashed(y, true).unwrap();
    assert!(db.related(x).unwrap().is_empty());
    db.set_trashed(y, false).unwrap();
    assert_eq!(db.related(x).unwrap()[0].source_id, *y);
    db.set_trashed(y, true).unwrap();
    db.purge(y).unwrap();
    assert!(db.related(x).unwrap().is_empty());
    assert_eq!(db.resolve(&cited.id).unwrap().1, cited);
    capture::verify(&root.path().join("capture-v1")).unwrap();
}

#[test]
fn interrupted_capture_transaction_rolls_back_before_reopening() {
    const COOKIE: &str = "WRITER_CAPTURE_SYNTHETIC_FAULT_TEST";
    if let Ok(cookie) = std::env::var(COOKIE) {
        // The child can touch only the synthetic directory just created by
        // this test. Exit before Connection::drop can roll the transaction back.
        assert_eq!(fs::read_to_string(".synthetic-fault-test").unwrap(), cookie);
        let conn = Connection::open_with_flags(
            "capture-v1/catalog.sqlite",
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
        )
        .unwrap();
        conn.execute_batch(
            "PRAGMA cache_size=4; PRAGMA synchronous=FULL; BEGIN IMMEDIATE;
            UPDATE sources SET title='未提交';
            CREATE TABLE uncommitted_page_spill(bytes BLOB);
            INSERT INTO uncommitted_page_spill VALUES(zeroblob(1048576));",
        )
        .unwrap();
        std::process::exit(0);
    }
    let (root, _notes, db) = fixture();
    let original = example("P08", "web", "paragraph", "断电前");
    let a = db.save(original.clone()).unwrap();
    let cookie = uuid::Uuid::new_v4().to_string();
    fs::write(root.path().join(".synthetic-fault-test"), &cookie).unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .current_dir(root.path())
        .env(COOKIE, cookie)
        .args([
            "--exact",
            "interrupted_capture_transaction_rolls_back_before_reopening",
        ])
        .status()
        .unwrap();
    assert!(status.success());
    assert!(
        root.path()
            .join("capture-v1/catalog.sqlite-journal")
            .is_file()
    );
    let reopened = CaptureStore::open(root.path()).unwrap();
    assert_eq!(
        reopened.get(&a.source_id, None).unwrap().summary.title,
        original.title
    );
    assert_eq!(reopened.save(original).unwrap(), a);
    let conn = Connection::open(root.path().join("capture-v1/catalog.sqlite")).unwrap();
    assert_eq!(
        conn.query_row("SELECT serial FROM metadata", [], |r| r.get::<_, u64>(0))
            .unwrap(),
        1
    );
    capture::verify(&root.path().join("capture-v1")).unwrap();
}

#[test]
fn anonymous_copies_and_sensitive_urls_do_not_bind_unrelated_material() {
    let (root, _notes, db) = fixture();
    let mut pasted = example("P09", "web", "paragraph", "无网址");
    pasted.url.clear();
    let a = db.save(pasted.clone()).unwrap();
    db.rename(&a.source_id, "本机显示名称").unwrap();
    pasted.request_id = "P09b".into();
    let b = db.save(pasted).unwrap();
    assert_ne!(a.source_id, b.source_id);
    assert_eq!(
        db.suggestions(&a.source_id).unwrap()[0].source_id,
        b.source_id
    );
    for url in [
        "file:///tmp/test",
        "https://127.0.0.1/",
        "https://a.localhost./",
        "https://user:bad@site.example/",
        "https://site.example/#token=private",
        "https://site.example/#sig=private",
    ] {
        let mut doc = input("P10", "web");
        doc.url = url.into();
        assert!(db.save(doc).is_err());
    }
    let mut doc = input("P11", "web");
    doc.url = "https://site.example/read?author=one&chapter=3#p14".into();
    let c = db.save(doc.clone()).unwrap();
    assert_eq!(db.get(&c.source_id, None).unwrap().summary.url, doc.url);
    doc.request_id.push('b');
    doc.url = doc.url.replace("author=one", "author=two");
    assert_ne!(db.save(doc).unwrap().source_id, c.source_id);
    let path = root.path().join("capture-v1/catalog.sqlite");
    let conn = Connection::open(path).unwrap();
    conn.execute(
        "UPDATE sources SET identity='injected' WHERE id=?",
        [c.source_id],
    )
    .unwrap();
    assert!(capture::verify(&root.path().join("capture-v1")).is_err());
}

/// Synthetic demo B. This exercises explicit, post-extraction relationships,
/// with no assumption about access to either platform.
#[test]
fn demo_b_missing_parent_distinct_image_owners_and_revision_pinned_quote() {
    let (root, notes, db) = fixture();
    let mut thread = input("X42", "x");
    thread.title = "小样本与风向".into();
    thread.author = "A".into();
    thread.blocks = vec![
        post("A", "A1", "", "original", "先提出一个观点"),
        post("B", "B", "A1", "reply", "我反对这个假设。"),
        post(
            "A",
            "A3",
            "A2",
            "continuation",
            "当样本只有 12 组时，图中差异不明显。",
        ),
        Block {
            post_id: "A3".into(),
            author: "A".into(),
            ..block("paragraph", "请在测试结束后复查。")
        },
        photo("", "A3", 0),
        post("A", "A4", "A3", "continuation", "最后补一条限制。"),
        post("C", "C", "A4", "quote", "另一组的原话。"),
        photo("C", "C", 0),
    ];
    let a = db.save(thread.clone()).unwrap();
    assert_eq!(a.scope, "partial");
    let before = db.get(&a.source_id, None).unwrap();
    let blocks = &before.blocks;
    assert_eq!(
        (blocks[2].kind.as_str(), blocks[2].post_id.as_str()),
        ("gap", "A2")
    );
    assert!(blocks[2].text.contains("A2"));
    assert_eq!(before.gaps, [blocks[2].text.clone()]);
    assert_eq!(blocks[3].relation, "");
    assert_eq!(blocks[3].parent_id, "A2");
    assert_eq!(blocks[6].relation, "continuation");
    assert_eq!(blocks[1].relation, "reply");
    assert_eq!(blocks[7].relation, "quote");
    assert_eq!(blocks[5].author, "A");
    assert_eq!(blocks[8].author, "C");
    assert_eq!(blocks[5].image, blocks[8].image);
    assert!(!blocks[8].image.is_empty());
    let intro = Selection {
        block: 0,
        start: 0,
        end: "先提出".len(),
    };
    let spans = [
        Selection {
            block: 3,
            start: "当样本只有 ".len(),
            end: "当样本只有 12 组时".len(),
        },
        Selection {
            block: 4,
            start: 0,
            end: "请在测试结束后".len(),
        },
    ];
    assert!(db.cite(&a.revision_id, &[intro, spans[0].clone()]).is_err());
    let mark = db.mark(&a.revision_id, &spans, "这里的数字要复核").unwrap();
    let quote = db.cite(&a.revision_id, &spans).unwrap();
    assert_eq!(quote.quote, "12 组时\n请在测试结束后");
    db.confirm_citation(&quote.id).unwrap();
    let mut supplement = thread;
    supplement.request_id = "again-with-gap".into();
    supplement.url.clear();
    supplement.gaps = before.gaps.clone();
    supplement.blocks = blocks.clone();
    for b in &mut supplement.blocks {
        if !b.image.is_empty() {
            b.image = STANDARD.encode(fs::read(db.image_path(&b.image).unwrap()).unwrap());
        }
    }
    // Reusing a reading copy must not insert the gap twice.
    assert_eq!(
        db.supplement(&a.source_id, supplement.clone())
            .unwrap()
            .revision_id,
        a.revision_id
    );
    supplement.request_id = "corrected".into();
    supplement.blocks[3].relation = "continuation".into();
    supplement.blocks[3].text = supplement.blocks[3].text.replace("12", "24");
    supplement
        .blocks
        .insert(2, post("A", "A2", "A1", "continuation", "只有在无风时"));
    let updated = db.supplement(&a.source_id, supplement.clone()).unwrap();
    assert_eq!(updated.scope, "full");
    assert_eq!(db.supplement(&a.source_id, supplement).unwrap(), updated);
    assert_eq!(db.revisions(&a.source_id).unwrap().len(), 2);
    db.rename(&a.source_id, "数据与假设").unwrap();
    for id in ["topic-a", "topic-b"] {
        notes
            .create_study_project(GroupId(id.into()), id, 1)
            .unwrap();
        db.set_project(&a.source_id, id, true).unwrap();
    }
    db.set_project(&a.source_id, "topic-a", false).unwrap();
    drop(db);
    drop(notes);
    capture::verify(&root.path().join("capture-v1")).unwrap();
    let db = CaptureStore::open_existing(root.path()).unwrap().unwrap();
    let latest = db.get(&a.source_id, None).unwrap();
    assert_eq!(latest.summary.revision_id, updated.revision_id);
    assert!(latest.gaps.is_empty());
    assert!(latest.blocks.iter().all(|b| b.kind != "gap"));
    assert_eq!(latest.projects, ["topic-b"]);
    assert_eq!(latest.blocks[2].post_id, "A2");
    assert!(latest.blocks[3].text.contains("24"));
    assert_eq!(latest.blocks[3].relation, "continuation");
    for saved in [quote, mark] {
        let (old, anchor) = db.resolve(&saved.id).unwrap();
        assert_eq!(old.summary.revision_id, a.revision_id);
        assert_eq!(old.blocks, *blocks);
        assert_eq!(anchor, saved);
    }
    for (query, want) in [
        ("数据与假设", &updated.revision_id),
        ("24 组时", &updated.revision_id),
        ("数字要复核", &a.revision_id),
    ] {
        let rows = db
            .list(&Filter {
                query: query.into(),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(&rows[0].revision_id, want);
        if query == "数字要复核" {
            assert_eq!(rows[0].hit.as_ref(), Some(&spans[0]));
        }
    }
    let rows = db
        .list(&Filter {
            query: "数字要复核".into(),
            history: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].revision_id, a.revision_id);
}

#[test]
fn demo_b_weibo_nested_reposts_keep_distinct_media_and_missing_original() {
    let (root, _notes, db) = fixture();
    let mut thread = input("W41", "weibo");
    thread.blocks = vec![
        post("甲", "w1", "", "original", "第一手数据"),
        photo("甲", "w1", 0),
        post("乙", "w2", "w1", "repost", "我转发原博"),
        post("丙", "w3", "w2", "repost", "我的观察与配图"),
        photo("", "w3", 1),
    ];
    let first = db.save(thread.clone()).unwrap();
    let article = db.get(&first.source_id, None).unwrap();
    assert_eq!(article.summary.scope, "full");
    assert_eq!(article.blocks[1].author, "甲");
    assert_eq!(article.blocks[4].author, "丙");
    assert_ne!(article.blocks[1].image, article.blocks[4].image);
    let mut bad = thread.clone();
    bad.request_id = "wrong-owner".into();
    bad.blocks[4].author = "甲".into();
    assert!(db.save(bad).is_err());
    let mut repost = thread.clone();
    repost.request_id = "missing-repost".into();
    repost.blocks.drain(0..2);
    let missing = db.save(repost).unwrap();
    assert_eq!(missing.scope, "partial");
    let shown = db
        .get(&first.source_id, Some(&missing.revision_id))
        .unwrap();
    assert_eq!(shown.blocks[0].kind, "gap");
    assert_eq!(shown.blocks[0].post_id, "w1");
    assert_eq!(shown.blocks[1].relation, "repost");
    assert_eq!(shown.blocks[1].author, "乙");
    assert_eq!(
        db.get(&first.source_id, None).unwrap().summary.revision_id,
        first.revision_id
    );
    let mut just_repost = input("W42", "weibo");
    just_repost.blocks = vec![post("乙", "w2", "", "repost", "只留下了转发语")];
    let r = db.save(just_repost).unwrap();
    assert_eq!(r.scope, "partial");
    let copy = db.get(&r.source_id, None).unwrap();
    assert_eq!(copy.blocks[0].text, "只留下了转发语");
    assert_eq!(copy.blocks[1].kind, "gap");
    let mut wrong = thread.clone();
    wrong.request_id = "not-a-continuation".into();
    wrong.blocks[3].author = "乙".into();
    wrong.blocks[3].relation = "continuation".into();
    let r = db.save(wrong).unwrap();
    assert_eq!(r.scope, "partial");
    assert_ne!(
        db.get(&r.source_id, Some(&r.revision_id)).unwrap().blocks[3].relation,
        "continuation"
    );
    capture::verify(&root.path().join("capture-v1")).unwrap();
}

#[test]
fn supplement_requires_its_explicit_live_target_even_after_retry_and_switch() {
    let (root, _notes, db) = fixture();
    let (_other_root, _other_notes, other) = fixture();
    for (index, url) in [
        "",
        "https://t.cn/abc",
        "https://t.co/abc",
        "https://example.org/chapter?part=1",
    ]
    .into_iter()
    .enumerate()
    {
        let mut doc = CaptureInput {
            request_id: format!("link-{index}"),
            url: url.into(),
            ..Default::default()
        };
        if url.is_empty() {
            doc.text = "无链接的旧段落".into();
        }
        let first = db.save(doc.clone()).unwrap();
        let source = &first.source_id;
        let mut addition = CaptureInput {
            request_id: format!("add-{index}"),
            text: "手工补录的全文".into(),
            scope: "full".into(),
            ..Default::default()
        };
        let receipt = db.supplement(source, addition.clone()).unwrap();
        assert_eq!(&receipt.source_id, source);
        assert_ne!(receipt.revision_id, first.revision_id);
        assert_eq!(db.get(source, None).unwrap().summary.url, url);
        assert_eq!(db.supplement(source, addition.clone()).unwrap(), receipt);
        assert!(other.supplement(source, addition.clone()).is_err());
        assert!(db.save(addition.clone()).is_err());
        if index < 3 {
            doc.request_id.push('b');
            let same = db.save(doc).unwrap();
            assert_ne!(same.source_id, *source);
            assert!(db.supplement(&same.source_id, addition.clone()).is_err());
        }
        addition.request_id.push('z');
        addition.url = "https://other.example/page".into();
        assert!(db.supplement(source, addition.clone()).is_err());
        assert!(db.receipt(&addition.request_id).unwrap().is_none());
        addition.url.clear();
        addition.platform = "substack".into();
        assert!(db.supplement(source, addition.clone()).is_err());
        addition.platform.clear();
        db.set_trashed(source, true).unwrap();
        assert!(db.supplement(source, addition.clone()).is_err());
        db.purge(source).unwrap();
        assert!(db.supplement(source, addition).is_err());
    }
    capture::verify(&root.path().join("capture-v1")).unwrap();
}

#[test]
fn canonical_status_versions_and_undo_choose_the_latest_live_complete_copy() {
    let (root, _notes, db) = fixture();
    let mut doc = input("X51", "x");
    doc.text = "初版".into();
    doc.url = "https://twitter.com/alice/status/95001".into();
    let a = db.save(doc.clone()).unwrap();
    doc.request_id = "alias".into();
    doc.url = "https://x.com/i/web/status/95001".into();
    doc.text = "校订".into();
    let b = db.save(doc.clone()).unwrap();
    assert_eq!(a.source_id, b.source_id);
    assert_eq!(
        db.get(&a.source_id, None).unwrap().summary.revision_id,
        b.revision_id
    );
    let anchored = quote(&db, &b.revision_id, 0, "校订");
    db.undo("alias").unwrap();
    assert_eq!(
        db.get(&a.source_id, None).unwrap().summary.revision_id,
        a.revision_id
    );
    assert_eq!(db.resolve(&anchored.id).unwrap().1, anchored);
    doc.request_id = "third".into();
    doc.url = "https://x.com/alice/status/95001?utm_source=foo".into();
    doc.text = "新".into();
    let c = db.save(doc.clone()).unwrap();
    assert_eq!(
        db.get(&a.source_id, None).unwrap().summary.revision_id,
        c.revision_id
    );
    let conn = Connection::open(root.path().join("capture-v1/catalog.sqlite")).unwrap();
    conn.execute(
        "UPDATE revisions SET created=1 WHERE id=?",
        [&c.revision_id],
    )
    .unwrap();
    conn.execute("UPDATE events SET created=2 WHERE request='third'", [])
        .unwrap();
    assert_eq!(db.get(&a.source_id, None).unwrap().summary.saved_at, 2);
    doc.request_id = "repeat".into();
    assert!(db.save(doc).unwrap().duplicate);
    assert!(db.get(&a.source_id, None).unwrap().summary.saved_at > 2);
    db.undo("repeat").unwrap();
    assert_eq!(db.get(&a.source_id, None).unwrap().summary.saved_at, 2);
    capture::verify(&root.path().join("capture-v1")).unwrap();
}

#[test]
fn missing_parent_gap_is_idempotent_through_image_delivery_and_replacement() {
    let (root, _notes, db) = fixture();
    let mut doc = input("X52", "x");
    doc.blocks = vec![
        post("甲", "A1", "", "original", "开头"),
        post("甲", "A3", "A2", "continuation", "图里的内容"),
        Block {
            post_id: "A3".into(),
            ..block("image", "未加载")
        },
    ];
    let saved = db.save(doc.clone()).unwrap();
    let before = db.get(&saved.source_id, None).unwrap();
    assert_eq!(before.blocks.len(), 4);
    assert_eq!(before.blocks[1].kind, "gap");
    assert_eq!(before.blocks[3].kind, "image");
    let png = image(ImageFormat::Png);
    let fixed = db
        .complete_images(&saved.request_id, &[(3, png.clone())])
        .unwrap();
    let partial = db.get(&saved.source_id, None).unwrap();
    assert_eq!(partial.summary.scope, "partial");
    assert_eq!(partial.summary.revision_id, fixed.revision_id);
    assert_eq!(partial.summary.missing_images, 0);
    assert_eq!(partial.blocks.len(), 4);
    doc.gaps = partial.gaps;
    doc.blocks = partial.blocks;
    doc.blocks[3].image = STANDARD.encode(png);
    doc.request_id = "with-picture".into();
    assert_eq!(
        db.supplement(&saved.source_id, doc.clone())
            .unwrap()
            .revision_id,
        fixed.revision_id
    );
    doc.request_id = "parent-restored".into();
    doc.blocks[1] = post("甲", "A2", "A1", "continuation", "补回上一帖");
    doc.blocks[2].relation = "continuation".into();
    let done = db.supplement(&saved.source_id, doc).unwrap();
    assert_eq!(done.scope, "full");
    let complete = db.get(&saved.source_id, None).unwrap();
    assert!(complete.gaps.is_empty());
    assert_eq!(complete.blocks[2].parent_id, "A2");
    assert_eq!(complete.blocks[3].author, "甲");
    capture::verify(&root.path().join("capture-v1")).unwrap();
}

#[test]
fn cycles_unattributed_speech_and_invalid_supplements_do_not_become_complete() {
    let (root, _notes, db) = fixture();
    let mut doc = input("X53", "x");
    doc.blocks = vec![
        post("甲", "A", "B", "continuation", "开头"),
        post("甲", "B", "A", "continuation", "内容"),
    ];
    assert!(db.save(doc.clone()).is_err());
    doc.blocks[0] = post("甲", "A", "", "original", "开头");
    doc.blocks[1] = post("乙", "B", "A", "continuation", "乙的回复");
    let r = db.save(doc.clone()).unwrap();
    assert_eq!(r.scope, "partial");
    assert_eq!(
        db.get(&r.source_id, None).unwrap().blocks[1].relation,
        "reply"
    );
    let mut wrong = doc.clone();
    wrong.request_id = "wrong-owner".into();
    wrong.blocks.push(Block {
        post_id: "B".into(),
        author: "甲".into(),
        ..block("paragraph", "不能张冠李戴")
    });
    assert!(db.supplement(&r.source_id, wrong).is_err());
    for blocks in [
        vec![],
        vec![block("image", "只有替代文字")],
        vec![block("gap", "没有内容")],
    ] {
        assert!(
            db.supplement(
                &r.source_id,
                CaptureInput {
                    blocks,
                    ..Default::default()
                }
            )
            .is_err()
        );
    }
    assert_eq!(db.revisions(&r.source_id).unwrap().len(), 1);
    capture::verify(&root.path().join("capture-v1")).unwrap();
}

#[test]
fn unconfirmed_social_material_replays_without_claiming_an_author_or_root() {
    let (root, _notes, db) = fixture();
    for (i, blocks) in [
        vec![
            post("甲", "A", "", "original", "原帖"),
            post("", "B", "A", "continuation", "未署名"),
        ],
        vec![
            post("甲", "A", "", "original", "原帖"),
            post("乙", "B", "A", "original", "不能既是关联内容又是主帖"),
        ],
        vec![post("甲", "A", "", "original", "原帖"), photo("乙", "", 0)],
        vec![post("乙", "B", "", "reply", "只保留反驳")],
        vec![post("乙", "B", "", "quote", "引文的出处未收录")],
        vec![
            post("乙", "B", "", "repost", "只有转发语"),
            block("gap", "另缺一张图"),
        ],
    ]
    .into_iter()
    .enumerate()
    {
        let mut doc = input(&format!("X9{i}"), "x");
        doc.blocks = blocks;
        let saved = db.save(doc.clone()).unwrap();
        let copy = db.get(&saved.source_id, None).unwrap();
        assert_eq!(copy.summary.scope, "partial");
        assert!(!copy.gaps.is_empty());
        if i == 2 {
            assert!(copy.blocks[1].post_id.is_empty());
            assert_eq!(copy.blocks[1].author, "乙");
        }
        doc.blocks = copy.blocks;
        doc.gaps = copy.gaps;
        for b in &mut doc.blocks {
            if !b.image.is_empty() {
                b.image = STANDARD.encode(fs::read(db.image_path(&b.image).unwrap()).unwrap());
            }
        }
        doc.request_id.push_str("-repeat");
        let again = db.supplement(&saved.source_id, doc).unwrap();
        assert_eq!(again.revision_id, saved.revision_id, "case {i}");
    }
    capture::verify(&root.path().join("capture-v1")).unwrap();
}

#[test]
fn late_image_delivery_does_not_make_older_text_the_newest_collection() {
    let (root, _notes, db) = fixture();
    let mut older = input("X86", "x");
    older.blocks = vec![
        post("甲", "A", "", "original", "旧数字 12"),
        block("image", "未到的配图"),
    ];
    let first = db.save(older.clone()).unwrap();
    let mut newer = older.clone();
    newer.request_id = "newer-revision".into();
    newer.blocks[0].text = "新数字 24".into();
    let image = image(ImageFormat::Png);
    newer.blocks[1].image = STANDARD.encode(&image);
    let second = db.save(newer).unwrap();
    let conn = Connection::open(root.path().join("capture-v1/catalog.sqlite")).unwrap();
    conn.execute(
        "UPDATE events SET created=12 WHERE request=?",
        [&first.request_id],
    )
    .unwrap();
    let delayed = db
        .complete_images(&first.request_id, &[(1, image)])
        .unwrap();
    let read = |revision: Option<&str>| db.get(&first.source_id, revision).unwrap();
    assert_eq!(read(None).summary.revision_id, second.revision_id);
    let old = read(Some(&delayed.revision_id));
    assert_eq!(old.summary.saved_at, 12);
    assert_eq!(old.summary.saved_images, 1);
    assert_eq!(old.blocks[0].text, "旧数字 12");
    older.request_id = "explicit-repeat".into();
    older.blocks[1].image =
        STANDARD.encode(fs::read(db.image_path(&old.blocks[1].image).unwrap()).unwrap());
    let latest = db.save(older).unwrap();
    assert!(latest.duplicate);
    assert_eq!(read(None).summary.revision_id, delayed.revision_id);
    db.undo(&latest.request_id).unwrap();
    assert_eq!(read(None).summary.revision_id, second.revision_id);
    capture::verify(&root.path().join("capture-v1")).unwrap();
}

#[test]
fn attach_url_retains_immutable_text_progress_blobs_and_portable_history() {
    use writer_store::backup::{BackupManager, CapturePackage};
    let (root, notes, db) = fixture();
    let mut input = example("P71", "web", "caption", "原句");
    input.url.clear();
    input.note = "为何要留".into();
    let original = db.save(input).unwrap();
    let source = &original.source_id;
    let before = db.get(source, None).unwrap();
    let anchor = quote(&db, &original.revision_id, 0, "文章");
    db.confirm_citation(&anchor.id).unwrap();
    db.set_progress(source, "reading", 0, "文章".len()).unwrap();
    db.rename(source, "手工题名").unwrap();
    let url = "https://x.com/alice/status/471?utm_source=test&token=never-copy";
    let attach = || db.attach_url(source, &original.revision_id, url, "bind71");
    let bound = attach().unwrap();
    assert_eq!(bound, attach().unwrap());
    assert_eq!(bound.source_id, *source);
    assert_ne!(bound.revision_id, original.revision_id);
    let after = db.get(source, None).unwrap();
    assert_eq!(after.summary.url, "https://x.com/alice/status/471");
    assert_eq!(after.summary.platform, "x");
    assert_eq!(after.summary.title, "手工题名");
    assert_eq!(after.summary.offset, "文章".len());
    assert_eq!(after.blocks, before.blocks);
    assert_eq!(after.notes, before.notes);
    assert_eq!(after.summary.versions, 2);
    assert_eq!(db.resolve(&anchor.id).unwrap().0.summary.url, "");
    assert!(
        db.attach_url(
            source,
            &original.revision_id,
            "https://example.org/other",
            "bind71"
        )
        .is_err()
    );
    assert!(
        db.attach_url(
            source,
            &original.revision_id,
            "https://example.org/other",
            "bind72"
        )
        .is_err()
    );
    let export = tempfile::tempdir().unwrap();
    let package = export.path().join("source.capture");
    CapturePackage::export(&notes, &package).unwrap();
    let (other, target, _other_db) = fixture();
    assert!(CapturePackage::import(&target, &package).unwrap());
    let manager = BackupManager::new(root.path().join("backups")).unwrap();
    let backup = manager.create_backup(&notes, 9, true).unwrap();
    let restored = export.path().join("restored");
    let _restored = manager.restore_full_library(&backup.id, &restored).unwrap();
    for root in [other.path(), restored.as_path(), root.path()] {
        capture::verify(&root.join("capture-v1")).unwrap();
        let copied = CaptureStore::open_existing(root).unwrap().unwrap();
        assert_eq!(copied.get(source, None).unwrap(), after);
        assert_eq!(copied.resolve(&anchor.id).unwrap().0.summary.url, "");
        assert_eq!(copied.receipt("bind71").unwrap(), Some(bound.clone()));
        let alias = CaptureInput {
            url: "https://twitter.com/alice/status/471".into(),
            ..Default::default()
        };
        assert_eq!(&copied.save(alias).unwrap().source_id, source);
    }
}

#[test]
fn attach_url_undo_frees_only_the_last_live_binding_and_rejects_stale_supplements() {
    let (root, _notes, db) = fixture();
    let original = db
        .save(CaptureInput {
            text: "仅摘录".into(),
            ..Default::default()
        })
        .unwrap();
    let source = &original.source_id;
    let address = "https://site.example/article?part=2";
    let bound = db
        .attach_url(source, &original.revision_id, address, "attach")
        .unwrap();
    let quote = quote(&db, &bound.revision_id, 0, "仅摘录");
    db.confirm_citation(&quote.id).unwrap();
    let supplement = CaptureInput {
        text: "全文".into(),
        scope: "full".into(),
        ..Default::default()
    };
    let next = db.supplement(source, supplement.clone()).unwrap();
    assert_eq!(db.get(source, None).unwrap().summary.url, address);
    db.undo("attach").unwrap();
    assert!(
        db.attach_url(source, &original.revision_id, address, "attach")
            .unwrap()
            .undone
    );
    assert!(
        db.attach_url(
            source,
            &original.revision_id,
            "https://other.example",
            "other"
        )
        .is_err()
    );
    capture::verify(&root.path().join("capture-v1")).unwrap();
    db.undo(&next.request_id).unwrap();
    assert!(db.get(source, None).unwrap().summary.url.is_empty());
    assert_eq!(db.resolve(&quote.id).unwrap().0.summary.url, address);
    let mut stale = supplement;
    stale.url = address.into();
    assert!(db.supplement(source, stale.clone()).is_err());
    let other = db.save(stale).unwrap();
    assert_ne!(&other.source_id, source);
    assert!(
        db.attach_url(source, &original.revision_id, address, "retry")
            .is_err()
    );
    let rebound = db
        .attach_url(
            source,
            &original.revision_id,
            "https://site.example/actual",
            "new",
        )
        .unwrap();
    assert_eq!(&rebound.source_id, source);
    assert_eq!(db.resolve(&quote.id).unwrap().0.summary.url, address);
    capture::verify(&root.path().join("capture-v1")).unwrap();
    db.undo("new").unwrap();
    capture::verify(&root.path().join("capture-v1")).unwrap();
}

#[test]
fn attach_url_declines_unsafe_short_stale_conflicting_or_cross_library_destinations() {
    let (root, _notes, db) = fixture();
    let (_r, _n, other) = fixture();
    let local = || {
        db.save(CaptureInput {
            text: "先保存".into(),
            ..Default::default()
        })
        .unwrap()
    };
    let first = local();
    let second = local();
    let url = "https://m.weibo.cn/detail/88221";
    let addr = |url: &str| db.attach_url(&first.source_id, &first.revision_id, url, "new-url");
    for bad in [
        "",
        "ftp://site.example/a",
        "file:///tmp/test",
        "http://127.0.0.1",
        "http://[::1]",
        "https://user:pw@public.example",
        "https://printer",
        "https://t.co/1",
        "https://t.cn/ABC",
        "https://bit.ly/abc",
        "https://localhost/a",
        "https://site.local/path",
        "http://100.64.0.1/",
        "http://169.254.0.1/",
    ] {
        assert!(addr(bad).is_err(), "{bad}");
    }
    assert!(
        other
            .attach_url(&first.source_id, &first.revision_id, url, "x")
            .is_err()
    );
    assert!(
        db.attach_url(&first.source_id, &second.revision_id, url, "x")
            .is_err()
    );
    db.set_trashed(&first.source_id, true).unwrap();
    assert!(addr(url).is_err());
    db.set_trashed(&first.source_id, false).unwrap();
    let owner = db
        .save(CaptureInput {
            url: "https://weibo.com/3355/88221".into(),
            ..Default::default()
        })
        .unwrap();
    assert!(addr(url).is_err());
    db.set_trashed(&owner.source_id, true).unwrap();
    assert!(addr(url).is_err());
    assert!(db.receipt("new-url").unwrap().is_none());
    db.purge(&owner.source_id).unwrap();
    let linked = addr(url).unwrap();
    assert_eq!(linked.source_id, first.source_id);
    let conn = Connection::open(root.path().join("capture-v1/catalog.sqlite")).unwrap();
    capture::verify(&root.path().join("capture-v1")).unwrap();
    conn.execute(
        "DELETE FROM event_history WHERE request='new-url' AND revision=?",
        [&first.revision_id],
    )
    .unwrap();
    assert!(capture::verify(&root.path().join("capture-v1")).is_err());
}

#[test]
fn shared_page_choices_own_distinct_replay_notes_and_unchanged_provenance() {
    use writer_store::backup::CapturePackage;
    let (root, notes, db) = fixture();
    let url = "https://learning.example.org/multiple?part=3#list";
    let first = CaptureInput {
        request_id: "choice-one".into(),
        title: "第一篇".into(),
        url: url.into(),
        author: "甲".into(),
        platform: "web".into(),
        scope: "partial".into(),
        blocks: vec![block("paragraph", "甲提出假设"), photo("", "", 0)],
        ..Default::default()
    };
    let mut second = first.clone();
    second.request_id = "choice-two".into();
    second.title = "第二篇".into();
    second.author = "乙".into();
    second.blocks[0].text = "乙反驳假设".into();
    let a = db.save_separate(first.clone()).unwrap();
    let b = db.save_separate(second.clone()).unwrap();
    assert_ne!(a.source_id, b.source_id);
    assert_eq!(db.save_separate(first.clone()).unwrap(), a);
    assert_eq!(db.save_separate(second.clone()).unwrap(), b);
    assert!(db.save(first.clone()).is_err());
    assert!(db.supplement(&a.source_id, first.clone()).is_err());
    let mut identical = first.clone();
    identical.request_id = "same-text-new-choice".into();
    let c = db.save_separate(identical.clone()).unwrap();
    assert_ne!(a.source_id, c.source_id);
    assert_ne!(a.revision_id, c.revision_id);
    db.add_note(&a.request_id, "甲的说明").unwrap();
    db.add_note(&b.request_id, "乙的说明").unwrap();
    let anchor = quote(&db, &a.revision_id, 0, "甲提出");
    db.confirm_citation(&anchor.id).unwrap();
    let mut normal = first.clone();
    normal.request_id = "ordinary".into();
    let ordinary = db.save(normal.clone()).unwrap();
    assert!(db.save_separate(normal.clone()).is_err());
    normal.request_id.push_str("-repeat");
    assert_eq!(
        db.save(normal.clone()).unwrap().source_id,
        ordinary.source_id
    );
    assert_ne!(ordinary.source_id, a.source_id);
    let mut update = CaptureInput {
        text: "乙的全文".into(),
        scope: "full".into(),
        ..Default::default()
    };
    let revision = db.supplement(&b.source_id, update.clone()).unwrap();
    assert_eq!(revision.source_id, b.source_id);
    assert_ne!(revision.revision_id, b.revision_id);
    update.url = "https://learning.example.org/multiple?part=4#list".into();
    assert!(db.supplement(&b.source_id, update).is_err());
    assert!(
        db.attach_url(
            &b.source_id,
            &b.revision_id,
            "https://other.example/",
            "retarget"
        )
        .is_err()
    );
    let temp = tempfile::tempdir().unwrap();
    let package = temp.path().join("independent.capture");
    CapturePackage::export(&notes, &package).unwrap();
    let (other, target, _db) = fixture();
    assert!(CapturePackage::import(&target, &package).unwrap());
    for root in [root.path(), other.path()] {
        capture::verify(&root.join("capture-v1")).unwrap();
        let db = CaptureStore::open_existing(root).unwrap().unwrap();
        assert_eq!(db.save_separate(first.clone()).unwrap(), a);
        assert_eq!(db.save_separate(second.clone()).unwrap(), b);
        assert_eq!(db.list(&Filter::default()).unwrap().len(), 4);
        let one = db.get(&a.source_id, None).unwrap();
        let two = db.get(&b.source_id, None).unwrap();
        assert_eq!(one.summary.url, url);
        assert_eq!(two.summary.url, url);
        assert_eq!(one.notes, ["甲的说明"]);
        assert_eq!(two.notes, ["乙的说明"]);
        assert_eq!(one.summary.versions, 1);
        assert_eq!(two.summary.versions, 2);
        assert_eq!(two.blocks[0].text, "乙的全文");
        assert_eq!(db.resolve(&anchor.id).unwrap().0.summary.url, url);
        assert!(db.get(&ordinary.source_id, None).unwrap().notes.is_empty());
        assert!(db.get(&c.source_id, None).unwrap().notes.is_empty());
        assert!(db.save(normal.clone()).unwrap().duplicate);
        db.undo(&b.request_id).unwrap();
        assert!(db.save_separate(second.clone()).unwrap().undone);
        assert_eq!(db.get(&a.source_id, None).unwrap(), one);
        assert!(db.get(&b.source_id, None).unwrap().notes.is_empty());
        db.set_trashed(&c.source_id, true).unwrap();
        db.purge(&c.source_id).unwrap();
        assert!(db.save_separate(identical.clone()).is_err());
        capture::verify(&root.join("capture-v1")).unwrap();
    }
}

#[test]
fn independent_choices_reject_links_unsupported_sources_and_tampered_bindings() {
    let (root, _notes, db) = fixture();
    let mut doc = example("P86", "web", "paragraph", "选择的文章");
    for address in [
        "",
        "http://127.0.0.1/test",
        "https://a.lan/",
        "http://192.168.0.2/",
        "https://substack.com/read",
        "https://public.weibo.cn/status/9",
        "https://t.co/abc",
        "https://twitter.com/alice/status/1",
        "https://host.substack.net/a",
        "file:///home/test",
        "https://user:pw@example.org/test",
    ] {
        doc.url = address.into();
        assert!(db.save_separate(doc.clone()).is_err(), "{address}");
    }
    doc.url = "https://learning.example.org/feed?utm_medium=message&chapter=2".into();
    doc.scope = "link".into();
    assert!(db.save_separate(doc.clone()).is_err());
    doc.scope = "selection".into();
    doc.platform = "x".into();
    assert!(db.save_separate(doc.clone()).is_err());
    doc.platform = "web".into();
    assert!(
        db.save_separate(CaptureInput {
            blocks: vec![],
            ..doc.clone()
        })
        .is_err()
    );
    assert!(db.receipt(&doc.request_id).unwrap().is_none());
    let r = db.save_separate(doc).unwrap();
    let url = "https://learning.example.org/feed?chapter=2";
    assert_eq!(db.get(&r.source_id, None).unwrap().summary.url, url);
    let bare = db
        .save(CaptureInput {
            text: "另一篇".into(),
            ..Default::default()
        })
        .unwrap();
    let canonical = db
        .attach_url(&bare.source_id, &bare.revision_id, url, "set-url")
        .unwrap();
    assert_eq!(canonical.source_id, bare.source_id);
    assert_ne!(canonical.source_id, r.source_id);
    let folder = root.path().join("capture-v1");
    capture::verify(&folder).unwrap();
    let conn = Connection::open(folder.join("catalog.sqlite")).unwrap();
    conn.execute(
        "UPDATE sources SET identity='separate:'||id||':forged' WHERE id=?",
        [&r.source_id],
    )
    .unwrap();
    assert!(capture::verify(&folder).is_err());
}

#[test]
fn reading_page_cancels_and_validates_image_slots_and_whole_graphemes() {
    use std::sync::atomic::AtomicBool;
    let (_root, _notes, db) = fixture();
    let mut item = input("G01", "web");
    item.blocks = vec![
        block("paragraph", "混排 İ 👍🏽 和 👍🏻"),
        photo("", "", 0),
        photo("", "", 0),
    ];
    let a = db.save(item).unwrap();
    assert!(
        db.get_for_reading(&a.source_id, None, &AtomicBool::new(true))
            .is_err()
    );
    let (article, paths) = db
        .get_for_reading(&a.source_id, None, &AtomicBool::new(false))
        .unwrap();
    assert_eq!(paths.len(), 1);
    assert_eq!(article.summary.saved_images, 2);
    assert_eq!(
        std::fs::read(&paths[&article.blocks[1].image]).unwrap(),
        image(ImageFormat::Png)
    );
    for (query, expected) in [("👍", "👍🏽"), ("i", "İ")] {
        let rows = db
            .list(&Filter {
                query: query.into(),
                ..Default::default()
            })
            .unwrap();
        let hit = rows[0].hit.as_ref().unwrap();
        assert_eq!(
            &article.blocks[hit.block].text[hit.start..hit.end],
            expected
        );
    }
}
