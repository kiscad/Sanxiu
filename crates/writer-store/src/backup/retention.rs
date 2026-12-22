//! A cleanup preview is valid for one exact inventory. Rebuild the plan
//! under the publication lock before retiring any snapshot.
use super::*;
use crate::vault_lock::Lease;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackupPolicy {
    /// Ongoing cost of automatic points, including the objects only they need.
    /// Protected copies, the last recovery point and the cache are never evicted for this limit.
    pub max_auto_bytes: u64,
    pub recent_sync: usize,
}
impl Default for BackupPolicy {
    fn default() -> Self {
        Self {
            max_auto_bytes: 2 << 30,
            recent_sync: 8,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BackupPreview {
    pub policy: BackupPolicy,
    /// Directory bytes by source, excluding the shared object pool.
    pub by_source: BTreeMap<BackupSource, u64>,
    pub shared_bytes: u64,
    pub cache_bytes: u64,
    pub reclaim_bytes: u64,
    pub kept_auto_bytes: u64,
    pub remove: Vec<BackupManifest>,
    /// An older client may have opened one of these as a writable vault.
    pub skipped: Vec<String>,
    inventory: Vec<BackupManifest>,
    objects: Vec<String>,
    retired: Vec<BackupManifest>,
}

impl BackupPreview {
    pub fn can_clean(&self) -> bool {
        !(self.remove.is_empty() && self.objects.is_empty() && self.retired.is_empty())
    }
}

fn invalid() -> StoreError {
    StoreError::IntegrityFailed(
        "backup inventory changed or incomplete, review again · 备份目录已变化或不完整，请重新检查"
            .into(),
    )
}

fn bytes(dir: &Path) -> Result<u64, StoreError> {
    let mut total = 0;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let meta = entry.path().symlink_metadata()?;
        if meta.is_dir() {
            total += bytes(&entry.path())?;
        } else if meta.is_file() {
            total += meta.len();
        } else {
            return Err(invalid());
        }
    }
    Ok(total)
}

fn cache_usage(root: &Path) -> Result<u64, StoreError> {
    let Some(parent) = root.parent() else {
        return Ok(0);
    };
    let path = parent.join(crate::profile::Profile::current().cache_name());
    if path.symlink_metadata().is_ok_and(|m| m.is_dir())
        && path
            .join("sanxiu-v2.cache")
            .symlink_metadata()
            .is_ok_and(|m| m.is_file())
    {
        return bytes(&path);
    }
    Ok(0)
}

type Sizes = BTreeMap<String, u64>;

fn inventory_objects(root: &Path) -> Result<Sizes, StoreError> {
    let mut out = Sizes::new();
    if !root.join(objects::OBJECTS).try_exists()? {
        return Ok(out);
    }
    let pool = objects::object_root(root, false)?;
    for prefix in fs::read_dir(pool)? {
        let prefix = prefix?;
        let name = prefix.file_name();
        let name = name.to_string_lossy();
        if name.len() != 2 || !name.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        if !prefix.file_type()?.is_dir() {
            return Err(invalid());
        }
        for entry in fs::read_dir(prefix.path())? {
            let entry = entry?;
            let sha = entry.file_name().to_string_lossy().into_owned();
            if !crate::assets::valid_hash(&sha) {
                continue;
            }
            if !entry.file_type()?.is_file() || !sha.starts_with(name.as_ref()) {
                return Err(invalid());
            }
            out.insert(sha, entry.metadata()?.len());
        }
    }
    Ok(out)
}

const TRASH: &str = ".retired-v1";
const MARKER: &str = ".sanxiu-backup-retired";
fn trash_dir(root: &Path, create: bool) -> Result<Option<PathBuf>, StoreError> {
    let trash = root.join(TRASH);
    if !trash.try_exists()? {
        if !create {
            return Ok(None);
        }
        let tmp = tempfile::Builder::new()
            .prefix(".retiring-")
            .tempdir_in(root)?;
        File::create_new(tmp.path().join(MARKER))?.sync_all()?;
        sync_dir(tmp.path())?;
        fs::rename(tmp.path(), &trash)?;
        let _ = tmp.keep();
        sync_dir(root)?;
    }
    if !trash.symlink_metadata()?.is_dir() || !trash.join(MARKER).symlink_metadata()?.is_file() {
        return Err(invalid());
    }
    Ok(Some(trash))
}

fn referenced(m: &BackupManifest) -> &[String] {
    if m.layout == BackupAssets::SharedV1 {
        &m.assets
    } else {
        &[]
    }
}

/// Old clients allowed editing a snapshot in place. A catalog lock does
/// not exclude a writer inside the directory. Require both locks and the
/// exact files our automatic snapshot writer creates, even on crash retry.
fn retirement_candidate(dir: &Path) -> Result<Option<(Lease, BackupManifest)>, StoreError> {
    if !dir.symlink_metadata()?.is_dir() {
        return Err(invalid());
    }
    let lease = match Lease::lock(File::open(dir)?) {
        Err(StoreError::VaultBusy) => return Ok(None),
        other => other?,
    };
    if !lease.matches(dir)? {
        return Err(invalid());
    }
    let mut has_assets = false;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        match entry.file_name().to_str() {
            Some("manifest.json" | "library.sqlite") if ty.is_file() => {}
            // Read-only SQLite verification can leave the shared-memory
            // index and an empty WAL. A nonempty WAL may hold user edits.
            Some("library.sqlite-shm") if ty.is_file() => {}
            Some("library.sqlite-wal") if ty.is_file() && entry.metadata()?.len() == 0 => {}
            Some("assets") if ty.is_dir() && fs::read_dir(entry.path())?.next().is_none() => {
                has_assets = true;
            }
            _ => return Ok(None),
        }
    }
    let db = dir.join("library.sqlite");
    if !db.try_exists()? {
        return Ok(None);
    }
    let Ok(m) = read_manifest(dir) else {
        return Ok(None);
    };
    // An unprotected snapshot with attachments always uses the shared pool.
    if m.is_protected()
        || dir.file_name().and_then(|s| s.to_str()) != Some(&m.id)
        || has_assets != (m.layout == BackupAssets::Embedded)
        || (has_assets && !m.assets.is_empty())
        || sha256_file(&db)? != m.db_sha256
    {
        return Ok(None);
    }
    Ok(Some((lease, m)))
}

fn lock_retirement(dir: &Path, expected: &BackupManifest) -> Result<Lease, StoreError> {
    let (lease, current) = retirement_candidate(dir)?.ok_or_else(invalid)?;
    if current != *expected {
        return Err(invalid());
    }
    Ok(lease)
}

/// Delete only the known snapshot files relative to the locked directory.
/// Even if a file appears after validation, it cannot be swept up recursively.
fn remove_retired(dir: &Path, lease: Lease) -> Result<(), StoreError> {
    use rustix::fs::{AtFlags, unlinkat};
    if !lease.matches(dir)? {
        return Err(invalid());
    }
    let fd = lease.directory();
    for (name, flags) in [
        ("assets", AtFlags::REMOVEDIR),
        ("library.sqlite-shm", AtFlags::empty()),
        ("library.sqlite-wal", AtFlags::empty()),
    ] {
        match unlinkat(fd, name, flags) {
            Ok(()) | Err(rustix::io::Errno::NOENT) => {}
            Err(e) => return Err(std::io::Error::from(e).into()),
        }
    }
    for name in ["library.sqlite", "manifest.json"] {
        unlinkat(fd, name, AtFlags::empty()).map_err(std::io::Error::from)?;
    }
    if !lease.matches(dir)? {
        return Err(invalid());
    }
    fs::remove_dir(dir)?;
    Ok(())
}

impl BackupManager {
    pub fn preview_cleanup(&self, policy: BackupPolicy) -> Result<BackupPreview, StoreError> {
        if self.read_only && !self.backup_root.try_exists()? {
            return Ok(BackupPreview {
                policy,
                cache_bytes: cache_usage(&self.backup_root)?,
                ..Default::default()
            });
        }
        let _guard = self.lock_catalog()?;
        self.plan(policy)
    }

