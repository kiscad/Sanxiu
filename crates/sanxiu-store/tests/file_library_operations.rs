//! B03.09–10, exclusively against temporary file libraries.
use std::{collections::BTreeSet, fs, path::Path};
use tempfile::TempDir;
use sanxiu_core::{
    AssetHash, ByteOffset, FilterCombinator, FilterDefinition, GoalDirection, GroupId,
    InlineObject, ObjectId, ObjectKind, SortMode, SubDocument,
};
use sanxiu_store::file_library::operations::Operation;
use sanxiu_store::{
    file_library::{
        Action, Attachment, Receipt, Request, Writer,
        operations::{NewNote, Operation::*},
    },
    schema::StoreError,
};

fn new_library() -> (TempDir, Writer, u64) {
    let dir = tempfile::tempdir().unwrap();
    let writer = Writer::create(&dir.path().join("library")).unwrap();
    let session = writer.begin().unwrap();
    (dir, writer, session)
}

fn req(writer: &Writer, session: u64, op: Operation) -> Request {
    let base = writer.snapshot().unwrap().seq();
    Request {
        key: writer.next(session, None).unwrap(),
        now: 1_700_000_000 + base as i64,
        action: Action::Structure { base, op },
        assets: vec![],
    }
}

fn commit(writer: &Writer, session: u64, op: Operation) -> Receipt {
    writer
        .commit(&[req(writer, session, op)])
        .unwrap()
        .remove(0)
}

fn reject(writer: &Writer, session: u64, op: Operation) {
    let before = writer.snapshot().unwrap().seq();
    assert!(writer.commit(&[req(writer, session, op)]).is_err());
    assert_eq!(writer.snapshot().unwrap().seq(), before);
}

fn create(id: &str, group: &str) -> Operation {
    Create {
        id: id.into(),
        group: group.into(),
        source: format!("正文 {id}\n"),
        objects: vec![],
    }
}

fn ids(names: &[&str]) -> Vec<String> {
    names.iter().map(|s| s.to_string()).collect()
}

fn asset(attached: bool) -> Attachment {
    Attachment {
        name: "chapter.png".into(),
        mime: "image/png".into(),
        bytes: b"synthetic image".to_vec(),
        attached,
    }
}

fn original(dir: &Path, writer: &Writer, id: &str) -> (String, Vec<u8>) {
    let snap = writer.snapshot().unwrap();
    let path = snap.state().notes[id]["file"]["path"].as_str().unwrap();
    (
        path.into(),
        fs::read(dir.join("library").join(path)).unwrap(),
    )
}

