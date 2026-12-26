//! Exercise `read_document` against disposable Plan B vaults.
use tempfile::TempDir;
use sanxiu_core::{
    ByteOffset, EditTransaction, GroupId, InlineObject, ObjectId, ObjectKind, Selection, SheetId,
    SheetSnapshot, SubDocument, TableCell, TextEdit,
};
use sanxiu_store::{
    documents::read_document,
    library::LibraryRepository,
    writer_queue::{FaultInjector, WriterStore},
};

fn setup() -> (TempDir, WriterStore, LibraryRepository) {
    let dir = TempDir::new().unwrap();
    let store = WriterStore::open(dir.path()).unwrap();
    let repo = LibraryRepository::new(store.db_path());
    (dir, store, repo)
}

fn add(store: &WriterStore, name: &str, text: &str) -> SheetId {
    let id = SheetId(name.to_owned());
    let mut note = SheetSnapshot::new(id.clone(), GroupId("inbox".into()), text);
    if let Some(start) = text.find("(fn)") {
        note.objects.push(InlineObject {
            id: ObjectId::generate(),
            start: ByteOffset(start),
            end: ByteOffset(start + 4),
            kind: ObjectKind::Footnote {
                body: SubDocument::new("脚注内容"),
            },
        });
    }
    store.create_sheet(note, 1).unwrap();
    id
}

fn insert(sheet: &SheetSnapshot, text: &str) -> EditTransaction {
    EditTransaction::simple_text(
        sheet,
        TextEdit::insert(ByteOffset(0), text),
        Selection::caret(ByteOffset(0)),
        Selection::caret(ByteOffset(text.len())),
        false,
        "insert",
    )
}

#[test]
fn read_is_exact_per_vault_even_for_glued_notes_and_tag_only_changes() {
    let (_dir, store, repo) = setup();
    let left = add(&store, "same", "# 只读\n第一篇");
    let right = add(&store, "right", "不能展开相邻文稿");
    store.glue_sheets(&[left.clone(), right.clone()]).unwrap();
    let before = read_document(repo.db_path(), &left).unwrap();
    assert_eq!(before.title, "只读");
    assert_eq!(before.kind, "note");
    assert_eq!(before.id, left.0);
    assert!(!before.markdown.contains("相邻"));
    repo.add_keyword_to_sheet("notes", &right, "别篇标签", "#abcdef")
        .unwrap();
    repo.add_keyword_to_sheet("notes", &left, "电路", "#abcdef")
        .unwrap();
    let tagged = read_document(repo.db_path(), &left).unwrap();
    assert_eq!(tagged.tags, ["电路"]);
    assert_eq!(tagged.revision, before.revision);
    let (_other_dir, other, _) = setup();
    add(&other, "same", "# 另一文库");
    assert_eq!(
        read_document(other.db_path(), &left).unwrap().title,
        "另一文库"
    );
    repo.trash_sheet(&left, 2).unwrap();
    assert!(read_document(repo.db_path(), &left).is_err());
    repo.restore_trashed_sheet(&left, 3).unwrap();
    assert_eq!(read_document(repo.db_path(), &left).unwrap(), tagged);
    let (a, b, _) = store.split_sheet(&left, "# 只读\n".len(), true, 4).unwrap();
    assert!(
        !read_document(repo.db_path(), &a.id)
            .unwrap()
            .markdown
            .contains("第一篇")
    );
    assert_eq!(
        read_document(repo.db_path(), &b.id)
            .unwrap()
            .markdown
            .trim(),
        "第一篇"
    );
    store.merge_sheets(&a.id, &b.id, "", 5).unwrap();
    assert!(read_document(repo.db_path(), &b.id).is_err());
    assert_eq!(
        read_document(repo.db_path(), &left).unwrap().markdown,
        before.markdown
    );
}

