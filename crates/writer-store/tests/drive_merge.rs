//! Portable three-way merges. Every input vault and output path is disposable.
use rusqlite::Connection;
use std::{
    fs,
    path::{Path, PathBuf},
};
use tempfile::TempDir;
use writer_core::{
    ByteOffset, EditTransaction, GoalDirection, GroupId, InlineObject, ObjectId, ObjectKind,
    ObjectOp, Selection, SheetId, SheetSnapshot, SubDocument, TextEdit,
};
use writer_store::{
    documents::read_document,
    drive::{MAX_BUNDLE_BYTES, MergePolicy, MergeReport, VaultBundle},
    library::LibraryRepository,
    writer_queue::WriterStore,
};

fn id(name: &str) -> SheetId {
    SheetId(name.into())
}
fn inbox() -> GroupId {
    GroupId("inbox".into())
}
fn note(name: &str) -> SheetSnapshot {
    SheetSnapshot::new(id(name), inbox(), name)
}
fn repo(s: &WriterStore) -> LibraryRepository {
    LibraryRepository::new(s.db_path())
}
fn digest(s: &WriterStore) -> String {
    VaultBundle::logical_digest(s).unwrap()
}
fn restore(path: &Path, dest: &Path) -> WriterStore {
    VaultBundle::restore(path, dest, MAX_BUNDLE_BYTES).unwrap()
}
fn insert(s: &WriterStore, name: &str, text: &str) {
    let sheet = s.load_sheet(&id(name)).unwrap();
    let tx = EditTransaction::simple_text(
        &sheet,
        TextEdit::insert(ByteOffset(0), text),
        Selection::caret(ByteOffset(0)),
        Selection::caret(ByteOffset(text.len())),
        false,
        "insert",
    );
    s.commit_transaction(sheet.id, tx, 20).unwrap();
}
fn attachment(s: &WriterStore, name: &str, data: &[u8]) -> String {
    let file = s.db_path().with_file_name("test.bin");
    fs::write(&file, data).unwrap();
    s.import_asset_for_sheet(
        &id(name),
        &file,
        "application/octet-stream",
        "attachment",
        21,
    )
    .unwrap()
    .0
}

struct Pair {
    a: WriterStore,
    b: WriterStore,
    tmp: TempDir,
}

impl Pair {
    fn new(seed: impl FnOnce(&WriterStore)) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        // Keep vaults distinct from bundles "a" and "b" on case-insensitive volumes.
        let a = WriterStore::open(tmp.path().join("vault-a")).unwrap();
        for name in ["one", "two", "three"] {
            a.create_sheet(note(name), 10).unwrap();
        }
        seed(&a);
        let base = tmp.path().join("base");
        VaultBundle::create(&a, &base, 12).unwrap();
        let b = restore(&base, &tmp.path().join("vault-b"));
        Self { a, b, tmp }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.tmp.path().join(name)
    }

    fn freeze(&self) {
        VaultBundle::create(&self.a, self.file("a"), 30).unwrap();
        VaultBundle::create(&self.b, self.file("b"), 31).unwrap();
    }

    fn merge(&self, name: &str, policy: MergePolicy) -> MergeReport {
        let a = digest(&self.a);
        let b = digest(&self.b);
        let out = self.file(name);
        let report = VaultBundle::merge(
            &self.file("base"),
            &self.file("a"),
            &self.file("b"),
            &out,
            40,
            policy,
        )
        .unwrap();
        assert_eq!(a, digest(&self.a));
        assert_eq!(b, digest(&self.b));
        assert_eq!(out.exists(), report.merged.is_some());
        if let Some(meta) = &report.merged {
            assert_eq!(&VaultBundle::verify(&out, MAX_BUNDLE_BYTES).unwrap(), meta);
        }
        report
    }

    fn load(&self, name: &str) -> WriterStore {
        restore(&self.file(name), &self.file(&format!("{name}-restored")))
    }
}

#[test]
fn independent_edits_additions_history_tags_and_assets_merge_symmetrically() {
    let p = Pair::new(|s| insert(s, "one", "base "));
    let mut hashes = Vec::new();
    for (store, name, added, text) in [(&p.a, "one", "z", "left "), (&p.b, "two", "a", "right ")] {
        insert(store, name, text);
        store.create_sheet_at_start(note(added), 20).unwrap();
        store.create_version(&id(name), added, 25).unwrap();
        repo(store)
            .add_keyword_to_sheet("notes", &id(name), added, "#123456")
            .unwrap();
        repo(store)
            .set_sheet_goal(&id(name), 100, GoalDirection::About)
            .unwrap();
        repo(store)
            .set_sheet_pinned(&inbox(), &id(name), true)
            .unwrap();
        hashes.push(attachment(store, name, text.as_bytes()));
    }
    p.freeze();
    let result = p.merge("new", MergePolicy::Auto);
    assert_eq!((result.local_changes, result.remote_changes), (2, 2));
    assert!(result.conflicts.is_empty() && !result.structural_conflict);
    let m = result.merged.unwrap();
    assert_eq!((m.sheets, m.assets), (5, 2));
    let reverse = VaultBundle::merge(
        &p.file("base"),
        &p.file("b"),
        &p.file("a"),
        &p.file("reverse"),
        40,
        MergePolicy::Auto,
    )
    .unwrap();
    assert_eq!(reverse.merged.unwrap(), m);
    let merged = p.load("new");
    for (name, added, expected) in [("one", "z", "left base one"), ("two", "a", "right two")] {
        assert_eq!(
            read_document(merged.db_path(), &id(name)).unwrap().markdown,
            expected
        );
        assert_eq!(repo(&merged).list_versions(&id(name)).unwrap()[0].2, added);
        assert_eq!(
            repo(&merged).keywords_for_sheet(&id(name)).unwrap(),
            [added]
        );
        assert!(repo(&merged).sheet_summary(&id(name)).unwrap().pinned);
        assert_eq!(merged.load_sheet(&id(added)).unwrap().text_string(), added);
    }
    assert_eq!(repo(&merged).load_goals().unwrap().len(), 2);
    for h in hashes {
        assert!(merged.assets().verify_blob(&h).unwrap());
    }
    let rows = repo(&merged).list_sheets_in_group(&inbox()).unwrap();
    let unpinned: Vec<_> = rows
        .iter()
        .filter(|s| !s.pinned)
        .map(|s| &s.id.0[..])
        .collect();
    assert_eq!(unpinned, ["a", "z", "three"]);
    assert_eq!(m.digest, digest(&merged));
    VaultBundle::apply(&p.a, p.file("new"), &digest(&p.a), MAX_BUNDLE_BYTES).unwrap();
    assert_eq!(digest(&p.a), m.digest);
}