#[test]
fn metadata_only_changes_preserve_original_bytes_reopen_and_enforce_preconditions() {
    let (dir, w, s) = new_library();
    for (id, parent) in [
        ("parent", None),
        ("child", Some("parent")),
        ("target", None),
    ] {
        commit(
            &w,
            s,
            CreateGroup {
                id: id.into(),
                name: id.into(),
                parent: parent.map(str::to_owned),
            },
        );
    }
    reject(
        &w,
        s,
        MoveGroup {
            id: "parent".into(),
            parent: Some("child".into()),
        },
    );
    for id in ["a", "b", "c", "d"] {
        commit(&w, s, create(id, "child"));
    }
    let before = original(dir.path(), &w, "a");
    let base = w.snapshot().unwrap().seq();
    let drag = Reorder {
        group: "child".into(),
        ids: ids(&["b", "a"]),
    };
    commit(
        &w,
        s,
        Reorder {
            group: "child".into(),
            ids: ids(&["d", "c", "b", "a"]),
        },
    );
    let mut stale = req(&w, s, drag.clone());
    stale.action = Action::Structure {
        base,
        op: drag.clone(),
    };
    assert!(w.commit(&[stale]).is_err());
    assert_eq!(w.snapshot().unwrap().state().notes["d"]["manual_order"], 0);
    for id in ["a", "b", "c", "c"] {
        commit(
            &w,
            s,
            Pin {
                id: id.into(),
                pinned: true,
            },
        );
    }
    let pin = Pin {
        id: "d".into(),
        pinned: true,
    };
    assert!(matches!(
        w.commit(&[req(&w, s, pin.clone())]),
        Err(StoreError::SheetPinLimit)
    ));
    commit(
        &w,
        s,
        Move {
            ids: ids(&["c"]),
            target: "target".into(),
        },
    );
    commit(&w, s, pin);
    commit(
        &w,
        s,
        Flags {
            id: "a".into(),
            favorite: Some(true),
            material: Some(true),
        },
    );
    for name in [" Road ", "ROAD"] {
        commit(
            &w,
            s,
            Tag {
                id: "a".into(),
                scope: "notes".into(),
                name: name.into(),
                color: "#abcdef".into(),
            },
        );
    }
    commit(
        &w,
        s,
        Goal {
            id: "a".into(),
            words: Some(200),
            direction: GoalDirection::AtLeast,
        },
    );
    let mut filter = FilterDefinition::new(
        "f",
        "筛选",
        Some(GroupId("child".into())),
        FilterCombinator::All,
        vec![],
    );
    commit(
        &w,
        s,
        SaveFilter {
            filter: filter.clone(),
        },
    );
    filter.schema_version = 2;
    reject(&w, s, SaveFilter { filter });
    commit(
        &w,
        s,
        Archive {
            id: "parent".into(),
            archived: true,
        },
    );
    reject(&w, s, DeleteFilter { id: "f".into() });
    reject(&w, s, create("x", "child"));
    reject(&w, s, Trash { ids: ids(&["b"]) });
    commit(
        &w,
        s,
        Archive {
            id: "parent".into(),
            archived: false,
        },
    );
    commit(
        &w,
        s,
        MoveGroup {
            id: "child".into(),
            parent: Some("target".into()),
        },
    );
    commit(
        &w,
        s,
        Sort {
            group: "child".into(),
            mode: SortMode::Title { reversed: true },
        },
    );
    reject(&w, s, drag);
    drop(w);
    let w = Writer::open(&dir.path().join("library")).unwrap();
    let snap = w.snapshot().unwrap();
    let state = snap.state();
    let note = snap.load("a").unwrap();
    assert_eq!(note.rev.0, 0);
    assert!(note.favorite && note.material);
    assert_eq!(original(dir.path(), &w, "a"), before);
    assert_eq!(state.notes["c"]["group_id"], "target");
    assert_eq!(state.notes["d"]["manual_order"], 0);
    let child = state.directory["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "child")
        .unwrap();
    assert_eq!(child["parent_id"], "target");
    assert_eq!(child["sort_mode"], "title_desc");
    for (table, count) in [
        ("sheet_pins", 3),
        ("keywords", 1),
        ("sheet_keywords", 1),
        ("sheet_goals", 1),
        ("filters", 1),
    ] {
        assert_eq!(state.relations[table].as_array().unwrap().len(), count);
    }
    assert_eq!(state.relations["sheet_goals"][0]["direction"], "at_least");
    let session = w.begin().unwrap();
    commit(&w, session, DeleteFilter { id: "f".into() });
    commit(
        &w,
        session,
        Untag {
            id: "a".into(),
            name: "road".into(),
        },
    );
    commit(
        &w,
        session,
        Goal {
            id: "a".into(),
            words: None,
            direction: GoalDirection::About,
        },
    );
    let current = w.snapshot().unwrap();
    for table in ["sheet_keywords", "sheet_goals", "filters"] {
        assert!(
            current.state().relations[table]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert_eq!(state.relations[table].as_array().unwrap().len(), 1);
    }
}

#[test]
fn projects_templates_whole_and_partial_chains_and_restore_to_inbox() {
    let (_dir, w, s) = new_library();
    let project = commit(
        &w,
        s,
        CreateProject {
            id: "study".into(),
            name: "课题".into(),
            study: true,
        },
    );
    assert_eq!(project.created.len(), 5);
    assert_eq!(
        w.snapshot()
            .unwrap()
            .load(&project.created[4])
            .unwrap()
            .group_id
            .0,
        "study-notes"
    );
    commit(
        &w,
        s,
        CreateProject {
            id: "p".into(),
            name: "项目".into(),
            study: false,
        },
    );
    let chosen = ids(&["a", "b", "c"]);
    for id in &chosen {
        commit(&w, s, create(id, "inbox"));
    }
    let chain = commit(
        &w,
        s,
        Glue {
            ids: chosen.clone(),
        },
    )
    .created
    .remove(0);
    reject(
        &w,
        s,
        Glue {
            ids: ids(&["a", "b"]),
        },
    );
    commit(
        &w,
        s,
        Move {
            ids: chosen.clone(),
            target: "p-main".into(),
        },
    );
    let templates = commit(
        &w,
        s,
        Move {
            ids: chosen,
            target: "p-templates".into(),
        },
    );
    assert_eq!(templates.created.len(), 4);
    let snap = w.snapshot().unwrap();
    let state = snap.state();
    assert_eq!(state.notes["a"]["group_id"], "p-main");
    assert_eq!(
        state.notes[&templates.created[0]]["group_id"],
        "p-templates"
    );
    assert_eq!(state.relations["glue_members"].as_array().unwrap().len(), 6);
    commit(
        &w,
        s,
        Move {
            ids: ids(&["b"]),
            target: "inbox".into(),
        },
    );
    let snap = w.snapshot().unwrap();
    let members: Vec<_> = snap.state().relations["glue_members"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["chain_id"] == chain)
        .collect();
    assert_eq!(members.len(), 2);
    assert_eq!(members[1]["sheet_id"], "c");
    assert_eq!(members[1]["seq"], 1);
    let removed = commit(&w, s, DeleteGroup { id: "p".into() });
    assert_eq!(removed.revisions.len(), 5);
    let snap = w.snapshot().unwrap();
    let records = snap.state().directory["trash"].as_array().unwrap();
    assert_eq!(records.len(), 5);
    assert!(
        records
            .iter()
            .all(|r| r["batch_id"] == records[0]["batch_id"])
    );
    assert!(
        snap.state().relations["glue_members"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    reject(&w, s, create("bad", "p-main"));
    commit(&w, s, Restore { id: "a".into() });
    let restored = w.snapshot().unwrap();
    assert_eq!(restored.state().notes["a"]["group_id"], "inbox");
    assert_eq!(restored.state().notes["a"]["deleted"], 0);
}

fn footnote(hash: &str) -> InlineObject {
    InlineObject {
        id: ObjectId("fn".into()),
        start: ByteOffset(3),
        end: ByteOffset(6),
        kind: ObjectKind::Footnote {
            body: SubDocument {
                source: "图".into(),
                objects: vec![InlineObject {
                    id: ObjectId("img".into()),
                    start: ByteOffset(0),
                    end: ByteOffset(3),
                    kind: ObjectKind::Image {
                        asset: Some(AssetHash(hash.into())),
                        caption: "子文档图片".into(),
                    },
                }],
            },
        },
    }
}

#[test]
fn split_replay_after_reopen_then_merge_preserves_nested_asset_and_traceable_copies() {
    let (dir, w, s) = new_library();
    let image = asset(false);
    let hash = image.hash();
    let op = Create {
        id: "n".into(),
        group: "inbox".into(),
        source: "甲乙".into(),
        objects: vec![footnote(&hash)],
    };
    let mut create = req(&w, s, op);
    create.assets.push(image.clone());
    w.commit(&[create]).unwrap();
    commit(
        &w,
        s,
        Tag {
            id: "n".into(),
            scope: "notes".into(),
            name: "图".into(),
            color: "blue".into(),
        },
    );
    commit(
        &w,
        s,
        Goal {
            id: "n".into(),
            words: Some(60),
            direction: GoalDirection::AtMost,
        },
    );
    reject(
        &w,
        s,
        Split {
            id: "n".into(),
            at: 1,
        },
    );
    let request = req(
        &w,
        s,
        Split {
            id: "n".into(),
            at: 3,
        },
    );
    let receipt = w.commit(std::slice::from_ref(&request)).unwrap();
    let right = receipt[0].created[0].clone();
    assert_eq!(receipt[0].revisions["n"], 1);
    assert_eq!(receipt[0].revisions[&right], 0);
    drop(w);
    let w = Writer::open(&dir.path().join("library")).unwrap();
    assert_eq!(w.commit(&[request]).unwrap(), receipt);
    let before = w.snapshot().unwrap();
    assert_eq!(before.state().notes.len(), 2);
    assert_eq!(before.load("n").unwrap().text_string(), "甲");
    assert!(before.load("n").unwrap().bound_assets.is_empty());
    assert_eq!(before.load(&right).unwrap().text_string(), "乙");
    assert!(before.load(&right).unwrap().bound_assets.contains(&hash));
    assert_eq!(before.asset(&hash).unwrap(), image.bytes);
    assert_eq!(
        before.state().relations["sheet_keywords"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        before.state().relations["glue_members"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        before.state().relations["sheet_goals"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let s = w.begin().unwrap();
    let mut object_ids = BTreeSet::from(["fn".to_owned(), "img".to_owned()]);
    for (op, kind) in [
        (
            Copy {
                id: right.clone(),
                target: "inbox".into(),
            },
            "copy",
        ),
        (
            ConflictCopy {
                id: right.clone(),
                target: "inbox".into(),
            },
            "conflict_copy",
        ),
        (
            RestoreCopy {
                id: right.clone(),
                target: "inbox".into(),
            },
            "restore_copy",
        ),
    ] {
        let copy = commit(&w, s, op).created.remove(0);
        let snap = w.snapshot().unwrap();
        let origin = &snap.state().notes[&copy]["derived_from"];
        assert_eq!(origin["id"], right);
        assert_eq!(origin["revision"], 0);
        assert_eq!(origin["kind"], kind);
        let note = snap.load(&copy).unwrap();
        assert!(note.bound_assets.contains(&hash));
        assert!(object_ids.insert(note.objects[0].id.0.clone()));
        let ObjectKind::Footnote { body } = &note.objects[0].kind else {
            panic!("missing footnote")
        };
        assert!(object_ids.insert(body.objects[0].id.0.clone()));
    }
    commit(
        &w,
        s,
        Merge {
            ids: ids(&["n", &right]),
            separator: "\n".into(),
        },
    );
    let merged = w.snapshot().unwrap();
    assert_eq!(merged.load("n").unwrap().text_string(), "甲\n乙");
    assert_eq!(merged.load("n").unwrap().rev.0, 2);
    assert!(merged.load("n").unwrap().bound_assets.contains(&hash));
    assert_eq!(merged.state().notes[&right]["deleted"], 1);
    assert_eq!(before.state().notes[&right]["deleted"], 0);
    assert!(
        merged.state().relations["glue_members"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    commit(&w, s, Restore { id: right.clone() });
    let restored = w.snapshot().unwrap();
    assert_ne!(
        restored.load("n").unwrap().objects[0].id,
        restored.load(&right).unwrap().objects[0].id
    );
}

#[test]
fn import_grants_are_per_note_and_bad_tail_aborts_whole_batch() {
    let (_dir, w, s) = new_library();
    let image = asset(false);
    let hash = image.hash();
    let note = |id: &str, assets: Vec<String>| NewNote {
        id: id.into(),
        group: "inbox".into(),
        source: format!("asset://{hash}.png"),
        objects: vec![],
        assets,
    };
    let first = note("owner", vec![hash.clone()]);
    let second = note("literal", vec![]);
    let mut bad = req(
        &w,
        s,
        Import {
            notes: vec![first.clone(), first.clone()],
        },
    );
    bad.assets.push(image.clone());
    assert!(w.commit(&[bad]).is_err());
    let empty = w.snapshot().unwrap();
    assert!(empty.state().notes.is_empty());
    assert!(empty.state().media["assets"].as_array().unwrap().is_empty());
    let mut ok = req(
        &w,
        s,
        Import {
            notes: vec![first, second],
        },
    );
    ok.assets.push(image);
    let receipt = w.commit(&[ok]).unwrap();
    assert_eq!(receipt[0].created, ids(&["owner", "literal"]));
    let snap = w.snapshot().unwrap();
    assert!(snap.load("owner").unwrap().bound_assets.contains(&hash));
    assert!(snap.load("literal").unwrap().bound_assets.is_empty());
    assert_eq!(snap.state().docs["literal"]["unbound"][0], hash);
    reject(
        &w,
        s,
        Import {
            notes: vec![note("third", vec![hash.clone()])],
        },
    );
    commit(&w, s, create("standalone", "inbox"));
    let mut attach = req(
        &w,
        s,
        Attach {
            id: "standalone".into(),
        },
    );
    attach.assets.push(asset(true));
    w.commit(&[attach]).unwrap();
    assert!(
        w.snapshot()
            .unwrap()
            .load("standalone")
            .unwrap()
            .bound_assets
            .contains(&hash)
    );
    commit(
        &w,
        s,
        Detach {
            id: "standalone".into(),
            hash: hash.clone(),
        },
    );
    let after = w.snapshot().unwrap();
    assert!(after.load("standalone").unwrap().bound_assets.is_empty());
    assert!(after.load("owner").unwrap().bound_assets.contains(&hash));
    assert!(after.load("literal").unwrap().bound_assets.is_empty());
}

#[test]
fn restore_named_version_uses_only_its_historical_permissions() {
    use sanxiu_core::{EditTransaction, Selection, SheetId, SheetSnapshot, TextEdit};
    use sanxiu_store::writer_queue::WriterStore;
    let temp = tempfile::tempdir().unwrap();
    let dest = temp.path().join("library");
    let old = WriterStore::open(&dest).unwrap();
    let id = SheetId("owner".into());
    let empty = SheetSnapshot::new(id.clone(), GroupId("inbox".into()), "");
    old.create_sheet(empty, 10).unwrap();
    let pending = old
        .stage_editor_asset(b"from a named version", "text/plain", "old.txt")
        .unwrap();
    let hash = pending.hash().to_owned();
    let body = format!("asset://{hash}.txt");
    let replace = |source: &str, assets: Vec<sanxiu_store::assets::PendingAsset>| {
        let original = old.load_sheet(&id).unwrap();
        let change = EditTransaction::simple_text(
            &original,
            TextEdit::replace(ByteOffset(0), ByteOffset(original.len_bytes()), source),
            Selection::caret(ByteOffset(0)),
            Selection::caret(ByteOffset(source.len())),
            false,
            "replace",
        );
        old.commit_transaction_with_assets_async(id.clone(), change, 12, assets)
            .unwrap()
            .wait()
            .unwrap();
    };
    replace(&body, vec![pending]);
    let version = old.create_version(&id, "原始版本", 13).unwrap();
    replace("现稿", vec![]);
    drop(old);
    let w = Writer::open(&dest).unwrap();
    let s = w.begin().unwrap();
    commit(&w, s, create("other", "inbox"));
    let restore = |id: &str| RestoreVersionCopy {
        id: id.into(),
        version: version.clone(),
        target: "inbox".into(),
    };
    reject(&w, s, restore("other"));
    let mut attach = req(&w, s, Attach { id: "owner".into() });
    attach.assets.push(asset(true));
    w.commit(&[attach]).unwrap();
    let before = w.snapshot().unwrap();
    let history = before.state().history.clone();
    assert!(
        before
            .load("owner")
            .unwrap()
            .bound_assets
            .contains(&asset(true).hash())
    );
    assert!(!before.load("owner").unwrap().bound_assets.contains(&hash));
    let copied = commit(&w, s, restore("owner")).created.remove(0);
    drop(before);
    drop(w);
    let w = Writer::open(&dest).unwrap();
    let snap = w.snapshot().unwrap();
    assert_eq!(snap.state().history, history);
    assert_eq!(snap.load("owner").unwrap().text_string(), "现稿");
    let restored = snap.load(&copied).unwrap();
    assert_eq!(restored.text_string(), body);
    assert_eq!(restored.rev.0, 0);
    assert_eq!(*restored.bound_assets, BTreeSet::from([hash]));
    assert_eq!(
        snap.state().notes[&copied]["derived_from"]["version"],
        version
    );
}

#[test]
fn selection_validation_manual_order_and_trash_restore_are_atomic() {
    let (dir, w, s) = new_library();
    let group = "g";
    commit(
        &w,
        s,
        CreateGroup {
            id: group.into(),
            name: "旧名".into(),
            parent: None,
        },
    );
    commit(
        &w,
        s,
        RenameGroup {
            id: group.into(),
            name: "新名".into(),
        },
    );
    for id in ["a", "b", "c"] {
        commit(&w, s, create(id, group));
    }
    commit(&w, s, create("outsider", "inbox"));
    let original_a = original(dir.path(), &w, "a");
    let revision = w.snapshot().unwrap().seq();
    for names in [&["a", "outsider"][..], &["a", "a"], &["a", "missing"]] {
        reject(
            &w,
            s,
            Merge {
                ids: ids(names),
                separator: "".into(),
            },
        );
        reject(
            &w,
            s,
            Reorder {
                group: group.into(),
                ids: ids(names),
            },
        );
        reject(&w, s, Glue { ids: ids(names) });
    }
    reject(
        &w,
        s,
        Move {
            ids: ids(&["a", "missing"]),
            target: "inbox".into(),
        },
    );
    reject(
        &w,
        s,
        Trash {
            ids: ids(&["a", "missing"]),
        },
    );
    reject(&w, s, DeleteGroup { id: "inbox".into() });
    let snap = w.snapshot().unwrap();
    assert_eq!(snap.seq(), revision);
    assert_eq!(snap.state().notes["a"]["group_id"], group);
    assert_eq!(snap.state().notes["a"]["deleted"], 0);
    let row = snap.state().directory["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == group)
        .unwrap();
    assert_eq!(row["name"], "新名");
    commit(
        &w,
        s,
        Reorder {
            group: group.into(),
            ids: ids(&["c", "a"]),
        },
    );
    let active = w.snapshot().unwrap();
    assert_eq!(active.state().notes["b"]["manual_order"], 1);
    assert_eq!(active.state().notes["a"]["manual_order"], 2);
    commit(
        &w,
        s,
        Glue {
            ids: ids(&["c", "b", "a"]),
        },
    );
    let detached = commit(&w, s, Unglue { id: "b".into() });
    assert_eq!(
        detached.revisions.into_keys().collect::<Vec<_>>(),
        ids(&["a", "b", "c"])
    );
    commit(
        &w,
        s,
        Pin {
            id: "a".into(),
            pinned: true,
        },
    );
    commit(&w, s, Trash { ids: ids(&["a"]) });
    let trashed = w.snapshot().unwrap();
    assert!(
        trashed.state().relations["sheet_pins"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        trashed.state().relations["glue_members"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        trashed.state().directory["trash"][0]["original_parent_id"],
        group
    );
    assert_eq!(trashed.state().directory["trash"][0]["original_order"], 2);
    let copy = commit(
        &w,
        s,
        RestoreCopy {
            id: "a".into(),
            target: "inbox".into(),
        },
    )
    .created
    .remove(0);
    let after = w.snapshot().unwrap();
    assert_eq!(after.state().notes["a"]["deleted"], 1);
    assert_eq!(after.state().notes[&copy]["group_id"], "inbox");
    commit(&w, s, Restore { id: "a".into() });
    let restored = w.snapshot().unwrap();
    assert_eq!(restored.state().notes["a"]["manual_order"], 2);
    assert_eq!(restored.state().notes["a"]["group_id"], group);
    assert_eq!(original(dir.path(), &w, "a"), original_a);
    assert!(
        restored.state().directory["trash"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn bulk_import_keeps_source_order_across_buckets_and_per_group() {
    let (dir, w, s) = new_library();
    commit(
        &w,
        s,
        CreateGroup {
            id: "g".into(),
            name: "甲".into(),
            parent: None,
        },
    );
    commit(&w, s, create("initial", "inbox"));
    let notes = (0..300)
        .rev()
        .map(|i| NewNote {
            id: format!("note-{i}"),
            group: if i % 2 == 0 {
                "inbox".into()
            } else {
                "g".into()
            },
            source: "同名".into(),
            objects: vec![],
            assets: vec![],
        })
        .collect();
    let result = commit(&w, s, Import { notes });
    assert_eq!(result.created.len(), 300);
    drop(w);
    let w = Writer::open(&dir.path().join("library")).unwrap();
    let snap = w.snapshot().unwrap();
    for (i, id) in result.created.iter().enumerate() {
        assert_eq!(id, &format!("note-{}", 299 - i));
        let row = &snap.state().notes[id];
        assert_eq!(row["order_key"], i + 2);
        assert_eq!(row["manual_order"], i.div_ceil(2));
    }
}
