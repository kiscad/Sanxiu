//! Measure local backup growth when one vault repeatedly receives text-only edits.
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, fs, os::unix::fs::MetadataExt, path::Path};
use writer_core::{ByteOffset, EditTransaction, Selection, TextEdit, TransactionId};
use writer_core::{GroupId, SheetId, SheetSnapshot};
use writer_store::schema::StoreError;
use writer_store::{
    backup::{BackupAssets, BackupManager, BackupSource},
    drive::{BundleManifest, MAX_BUNDLE_BYTES, VaultBundle, repository},
    writer_queue::WriterStore,
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const T0: i64 = 1_700_000_000;
const KIB: usize = 1024;
// Deterministic bytes, independent of the random local vault and backup IDs.
pub fn next(seed: &mut u64) -> u64 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    *seed
}

pub fn note(i: u64) -> String {
    let mut seed = i + 1;
    let mut text = format!("甲地，第 {i} 篇\n");
    while text.len() + 100 <= 4 * KIB {
        text.push_str(&format!(
            "河岸的柳树刚刚发芽。今天的观测记录为 {:016x}。\n",
            next(&mut seed)
        ));
    }
    text.push_str(&".".repeat(4 * KIB - text.len()));
    text
}

pub fn edit(store: &WriterStore, rev: u64) -> std::result::Result<(), StoreError> {
    let letter = if rev.is_multiple_of(2) { "乙" } else { "甲" };
    let mut tx = EditTransaction::simple_text(
        &store.load_sheet(&SheetId("s0".into()))?,
        TextEdit::replace(ByteOffset(0), ByteOffset(3), letter),
        Selection::caret(ByteOffset(0)),
        Selection::caret(ByteOffset(3)),
        false,
        "replace",
    );
    let mut seed = rev + 1;
    tx.id = TransactionId(uuid::Uuid::from_u64_pair(next(&mut seed), next(&mut seed)).to_string());
    let receipt = store.commit_transaction(SheetId("s0".into()), tx, T0 + rev as i64 + 1)?;
    assert_eq!(receipt.rev.0, rev + 1);
    Ok(())
}

// Account separately for the logical lengths and the blocks reported by the filesystem.
fn size(dir: &Path) -> Result<(u64, u64)> {
    let (mut bytes, mut disk) = (0, dir.metadata()?.blocks() * 512);
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let m = entry.metadata()?;
        let (b, d) = if m.is_dir() {
            size(&entry.path())?
        } else {
            (m.len(), m.blocks() * 512)
        };
        bytes += b;
        disk += d;
    }
    Ok((bytes, disk))
}

#[derive(Default)]
struct Remote {
    parents: Vec<String>,
    seen: BTreeSet<String>,
    new_bytes: u64,
}

impl Remote {
    fn record(&mut self, path: &Path, m: &BundleManifest) -> Result<()> {
        let index = repository::split(
            path,
            m,
            "0123456789abcdef",
            &self.parents,
            |sha, data, rows| {
                if self.seen.insert(sha.to_owned()) && !self.parents.is_empty() {
                    assert!(rows, "unchanged attachment transferred again");
                    self.new_bytes += data.len() as u64;
                }
                Ok(())
            },
        )?
        .unwrap();
        if !self.parents.is_empty() {
            self.new_bytes += index.len() as u64;
        }
        self.parents = vec![format!("{:x}", Sha256::digest(index))[..32].to_owned()];
        Ok(())
    }
}