#[test]
fn resolving_one_conflict_never_discards_unrelated_changes() {
    let p = Pair::new(|_| {});
    insert(&p.a, "one", "A ");
    insert(&p.b, "one", "B ");
    insert(&p.a, "two", "A ");
    insert(&p.b, "three", "B ");
    p.freeze();
    let report = p.merge("none", MergePolicy::Auto);
    assert!(report.merged.is_none() && !report.structural_conflict);
    assert_eq!(report.conflicts.len(), 1);
    assert_eq!(report.conflicts[0].sheet_id, "one");
    assert_eq!(report.conflicts[0].local_title.as_deref(), Some("A one"));
    assert_eq!(report.conflicts[0].remote_title.as_deref(), Some("B one"));
    for (out, policy, expected) in [
        ("local", MergePolicy::PreferLocal, "A one"),
        ("remote", MergePolicy::PreferRemote, "B one"),
    ] {
        let result = p.merge(out, policy);
        assert_eq!(result.conflicts, report.conflicts);
        let merged = p.load(out);
        assert_eq!(
            merged.load_sheet(&id("one")).unwrap().text_string(),
            expected
        );
        assert_eq!(
            merged.load_sheet(&id("two")).unwrap().text_string(),
            "A two"
        );
        assert_eq!(
            merged.load_sheet(&id("three")).unwrap().text_string(),
            "B three"
        );
    }
}

#[test]
fn keep_both_rekeys_nested_objects_transactions_versions_and_references() {
    let p = Pair::new(|s| {
        let mut sheet = note("footnote");
        sheet.objects.push(InlineObject {
            id: ObjectId("outer".into()),
            start: ByteOffset(0),
            end: ByteOffset(1),
            kind: ObjectKind::Footnote {
                body: SubDocument::new("original"),
            },
        });
        s.create_sheet(sheet, 11).unwrap();
        s.create_version(&id("footnote"), "base version", 12)
            .unwrap();
    });
    insert(&p.a, "footnote", "A ");
    let mut body = SubDocument::new("remote body");
    body.objects.push(InlineObject {
        id: ObjectId("inner".into()),
        start: ByteOffset(0),
        end: ByteOffset(1),
        kind: ObjectKind::Annotation {
            note: SubDocument::new("nested"),
        },
    });
    let mut tx = EditTransaction::simple_text(
        &p.b.load_sheet(&id("footnote")).unwrap(),
        TextEdit::insert(ByteOffset(0), "B "),
        Selection::caret(ByteOffset(0)),
        Selection::caret(ByteOffset(2)),
        false,
        "footnote",
    );
    tx.object_ops.push(ObjectOp::UpdateFootnoteBody {
        id: ObjectId("outer".into()),
        body,
    });
    p.b.commit_transaction(id("footnote"), tx.clone(), 20)
        .unwrap();
    p.b.create_version(&id("footnote"), "remote version", 21)
        .unwrap();
    let h = attachment(&p.b, "footnote", b"remote only");
    p.freeze();
    let first = p.merge("first", MergePolicy::KeepBoth).merged.unwrap();
    assert_eq!(
        first,
        p.merge("retry", MergePolicy::KeepBoth).merged.unwrap()
    );
    assert_eq!(first.sheets, 5);
    let m = p.load("first");
    let original = m.load_sheet(&id("footnote")).unwrap();
    assert_eq!(original.text_string(), "A footnote");
    let copy = repo(&m)
        .list_all_sheet_summaries()
        .unwrap()
        .into_iter()
        .find(|s| s.title.contains("B "))
        .unwrap()
        .id;
    let branch = m.load_sheet(&copy).unwrap();
    assert_ne!(copy, id("footnote"));
    assert_eq!(branch.text_string(), "B footnote");
    assert_ne!(branch.objects[0].id, original.objects[0].id);
    let ObjectKind::Footnote { body } = &branch.objects[0].kind else {
        panic!()
    };
    assert_eq!(body.source, "remote body");
    assert_ne!(body.objects[0].id.0, "inner");
    let versions = repo(&m).list_versions(&copy).unwrap();
    assert_eq!(versions.len(), 3);
    let saved = |name| {
        repo(&m)
            .read_version(&copy, &versions.iter().find(|v| v.2 == name).unwrap().0)
            .unwrap()
    };
    let base = saved("base version");
    assert_eq!(saved("remote version").objects, branch.objects);
    let db = Connection::open(m.db_path()).unwrap();
    let raw: String = db
        .query_row(
            "SELECT tx_json FROM changes WHERE sheet_id=?1",
            [&copy.0],
            |r| r.get(0),
        )
        .unwrap();
    let replay: EditTransaction = serde_json::from_str(&raw).unwrap();
    assert_ne!(replay.id, tx.id);
    let replayed = writer_core::apply_transaction(&base, &replay).unwrap().0;
    assert_eq!(replayed.objects, branch.objects);
    assert_eq!(replayed.text_string(), branch.text_string());
    assert!(m.assets().verify_blob(&h).unwrap());
    assert!(
        db.prepare("SELECT 1 FROM asset_refs WHERE owner_id=?1 AND sha256=?2")
            .unwrap()
            .exists([&copy.0, &h])
            .unwrap()
    );
    insert(&m, &copy.0, "new ");
    assert_eq!(
        original.text_string(),
        m.load_sheet(&id("footnote")).unwrap().text_string()
    );
}

