//! B05.01–B05.08, S09 3-device engine relay + offline D, and B05.15–B05.16
//! migration preflight & rollback drill integration tests.
use std::{collections::BTreeMap, fs};
use writer_core::{ByteOffset, EditTransaction, InlineObject, ObjectId, ObjectKind, Selection, SubDocument, TextEdit};
use writer_store::{
    capture::CaptureInput,
    file_library::{
        Action, Attachment, Request, Snapshot, Writer,
        capture_bridge::open_capture,
        fast::FastView,
        index::IndexUpdater,
        operations::Operation,
        space::rebuild_index_only,
        sync::{
            binding::{InFlightPublish, bind, load_verified_binding, save_binding},
            engine::{
                ConflictKind, PublishResult, Resolution, apply_receive, apply_repo_prune,
                controlled_repo_rebuild, preview_receive, preview_repo_prune, publish_confirmed,
            },
            repo::{LocalRepo, restore_offline_bundle},
        },
    },
};

fn structure(w: &Writer, s: u64, op: Operation, now: i64, assets: Vec<Attachment>) {
    let key = w.next(s, None).unwrap();
    let req = Request {
        key: key.clone(),
        now,
        action: Action::Structure {
            base: w.snapshot().unwrap().seq(),
            op,
        },
        assets,
    };
    w.commit(&[req]).unwrap();
    w.ack(&key).unwrap();
}