#[test]
fn rollback_and_retry_keep_document_and_editor_in_one_commit() {
    let (_dir, store, repo) = setup();
    let id = add(&store, "fault", "正文");
    let original = read_document(repo.db_path(), &id).unwrap();
    let tx = insert(&store.load_sheet(&id).unwrap(), "更新");
    store.set_faults(FaultInjector {
        fail_before_commit: true,
        ..Default::default()
    });
    assert!(store.commit_transaction(id.clone(), tx.clone(), 2).is_err());
    assert_eq!(read_document(repo.db_path(), &id).unwrap(), original);
    store.set_faults(FaultInjector {
        fail_after_commit_before_ack: true,
        ..Default::default()
    });
    assert!(store.commit_transaction(id.clone(), tx.clone(), 3).is_err());
    let committed = read_document(repo.db_path(), &id).unwrap();
    assert_eq!(committed.markdown.trim(), "更新正文");
    assert_eq!(committed.revision, 1);
    store.set_faults(Default::default());
    store.commit_transaction(id.clone(), tx, 4).unwrap();
    assert_eq!(read_document(repo.db_path(), &id).unwrap(), committed);
}

#[test]
fn final_copy_preserves_math_tables_and_footnotes_without_review_payloads() {
    let (_dir, store, repo) = setup();
    let id = SheetId("a".into());
    let text = concat!(
        "%%私密行\n",
        "#电路🙂++私密短评++\n",
        "- **电压++私密重叠++** ||私密已删|| ::重点::\n",
        "{标注}(fn) [资料] ![旧描述]\n",
        "$$x$$\n",
        "(tbl)\n",
        "++(fn)++\n",
        "```rust\n++代码++\n```\n",
        "'''text\n```\n'''\n",
        "'' 代码\n",
        "行内 `||字面代码||`",
    );
    let mut note = SheetSnapshot::new(id.clone(), GroupId("inbox".into()), text);
    let object = |anchor: &str, kind| {
        let start = text.find(anchor).unwrap();
        InlineObject {
            id: ObjectId::generate(),
            start: ByteOffset(start),
            end: ByteOffset(start + anchor.len()),
            kind,
        }
    };
    note.objects = vec![
        object(
            "{标注}",
            ObjectKind::Annotation {
                note: SubDocument::new("私密批注"),
            },
        ),
        object(
            "(fn)",
            ObjectKind::Footnote {
                body: SubDocument::new("脚注++私密短评++\n%%私密行"),
            },
        ),
        object(
            "[资料]",
            ObjectKind::Link {
                url: Some("https://example.org/".into()),
                target_heading: None,
                fallback_label: "私密旧数据".into(),
            },
        ),
        object(
            "![旧描述]",
            ObjectKind::Image {
                asset: None,
                caption: "图片说明||私密旧图||".into(),
            },
        ),
        object(
            "$$x$$",
            ObjectKind::Equation {
                latex: "U=IR".into(),
                is_block: true,
            },
        ),
        object(
            "(tbl)",
            ObjectKind::Table {
                caption: "标题++私密标题++".into(),
                rows: vec![
                    vec![TableCell::value("量"), TableCell::value("单位")],
                    vec![
                        TableCell::value("a|b++私密表格++"),
                        TableCell::placeholder("私密示例"),
                    ],
                    vec![
                        TableCell::placeholder("私密占位"),
                        TableCell::placeholder("私密占位2"),
                    ],
                ],
            },
        ),
    ];
    let start = text.rfind("(fn)").unwrap();
    note.objects.push(InlineObject {
        id: ObjectId::generate(),
        start: ByteOffset(start),
        end: ByteOffset(start + 4),
        kind: ObjectKind::Footnote {
            body: SubDocument::new("私密脚注"),
        },
    });
    store.create_sheet(note, 1).unwrap();
    let doc = read_document(repo.db_path(), &id).unwrap();
    assert_eq!(doc.title, "电路🙂");
    assert!(!serde_json::to_string(&doc).unwrap().contains("私密"));
    assert!(doc.markdown.starts_with("# 电路🙂\n- **电压**  ==重点=="));
    for expected in [
        "标注[^1]",
        "[^1]: 脚注",
        "[资料](https://example.org/)",
        "〔图片〕图片说明",
        "$$U=IR$$",
        "| 量 | 单位 |\n| --- | --- |\n| a\\|b |  |\n\n标题",
        "```rust\n++代码++\n```",
        "\n````text\n```\n````\n",
        "\n```\n代码\n```\n",
        "行内 `||字面代码||`",
    ] {
        assert!(
            doc.markdown.contains(expected),
            "missing {expected:?} in {:?}",
            doc.markdown
        );
    }
    assert_eq!(store.load_sheet(&id).unwrap().text_string(), text);
    assert!(!doc.markdown.contains("旧描述"));
    assert!(!doc.markdown.contains("[^2]"));
}