#[test]
fn delete_and_edit_keeps_the_tombstone_and_an_editable_copy_in_either_direction() {
    for delete_local in [false, true] {
        let p = Pair::new(|_| {});
        let (deleter, editor) = if delete_local {
            (&p.a, &p.b)
        } else {
            (&p.b, &p.a)
        };
        repo(deleter).trash_sheet(&id("one"), 21).unwrap();
        insert(editor, "one", "edited ");
        p.freeze();
        let report = p.merge("preview", MergePolicy::Auto);
        assert_eq!(report.conflicts.len(), 1);
        let conflict = &report.conflicts[0];
        assert_eq!(conflict.local_title.is_none(), delete_local);
        assert_eq!(conflict.remote_title.is_none(), !delete_local);
        assert_eq!(
            conflict.local_preview.as_deref(),
            (!delete_local).then_some("edited one")
        );
        assert_eq!(
            conflict.remote_preview.as_deref(),
            delete_local.then_some("edited one")
        );
        p.merge("both", MergePolicy::KeepBoth).merged.unwrap();
        let merged = p.load("both");
        assert_eq!(
            repo(&merged).list_trashed_sheets().unwrap()[0].id,
            id("one")
        );
        let live = repo(&merged).list_all_sheet_summaries().unwrap();
        assert_eq!(live.len(), 3);
        let copy = live.iter().find(|s| s.title == "edited one").unwrap();
        assert_ne!(copy.id, id("one"));
        assert_eq!(
            merged.load_sheet(&copy.id).unwrap().text_string(),
            "edited one"
        );
        repo(&merged).restore_trashed_sheet(&id("one"), 50).unwrap();
        assert_eq!(merged.load_sheet(&id("one")).unwrap().text_string(), "one");
    }
}

#[test]
fn unsafe_group_split_and_overfull_pins_require_explicit_whole_vault_review() {
    for case in ["group", "split", "pins"] {
        let p = Pair::new(|s| {
            if case == "pins" {
                s.create_sheet(note("four"), 11).unwrap();
                for name in ["one", "two"] {
                    repo(s).set_sheet_pinned(&inbox(), &id(name), true).unwrap();
                }
            }
        });
        match case {
            "group" => {
                repo(&p.a).rename_group(&inbox(), "local").unwrap();
                repo(&p.b).rename_group(&inbox(), "remote").unwrap();
            }
            "split" => {
                p.a.split_sheet(&id("three"), 2, false, 20).unwrap();
                insert(&p.b, "three", "remote ");
            }
            _ => {
                repo(&p.a)
                    .set_sheet_pinned(&inbox(), &id("three"), true)
                    .unwrap();
                repo(&p.b)
                    .set_sheet_pinned(&inbox(), &id("four"), true)
                    .unwrap();
            }
        }
        p.freeze();
        for policy in [
            MergePolicy::Auto,
            MergePolicy::PreferRemote,
            MergePolicy::KeepBoth,
        ] {
            let review = p.merge("blocked", policy);
            assert!(
                review.structural_conflict && review.merged.is_none(),
                "{case}: {review:?}"
            );
        }
    }
}

#[test]
fn invalid_inputs_and_existing_output_cannot_be_published_or_overwritten() {
    let p = Pair::new(|_| {});
    insert(&p.a, "one", "local ");
    p.freeze();
    let result = p.merge("fast-forward", MergePolicy::Auto);
    assert_eq!(result.merged.unwrap().digest, digest(&p.a));
    let old = fs::read(p.file("a")).unwrap();
    let attempt = |out| {
        VaultBundle::merge(
            &p.file("base"),
            &p.file("a"),
            &p.file("b"),
            &p.file(out),
            44,
            MergePolicy::PreferLocal,
        )
    };
    assert!(attempt("a").is_err());
    assert_eq!(fs::read(p.file("a")).unwrap(), old);
    fs::write(p.file("b"), b"invalid bundle").unwrap();
    assert!(attempt("missing").is_err());
    assert!(!p.file("missing").exists());
}

#[test]
fn independently_created_equivalent_tags_are_relinked_and_color_conflicts_stop() {
    for color in ["#ff0000", "#0000ff"] {
        let p = Pair::new(|_| {});
        let left = repo(&p.a)
            .add_keyword_to_sheet("notes", &id("one"), "学习", "#ff0000")
            .unwrap();
        let right = repo(&p.b)
            .add_keyword_to_sheet("notes", &id("two"), "学习", color)
            .unwrap();
        assert_ne!(left, right);
        p.freeze();
        let result = p.merge("tagged", MergePolicy::Auto);
        if color == "#0000ff" {
            assert!(result.structural_conflict && result.merged.is_none());
        } else {
            let merged = p.load("tagged");
            for name in ["one", "two"] {
                assert_eq!(
                    repo(&merged).keywords_for_sheet(&id(name)).unwrap(),
                    ["学习"]
                );
            }
            let db = Connection::open(merged.db_path()).unwrap();
            let keys: Vec<String> = db
                .prepare("SELECT id FROM keywords")
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            assert_eq!(keys, [left.min(right)]);
        }
    }
}

