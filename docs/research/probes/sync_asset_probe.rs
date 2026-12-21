//! Run against writer-store from an isolated Cargo project. See SYNC_DECISION.zh-CN.md.
//! Reports the observed behavior. Assertions enforce the control and the test setup,
//! not the presence of a bug. Everything lives inside a temporary directory.
use tempfile::tempdir;
use writer_core::{
    ByteOffset, EditTransaction, GroupId, Revision, Selection, SheetId, SheetSnapshot, TextEdit,
};
use writer_store::{
    drive::{MAX_BUNDLE_BYTES, VaultBundle},
    writer_queue::WriterStore,
};

const LEAD: &str = "第一段\n";
const SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><circle r="4" cx="5" cy="5"/></svg>"#;
fn edit(db: &WriterStore, id: &SheetId, rev: u64, end: usize, text: &str) {
    let tx = EditTransaction::simple_text(
        Revision(rev),
        TextEdit::replace(ByteOffset(LEAD.len()), ByteOffset(end), text),
        Selection::caret(ByteOffset(LEAD.len())),
        Selection::caret(ByteOffset(LEAD.len() + text.len())),
        false,
        "fixture",
    );
    db.commit_transaction(id.clone(), tx, 10 + rev as i64)
        .unwrap();
}
fn main() {
    for scenario in ["control", "split", "version"] {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        let store = WriterStore::open(root.join("a")).unwrap();
        let id = SheetId("note".into());
        store
            .create_sheet(
                SheetSnapshot::new(id.clone(), GroupId("inbox".into()), LEAD),
                1,
            )
            .unwrap();
        let input = root.join("dot.svg");
        std::fs::write(&input, SVG).unwrap();
        let sha = store
            .import_asset_for_sheet(&id, &input, "image/svg+xml", "image", 2)
            .unwrap()
            .0;
        let line = format!("![dot](asset://{sha}.svg)\n");
        edit(&store, &id, 0, LEAD.len(), &line);
        let mut check_id = id.clone();
        let mut history = None;
        if scenario == "split" {
            let (_, right, _) = store.split_sheet(&id, LEAD.len(), true, 12).unwrap();
            check_id = right.id;
        } else if scenario == "version" {
            history = Some(store.create_version(&id, "with image", 12).unwrap());
            edit(&store, &id, 1, LEAD.len() + line.len(), "");
        }
        assert!(store.assets().verify_blob(&sha).unwrap());
        let bundle = root.join("transfer.bundle");
        let m = VaultBundle::create(&store, &bundle, 20).unwrap();
        assert_eq!(m, VaultBundle::verify(&bundle, MAX_BUNDLE_BYTES).unwrap());
        let other = VaultBundle::restore(&bundle, root.join("b"), MAX_BUNDLE_BYTES).unwrap();
        let same_digest = m.digest == VaultBundle::logical_digest(&other).unwrap();
        assert!(same_digest);
        if let Some(version) = history {
            other.restore_version(&id, &version, 30).unwrap();
        }
        let uri = other
            .load_sheet(&check_id)
            .unwrap()
            .text_string()
            .contains(&line);
        assert!(uri);
        let restored_blob = other.assets().verify_blob(&sha).unwrap();
        let collected = store.gc_orphan_assets().unwrap();
        let original_blob = store.assets().verify_blob(&sha).unwrap();
        if scenario == "control" {
            assert!(restored_blob && original_blob && m.assets == 1);
        }
        println!(
            "{scenario}: assets={} same_digest={same_digest} restored_uri={uri} restored_blob={restored_blob} source_gc={collected} source_blob={original_blob}",
            m.assets
        );
    }
}