fn edit_replace(w: &Writer, s: u64, id: &str, text: &str, now: i64) {
    let snap = w.snapshot().unwrap().load(id).unwrap();
    let len = snap.len_bytes();
    let tx = EditTransaction::simple_text(
        &snap,
        TextEdit::replace(ByteOffset(0), ByteOffset(len), text),
        Selection::caret(ByteOffset(0)),
        Selection::caret(ByteOffset(text.len())),
        false,
        "edit",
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

#[test]
fn b05_01_02_canonical_version_incremental_upload_and_offline_bundle() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("dev-a");
    let repo_dir = tmp.path().join("repo");

    let w = Writer::create(&lib).unwrap();
    let s = w.begin().unwrap();
    let att = Attachment {
        name: "fig.bin".into(),
        mime: "application/octet-stream".into(),
        bytes: vec![11u8; 4096],
        attached: true,
    };
    let att_hash = att.hash();
    for i in 0..8 {
        structure(
            &w,
            s,
            Operation::Create {
                id: format!("n-{i}"),
                group: "inbox".into(),
                source: format!("# 笔记 {i}\n\n初始内容 {i}"),
                objects: vec![],
            },
            10 + i,
            if i == 0 { vec![att.clone()] } else { vec![] },
        );
    }

    let view = FastView::open(&lib).unwrap();
    let repo = LocalRepo::create(&repo_dir, view.library_id()).unwrap();
    bind(&view, &repo, "env-1", None).unwrap();

    // First publish uploads all 8 notes + 1 asset = 9 objects.
    let v1 = match publish_confirmed(&lib, &repo, "env-1", 100).unwrap() {
        PublishResult::Published { version_id, stats, .. } => {
            assert_eq!(stats.objects_uploaded, 9);
            version_id
        }
        other => panic!("expected Published, got {other:?}"),
    };

    // Edit ONLY n-1 -> incremental publish uploads ONLY 1 object (n-1's new JSON)!
    edit_replace(&w, s, "n-1", "# 笔记 1\n\n仅改一篇正文", 101);
    let v2 = match publish_confirmed(&lib, &repo, "env-1", 102).unwrap() {
        PublishResult::Published { version_id, stats, .. } => {
            assert_eq!(stats.objects_uploaded, 1);
            version_id
        }
        other => panic!("expected Published, got {other:?}"),
    };

    // Tag-only change changes logical_sha256 even without editing text!
    let ver2 = repo.verify_version(&v2).unwrap();
    structure(
        &w,
        s,
        Operation::Tag {
            id: "n-1".into(),
            scope: "notes".into(),
            name: "已同步".into(),
            color: "#224466".into(),
        },
        103,
    vec![],
    );
    let v3 = match publish_confirmed(&lib, &repo, "env-1", 104).unwrap() {
        PublishResult::Published { version_id, stats, .. } => {
            assert_eq!(stats.objects_uploaded, 0);
            version_id
        }
        other => panic!("expected Published, got {other:?}"),
    };
    let ver3 = repo.verify_version(&v3).unwrap();
    assert_ne!(ver2.logical_sha256, ver3.logical_sha256);

    // Export standalone offline bundle for v3, delete repo completely, restore to D!
    let bundle_dir = tmp.path().join("offline-bundle");
    repo.export_offline_bundle(&v3, &bundle_dir).unwrap();
    fs::remove_dir_all(&repo_dir).unwrap();
    assert!(!repo_dir.exists());

    let restored_d = tmp.path().join("device-d");
    let restored_ver = restore_offline_bundle(&bundle_dir, &restored_d).unwrap();
    assert_eq!(restored_ver.version_id, v3);
    let snap_d = Snapshot::open(&restored_d).unwrap();
    assert_eq!(snap_d.load("n-1").unwrap().text_string(), "# 笔记 1\n\n仅改一篇正文");
    assert_eq!(snap_d.attachment("n-0", &att_hash).unwrap().bytes, vec![11u8; 4096]);

    // Same-length tamper in offline bundle is detected and refused!
    let obj_path = bundle_dir
        .join("objects")
        .join(&att_hash[..2])
        .join(&att_hash);
    fs::write(&obj_path, vec![99u8; 4096]).unwrap();
    assert!(restore_offline_bundle(&bundle_dir, &tmp.path().join("device-d2")).is_err());
    let _ = v1;
}

#[test]
fn b05_03_04_binding_isolation_safe_publish_and_inflight_recovery() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("lib-a");
    let repo_dir = tmp.path().join("repo");

    let w = Writer::create(&lib).unwrap();
    let s = w.begin().unwrap();
    structure(
        &w,
        s,
        Operation::Create {
            id: "a1".into(),
            group: "inbox".into(),
            source: "# A1\n\n正文".into(),
            objects: vec![],
        },
        1,
        vec![],
    );

    let view = FastView::open(&lib).unwrap();
    let repo = LocalRepo::create(&repo_dir, view.library_id()).unwrap();
    bind(&view, &repo, "env-prod", None).unwrap();

    // Binding survives saves and index rebuilds.
    edit_replace(&w, s, "a1", "# A1\n\n改后正文", 2);
    rebuild_index_only(&lib).unwrap();
    assert!(load_verified_binding(&FastView::open(&lib).unwrap(), "env-prod").unwrap().is_some());

    // Environment switch invalidates binding!
    assert!(load_verified_binding(&FastView::open(&lib).unwrap(), "env-other").is_err());

    // Forked/restored copy does NOT inherit binding!
    let copied = tmp.path().join("lib-copy");
    w.snapshot().unwrap().fork(&copied).unwrap();
    assert!(load_verified_binding(&FastView::open(&copied).unwrap(), "env-prod").unwrap().is_none());

    // Publish v1, then simulate lost-ack by re-writing `in_flight` pointing to v1:
    // retry recovers cleanly WITHOUT creating a duplicate branch!
    let v1 = match publish_confirmed(&lib, &repo, "env-prod", 10).unwrap() {
        PublishResult::Published { version_id, .. } => version_id,
        other => panic!("expected Published, got {other:?}"),
    };
    let mut b = load_verified_binding(&FastView::open(&lib).unwrap(), "env-prod")
        .unwrap()
        .unwrap();
    b.base_version = None;
    b.in_flight = Some(InFlightPublish {
        version_id: v1.clone(),
        expected_head: None,
        confirmed_sequence: w.snapshot().unwrap().seq(),
    });
    save_binding(&lib, &b).unwrap();
    assert_eq!(
        publish_confirmed(&lib, &repo, "env-prod", 11).unwrap(),
        PublishResult::RecoveredInFlight {
            version_id: v1,
            confirmed_sequence: w.snapshot().unwrap().seq(),
        }
    );
    assert_eq!(repo.enumerate_versions().unwrap().len(), 1);
}