#[test]
fn version_only_changes_survive_but_rewritten_ancestry_needs_review() {
    for change_history in [false, true] {
        let p = Pair::new(|s| {
            s.create_version(&id("one"), "original", 12).unwrap();
        });
        if change_history {
            let db = Connection::open(p.a.db_path()).unwrap();
            db.execute("DELETE FROM versions WHERE sheet_id='one'", [])
                .unwrap();
        } else {
            p.a.create_version(&id("one"), "new", 20).unwrap();
        }
        insert(&p.b, "two", "remote ");
        p.freeze();
        let result = p.merge("new", MergePolicy::Auto);
        assert_eq!((result.local_changes, result.remote_changes), (1, 1));
        if change_history {
            assert!(result.structural_conflict && result.merged.is_none());
        } else {
            let merged = p.load("new");
            assert_eq!(repo(&merged).list_versions(&id("one")).unwrap().len(), 2);
            assert_eq!(
                merged.load_sheet(&id("two")).unwrap().text_string(),
                "remote two"
            );
        }
    }
}

#[test]
fn keep_both_restores_images_reachable_only_from_the_cloned_history() {
    let p = Pair::new(|_| {});
    insert(&p.a, "one", "local ");
    let path = p.file("remote.png");
    fs::write(&path, b"synthetic image").unwrap();
    let hash =
        p.b.import_asset_for_sheet(&id("one"), &path, "image/png", "image", 20)
            .unwrap()
            .0;
    let markup = format!("![历史](asset://{hash}.png)\n");
    insert(&p.b, "one", &markup);
    p.b.create_version(&id("one"), "original image", 21)
        .unwrap();
    let tx = EditTransaction::simple_text(
        &p.b.load_sheet(&id("one")).unwrap(),
        TextEdit::replace(ByteOffset(0), ByteOffset(markup.len()), "remote "),
        Selection::caret(ByteOffset(0)),
        Selection::caret(ByteOffset(7)),
        false,
        "remove",
    );
    p.b.commit_transaction(id("one"), tx, 22).unwrap();
    p.freeze();
    let meta = p.merge("new", MergePolicy::KeepBoth).merged.unwrap();
    assert_eq!(meta.assets, 1);
    let merged = p.load("new");
    assert_eq!(merged.gc_orphan_assets().unwrap(), 0);
    let copy = repo(&merged)
        .list_all_sheet_summaries()
        .unwrap()
        .into_iter()
        .find(|s| s.title == "remote one")
        .unwrap()
        .id;
    let old = repo(&merged)
        .list_versions(&copy)
        .unwrap()
        .into_iter()
        .find(|v| v.2 == "original image")
        .unwrap();
    assert_eq!(
        merged
            .restore_version(&copy, &old.0, 50)
            .unwrap()
            .text_string(),
        format!("{markup}one")
    );
    assert!(merged.assets().verify_blob(&hash).unwrap());
    assert_eq!(merged.verify_integrity().unwrap(), 1);
}

#[test]
fn equal_visible_text_with_distinct_edit_histories_is_a_conflict() {
    let p = Pair::new(|_| {});
    for s in [&p.a, &p.b] {
        insert(s, "one", "same ");
    }
    p.freeze();
    let review = p.merge("blocked", MergePolicy::Auto);
    assert_eq!(review.conflicts.len(), 1);
    assert!(!review.structural_conflict && review.merged.is_none());
    assert!(review.conflicts[0].local_preview.is_none());
    assert!(review.conflicts[0].remote_preview.is_none());
    assert_eq!(
        p.merge("both", MergePolicy::KeepBoth)
            .merged
            .unwrap()
            .sheets,
        4
    );
}

#[test]
fn previews_show_the_first_body_difference_privately_even_with_identical_headings() {
    let p = Pair::new(|_| {});
    let prefix = format!("# 共用标题\n{}👩‍💻", "同一段".repeat(100));
    let suffix = "🍒".repeat(100);
    for (side, text) in [(&p.a, "秘密甲"), (&p.b, "秘密乙")] {
        insert(side, "one", &format!("{prefix}{text}{suffix}"));
    }
    repo(&p.a)
        .set_sheet_flags(&id("two"), Some(true), None)
        .unwrap();
    repo(&p.b)
        .set_sheet_goal(&id("two"), 300, GoalDirection::AtLeast)
        .unwrap();
    p.freeze();
    let report = p.merge("preview", MergePolicy::Auto);
    let [body, flags] = report.conflicts.as_slice() else {
        panic!()
    };
    assert_eq!(body.local_title.as_deref(), Some("共用标题"));
    assert_eq!(body.local_title, body.remote_title);
    for (snippet, change) in [
        (&body.local_preview, "秘密甲"),
        (&body.remote_preview, "秘密乙"),
    ] {
        let snippet = snippet.as_ref().unwrap();
        assert!(snippet.contains("👩‍💻") && snippet.contains(change));
        assert!(snippet.starts_with('…') && snippet.ends_with('…'));
        assert!(snippet.chars().count() < 50);
    }
    assert!(flags.local_preview.is_none() && flags.remote_preview.is_none());
    let diagnostics = format!("{report:?}");
    assert!(!diagnostics.contains("秘密") && !diagnostics.contains("共用标题"));
}