#[test]
#[ignore = "64 MiB asset, seven receives, seven full restores"]
fn seven_receives_reuse_one_independent_object_and_restore_offline() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    let a = WriterStore::open(dir.join("a"))?;
    for i in 0..100 {
        a.create_sheet(
            SheetSnapshot::new(SheetId(format!("s{i}")), GroupId("inbox".into()), &note(i)),
            T0,
        )?;
    }
    let mut seed = 0x123456789abcdef;
    let mut data = vec![0; 64 * 1024 * 1024];
    for chunk in data.as_chunks_mut::<8>().0 {
        *chunk = next(&mut seed).to_le_bytes();
    }
    let path = dir.join("payload");
    fs::write(&path, &data)?;
    drop(data);
    let sha = a.import_asset_for_sheet(
        &SheetId("s1".into()),
        &path,
        "application/octet-stream",
        "attachment",
        T0,
    )?;
    let initial = dir.join("base.bundle");
    let mut remote = Remote::default();
    remote.record(&initial, &VaultBundle::create(&a, &initial, T0)?)?;
    let mut expected = BTreeSet::new();
    let b = VaultBundle::restore(&initial, dir.join("b"), MAX_BUNDLE_BYTES)?;
    let root = dir.join("b/backups");
    let backups = BackupManager::new(&root)?;
    let start = size(&root)?;
    let before = backups.list_backups()?.len();
    for round in 1..=7 {
        edit(&a, round - 1)?;
        let snapshot = dir.join(format!("{round}.bundle"));
        let m = VaultBundle::create(&a, &snapshot, T0 + round as i64)?;
        let base = VaultBundle::logical_digest(&b)?;
        remote.record(&snapshot, &m)?;
        assert!(expected.insert(base.clone()));
        let result = VaultBundle::apply(&b, &snapshot, &base, MAX_BUNDLE_BYTES)?;
        assert_eq!(m.digest, result.digest);
        assert_eq!(VaultBundle::logical_digest(&b)?, m.digest);
        assert!(b.assets().verify_blob(&sha.0)?);
        fs::remove_file(snapshot)?;
    }
    let all = backups.list_backups()?;
    assert_eq!(all.len() - before, 7);
    let object = root.join("objects-v1").join(&sha.0[..2]).join(&sha.0);
    assert_eq!(object.metadata()?.len(), 64 << 20);
    assert_eq!(object.metadata()?.nlink(), 1);
    assert_eq!(size(&root.join("objects-v1"))?.0, 64 << 20);
    assert!(size(&root)?.0 < 80 << 20);
    let end = size(&root)?;
    println!(
        "backup_growth={} backup_allocated_growth={} shared_bytes={} v2_delta={}",
        end.0 - start.0,
        end.1 - start.1,
        object.metadata()?.len(),
        remote.new_bytes
    );
    let offline = tempfile::tempdir()?;
    let archive = offline.path().join("archive");
    fs::rename(&root, &archive)?;
    drop((a, b, remote));
    tmp.close()?;
    let backups = BackupManager::new(&archive)?;
    for m in &all {
        assert_eq!(m.source, BackupSource::Sync);
        assert_eq!(m.layout, BackupAssets::SharedV1);
        assert!(!m.is_protected());
        let target = offline.path().join("restored");
        let restored = backups.restore_full_library(&m.id, &target)?;
        assert!(expected.remove(&VaultBundle::logical_digest(&restored)?));
        assert_eq!(restored.verify_integrity()?, 1);
        assert!(restored.assets().verify_blob(&sha.0)?);
        drop(restored);
        fs::remove_dir_all(target)?;
    }
    assert!(expected.is_empty());
    println!("restored={}", all.len());
    let policy = writer_store::backup::BackupPolicy {
        max_auto_bytes: 0,
        recent_sync: 0,
    };
    let plan = backups.preview_cleanup(policy)?;
    assert_eq!(plan.remove.len(), 6);
    let before = size(&archive)?;
    assert_eq!(backups.apply_cleanup(&plan)?, 6);
    let after = size(&archive)?;
    println!(
        "reclaimed={} allocated_reclaimed={}",
        before.0 - after.0,
        before.1 - after.1
    );
    assert_eq!(plan.reclaim_bytes, before.0 - after.0);
    assert_eq!(backups.list_backups()?.len(), 1);
    backups.verify_backup(&all.last().unwrap().id)?;
    Ok(())
}
