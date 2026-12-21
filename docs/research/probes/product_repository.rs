//! Synthetic fixtures only. Use the shipped split and assemble implementation unchanged.
#[allow(dead_code)]
#[path = "sync_probe.rs"]
mod workload;

use sha2::{Digest, Sha256};
use std::{fs, path::Path};
use workload::{T0, edit, next, note};
use writer_core::{GroupId, SheetId, SheetSnapshot};
use writer_store::{
    drive::{
        MAX_BUNDLE_BYTES, VaultBundle,
        repository::{self, object_name},
    },
    writer_queue::WriterStore,
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
fn hash(input: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(input))
}
fn size(dir: &Path) -> Result<u64> {
    let mut bytes = 0;
    for f in fs::read_dir(dir)? {
        bytes += f?.metadata()?.len();
    }
    Ok(bytes)
}
fn main() -> Result<()> {
    let repo_tmp = tempfile::tempdir()?;
    let repo = repo_tmp.path();
    let origin = tempfile::tempdir()?;
    let root = origin.path();
    let store = WriterStore::open(root.join("A"))?;
    for i in 0..100 {
        let body = note(i);
        assert_eq!(body.len(), 4096);
        store.create_sheet(
            SheetSnapshot::new(SheetId(format!("s{i}")), GroupId("inbox".into()), &body),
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
    fs::remove_file(path)?;
    let namespace = &hash("probe")[..16];
    println!("namespace={namespace} asset_sha={}", sha.0);
    let mut parents: Vec<String> = vec![];
    let mut commits = vec![];
    let (mut full, mut delta, mut first, mut sum_rows, mut sum_indices) = (0, 0, 0, 0, 0);
    for round in 0..=7 {
        if round > 0 {
            edit(&store, round - 1)?;
        }
        let src = root.join(format!("{round}.original"));
        let m = VaultBundle::create(&store, &src, T0 + round as i64)?;
        assert_eq!((m.assets, m.sheets), (1, 100));
        let start = size(repo)?;
        let (
            mut row_bytes,
            mut row_new,
            mut rows,
            mut asset_bytes,
            mut asset_new,
            mut assets,
            mut old,
        ) = (0, 0, 0, 0, 0, 0, 0u64);
        let raw = repository::split(&src, &m, namespace, &parents, |sha, data, is_row| {
            if is_row {
                rows += 1;
            } else {
                assets += 1;
            }
            let file = repo.join(object_name(namespace, sha));
            if !file.exists() {
                fs::write(&file, data).map_err(|e| e.to_string())?;
                if is_row {
                    row_new += 1;
                    row_bytes += data.len() as u64;
                } else {
                    asset_new += 1;
                    asset_bytes += data.len() as u64;
                }
            } else {
                old += data.len() as u64;
            }
            Ok(())
        })?
        .expect("nonempty v2 index");
        let links = parents.first().map_or("0", String::as_str);
        let name = format!(
            "01-{namespace}-02-{links}-{}-{}-{:x}-{:x}.bundle",
            m.digest,
            hash(&raw),
            m.created_at_secs,
            m.sheets
        );
        let id = hash(&name)[..32].to_string();
        fs::write(repo.join(&name), &raw)?;
        let index = raw.len() as u64;
        let total = size(repo)? - start;
        assert_eq!(total, index + row_bytes + asset_bytes);
        if round == 0 {
            first = total;
            assert_eq!(asset_new, 16);
        } else {
            assert_eq!(asset_new, 0);
            full += m.bytes;
            delta += total;
            sum_rows += row_bytes;
            sum_indices += index;
        }
        println!(
            "r={round} v1={} added={total} index={index} rows={row_new}/{rows} row_bytes={row_bytes} assets={asset_new}/{assets} asset_bytes={asset_bytes} reused_bytes={old}",
            m.bytes
        );
        commits.push((name, parents, m));
        parents = vec![id];
        fs::remove_file(src)?;
    }
    assert_eq!(size(repo)?, first + delta);
    println!(
        "updates_v1={full} updates_added={delta} updates_rows={sum_rows} updates_indices={sum_indices} repo_total={} files={} pct_less={:.5}",
        size(repo)?,
        fs::read_dir(repo)?.count(),
        100. * (1. - delta as f64 / full as f64)
    );
    drop(store);
    let original = origin.path().to_path_buf();
    origin.close()?;
    assert!(!original.exists());
    let mut exact = 0;
    for (round, (name, parents, m)) in commits.iter().enumerate() {
        let out = tempfile::tempdir()?;
        let dst = out.path().join("standalone.bundle");
        let raw = fs::read(repo.join(name))?;
        if round == 7 {
            for missing in [true, false] {
                let err = repository::assemble(&raw, namespace, parents, &dst, |b| {
                    let mut bytes = fs::read(repo.join(object_name(namespace, b.sha256)))
                        .map_err(|e| e.to_string())?;
                    if b.asset.is_some() {
                        if missing {
                            return Err("simulated missing object".into());
                        }
                        bytes[0] ^= 1;
                    }
                    Ok(bytes)
                });
                assert!(err.is_err() && !dst.exists());
            }
        }
        let assembled = repository::assemble(&raw, namespace, parents, &dst, |b| {
            fs::read(repo.join(object_name(namespace, b.sha256))).map_err(|e| e.to_string())
        })?;
        assert_eq!(assembled.digest, m.digest);
        assert_eq!(assembled.created_at_secs, m.created_at_secs);
        assert_eq!(VaultBundle::verify(&dst, MAX_BUNDLE_BYTES)?, assembled);
        if assembled.sha256 == m.sha256 && assembled.bytes == m.bytes {
            exact += 1;
        }
        let restored = VaultBundle::restore(&dst, out.path().join("B"), MAX_BUNDLE_BYTES)?;
        assert_eq!(VaultBundle::logical_digest(&restored)?, m.digest);
        assert_eq!(restored.verify_integrity()?, 1);
        assert!(restored.assets().verify_blob(&sha.0)?);
        assert_eq!(
            restored.load_sheet(&SheetId("s0".into()))?.rev.0,
            round as u64
        );
        println!("r={round} verified=true fresh_restore=true asset_ok=true");
    }
    println!(
        "standalone_verified=8/8 fresh_restores=8/8 original_sha_match={exact}/8 missing_and_corrupt_rejected=true source_removed_before_rebuild=true"
    );
    Ok(())
}