#[test]
fn conflict_copy_is_unpinned_even_when_the_original_occupies_the_last_slot() {
    for pinned in [2, 3] {
        let p = Pair::new(|store| {
            for name in ["three", "one", "two"].into_iter().take(pinned) {
                repo(store)
                    .set_sheet_pinned(&inbox(), &id(name), true)
                    .unwrap();
            }
        });
        insert(&p.a, "one", "local ");
        insert(&p.b, "one", "remote ");
        p.b.create_version(&id("one"), "keep", 23).unwrap();
        let hash = attachment(&p.b, "one", b"portable");
        p.freeze();
        let review = p.merge("review", MergePolicy::Auto);
        assert!(!review.structural_conflict && review.merged.is_none());
        assert_eq!(review.conflicts.len(), 1);
        let result = p.merge("resolved", MergePolicy::KeepBoth);
        assert_eq!(result.conflicts, review.conflicts);
        assert!(!result.structural_conflict);
        assert_eq!(result.merged.unwrap().sheets, 4);
        let merged = p.load("resolved");
        let slots = |store: &WriterStore| {
            Connection::open(store.db_path()).unwrap()
                .prepare("SELECT sheet_id,slot,manual_order FROM sheet_pins JOIN sheets ON sheet_id=id ORDER BY slot")
                .unwrap().query_map([], |r| Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?)))
                .unwrap().collect::<Result<Vec<_>,_>>().unwrap()
        };
        assert_eq!(slots(&merged), slots(&p.a));
        let copy = repo(&merged)
            .list_all_sheet_summaries()
            .unwrap()
            .into_iter()
            .find(|s| s.title == "remote one")
            .unwrap();
        assert!(!copy.pinned);
        assert!(
            repo(&merged)
                .list_versions(&copy.id)
                .unwrap()
                .iter()
                .any(|v| v.2 == "keep")
        );
        assert!(merged.assets().verify_blob(&hash).unwrap());
        assert!(
            Connection::open(merged.db_path())
                .unwrap()
                .prepare("SELECT 1 FROM asset_refs WHERE owner_id=?1 AND sha256=?2")
                .unwrap()
                .exists([&copy.id.0, &hash])
                .unwrap()
        );
        insert(&merged, &copy.id.0, "next ");
        assert_eq!(
            merged.load_sheet(&copy.id).unwrap().text_string(),
            "next remote one"
        );
        assert_eq!(
            merged.load_sheet(&id("one")).unwrap().text_string(),
            "local one"
        );
    }
}

#[test]
fn organization_and_body_edits_preserve_both_sides_in_either_order() {
    let target = GroupId("target".into());
    for case in ["rename", "tag", "untag", "move", "combined"] {
        let p = Pair::new(|s| {
            repo(s)
                .create_group(target.clone(), "Reading", None)
                .unwrap();
            repo(s)
                .add_keyword_to_sheet("notes", &id("one"), "old", "#112233")
                .unwrap();
            repo(s)
                .set_sheet_pinned(&inbox(), &id("one"), true)
                .unwrap();
        });
        let a = repo(&p.a);
        let rename = matches!(case, "rename" | "combined");
        let moved = matches!(case, "move" | "combined");
        let tagged = matches!(case, "tag" | "combined");
        if rename {
            a.rename_group(&inbox(), "Reading").unwrap(); // Same name, distinct IDs.
        }
        if moved {
            a.transfer_sheet_between_groups(&id("one"), &target, 31)
                .unwrap();
        }
        if tagged {
            a.add_keyword_to_sheet("notes", &id("one"), "new", "#112233")
                .unwrap();
        }
        if matches!(case, "untag" | "combined") {
            a.remove_keyword_from_sheet(&id("one"), "old").unwrap();
        }
        insert(&p.b, "one", "正文 ");
        p.b.create_version(&id("one"), "revised", 26).unwrap();
        let hash = attachment(&p.b, "one", b"attachment");
        p.freeze();
        let review = p.merge("merged", MergePolicy::Auto);
        assert!(
            !review.structural_conflict && review.conflicts.is_empty(),
            "{case}: {review:?}"
        );
        let reverse = VaultBundle::merge(
            &p.file("base"),
            &p.file("b"),
            &p.file("a"),
            &p.file("reverse"),
            40,
            MergePolicy::Auto,
        )
        .unwrap();
        assert_eq!(
            review.merged.as_ref().unwrap(),
            reverse.merged.as_ref().unwrap(),
            "{case}"
        );
        let m = p.load("merged");
        let mr = repo(&m);
        let sheet = m.load_sheet(&id("one")).unwrap();
        assert_eq!(sheet.text_string(), "正文 one");
        assert_eq!(sheet.group_id, if moved { target.clone() } else { inbox() });
        assert_eq!(mr.sheet_summary(&id("one")).unwrap().pinned, !moved);
        assert_eq!(
            mr.keywords_for_sheet(&id("one")).unwrap(),
            a.keywords_for_sheet(&id("one")).unwrap()
        );
        assert_eq!(mr.list_versions(&id("one")).unwrap()[0].2, "revised");
        assert!(m.assets().verify_blob(&hash).unwrap());
        if rename {
            assert_eq!(
                mr.list_groups()
                    .unwrap()
                    .iter()
                    .filter(|g| g.name == "Reading")
                    .count(),
                2
            );
        }
        insert(&m, "one", "新 ");
        assert_eq!(
            m.load_sheet(&id("one")).unwrap().text_string(),
            "新 正文 one"
        );
    }
}

