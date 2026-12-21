//! Measure local backup growth when one vault repeatedly receives text-only edits.
#[allow(dead_code)]
#[path = "sync_probe.rs"]
mod workload;
use std::{fs, path::Path};
use workload::{T0, edit, next, note};
use writer_core::{GroupId, SheetId, SheetSnapshot};
use writer_store::{
    backup::BackupManager,
    drive::{MAX_BUNDLE_BYTES, VaultBundle},
    writer_queue::WriterStore,
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
fn size(dir: &Path) -> Result<u64> {
    let mut bytes = 0;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let meta = entry.metadata()?;
        if meta.is_dir() {
            bytes += size(&entry.path())?;
        } else if meta.is_file() {
            bytes += meta.len();
        }
    }
    Ok(bytes)
}
fn main() -> Result<()> {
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
    VaultBundle::create(&a, &initial, T0)?;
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
        let result = VaultBundle::apply(&b, &snapshot, &base, MAX_BUNDLE_BYTES)?;
        assert_eq!(m.digest, result.digest);
        assert_eq!(VaultBundle::logical_digest(&b)?, m.digest);
        assert!(b.assets().verify_blob(&sha.0)?);
        fs::remove_file(snapshot)?;
        println!(
            "received={} backup_growth={} bytes",
            round,
            size(&root)? - start
        );
    }
    let removed = backups.rotate_backups()?;
    let all = backups.list_backups()?;
    let mut attachment_bytes = 0;
    for m in &all {
        let verified = backups.verify_backup(&m.id)?;
        assert!(verified.manual_locked);
        attachment_bytes += size(&root.join(&m.id).join("assets"))?;
    }
    println!(
        "new_backups={} locked={} removed_by_rotation={} attachment_bytes={} backup_bytes_added={}",
        all.len() - before,
        all.iter().filter(|m| m.manual_locked).count(),
        removed,
        attachment_bytes,
        size(&root)? - start
    );
    Ok(())
}