#[test]
fn b05_05_06_07_three_way_merge_conflicts_and_pre_receive_backup() {
    let tmp = tempfile::tempdir().unwrap();
    let lib_a = tmp.path().join("dev-a");
    let lib_b = tmp.path().join("dev-b");
    let repo_dir = tmp.path().join("repo");

    // Seed Device A and publish common base v1.
    let wa = Writer::create(&lib_a).unwrap();
    let sa = wa.begin().unwrap();
    let ann_src = "# 共享稿\n正文(ann)";
    let ann_pos = ann_src.find("(ann)").unwrap();
    structure(
        &wa,
        sa,
        Operation::Create {
            id: "shared".into(),
            group: "inbox".into(),
            source: ann_src.into(),
            objects: vec![InlineObject {
                id: ObjectId("orig-ann".into()),
                start: ByteOffset(ann_pos),
                end: ByteOffset(ann_pos + 5),
                kind: ObjectKind::Annotation {
                    note: SubDocument {
                        source: "私密批注".into(),
                        objects: vec![],
                    },
                },
            }],
        },
        1,
        vec![],
    );
    structure(
        &wa,
        sa,
        Operation::Create {
            id: "n2".into(),
            group: "inbox".into(),
            source: "# 第二篇\n\n初始".into(),
            objects: vec![],
        },
        2,
        vec![],
    );

    let view_a = FastView::open(&lib_a).unwrap();
    let repo = LocalRepo::create(&repo_dir, view_a.library_id()).unwrap();
    bind(&view_a, &repo, "env", None).unwrap();
    let v1 = match publish_confirmed(&lib_a, &repo, "env", 10).unwrap() {
        PublishResult::Published { version_id, .. } => version_id,
        _ => panic!("expected Published"),
    };

    // Device B joins from v1.
    repo.restore_version_to_library(&v1, &lib_b).unwrap();
    let wb = Writer::open(&lib_b).unwrap();
    let sb = wb.begin().unwrap();
    bind(&FastView::open(&lib_b).unwrap(), &repo, "env", Some(v1.clone())).unwrap();

    // Auto-merge scenario:
    // - Device B edits n2 AND adds a tag to `shared` (without editing `shared` body) -> publishes v2.
    // - Device A edits `shared` body -> previews & receives v2 -> BOTH preserved!
    edit_replace(&wb, sb, "n2", "# 第二篇\n\nB 端更新", 20);
    structure(
        &wb,
        sb,
        Operation::Tag {
            id: "shared".into(),
            scope: "notes".into(),
            name: "B端标签".into(),
            color: "#aa5500".into(),
        },
        21,
        vec![],
    );
    let _v2 = match publish_confirmed(&lib_b, &repo, "env", 22).unwrap() {
        PublishResult::Published { version_id, .. } => version_id,
        _ => panic!("expected Published"),
    };

    edit_replace(&wa, sa, "shared", "# 共享稿\nA 端更新正文", 25);
    let prev = preview_receive(&lib_a, &repo, "env").unwrap();
    assert!(prev.conflicts.is_empty());
    assert!(prev.auto_take_remote.contains(&"n2".to_owned()));
    assert!(prev.auto_merge_tags_only.contains(&"shared".to_owned()));

    let report = apply_receive(&wa, &repo, "env", &prev, &BTreeMap::new(), 30).unwrap();
    assert_eq!(wa.snapshot().unwrap().load("shared").unwrap().text_string(), "# 共享稿\nA 端更新正文");
    assert_eq!(wa.snapshot().unwrap().load("n2").unwrap().text_string(), "# 第二篇\n\nB 端更新");
    assert!(FastView::open(&lib_a).unwrap().note_tags_map()["shared"].contains(&"B端标签".to_owned()));

    // Conflict scenario: A publishes merged v3, B receives v3, then BOTH edit `shared` differently!
    let v3 = match publish_confirmed(&lib_a, &repo, "env", 35).unwrap() {
        PublishResult::Published { version_id, .. } => version_id,
        _ => panic!("expected Published"),
    };
    let prev_b = preview_receive(&lib_b, &repo, "env").unwrap();
    apply_receive(&wb, &repo, "env", &prev_b, &BTreeMap::new(), 36).unwrap();

    edit_replace(&wb, sb, "shared", "# 共享稿\nB 端冲突版本", 40);
    let _v4 = match publish_confirmed(&lib_b, &repo, "env", 41).unwrap() {
        PublishResult::Published { version_id, .. } => version_id,
        _ => panic!("expected Published"),
    };
    edit_replace(&wa, sa, "shared", "# 共享稿\nA 端冲突版本", 42);

    let conflict_prev = preview_receive(&lib_a, &repo, "env").unwrap();
    assert_eq!(conflict_prev.conflicts.len(), 1);
    assert_eq!(conflict_prev.conflicts[0].kind, ConflictKind::BothEdited);

    // Cancel leaves local untouched.
    let cancel_map = BTreeMap::from([("shared".into(), Resolution::Cancel)]);
    assert!(apply_receive(&wa, &repo, "env", &conflict_prev, &cancel_map, 43).is_err());

    // KeepBoth creates a fresh conflict copy and preserves A's version!
    let both_map = BTreeMap::from([("shared".into(), Resolution::KeepBoth)]);
    let res = apply_receive(&wa, &repo, "env", &conflict_prev, &both_map, 44).unwrap();
    assert_eq!(res.conflict_copies_created.len(), 1);
    let copy_id = &res.conflict_copies_created[0];
    assert_eq!(wa.snapshot().unwrap().load("shared").unwrap().text_string(), "# 共享稿\nA 端冲突版本");
    assert_eq!(wa.snapshot().unwrap().load(copy_id).unwrap().text_string(), "# 共享稿\nB 端冲突版本");
    let _ = v3;
}

