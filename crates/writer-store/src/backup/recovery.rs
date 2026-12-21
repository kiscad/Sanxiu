//! Explicit local recovery does not open the editor or upgrade a library.
//! Every installed file is independently verifiable even after interruption.
use super::{BackupManager, copy_blob, sync_dir};
use crate::assets::{AssetStore, recovery_keys, repair_in_transaction, validate_references};
use crate::schema::{self, StoreError};
use rusqlite::{Connection, OpenFlags};
use std::collections::HashSet;
use std::path::Path;

impl BackupManager {
    /// Recover just the target's missing or damaged files from a verified
    /// backup, including prior to a schema upgrade. Never replace the notes,
    /// their revisions or a healthy file. Preserve damaged originals locally.
    /// If more backups are needed, already recovered bytes remain available.
    pub fn recover_vault_assets(
        &self,
        backup_id: &str,
        root_dir: impl AsRef<Path>,
    ) -> Result<usize, StoreError> {
        let backup = self.verify_backup(backup_id)?;
        let root = root_dir.as_ref();
        let _lease = crate::vault_lock::acquire(root, false)?;
        let db = root.join("library.sqlite");
        let source = self.backup_root.join(&backup.id);
        if !db.symlink_metadata()?.is_file() || source.canonicalize()? == root.canonicalize()? {
            return Err(StoreError::IntegrityFailed(
                "invalid recovery destination".into(),
            ));
        }
        let conn = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        conn.execute_batch(
            "PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL;",
        )?;
        let tx = schema::write_transaction(&conn)?;
        if !matches!(
            schema::schema_version(&tx)?,
            Some(1 | schema::CURRENT_SCHEMA_VERSION)
        ) {
            return Err(StoreError::ReadOnly);
        }
        let needed = recovery_keys(&tx)?;
        let asset_dir = backup.assets_root(&source)?;
        let available: HashSet<_> = backup.assets.into_iter().collect();
        let assets = AssetStore::for_vault(root.join("assets"), true)?;
        let mut count = 0;
        let mut missing = 0;
        for hash in needed {
            if assets.verify_blob(&hash)? {
                continue;
            }
            if !available.contains(&hash) {
                missing += 1;
                continue;
            }
            let from = asset_dir.join(&hash[..2]).join(&hash);
            let staged = assets.stage(&hash)?;
            copy_blob(&from, staged.path(), &hash)?;
            assets.publish(staged, &hash)?;
            count += 1;
        }
        if count > 0 {
            sync_dir(assets.root())?;
            sync_dir(root)?;
        }
        if missing > 0 {
            return Err(StoreError::IntegrityFailed(format!(
                "recovered {count} files, {missing} still missing from this backup"
            )));
        }
        repair_in_transaction(&tx, &assets)?;
        validate_references(&tx)?;
        assets.verify_files(&tx)?;
        tx.commit()?;
        Ok(count)
    }
}
