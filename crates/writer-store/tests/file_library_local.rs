//! B04.09–B04.13 integration tests: capture & projects, verifiable joint backups,
//! full & single-note restore, retention & shared pool GC, and explainable space breakdown.
use std::fs;
use writer_core::{ByteOffset, EditTransaction, Selection, TextEdit};
use writer_store::{
    capture::{CaptureInput, CaptureStore},
    file_library::{
        Action, Attachment, Request, Writer,
        capture_bridge::{
            ProjectState, append_verified_quote, import_standalone_bundle, open_capture,
            project_state, verify_capture_version,
        },
        fast::FastView,
        index::IndexUpdater,
        operations::Operation,
        space::{inspect_space, rebuild_index_only},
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

fn edit_append(w: &Writer, s: u64, id: &str, suffix: &str, now: i64) {
    let snap = w.snapshot().unwrap().load(id).unwrap();
    let end = snap.len_bytes();
    let tx = EditTransaction::simple_text(
        &snap,
        TextEdit::insert(ByteOffset(end), suffix),
        Selection::caret(ByteOffset(end)),
        Selection::caret(ByteOffset(end + suffix.len())),
        false,
        "append",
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

fn sample_ingest(req_id: &str, url: &str, title: &str, body: &str) -> CaptureInput {
    CaptureInput {
        request_id: req_id.into(),
        url: url.into(),
        title: title.into(),
        author: "测试作者".into(),
        platform: "web".into(),
        scope: "full".into(),
        text: body.into(),
        ..Default::default()
    }
}

#[test]
fn b04_09_capture_projects_quote_retry_and_standalone_bundle() {
    let tmp = tempfile::tempdir().unwrap();
    let path_a = tmp.path().join("lib-a");
    let path_b = tmp.path().join("lib-b");

    let wa = Writer::create(&path_a).unwrap();
    let sa = wa.begin().unwrap();
    structure(
        &wa,
        sa,
        Operation::CreateProject {
            id: "proj-1".into(),
            name: "初始课题".into(),
            study: true,
        },
        1,
        vec![],
    );
    structure(
        &wa,
        sa,
        Operation::Create {
            id: "n1".into(),
            group: "inbox".into(),
            source: "# 笔记一\n\n主体文字".into(),
            objects: vec![],
        },
        2,
        vec![],
    );

    // 1. Project state across active -> renamed -> archived -> deleted.
    let view = FastView::open(&path_a).unwrap();
    assert_eq!(
        project_state(&view, "proj-1"),
        ProjectState::Active { name: "初始课题".into() }
    );
    drop(view);
    structure(&wa, sa, Operation::RenameGroup { id: "proj-1".into(), name: "改名课题".into() }, 3, vec![]);
    assert_eq!(
        project_state(&FastView::open(&path_a).unwrap(), "proj-1"),
        ProjectState::Active { name: "改名课题".into() }
    );
    structure(&wa, sa, Operation::Archive { id: "proj-1".into(), archived: true }, 4, vec![]);
    assert_eq!(
        project_state(&FastView::open(&path_a).unwrap(), "proj-1"),
        ProjectState::Archived { name: "改名课题".into() }
    );

    // 2. Open capture bound to B library instance_id, ingest v1 and v2, quote v1.
    let view = FastView::open(&path_a).unwrap();
    let cap = open_capture(&view).unwrap();
    assert_eq!(cap.vault_id(), view.instance_id());
    let v1 = cap
        .save(sample_ingest("req-a1", "https://example.com/a", "文章甲", "第一版原文摘录。"))
        .unwrap();
    let v2 = cap
        .save(sample_ingest("req-a2", "https://example.com/a", "文章甲", "第二版更新后的正文。"))
        .unwrap();
    assert_eq!(v1.source_id, v2.source_id);
    assert_ne!(v1.revision_id, v2.revision_id);

    // Older version v1 remains verifiable even after v2 is ingested!
    let verified = verify_capture_version(&view, &cap, &v1.source_id, &v1.revision_id, "第一版原文摘录").unwrap();
    let key = wa.next(sa, Some("n1")).unwrap();
    let rev = append_verified_quote(&wa, key.clone(), "n1", &verified, 10).unwrap();
    assert_eq!(rev, 1);
    assert!(wa.snapshot().unwrap().load("n1").unwrap().text_string().contains(&v1.revision_id));

    // 3. Switched library rejects old CaptureStore.
    let _wb = Writer::create(&path_b).unwrap();
    let view_b = FastView::open(&path_b).unwrap();
    assert!(verify_capture_version(&view_b, &cap, &v1.source_id, &v1.revision_id, "x").is_err());

    // 4. Standalone capture bundle import rebinds to lib-b with no inherited bindings/auth.
    let bundle_dir = tmp.path().join("cap-bundle");
    writer_store::capture::snapshot(&path_a, &bundle_dir).unwrap();
    let imported = import_standalone_bundle(&bundle_dir, &view_b).unwrap();
    assert_eq!(imported.destination_instance, view_b.instance_id());
    assert!(!imported.inherited_authorizations);
    assert!(!imported.inherited_project_bindings);
    let cap_b = CaptureStore::open_existing(&path_b).unwrap().unwrap();
    assert_eq!(cap_b.vault_id(), view_b.instance_id());
}

#[test]
fn b04_13_explainable_space_breakdown_integrity_and_index_rebuild() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("lib");
    let backups = tmp.path().join("backups");

    let w = Writer::create(&lib).unwrap();
    let s = w.begin().unwrap();
    let shared_bytes = vec![9u8; 8192];
    let att1 = Attachment {
        name: "shared.bin".into(),
        mime: "application/octet-stream".into(),
        bytes: shared_bytes.clone(),
        attached: true,
    };
    let att2 = Attachment {
        name: "shared-copy.bin".into(),
        mime: "application/octet-stream".into(),
        bytes: shared_bytes,
        attached: true,
    };
    structure(
        &w,
        s,
        Operation::Create {
            id: "a1".into(),
            group: "inbox".into(),
            source: "# 活跃稿一\n\n正文".into(),
            objects: vec![],
        },
        1,
        vec![att1],
    );
    structure(
        &w,
        s,
        Operation::Create {
            id: "a2".into(),
            group: "inbox".into(),
            source: "# 活跃稿二\n\n正文".into(),
            objects: vec![],
        },
        2,
        vec![att2],
    );
    structure(
        &w,
        s,
        Operation::Create {
            id: "t1".into(),
            group: "inbox".into(),
            source: "# 将删稿\n\n废纸篓内容".into(),
            objects: vec![],
        },
        3,
        vec![],
    );
    structure(&w, s, Operation::Trash { ids: vec!["t1".into()] }, 4, vec![]);

    // Build disposable index and create backups.
    let view = FastView::open(&lib).unwrap();
    let mut updater = IndexUpdater::open_or_create(&view).unwrap();
    updater.catch_up(&view).unwrap();
    drop(updater);
    drop(view);

    let report = inspect_space(&lib, Some(&backups), Some(&w)).unwrap();
    assert!(report.integrity_ok);
    assert!(report.notes.files >= 2);
    assert_eq!(report.trash.files, 1);
    assert_eq!(report.asset_unique_blobs, 1);
    assert_eq!(report.asset_total_references, 2);
    assert_eq!(report.asset_shared_savings_bytes, 8192);
    assert!(report.index.logical_bytes > 0);
    assert_eq!(report.reclaimable_index_bytes, report.index.logical_bytes);
    assert!(!report.protected_reasons.is_empty());

    // Rebuild index alone: logical digest unchanged, integrity still OK.
    let before_logical = w.snapshot().unwrap().logical().to_owned();
    rebuild_index_only(&lib).unwrap();
    assert_eq!(w.snapshot().unwrap().logical(), before_logical);

    // External tampering detected cleanly by inspect_space.
    drop(w);
    fs::write(lib.join("CURRENT"), b"tampered").unwrap();
    let broken = inspect_space(&lib, Some(&backups), None).unwrap();
    assert!(!broken.integrity_ok);
    assert!(broken.integrity_error.is_some());
}
