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

impl BackupManager {
    /// Repair one registered, still-referenced content hash in the open
    /// vault. Never roll back any note or overwrite a healthy attachment.
    /// Return the backup ID actually used, or None for a healthy target.
    pub fn recover_attachment(
        &self,
        store: &crate::writer_queue::WriterStore,
        hash: &str,
    ) -> Result<Option<String>, StoreError> {
        if self.read_only || store.is_read_only() {
            return Err(StoreError::ReadOnly);
        }
        if !crate::assets::valid_hash(hash) {
            return Err(StoreError::IntegrityFailed(
                "invalid attachment hash".into(),
            ));
        }
        store.flush()?;
        let assets = store.assets();
        let _lease = assets.acquire_lease("repair one attachment");
        let db = Connection::open_with_flags(store.db_path(), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let tx = schema::write_transaction(&db)?;
        let expected: u64 = tx.query_row(
            "SELECT byte_len FROM assets a WHERE a.sha256=?1
            AND EXISTS(SELECT 1 FROM asset_refs r WHERE r.sha256=a.sha256)",
            [hash],
            |r| r.get(0),
        )?;
        if assets.verify_blob(hash)? {
            return if assets.path_for(hash).metadata()?.len() == expected {
                Ok(None)
            } else {
                Err(StoreError::IntegrityFailed(
                    "incorrect attachment size in vault metadata".into(),
                ))
            };
        }
        let _catalog = self.lock_catalog()?;
        for listed in self.list_backups()?.into_iter().rev() {
            if !listed.assets.iter().any(|h| h == hash) {
                continue;
            }
            let Ok(backup) = self.verify_backup(&listed.id) else {
                continue;
            };
            let source = backup
                .assets_root(&self.backup_root.join(&backup.id))?
                .join(&hash[..2])
                .join(hash);
            if source.metadata()?.len() != expected {
                continue;
            }
            crate::space::require(&[(crate::space::Area::Vault, assets.root(), expected)])?;
            let staged = assets.stage(hash)?;
            copy_blob(&source, staged.path(), hash)?;
            assets.publish(staged, hash)?;
            if !assets.verify_blob(hash)? {
                return Err(StoreError::IntegrityFailed(
                    "attachment verification failed after restore".into(),
                ));
            }
            tx.commit()?;
            return Ok(Some(backup.id));
        }
        Err(StoreError::NotFound(
            "No valid backup contains this file · 没有包含此文件的可用备份".into(),
        ))
    }
}