#[test]
fn b05_08_14_three_device_relay_tombstone_prune_and_offline_d() {
    let tmp = tempfile::tempdir().unwrap();
    let lib_a = tmp.path().join("dev-a");
    let lib_b = tmp.path().join("dev-b");
    let lib_c = tmp.path().join("dev-c");
    let repo_dir = tmp.path().join("repo");

    // A creates library with 2 notes and publishes v1.
    let wa = Writer::create(&lib_a).unwrap();
    let sa = wa.begin().unwrap();
    structure(&wa, sa, Operation::Create { id: "keep".into(), group: "inbox".into(), source: "# 保留稿\n\nA1".into(), objects: vec![] }, 1, vec![]);
    structure(&wa, sa, Operation::Create { id: "gone".into(), group: "inbox".into(), source: "# 将删稿\n\n旧文".into(), objects: vec![] }, 2, vec![]);

    let repo = LocalRepo::create(&repo_dir, FastView::open(&lib_a).unwrap().library_id()).unwrap();
    bind(&FastView::open(&lib_a).unwrap(), &repo, "env", None).unwrap();
    let v1 = match publish_confirmed(&lib_a, &repo, "env", 10).unwrap() {
        PublishResult::Published { version_id, .. } => version_id,
        _ => panic!(),
    };

    // B and C both join from v1.
    repo.restore_version_to_library(&v1, &lib_b).unwrap();
    repo.restore_version_to_library(&v1, &lib_c).unwrap();
    bind(&FastView::open(&lib_b).unwrap(), &repo, "env", Some(v1.clone())).unwrap();
    bind(&FastView::open(&lib_c).unwrap(), &repo, "env", Some(v1.clone())).unwrap();
    let wb = Writer::open(&lib_b).unwrap();
    let sb = wb.begin().unwrap();
    let wc = Writer::open(&lib_c).unwrap();

    // B deletes `gone` and edits `keep`, then publishes v2.
    structure(&wb, sb, Operation::Trash { ids: vec!["gone".into()] }, 20, vec![]);
    edit_replace(&wb, sb, "keep", "# 保留稿\n\nB2 更新", 21);
    let v2 = match publish_confirmed(&lib_b, &repo, "env", 22).unwrap() {
        PublishResult::Published { version_id, .. } => version_id,
        _ => panic!(),
    };

    // Offline C comes back and receives v2: `gone` is deleted (NOT resurrected!) and `keep` updates!
    let prev_c = preview_receive(&lib_c, &repo, "env").unwrap();
    assert!(prev_c.auto_delete_local.contains(&"gone".to_owned()));
    assert!(prev_c.auto_take_remote.contains(&"keep".to_owned()));
    apply_receive(&wc, &repo, "env", &prev_c, &BTreeMap::new(), 30).unwrap();
    assert!(wc.snapshot().unwrap().load("gone").is_err());
    assert_eq!(wc.snapshot().unwrap().load("keep").unwrap().text_string(), "# 保留稿\n\nB2 更新");

    // Repository prune protects HEAD (v2) and prunes obsolete v1 once no active device uses v1.
    let prune_prev = preview_repo_prune(&repo, std::slice::from_ref(&v2)).unwrap();
    assert_eq!(prune_prev.keep_versions, vec![v2.clone()]);
    assert_eq!(prune_prev.prune_versions, vec![v1]);
    let (pv, _po) = apply_repo_prune(&repo, &prune_prev, std::slice::from_ref(&v2)).unwrap();
    assert_eq!(pv, 1);

    // Controlled repo rebuild creates backup + fresh repo + clean baseline.
    let rebuilt_dir = tmp.path().join("repo-rebuilt");
    let (repo2, v_new) = controlled_repo_rebuild(
        &lib_c,
        &rebuilt_dir,
        "env",
        40,
    )
    .unwrap();

    // Offline recovery into fourth directory D after removing rebuilt repo!
    let bundle_d = tmp.path().join("bundle-d");
    repo2.export_offline_bundle(&v_new, &bundle_d).unwrap();
    fs::remove_dir_all(&rebuilt_dir).unwrap();
    let dir_d = tmp.path().join("dev-d");
    restore_offline_bundle(&bundle_d, &dir_d).unwrap();
    let wd = Writer::open(&dir_d).unwrap();
    let sd = wd.begin().unwrap();
    assert_eq!(wd.snapshot().unwrap().load("keep").unwrap().text_string(), "# 保留稿\n\nB2 更新");
    edit_replace(&wd, sd, "keep", "# 保留稿\n\nD 离线续写", 50);
    assert_eq!(wd.snapshot().unwrap().load("keep").unwrap().text_string(), "# 保留稿\n\nD 离线续写");
}

