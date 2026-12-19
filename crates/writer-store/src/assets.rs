use crate::schema::StoreError;
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use writer_core::AssetHash;

/// Content-addressed immutable binary asset store with atomic write-temp-fsync-rename
/// and lease protection against premature garbage collection during backup/export.
#[derive(Debug, Clone)]
pub struct AssetStore {
    root: PathBuf,
    read_only: bool,
    leases: Arc<Mutex<HashSet<String>>>,
}

impl AssetStore {
    pub fn new(root: impl AsRef<Path>) -> Result<Self, StoreError> {
        Self::for_vault(root, false)
    }

    pub(crate) fn for_vault(root: impl AsRef<Path>, read_only: bool) -> Result<Self, StoreError> {
        if !read_only {
            fs::create_dir_all(root.as_ref())?;
        }
        Ok(Self {
            read_only,
            root: root.as_ref().to_path_buf(),
            leases: Arc::new(Mutex::new(HashSet::new())),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn path_for(&self, sha256: &str) -> PathBuf {
        let prefix = &sha256[..2.min(sha256.len())];
        self.root.join(prefix).join(sha256)
    }

    /// Acquire a lease preventing GC from deleting any asset while backup/export runs.
    pub fn acquire_lease(&self, lease_id: impl Into<String>) -> LeaseGuard {
        let id = lease_id.into();
        self.leases.lock().unwrap().insert(id.clone());
        LeaseGuard {
            id,
            leases: self.leases.clone(),
        }
    }

    pub fn has_active_leases(&self) -> bool {
        !self.leases.lock().unwrap().is_empty()
    }

    /// Write immutable asset bytes safely: temp file -> sha256 -> sync_all -> atomic rename -> sync dir.
    pub fn write_blob(&self, data: &[u8]) -> Result<AssetHash, StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        let mut hasher = Sha256::new();
        hasher.update(data);
        let hex = format!("{:x}", hasher.finalize());

        let target = self.path_for(&hex);
        if target.exists() && self.verify_blob(&hex)? {
            return Ok(AssetHash(hex));
        }

        let parent = target.parent().expect("asset parent dir");
        fs::create_dir_all(parent)?;

        let tmp_name = format!(".tmp-{}-{}", hex, uuid::Uuid::new_v4());
        let tmp_path = parent.join(tmp_name);
        {
            let mut file = File::create(&tmp_path)?;
            file.write_all(data)?;
            file.sync_all()?;
        }

        fs::rename(&tmp_path, &target)?;
        if let Ok(dir_handle) = File::open(parent) {
            let _ = dir_handle.sync_all();
        }
        Ok(AssetHash(hex))
    }

    /// Persist asset metadata + reference inside an open SQLite transaction AFTER blob is durable.
    #[allow(clippy::too_many_arguments)]
    pub fn register_asset_ref(
        conn: &Connection,
        hash: &AssetHash,
        mime: &str,
        byte_len: usize,
        original_name: &str,
        owner_kind: &str,
        owner_id: &str,
        role: &str,
        now_secs: i64,
    ) -> Result<(), StoreError> {
        if crate::schema::has_newer_schema(conn)? {
            return Err(StoreError::ReadOnly);
        }
        conn.execute(
            "INSERT OR IGNORE INTO assets (sha256, mime, byte_len, original_name, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![hash.0, mime, byte_len as i64, original_name, now_secs],
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO asset_refs (sha256, owner_kind, owner_id, role)
             VALUES (?1, ?2, ?3, ?4)",
            params![hash.0, owner_kind, owner_id, role],
        )?;
        Ok(())
    }

    /// Drop sheet-scoped references whose content-addressed URI no longer
    /// appears in the saved source. This keeps deleting an embedded animation
    /// from a note from retaining its blob forever.
    pub fn reconcile_sheet_refs(
        conn: &Connection,
        sheet_id: &str,
        source: &str,
    ) -> Result<usize, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT sha256 FROM asset_refs
             WHERE owner_kind='sheet' AND owner_id=?1
               AND role IN ('dotlottie', 'image')",
        )?;
        let hashes = stmt
            .query_map([sheet_id], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut removed = 0usize;
        for hash in hashes {
            if !source.contains(&hash) {
                removed += conn.execute(
                    "DELETE FROM asset_refs WHERE owner_kind='sheet' AND owner_id=?1 AND sha256=?2",
                    params![sheet_id, hash],
                )?;
            }
        }
        Ok(removed)
    }

    /// Verify that a stored blob exists and matches its SHA-256 hash.
    pub fn verify_blob(&self, sha256: &str) -> Result<bool, StoreError> {
        let path = self.path_for(sha256);
        if !path.exists() {
            return Ok(false);
        }
        let data = fs::read(&path)?;
        let mut hasher = Sha256::new();
        hasher.update(&data);
        Ok(format!("{:x}", hasher.finalize()) == sha256)
    }

    /// Remove unreferenced orphan blobs when no leases are active.
    pub fn gc_orphans(&self, conn: &Connection) -> Result<usize, StoreError> {
        if self.read_only || crate::schema::has_newer_schema(conn)? {
            return Err(StoreError::ReadOnly);
        }
        if self.has_active_leases() {
            return Ok(0);
        }
        let mut stmt = conn.prepare("SELECT DISTINCT sha256 FROM asset_refs")?;
        let referenced: HashSet<String> = stmt
            .query_map([], |row| row.get(0))?
            .filter_map(Result::ok)
            .collect();

        let mut removed = 0usize;
        if let Ok(entries) = fs::read_dir(&self.root) {
            for prefix_dir in entries.flatten() {
                if !prefix_dir.path().is_dir() {
                    continue;
                }
                if let Ok(files) = fs::read_dir(prefix_dir.path()) {
                    for file in files.flatten() {
                        let name = file.file_name().to_string_lossy().to_string();
                        let is_preview_sidecar = name.len() > 64
                            && name.as_bytes().get(64) == Some(&b'.')
                            && referenced.contains(&name[..64])
                            && (name[64..].starts_with(".frame-")
                                || &name[64..] == ".poster.png"
                                || &name[64..] == ".preview.gif"
                                || &name[64..] == ".preview.thorvg");
                        if !name.starts_with(".tmp-")
                            && !referenced.contains(&name)
                            && !is_preview_sidecar
                        {
                            if fs::remove_file(file.path()).is_ok() {
                                removed += 1;
                            }
                        }
                    }
                    let _ = fs::remove_dir(prefix_dir.path());
                }
            }
        }
        // Metadata is disposable once no sheet reference remains. This keeps
        // repeated imports and later cleanup from leaving an ever-growing
        // `assets` table after the blob has been removed.
        conn.execute(
            "DELETE FROM assets WHERE sha256 NOT IN (SELECT DISTINCT sha256 FROM asset_refs)",
            [],
        )?;
        Ok(removed)
    }
}

pub struct LeaseGuard {
    id: String,
    leases: Arc<Mutex<HashSet<String>>>,
}

impl Drop for LeaseGuard {
    fn drop(&mut self) {
        if let Ok(mut set) = self.leases.lock() {
            set.remove(&self.id);
        }
    }
}
