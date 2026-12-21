//! The inventory is a hint for deduplication. Only verified contents
//! can be used to reconstruct a vault. Check the commit graph again after
//! publishing the objects and before making the commit visible.
use super::*;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::DirBuilderExt;
use writer_store::drive::repository::{self, Block, MAX_INDEX, object_name};

const CORRUPT: &str = "Snapshot integrity check failed · 快照或数据块不完整，请检查仓库";
const CACHE_BUDGET: u64 = 512 << 20;

fn read_block(path: &Path, len: usize) -> Option<Vec<u8>> {
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() != len as u64 {
        return None;
    }
    let mut data = vec![0; len];
    File::open(path).ok()?.read_exact(&mut data).ok()?;
    Some(data)
}

// A disposable per-vault cache, never a source of truth. Eviction can
// increase later transfers but cannot remove objects from a repository.
struct Cache(PathBuf);
impl Cache {
    fn new(store: &WriterStore) -> Option<Self> {
        let path = store
            .db_path()
            .parent()?
            .join(writer_store::profile::Profile::current().cache_name());
        let marker = path.join("sanxiu-v2.cache");
        if fs::DirBuilder::new().mode(0o700).create(&path).is_ok() {
            File::create_new(&marker).ok()?;
        }
        // Never take ownership of a pre-existing, unrelated directory.
        if !path.symlink_metadata().ok()?.is_dir() || !marker.symlink_metadata().ok()?.is_file() {
            return None;
        }
        Some(Self(path))
    }
    fn put(&self, sha: &str, data: &[u8]) {
        let write = || -> std::io::Result<()> {
            let mut tmp = tempfile::NamedTempFile::new_in(&self.0)?;
            tmp.write_all(data)?;
            tmp.persist(self.0.join(sha))?;
            Ok(())
        };
        let _ = write();
    }
    fn prune(&self) {
        let Ok(files) = fs::read_dir(&self.0) else {
            return;
        };
        let mut blocks: Vec<_> = files
            .flatten()
            .filter_map(|e| {
                let name = e.file_name();
                if name.len() != 64 || !name.as_encoded_bytes().iter().all(u8::is_ascii_hexdigit) {
                    return None;
                }
                let meta = e.path().symlink_metadata().ok()?;
                meta.is_file()
                    .then_some((meta.modified().ok()?, meta.len(), e.path()))
            })
            .collect();
        blocks.sort_unstable_by_key(|b| std::cmp::Reverse(b.0));
        let mut sum = 0u64;
        for (_, size, path) in blocks {
            sum = sum.saturating_add(size);
            if sum > CACHE_BUDGET {
                let _ = fs::remove_file(path);
            }
        }
    }
}

fn local_asset(store: &WriterStore, block: &Block<'_>) -> Option<Vec<u8>> {
    let (asset, offset) = block.asset?;
    let path = store.assets().path_for(asset);
    if !store.assets().root().symlink_metadata().ok()?.is_dir()
        || !path.parent()?.symlink_metadata().ok()?.is_dir()
        || !path.symlink_metadata().ok()?.is_file()
    {
        return None;
    }
    let mut file = File::open(path).ok()?;
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut data = vec![0; block.bytes];
    file.read_exact(&mut data).ok()?;
    Some(data)
}

pub(super) fn check_meta(tip: &Tip, meta: &BundleManifest) -> Result<()> {
    if (!tip.indexed && meta.sha256 != tip.sha)
        || meta.digest != tip.digest
        || meta.sheets != tip.sheets
        || meta.created_at_secs != tip.when
    {
        return Err(CORRUPT.into());
    }
    Ok(())
}