#[test]
fn movement_does_not_hide_deletion_reordering_glue_or_conflicting_histories() {
    let target = GroupId("target".into());
    for case in [
        "deleted",
        "reordered",
        "glued",
        "double_edit",
        "two_moves",
        "history",
    ] {
        let p = Pair::new(|s| {
            repo(s)
                .create_group(target.clone(), "Reading", None)
                .unwrap();
        });
        if case == "reordered" {
            repo(&p.a)
                .reorder_sheets(&inbox(), &[id("two"), id("one"), id("three")])
                .unwrap();
        } else {
            repo(&p.a)
                .transfer_sheet_between_groups(&id("one"), &target, 23)
                .unwrap();
        }
        match case {
            "deleted" => repo(&p.b).delete_group(&target, 24).unwrap(),
            "glued" => {
                p.b.glue_sheets(&[id("one"), id("two")]).unwrap();
            }
            "double_edit" => insert(&p.a, "one", "also changed "),
            "two_moves" => {
                repo(&p.b)
                    .transfer_sheet_between_groups(&id("two"), &target, 22)
                    .unwrap();
            }
            "history" => {
                p.a.create_version(&id("one"), "preserve", 26).unwrap();
            }
            _ => {}
        }
        insert(&p.b, "one", "body ");
        p.freeze();
        let review = p.merge("blocked", MergePolicy::Auto);
        assert!(review.merged.is_none(), "{case}");
        if matches!(case, "double_edit" | "history") {
            assert_eq!(review.conflicts.len(), 1, "{case}");
        } else {
            assert!(review.structural_conflict, "{case}");
        }
    }
}

#[test]
fn mixed_review_shows_private_metadata_and_handles_delete_edit_in_both_directions() {
    use writer_store::drive::{NoteChoice, NoteChoices};
    let p = Pair::new(|_| {});
    for (deleter, editor, name) in [(&p.a, &p.b, "one"), (&p.b, &p.a, "two")] {
        repo(deleter).trash_sheet(&id(name), 24).unwrap();
        insert(editor, name, "edited ");
    }
    repo(&p.a)
        .set_sheet_pinned(&inbox(), &id("three"), true)
        .unwrap();
    repo(&p.a)
        .add_keyword_to_sheet("notes", &id("three"), "sensitive tag", "#112233")
        .unwrap();
    repo(&p.b)
        .set_sheet_goal(&id("three"), 500, GoalDirection::About)
        .unwrap();
    let left = attachment(&p.a, "three", b"a");
    let right = attachment(&p.b, "three", b"b");
    p.freeze();
    let review = p.merge("review", MergePolicy::Auto);
    let c = review
        .conflicts
        .iter()
        .find(|c| c.sheet_id == "three")
        .unwrap();
    assert!(c.local_details.pinned && !c.remote_details.pinned);
    assert_eq!(c.local_details.tags, ["sensitive tag"]);
    assert!(c.remote_details.tags.is_empty());
    assert_eq!(c.remote_details.goal, Some((500, "about".into())));
    assert!(c.local_details.attachments[0].contains(&left[..10]));
    assert!(c.remote_details.attachments[0].contains(&right[..10]));
    let diagnostics = format!("{review:?}");
    assert!(!diagnostics.contains("sensitive") && !diagnostics.contains("test.bin"));
    let mut choices = NoteChoices::default();
    choices
        .overrides
        .insert("unknown".into(), NoteChoice::Remote);
    assert!(
        VaultBundle::merge(
            &p.file("base"),
            &p.file("a"),
            &p.file("b"),
            &p.file("stale"),
            40,
            MergePolicy::ByNote(choices)
        )
        .is_err()
    );
    assert!(!p.file("stale").exists());
    let resolved = p.merge(
        "mixed",
        MergePolicy::ByNote(NoteChoices {
            default: NoteChoice::KeepBoth,
            overrides: [("three".into(), NoteChoice::Remote)].into(),
        }),
    );
    assert_eq!(resolved.conflicts, review.conflicts);
    let merged = p.load("mixed");
    let r = repo(&merged);
    assert_eq!(r.list_trashed_sheets().unwrap().len(), 2);
    let notes = r.list_all_sheet_summaries().unwrap();
    for name in ["one", "two"] {
        assert!(
            notes
                .iter()
                .any(|s| s.id != id(name) && s.title == format!("edited {name}"))
        );
    }
    assert!(r.keywords_for_sheet(&id("three")).unwrap().is_empty());
    assert!(!r.sheet_summary(&id("three")).unwrap().pinned);
    assert!(merged.assets().verify_blob(&right).unwrap());
    assert!(!merged.assets().path_for(&left).exists());
}

#[test]
fn verified_title_samples_are_bounded_and_exclude_trash() {
    let p = Pair::new(|_| {});
    for number in 0..6 {
        let name = format!("new-{number}");
        p.a.create_sheet(
            SheetSnapshot::new(id(&name), inbox(), &format!("{number}{}", "文".repeat(100))),
            100 + number,
        )
        .unwrap();
    }
    repo(&p.a).trash_sheet(&id("new-4"), 120).unwrap();
    p.freeze();
    let titles = VaultBundle::title_sample(p.file("a"), MAX_BUNDLE_BYTES).unwrap();
    assert_eq!(titles.len(), 5);
    assert_eq!(
        titles
            .iter()
            .map(|t| t.chars().next().unwrap())
            .collect::<String>(),
        "53210"
    );
    assert!(titles.iter().all(|s| s.chars().count() <= 80));
    assert!(VaultBundle::title_sample(p.file("a"), 16).is_err());
    fs::write(p.file("a"), b"broken").unwrap();
    assert!(VaultBundle::title_sample(p.file("a"), MAX_BUNDLE_BYTES).is_err());
}