    pub fn apply_cleanup(&self, expected: &BackupPreview) -> Result<usize, StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        let _guard = self.lock_catalog()?;
        let current = self.plan(expected.policy)?;
        if &current != expected {
            return Err(invalid());
        }
        self.retire(current)
    }

    pub fn rotate_backups(&self) -> Result<usize, StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        let _guard = self.lock_catalog()?;
        self.retire(self.plan(BackupPolicy::default())?)
    }

    fn plan(&self, policy: BackupPolicy) -> Result<BackupPreview, StoreError> {
        let root = &self.backup_root;
        let mut preview = BackupPreview {
            policy,
            inventory: self.list_backups()?,
            cache_bytes: cache_usage(root)?,
            ..Default::default()
        };
        // Listing deliberately tolerates old or malformed entries for browsing.
        // Cleanup must fail closed if it cannot see every possible owner.
        let mut count = 0;
        for entry in fs::read_dir(root)? {
            let entry = entry?;
            if entry.file_name().as_encoded_bytes().starts_with(b"bk-") {
                if !entry.file_type()?.is_dir() {
                    return Err(invalid());
                }
                count += 1;
            }
        }
        if count != preview.inventory.len() {
            return Err(invalid());
        }
        if let Some(trash) = trash_dir(root, false)? {
            for entry in fs::read_dir(&trash)? {
                let entry = entry?;
                let name = entry.file_name().to_string_lossy().into_owned();
                if is_backup_id(&name) && entry.file_type()?.is_dir() {
                    if let Some((_, m)) = retirement_candidate(&entry.path())? {
                        preview.retired.push(m);
                        preview.reclaim_bytes += bytes(&entry.path())?;
                    } else {
                        preview.skipped.push(name);
                    }
                }
            }
            preview.retired.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        }
        let objects = inventory_objects(root)?;
        preview.shared_bytes = objects.values().sum();
        let mut live = BTreeSet::new();
        for m in &preview.inventory {
            if referenced(m).iter().any(|sha| !objects.contains_key(sha)) {
                return Err(invalid());
            }
            if m.is_protected() {
                live.extend(referenced(m));
            }
        }

        let mut hours = BTreeSet::new();
        let mut days = BTreeSet::new();
        let mut weeks = BTreeSet::new();
        let mut months = BTreeSet::new();
        let (mut first, mut recent) = (true, 0);
        for m in preview.inventory.iter().rev() {
            let length = bytes(&root.join(&m.id))?;
            *preview.by_source.entry(m.source).or_default() += length;
            if m.is_protected() {
                continue;
            }
            let t = m.created_at_secs;
            let hourly = hours.len() < 24 && hours.insert(t.div_euclid(3600));
            let daily = days.len() < 14 && days.insert(t.div_euclid(86400));
            let weekly = weeks.len() < 26 && weeks.insert(t.div_euclid(7 * 86400));
            let monthly = months.insert(t.div_euclid(30 * 86400));
            let fresh = m.source == BackupSource::Sync && recent < policy.recent_sync;
            if fresh {
                recent += 1;
            }
            let extra = length
                + referenced(m)
                    .iter()
                    .filter(|sha| !live.contains(*sha))
                    .map(|sha| objects[sha])
                    .sum::<u64>();
            if first
                || ((fresh || hourly || daily || weekly || monthly)
                    && preview.kept_auto_bytes.saturating_add(extra) <= policy.max_auto_bytes)
            {
                preview.kept_auto_bytes += extra;
                live.extend(referenced(m));
                first = false;
            } else if retirement_candidate(&root.join(&m.id))?
                .is_some_and(|(_, actual)| actual == *m)
            {
                preview.remove.push(m.clone());
                preview.reclaim_bytes += length;
            } else {
                preview.skipped.push(m.id.clone());
                preview.kept_auto_bytes += extra;
                live.extend(referenced(m));
            }
        }
        if !preview.skipped.is_empty() {
            // A changed or occupied directory may have additional bindings.
            // Defer pooled blob GC until every owner can be identified.
            preview.skipped.sort_unstable();
            return Ok(preview);
        }
        for (sha, size) in objects {
            if !live.contains(&sha) {
                preview.reclaim_bytes += size;
                preview.objects.push(sha);
            }
        }
        Ok(preview)
    }

    fn retire(&self, plan: BackupPreview) -> Result<usize, StoreError> {
        if !plan.can_clean() {
            return Ok(0);
        }
        let root = &self.backup_root;
        // Never trade the last known good automatic point for a damaged one.
        if let Some(m) = plan.inventory.iter().rev().find(|m| !m.is_protected()) {
            self.verify_backup(&m.id)?;
        }
        // A malformed manifest must not orphan a live blob. Cross-check all
        // shared owners against their SQLite graphs before reclaiming objects.
        if !plan.objects.is_empty() {
            for m in &plan.inventory {
                if m.layout == BackupAssets::Embedded {
                    // A lost layout field must never turn the only copy of
                    // an attachment into an apparently unowned object.
                    let embedded = AssetStore::for_vault(root.join(&m.id).join("assets"), true)?;
                    for sha in &m.assets {
                        if embedded.existing_blob(sha)?.is_none() {
                            return Err(invalid());
                        }
                    }
                } else {
                    let db = root.join(&m.id).join("library.sqlite");
                    if !db.symlink_metadata()?.is_file()
                        || sha256_file(&db)? != m.db_sha256
                        || snapshot_assets(&db)? != m.assets
                    {
                        return Err(invalid());
                    }
                }
            }
        }
        if !plan.remove.is_empty() || !plan.retired.is_empty() {
            let trash = trash_dir(root, true)?.ok_or_else(invalid)?;
            for m in plan.retired {
                let retired = trash.join(&m.id);
                remove_retired(&retired, lock_retirement(&retired, &m)?)?;
            }
            for m in plan.remove.iter().rev() {
                let dir = root.join(&m.id);
                let lease = lock_retirement(&dir, m)?;
                let retired = trash.join(&m.id);
                if retired.try_exists()? {
                    return Err(invalid());
                }
                fs::rename(dir, &retired)?;
                sync_dir(&trash)?;
                sync_dir(root)?;
                #[cfg(test)]
                space::fault("cleanup")?;
                remove_retired(&retired, lease)?;
            }
            sync_dir(&trash)?;
        }
        if !plan.objects.is_empty() {
            let pool = objects::object_root(root, false)?;
            for sha in plan.objects {
                let prefix = pool.join(&sha[..2]);
                fs::remove_file(prefix.join(&sha))?;
                sync_dir(&prefix)?;
            }
        }
        Ok(plan.remove.len())
    }
}
