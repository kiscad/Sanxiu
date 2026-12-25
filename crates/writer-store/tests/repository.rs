//! Exercise actual reader/writer boundaries with portable, synthetic data.
use std::{collections::HashMap, fs};
use writer_core::{
    ByteOffset, EditTransaction, GroupId, Selection, SheetId, SheetSnapshot, TextEdit,
};
use writer_store::{
    drive::{
        MAX_BUNDLE_BYTES, VaultBundle,
        repository::{self, assemble, split},
    },
    writer_queue::WriterStore,
};
const NS: &str = "deadbeefcafefeed";

#[test]
fn opening_a_sync_repository_cannot_turn_it_into_an_empty_vault() {
    let root = tempfile::tempdir().unwrap();
    for file in [
        format!(
            "01-{NS}-02-0-{}-{}-1-1.bundle",
            "a".repeat(64),
            "b".repeat(64)
        ),
        repository::object_name(NS, &"c".repeat(64)),
        format!("04-{NS}-{}.bundle", "d".repeat(64)),
    ] {
        let record = root.path().join(&file);
        fs::write(&record, b"record").unwrap();
        assert!(WriterStore::open_exclusive(root.path()).is_err());
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
        assert_eq!(fs::read(&record).unwrap(), b"record");
        fs::remove_file(record).unwrap();
    }
    fs::write(root.path().join("export.bundle"), b"standalone").unwrap();
    WriterStore::open(root.path()).unwrap();
}

fn note(store: &WriterStore, id: &str, source: &str) {
    store
        .create_sheet(
            SheetSnapshot::new(SheetId(id.into()), GroupId("inbox".into()), source),
            100,
        )
        .unwrap();
}

#[test]
fn large_text_edits_reuse_unaffected_blocks_and_restore_to_an_empty_vault() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let store = WriterStore::open(root.join("source")).unwrap();
    // Non-repeating text spanning many content-defined boundaries, with a
    // leading note whose length changes between the two snapshots.
    note(&store, "a", "first");
    let mut seed = 123u64;
    for i in 0..48 {
        let body: String = (0..48 * 1024)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                (b'a' + (seed % 26) as u8) as char
            })
            .collect();
        note(&store, &format!("b{i:02}"), &body);
    }
    let mut objects = HashMap::new();
    let first = root.join("first");
    let meta = VaultBundle::create(&store, &first, 1000).unwrap();
    split(&first, &meta, NS, &[], |id, bytes, is_row| {
        assert!(is_row);
        objects.insert(id.to_owned(), bytes.to_vec());
        Ok(())
    })
    .unwrap()
    .unwrap();
    assert!(objects.len() >= 5);
    let tx = EditTransaction::simple_text(
        &store.load_sheet(&SheetId("a".into())).unwrap(),
        TextEdit::insert(ByteOffset(0), "a longer prefix "),
        Selection::caret(ByteOffset(0)),
        Selection::caret(ByteOffset(16)),
        false,
        "edit",
    );
    store
        .commit_transaction(SheetId("a".into()), tx, 102)
        .unwrap();
    let second = root.join("second");
    let meta = VaultBundle::create(&store, &second, 1001).unwrap();
    let parents = ["c".repeat(32)];
    let (mut saved, mut added) = (0, 0);
    let raw = split(&second, &meta, NS, &parents, |id, data, _| {
        if objects.insert(id.to_owned(), data.to_vec()).is_some() {
            saved += data.len();
        } else {
            added += data.len();
        }
        Ok(())
    })
    .unwrap()
    .unwrap();
    assert!(saved > added && added > 0, "reused {saved}, new {added}");
    drop(store);
    let output = root.join("reconstructed");
    let assembled = assemble(&raw, NS, &parents, &output, |b| {
        Ok(objects[b.sha256].clone())
    })
    .unwrap();
    assert_eq!(assembled.digest, meta.digest);
    let restored = VaultBundle::restore(&output, root.join("fresh"), MAX_BUNDLE_BYTES).unwrap();
    assert_eq!(VaultBundle::logical_digest(&restored).unwrap(), meta.digest);
    assert_eq!(
        restored
            .load_sheet(&SheetId("a".into()))
            .unwrap()
            .text_string(),
        "a longer prefix first"
    );
}

#[test]
fn untrusted_index_metadata_and_damaged_blocks_never_leave_an_output() {
    use serde_json::{Value, json};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let store = WriterStore::open(root.join("vault")).unwrap();
    note(&store, "a", "body");
    let asset = root.join("blob");
    fs::write(&asset, b"unchanged bytes").unwrap();
    store
        .import_asset_for_sheet(
            &SheetId("a".into()),
            asset,
            "application/octet-stream",
            "attachment",
            100,
        )
        .unwrap();
    let first = root.join("first");
    let meta = VaultBundle::create(&store, &first, 101).unwrap();
    let mut objects = HashMap::new();
    let raw = split(&first, &meta, NS, &[], |id, data, _| {
        objects.insert(id.to_owned(), data.to_vec());
        Ok(())
    })
    .unwrap()
    .unwrap();
    let out = root.join("destination");
    let clean: Value = serde_json::from_slice(&raw).unwrap();
    for (key, value) in [
        ("/format", json!(99)),
        ("/namespace", json!("0123456789abcdef")),
        ("/parents", json!(["a".repeat(32)])),
        ("/rows/0/sha256", json!("../data")),
        ("/rows/0/expanded", json!(u32::MAX)),
        ("/rows/0/bytes", json!(0)),
        ("/assets/0/sha256", json!("../../asset")),
        ("/assets/0/blocks/0", json!("a".repeat(63))),
        ("/assets/0/bytes", json!(u64::MAX)),
        ("/assets/0/blocks", json!([])),
    ] {
        let mut changed = clean.clone();
        *changed.pointer_mut(key).unwrap() = value;
        assert!(
            assemble(
                &serde_json::to_vec(&changed).unwrap(),
                NS,
                &[],
                &out,
                |_| panic!("invalid index caused an object request for {key}")
            )
            .is_err()
        );
        assert!(!out.exists());
    }
    for corrupt_asset in [false, true] {
        assert!(
            assemble(&raw, NS, &[], &out, |b| {
                let mut bytes = objects[b.sha256].clone();
                if b.asset.is_some() == corrupt_asset {
                    bytes[0] ^= 1;
                }
                Ok(bytes)
            })
            .is_err()
        );
        assert!(!out.exists());
    }
    assert!(
        assemble(
            &vec![0; repository::MAX_INDEX as usize + 1],
            NS,
            &[],
            &out,
            |_| panic!()
        )
        .is_err()
    );
    fs::write(&out, b"do not overwrite").unwrap();
    assert!(assemble(&raw, NS, &[], &out, |b| Ok(objects[b.sha256].clone())).is_err());
    assert_eq!(fs::read(&out).unwrap(), b"do not overwrite");
    let mut swapped = fs::read(&first).unwrap();
    let index = swapped.len() - 33;
    swapped[index] ^= 1;
    fs::write(&first, &swapped).unwrap();
    assert!(split(&first, &meta, NS, &[], |_, _, _| Ok(())).is_err());
}