#[test]
fn offline_edits_can_outlive_the_common_checkpoints_but_not_the_journal() {
    for damage in ["none", "gap", "rewrite", "partial", "missing_tail", "split"] {
        let p = Pair::new(|s| {
            insert(s, "one", "base ");
            s.create_version(&id("one"), "saved", 15).unwrap();
        });
        let db = Connection::open(p.a.db_path()).unwrap();
        if damage == "partial" {
            db.execute_batch(
                "CREATE TEMP TABLE saved_base AS SELECT * FROM checkpoints WHERE sheet_id='one' AND rev=1"
            ).unwrap();
        }
        if damage == "split" {
            p.a.split_sheet(&id("one"), 4, false, 16).unwrap();
        }
        for _ in 0..7 {
            insert(&p.a, "one", "甲");
            insert(&p.b, "two", "乙");
        }
        let sql = match damage {
            "gap" => "DELETE FROM changes WHERE sheet_id='one' AND rev=3",
            "rewrite" | "partial" => {
                if damage == "partial" {
                    db.execute_batch(
                        "INSERT INTO checkpoints SELECT * FROM saved_base; DROP TABLE saved_base",
                    )
                    .unwrap();
                }
                "UPDATE changes SET tx_json=replace(tx_json,'甲','伪') WHERE sheet_id='one' AND rev=3"
            }
            "missing_tail" => "DELETE FROM checkpoints WHERE sheet_id='one' AND rev=7",
            _ => "",
        };
        if !sql.is_empty() {
            assert_eq!(db.execute(sql, []).unwrap(), 1);
        }
        p.freeze();
        let report = p.merge("offline", MergePolicy::Auto);
        if damage == "none" {
            assert!(report.merged.is_some() && !report.structural_conflict);
            let merged = p.load("offline");
            assert_eq!(
                merged.load_sheet(&id("one")).unwrap().text_string(),
                "甲甲甲甲甲甲甲base one"
            );
            assert_eq!(
                merged.load_sheet(&id("two")).unwrap().text_string(),
                "乙乙乙乙乙乙乙two"
            );
            let (version, _, _, _) = repo(&merged)
                .list_versions(&id("one"))
                .unwrap()
                .pop()
                .unwrap();
            assert_eq!(
                merged
                    .restore_version(&id("one"), &version, 42)
                    .unwrap()
                    .text_string(),
                "base one"
            );
        } else {
            assert!(
                report.structural_conflict && report.merged.is_none(),
                "{damage}"
            );
        }
    }
}

#[test]
fn both_branches_can_keep_distinct_versions_after_automatic_checkpoint_pruning() {
    let p = Pair::new(|s| insert(s, "one", "base "));
    for (s, prefix) in [(&p.a, "a"), (&p.b, "b")] {
        for _ in 0..4 {
            insert(s, "one", prefix);
        }
    }
    p.freeze();
    let review = p.merge("review", MergePolicy::Auto);
    assert!(review.merged.is_none() && !review.structural_conflict);
    assert_eq!(review.conflicts.len(), 1);
    assert!(p.merge("both", MergePolicy::KeepBoth).merged.is_some());
    let store = p.load("both");
    let notes = repo(&store).list_all_sheet_summaries().unwrap();
    for title in ["aaaabase one", "bbbbbase one"] {
        let note = notes.iter().find(|n| n.title == title).unwrap();
        assert_eq!(store.load_sheet(&note.id).unwrap().text_string(), title);
        insert(&store, &note.id.0, "edited ");
    }
    store.verify_integrity().unwrap();
}

#[test]
fn recreated_id_does_not_establish_a_common_ancestor_even_if_replay_matches() {
    for (created, body) in [(15, "three"), (10, "thXXX")] {
        let p = Pair::new(|_| {});
        repo(&p.a).trash_sheet(&id("three"), 13).unwrap();
        p.a.expire_trash(14).unwrap();
        let sheet = SheetSnapshot::new(id("three"), inbox(), body);
        p.a.create_sheet(sheet.clone(), created).unwrap();
        // Both "three" and "thXXX" become "thing". Even comparing the
        // replay with every surviving checkpoint cannot tell them apart.
        let tx = EditTransaction::simple_text(
            &sheet,
            TextEdit::replace(ByteOffset(2), ByteOffset(5), "ing"),
            Selection::default(),
            Selection::default(),
            false,
            "replace",
        );
        p.a.commit_transaction(id("three"), tx, 16).unwrap();
        insert(&p.a, "three", "new ");
        insert(&p.b, "two", "remote ");
        p.freeze();
        let report = p.merge("review", MergePolicy::Auto);
        assert!(
            report.structural_conflict && report.merged.is_none(),
            "{body}"
        );
    }
}

