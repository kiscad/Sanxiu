use super::*;

#[test]
fn required_space_is_summed_only_on_the_same_volume() {
    let areas = [
        (Area::Temp, Path::new("temp"), 100),
        (Area::Vault, Path::new("vault"), 110),
        (Area::Backup, Path::new("backup"), 90),
    ];
    let combined = check_volumes(&areas, |_| Ok((0, MARGIN + 299)))
        .unwrap_err()
        .to_string();
    for name in ["临时文件", "文库", "备份"] {
        assert!(combined.contains(name));
    }
    check_volumes(&areas, |_| Ok((0, MARGIN + 300))).unwrap();
    check_volumes(&areas, |path| {
        Ok((u64::from(path == Path::new("vault")), MARGIN + 190))
    })
    .unwrap();
    for (area, path, bytes) in areas {
        let failure = check_volumes(&areas, |p| {
            if p == path {
                Ok((1, MARGIN + bytes - 1))
            } else {
                Ok((2, u64::MAX))
            }
        });
        assert!(failure.unwrap_err().to_string().contains(area.name()));
    }
}

use crate::{
    backup::{BackupManager, BackupPolicy},
    drive::{MAX_BUNDLE_BYTES, VaultBundle},
    writer_queue::WriterStore,
};
use std::process::Command;
use writer_core::{GroupId, SheetId, SheetSnapshot};

fn fixture(root: &Path, name: &str) -> WriterStore {
    let store = WriterStore::open(root.join(name)).unwrap();
    let id = SheetId("same-id".into());
    store
        .create_sheet(
            SheetSnapshot::new(id.clone(), GroupId("inbox".into()), name),
            1,
        )
        .unwrap();
    let asset = root.join("payload");
    fs::write(&asset, name).unwrap();
    store
        .import_asset_for_sheet(&id, &asset, "application/octet-stream", "attachment", 2)
        .unwrap();
    store
}

fn cleanup(mgr: &BackupManager) -> Result<(), StoreError> {
    let preview = mgr.preview_cleanup(BackupPolicy {
        max_auto_bytes: 0,
        recent_sync: 0,
    })?;
    mgr.apply_cleanup(&preview)?;
    Ok(())
}

#[test]
fn interrupt_child() {
    let Some(dir) = std::env::var_os("SANXIU_UNIT_TEST_FIXTURE") else {
        return;
    };
    let root = Path::new(&dir);
    let store = WriterStore::open(root.join("old")).unwrap();
    let before = VaultBundle::logical_digest(&store).unwrap();
    let phase = std::env::var("SANXIU_UNIT_TEST_WRITE_FAILURE").unwrap();
    let error = match phase.as_str() {
        "pack" => VaultBundle::create(&store, root.join("output"), 10).map(|_| ()),
        "cleanup" => cleanup(&BackupManager::new(root.join("old/backups")).unwrap()),
        _ => {
            VaultBundle::apply(&store, root.join("incoming"), &before, MAX_BUNDLE_BYTES).map(|_| ())
        }
    }
    .unwrap_err();
    assert!(
        matches!(error,StoreError::Io(ref e) if e.kind()==io::ErrorKind::StorageFull),
        "{error}"
    );
}

#[test]
fn every_interruption_reopens_a_complete_old_or_new_vault_and_can_retry() {
    for phase in [
        "pack",
        "unpack",
        "backup",
        "replace",
        "committed",
        "cleanup",
    ] {
        for crash in [false, true] {
            if phase == "committed" && !crash {
                continue;
            }
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let old = fixture(root, "old");
            let old_digest = VaultBundle::logical_digest(&old).unwrap();
            let next = fixture(root, "new");
            let incoming = root.join("incoming");
            let new_digest = VaultBundle::create(&next, &incoming, 10).unwrap().digest;
            let mgr = BackupManager::new(root.join("old/backups")).unwrap();
            let locked = mgr.create_backup(&old, 1, true).unwrap();
            if phase == "cleanup" {
                mgr.create_backup(&old, 3600, false).unwrap();
                mgr.create_backup(&old, 7200, false).unwrap();
            }
            drop((old, next));
            let mut child = Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", "space::tests::interrupt_child"])
                .env("SANXIU_UNIT_TEST_WRITE_FAILURE", phase)
                .env("SANXIU_UNIT_TEST_FIXTURE", root)
                .env("TMPDIR", root);
            if crash {
                child.env("SANXIU_UNIT_TEST_CRASH", "1");
            }
            let output = child.output().unwrap();
            assert_eq!(
                output.status.code(),
                Some(if crash { 87 } else { 0 }),
                "{phase} crash={crash} · {} {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            let current = WriterStore::open(root.join("old")).unwrap();
            assert_eq!(current.verify_integrity().unwrap(), 1);
            assert_eq!(
                VaultBundle::logical_digest(&current).unwrap(),
                if phase == "committed" {
                    &new_digest
                } else {
                    &old_digest
                }
                .as_str()
            );
            mgr.verify_backup(&locked.id).unwrap();
            let backups = mgr.list_backups().unwrap();
            for m in &backups {
                mgr.verify_backup(&m.id).unwrap();
            }
            match phase {
                "cleanup" => {
                    cleanup(&mgr).unwrap();
                    cleanup(&mgr).unwrap();
                    assert_eq!(mgr.list_backups().unwrap().len(), 2);
                }
                "pack" => {
                    assert!(!root.join("output").exists());
                    VaultBundle::create(&current, root.join("output"), 10).unwrap();
                    assert_eq!(
                        VaultBundle::verify(root.join("output"), MAX_BUNDLE_BYTES)
                            .unwrap()
                            .digest,
                        old_digest
                    );
                }
                "committed" => assert_eq!(backups.len(), 2),
                _ => {
                    assert_eq!(backups.len(), if phase == "replace" { 2 } else { 1 });
                    VaultBundle::apply(&current, &incoming, &old_digest, MAX_BUNDLE_BYTES).unwrap();
                    assert_eq!(VaultBundle::logical_digest(&current).unwrap(), new_digest);
                    assert_eq!(current.verify_integrity().unwrap(), 1);
                }
            }
        }
    }
}
