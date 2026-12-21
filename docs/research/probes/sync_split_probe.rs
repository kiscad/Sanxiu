//! Size/round-trip experiment with *trusted* temporary fixtures only.
//! No network or protocol implementation. Run as described in SYNC_DECISION.zh-CN.md.
#[allow(dead_code)]
#[path = "sync_probe.rs"]
mod workload;

use sha2::{Digest, Sha256};
use std::{fs, path::Path};
use workload::{T0, edit, next, note};
use writer_core::{GroupId, SheetId, SheetSnapshot};
use writer_store::{
    drive::{MAX_BUNDLE_BYTES, VaultBundle},
    writer_queue::WriterStore,
};

fn hash(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}
fn length(bytes: &[u8]) -> usize {
    u64::from_le_bytes(bytes.try_into().unwrap()) as usize
}
// This recipe keeps the entire compressed v1 row stream, sizes and checksum.
// Each blob body is replaced by its raw 32-byte content ID. This small test
// uses one attachment, loaded in memory. Input can only come from create().
fn split(v1: &[u8]) -> (Vec<u8>, &[u8]) {
    assert_eq!(&v1[..13], b"SANXIU-VAULT\x01");
    let off = 37 + length(&v1[21..29]);
    let n = length(&v1[off..off + 8]);
    let blob = &v1[off + 8..off + 8 + n];
    assert_eq!(off + 8 + n + 32, v1.len());
    let recipe = [&v1[..off + 8], &hash(blob), &v1[off + 8 + n..]].concat();
    (recipe, blob)
}

fn join(recipe: &[u8], object: &Path) -> Option<Vec<u8>> {
    let blob = fs::read(object).ok()?;
    let off = 37 + length(&recipe[21..29]);
    if blob.len() != length(&recipe[off..off + 8]) || hash(&blob) != recipe[off + 8..off + 40] {
        return None;
    }
    Some([&recipe[..off + 8], &blob, &recipe[off + 40..]].concat())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let store = WriterStore::open(root.join("A"))?;
    for i in 0..100 {
        store.create_sheet(
            SheetSnapshot::new(SheetId(format!("s{i}")), GroupId("inbox".into()), &note(i)),
            T0,
        )?;
    }
    let path = root.join("0.bin");
    let mut seed = 0x123456789abcdef;
    let mut bytes = vec![0; 64 * 1024 * 1024];
    for chunk in bytes.chunks_exact_mut(8) {
        chunk.copy_from_slice(&next(&mut seed).to_le_bytes());
    }
    fs::write(&path, &bytes)?;
    drop(bytes);
    let sha = store.import_asset_for_sheet(
        &SheetId("s1".into()),
        &path,
        "application/octet-stream",
        "attachment",
        T0,
    )?;
    let object = root.join(&sha.0);
    let (mut full, mut delta) = (0, 0);
    for round in 0..=7 {
        if round > 0 {
            edit(&store, round - 1)?;
        }
        let src = root.join(format!("{round}.original"));
        let m = VaultBundle::create(&store, &src, T0 + round as i64)?;
        let original = fs::read(&src)?;
        let (recipe, blob) = split(&original);
        if round == 0 {
            assert!(join(&recipe, &object).is_none());
            let mut wrong = blob.to_vec();
            wrong[0] ^= 1;
            fs::write(&object, wrong)?;
            assert!(join(&recipe, &object).is_none());
            fs::write(&object, blob)?;
            println!(
                "first full={} separate={} missing_and_corrupt_rejected=true",
                original.len(),
                recipe.len() + blob.len()
            );
        } else {
            full += original.len();
            delta += recipe.len();
        }
        let rebuilt = join(&recipe, &object).unwrap();
        assert_eq!(rebuilt.as_slice(), original.as_slice());
        let dst = root.join(format!("{round}.rebuilt"));
        fs::write(&dst, rebuilt)?;
        assert_eq!(VaultBundle::verify(&dst, MAX_BUNDLE_BYTES)?, m);
        if round == 7 {
            let b = VaultBundle::restore(&dst, root.join("B"), MAX_BUNDLE_BYTES)?;
            assert_eq!(VaultBundle::logical_digest(&b)?, m.digest);
            assert!(b.assets().verify_blob(&sha.0)?);
        }
        fs::remove_file(src)?;
        fs::remove_file(dst)?;
    }
    println!("7 updates full={full} separate={delta} byte_identical=8/8 final_restore=true");
    Ok(())
}
