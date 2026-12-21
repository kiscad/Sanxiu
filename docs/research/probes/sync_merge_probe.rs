//! Isolated feasibility test. Only accepts synthetic inputs created below.
//! The common base is known and has no prior edits or assets. No network.
use rusqlite::{Connection, OpenFlags};
use std::path::Path;
use writer_core::{
    ByteOffset, EditTransaction, GroupId, InlineObject, ObjectId, ObjectKind, Revision, Selection,
    SheetId, SheetSnapshot, SubDocument, TextEdit,
};
use writer_store::{
    drive::{MAX_BUNDLE_BYTES, VaultBundle},
    library::LibraryRepository,
    writer_queue::WriterStore,
};

type Change = (SheetId, EditTransaction, i64);
fn id(s: &str) -> SheetId {
    SheetId(s.into())
}
fn load(path: &Path, dest: &Path) -> WriterStore {
    VaultBundle::restore(path, dest, MAX_BUNDLE_BYTES).unwrap()
}
fn digest(store: &WriterStore) -> String {
    VaultBundle::logical_digest(store).unwrap()
}
fn insert(store: &WriterStore, name: &str, text: &str, when: i64) {
    let rev = store.load_sheet(&id(name)).unwrap().rev;
    let tx = EditTransaction::simple_text(
        rev,
        TextEdit::insert(ByteOffset(0), text),
        Selection::caret(ByteOffset(0)),
        Selection::caret(ByteOffset(text.len())),
        false,
        "fixture",
    );
    store.commit_transaction(id(name), tx, when).unwrap();
}
fn changes(db: &WriterStore) -> Vec<Change> {
    let conn = Connection::open_with_flags(db.db_path(), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mut q = conn
        .prepare("SELECT sheet_id, tx_json, created_at FROM changes ORDER BY sheet_id,rev")
        .unwrap();
    q.query_map([], |r| {
        Ok((
            SheetId(r.get(0)?),
            serde_json::from_str::<EditTransaction>(&r.get::<_, String>(1)?).unwrap(),
            r.get(2)?,
        ))
    })
    .unwrap()
    .collect::<Result<Vec<_>, _>>()
    .unwrap()
}
fn replay(db: &WriterStore, list: &[Change]) {
    for (sheet, tx, time) in list {
        db.commit_transaction(sheet.clone(), tx.clone(), *time)
            .unwrap();
    }
}
fn attempt(
    root: &Path,
    base: &Path,
    a: &WriterStore,
    b: &WriterStore,
) -> Result<String, &'static str> {
    let left = changes(a);
    let right = changes(b);
    let ab = load(base, &root.join("ab"));
    let ba = load(base, &root.join("ba"));
    assert!(changes(&ab).is_empty());
    replay(&ab, &left);
    replay(&ba, &right);
    if digest(&ab) != digest(a) || digest(&ba) != digest(b) {
        return Err("unexplained rows");
    }
    if left.iter().any(|l| right.iter().any(|r| l.0 == r.0)) {
        return Err("same sheet");
    }
    replay(&ab, &right);
    replay(&ba, &left);
    let m = digest(&ab);
    assert_eq!(m, digest(&ba));
    replay(&ab, &right);
    assert_eq!(m, digest(&ab));
    let path = root.join("merged.bundle");
    let meta = VaultBundle::create(&ab, &path, 30).unwrap();
    assert_eq!(meta, VaultBundle::verify(&path, MAX_BUNDLE_BYTES).unwrap());
    let c = load(&path, &root.join("c"));
    assert_eq!(m, digest(&c));
    let first = c.load_sheet(&id("a")).unwrap();
    assert_eq!(first.text_string(), "补记｜家里｜提纲(fn)");
    assert_eq!(first.rev, Revision(2));
    let obj = &first.objects[0];
    assert_eq!(&first.text_string()[obj.start.0..obj.end.0], "(fn)");
    assert!(matches!(&obj.kind,ObjectKind::Footnote{body} if body.source=="引用原稿"));
    assert_eq!(c.load_sheet(&id("b")).unwrap().text_string(), "路上｜取材");
    Ok(m)
}
fn main() {
    for mode in ["independent", "same", "tag", "split"] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let seed = WriterStore::open(root.join("seed")).unwrap();
        let group = GroupId("inbox".into());
        let mut a = SheetSnapshot::new(id("a"), group.clone(), "提纲(fn)");
        a.objects.push(InlineObject {
            id: ObjectId::generate(),
            start: ByteOffset("提纲".len()),
            end: ByteOffset("提纲(fn)".len()),
            kind: ObjectKind::Footnote {
                body: SubDocument::new("引用原稿"),
            },
        });
        seed.create_sheet(a, 1).unwrap();
        seed.create_sheet(SheetSnapshot::new(id("b"), group, "取材"), 2)
            .unwrap();
        let base = root.join("base.bundle");
        VaultBundle::create(&seed, &base, 3).unwrap();
        let a = load(&base, &root.join("a"));
        let b = load(&base, &root.join("b"));
        insert(&a, "a", "家里｜", 20);
        insert(&a, "a", "补记｜", 21);
        insert(&b, if mode == "same" { "a" } else { "b" }, "路上｜", 10);
        if mode == "tag" {
            LibraryRepository::new(b.db_path())
                .add_keyword_to_sheet("notes", &id("b"), "路上", "#ffaa00")
                .unwrap();
        }
        if mode == "split" {
            b.split_sheet(&id("b"), "路上｜".len(), true, 11).unwrap();
        }
        let before = (digest(&a), digest(&b));
        let result = attempt(root, &base, &a, &b);
        assert_eq!(before, (digest(&a), digest(&b)));
        match mode {
            "independent" => assert!(result.is_ok()),
            "same" => assert_eq!(result, Err("same sheet")),
            _ => assert_eq!(result, Err("unexplained rows")),
        }
        println!(
            "{mode}: {:?}, originals unchanged",
            result.map(|_| "both orders match, replay idempotent, third vault restored")
        );
    }
}