#[test]
fn journal_receipts_retain_the_preimage_without_reviving_historical_intents() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("legacy");
    let s = WriterStore::open_exclusive(&root).unwrap();
    let sheet = note("one");
    s.create_sheet(sheet.clone(), 1).unwrap();
    let tx = EditTransaction::simple_text(
        &sheet,
        TextEdit::insert(ByteOffset(0), "new "),
        Selection::default(),
        Selection::default(),
        false,
        "edit",
    );
    let receipt = s
        .commit_transaction(sheet.id.clone(), tx.clone(), 2)
        .unwrap();
    let db = Connection::open(s.db_path()).unwrap();
    let bound: String = db
        .query_row("SELECT tx_json FROM changes", [], |r| r.get(0))
        .unwrap();
    let journal: serde_json::Value = serde_json::from_str(&bound).unwrap();
    assert_eq!(
        journal["journal_base"],
        serde_json::json!(sheet.content_id())
    );
    let replay: EditTransaction = serde_json::from_str(&bound).unwrap();
    assert!(replay.base_content.is_none());
    assert!(s.commit_transaction(sheet.id.clone(), replay, 3).is_err());
    let mut mismatch = tx.clone();
    mismatch.base_content = Some([0; 32]);
    assert!(s.commit_transaction(sheet.id.clone(), mismatch, 3).is_err());
    assert_eq!(
        s.commit_transaction(sheet.id.clone(), tx.clone(), 3)
            .unwrap(),
        receipt
    );

    // Simulate an acknowledgement lost before upgrading from an old binary.
    let old = serde_json::to_string(&tx).unwrap();
    db.execute("UPDATE changes SET tx_json=?1", [&old]).unwrap();
    drop(s);
    let reopened = WriterStore::open_exclusive(&root).unwrap();
    insert(&reopened, "one", "later ");
    insert(&reopened, "one", "again ");
    let before = digest(&reopened);
    assert_eq!(
        reopened
            .commit_transaction(sheet.id.clone(), tx.clone(), 5)
            .unwrap(),
        receipt
    );
    let mut conflict = tx;
    conflict.label = "different".into();
    assert!(reopened.commit_transaction(sheet.id, conflict, 6).is_err());
    assert_eq!(digest(&reopened), before);
    let stored: String = db
        .query_row("SELECT tx_json FROM changes WHERE rev=1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(stored, old);
}

#[test]
fn mixed_writer_histories_require_a_proven_common_base_and_check_each_recorded_preimage() {
    for case in [
        "legacy",
        "old_base",
        "old_first",
        "old_first_retained",
        "old_tail",
        "bad_middle",
        "nondefault_markup",
    ] {
        let p = Pair::new(|store| {
            if case == "nondefault_markup" {
                let mut sheet = note("custom");
                sheet.markup = "legacy-format".into();
                store.create_sheet(sheet, 10).unwrap();
            }
            if case == "old_base" {
                insert(store, "one", "base ");
                let db = Connection::open(store.db_path()).unwrap();
                db.execute(
                    "UPDATE changes SET tx_json=json_remove(tx_json,'$.journal_base')",
                    [],
                )
                .unwrap();
            }
        });
        let name = if case == "nondefault_markup" {
            "custom"
        } else {
            "one"
        };
        let db = Connection::open(p.a.db_path()).unwrap();
        if case == "old_first_retained" {
            db.execute_batch(
                "CREATE TEMP TABLE saved_base AS
                 SELECT * FROM checkpoints WHERE sheet_id='one' AND rev=0",
            )
            .unwrap();
        }
        // A legacy writer kept the common checkpoint. Simulate one such
        // edit, and longer histories across upgrades in both directions.
        let count = if case == "legacy" { 1 } else { 4 };
        for rev in 1..=count {
            insert(&p.a, name, "a");
            if case == "legacy"
                || (matches!(case, "old_first" | "old_first_retained") && rev == 1)
                || (case == "old_tail" && rev > 1)
            {
                let changed = db.execute(
                    "UPDATE changes SET tx_json=json_remove(tx_json,'$.journal_base') WHERE rev=?1",
                    [rev],
                ).unwrap();
                assert_eq!(changed, 1);
            }
        }
        if case == "old_first_retained" {
            db.execute("INSERT INTO checkpoints SELECT * FROM saved_base", [])
                .unwrap();
        }
        if case == "bad_middle" {
            db.execute(
                "UPDATE changes SET tx_json=json_set(tx_json,'$.journal_base',json(?1)) WHERE rev=2",
                [serde_json::to_string(&[0; 32]).unwrap()],
            ).unwrap();
        }
        insert(&p.b, "two", "remote ");
        p.freeze();
        let report = p.merge("mixed", MergePolicy::Auto);
        let blocked = matches!(case, "old_first" | "bad_middle");
        assert_eq!(report.structural_conflict, blocked, "{case}");
        assert_eq!(report.merged.is_none(), blocked, "{case}");
        if !blocked {
            let merged = p.load("mixed");
            assert_eq!(
                merged.load_sheet(&id(name)).unwrap().text_string(),
                p.a.load_sheet(&id(name)).unwrap().text_string()
            );
            assert_eq!(
                merged.load_sheet(&id("two")).unwrap().text_string(),
                "remote two"
            );
        }
    }
}

#[test]
fn unbound_uri_survives_independent_merge_and_conflict_copy() {
    let uri = format!("![](asset://{}.png) ", "b".repeat(64));
    for conflict in [false, true] {
        let p = Pair::new(|s| insert(s, "one", &uri));
        insert(&p.a, if conflict { "one" } else { "two" }, "local ");
        insert(&p.b, "one", "remote ");
        insert(&p.b, "one", "new ");
        p.freeze();
        let policy = if conflict {
            MergePolicy::KeepBoth
        } else {
            MergePolicy::Auto
        };
        let result = p.merge("merged", policy);
        assert!(!result.structural_conflict);
        assert_eq!(result.merged.unwrap().assets, 0);
        let m = p.load("merged");
        let expected = format!("new remote {uri}one");
        let summaries = repo(&m).list_all_sheet_summaries().unwrap();
        assert_eq!(summaries.len(), if conflict { 4 } else { 3 });
        let remote = summaries
            .iter()
            .find(|s| m.load_sheet(&s.id).unwrap().text_string() == expected)
            .unwrap();
        assert_eq!(remote.id != id("one"), conflict);
        assert_eq!(m.verify_integrity().unwrap(), 0);
        assert!(m.create_version(&remote.id, "unbound", 42).is_err());
    }
}