pub(super) struct Transfer<'a> {
    pub remote: &'a dyn Remote,
    pub store: &'a WriterStore,
    pub history: &'a History,
    pub space: &'a str,
    pub cancel: &'a AtomicBool,
}
impl Transfer<'_> {
    pub fn check(&self) -> Result<()> {
        if self.cancel.load(Ordering::Acquire) {
            Err(CANCELLED.into())
        } else {
            Ok(())
        }
    }
    pub fn unchanged(&self) -> Result<()> {
        self.check()?;
        if History::read(self.remote, self.space)?.heads != self.history.heads {
            return Err(CHANGED.into());
        }
        self.check()
    }
    pub fn download(&self, tip: &Tip, file: &Path, audit: bool) -> Result<BundleManifest> {
        self.check()?;
        let limit = writer_store::space::download_limit(file, MAX_BUNDLE_BYTES).map_err(err)?;
        let meta = if tip.indexed {
            let temp = tempfile::tempdir().map_err(err)?;
            let index = temp.path().join("index");
            let index_limit =
                writer_store::space::download_limit(&index, MAX_INDEX).map_err(err)?;
            self.remote.download(&tip.name, &index, index_limit)?;
            let raw = fs::read(index).map_err(err)?;
            if hash(&raw) != tip.sha {
                return Err(CORRUPT.into());
            }
            let cache = (!audit).then(|| Cache::new(self.store)).flatten();
            let meta = repository::assemble(&raw, self.space, &tip.parents, file, |block| {
                self.check()?;
                let name = object_name(self.space, block.sha256);
                if !self.history.objects.contains(&name) {
                    return Err(CORRUPT.into());
                }
                if !audit {
                    let cached = local_asset(self.store, block).or_else(|| {
                        cache
                            .as_ref()
                            .and_then(|c| read_block(&c.0.join(block.sha256), block.bytes))
                    });
                    if let Some(data) = cached
                        && hash(&data) == block.sha256
                    {
                        return Ok(data);
                    }
                }
                let path = temp.path().join("block");
                self.remote.download(&name, &path, block.bytes as u64)?;
                let data = read_block(&path, block.bytes).ok_or(CORRUPT)?;
                fs::remove_file(path).map_err(err)?;
                if hash(&data) != block.sha256 {
                    return Err(CORRUPT.into());
                }
                if let Some(c) = &cache {
                    c.put(block.sha256, &data);
                }
                Ok(data)
            });
            if let Some(c) = cache {
                c.prune();
            }
            meta?
        } else {
            self.remote.download(&tip.name, file, limit)?;
            self.check()?;
            VaultBundle::verify(file, MAX_BUNDLE_BYTES).map_err(err)?
        };
        check_meta(tip, &meta)?;
        self.check()?;
        Ok(meta)
    }
    pub fn publish(
        &self,
        file: &Path,
        meta: &BundleManifest,
        parents: &[Tip],
        expected_local: &str,
        before_commit: impl FnOnce(&Tip) -> Result<()>,
    ) -> Result<Tip> {
        // A commit has room for two parents. With more than two published
        // branches, an explicit whole-vault choice must cover exactly the set
        // reviewed, leaving every intervening version independently readable.
        let mut current = None;
        let mut remaining = parents.to_vec();
        while remaining.len() > 2 {
            let tx = Transfer {
                history: current.as_ref().unwrap_or(self.history),
                ..*self
            };
            let (next, history) =
                tx.commit(file, meta, &remaining[..2], expected_local, |_| Ok(()))?;
            remaining.drain(..2);
            remaining.insert(0, next);
            current = Some(history);
        }
        let tx = Transfer {
            history: current.as_ref().unwrap_or(self.history),
            ..*self
        };
        tx.commit(file, meta, &remaining, expected_local, before_commit)
            .map(|(tip, _)| tip)
    }
    fn commit(
        &self,
        file: &Path,
        meta: &BundleManifest,
        parents: &[Tip],
        expected_local: &str,
        before_commit: impl FnOnce(&Tip) -> Result<()>,
    ) -> Result<(Tip, History)> {
        let mut present = self.history.objects.clone();
        let staging = tempfile::tempdir().map_err(err)?;
        let cache = Cache::new(self.store);
        let mut required = HashSet::new();
        let mut reused = BTreeMap::new();
        let index = repository::split(
            file,
            meta,
            self.space,
            &parents.iter().map(Tip::id).collect::<Vec<_>>(),
            |sha, data, rows| {
                self.check()?;
                let name = object_name(self.space, sha);
                required.insert(name.clone());
                if self.history.objects.contains(&name) {
                    reused.insert(name.clone(), data.len() as u64);
                }
                if present.insert(name.clone()) {
                    let mut temp = tempfile::NamedTempFile::new_in(staging.path()).map_err(err)?;
                    temp.write_all(data).map_err(err)?;
                    // Another machine may have published the same block after
                    // our listing. A failed write only counts if verified by readback.
                    if let Err(e) = self.remote.upload(temp.path(), &name) {
                        self.check()?;
                        if !self.remote.list()?.contains(&name) {
                            return Err(e);
                        }
                        let path = staging.path().join("race");
                        self.remote.download(&name, &path, data.len() as u64)?;
                        if read_block(&path, data.len()).as_deref() != Some(data) {
                            return Err(CORRUPT.into());
                        }
                        fs::remove_file(path).map_err(err)?;
                    }
                }
                if rows && let Some(c) = &cache {
                    c.put(sha, data);
                }
                Ok(())
            },
        )?;
        if let Some(cache) = cache {
            cache.prune();
        }
        let mut published = meta.clone();
        let index_path = staging.path().join("index");
        let payload = if let Some(raw) = &index {
            fs::write(&index_path, raw).map_err(err)?;
            published.sha256 = hash(raw);
            &index_path
        } else {
            file
        };
        let tip = Tip::build(self.space, &published, parents, index.is_some())?;
        self.check()?;
        let current = History::read(self.remote, self.space)?;
        if self.history.heads != current.heads
            || !required.is_subset(&current.objects)
            || VaultBundle::logical_digest(self.store).map_err(err)? != expected_local
        {
            return Err(CHANGED.into());
        }
        if !reused.is_empty() {
            self.remote.verify_objects(&reused)?;
            self.unchanged()?;
            if VaultBundle::logical_digest(self.store).map_err(err)? != expected_local {
                return Err(CHANGED.into());
            }
        }
        before_commit(&tip)?;
        self.check()?;
        self.remote.upload(payload, &tip.name)?;
        if self.remote.label_publications() {
            self.check()?;
            // A failure of optional provenance cannot undo a durable upload.
            let _ = origin::publish(self, &tip);
        }
        let latest = History::read(self.remote, self.space)?;
        if !required.is_subset(&latest.objects) {
            return Err(CORRUPT.into());
        }
        let mut expected: Vec<_> = self
            .history
            .heads
            .iter()
            .filter(|h| !parents.contains(h))
            .cloned()
            .collect();
        expected.push(tip.clone());
        expected.sort_by_key(Tip::id);
        if latest.heads != expected {
            return Err(RACE.into());
        }
        self.check()?;
        let confirmed = latest.revisions.get(&tip.id()).ok_or(RACE)?.clone();
        Ok((confirmed, latest))
    }
}
