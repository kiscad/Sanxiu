//! The old editor stored a GIF, a poster, sampled PNGs and a completion marker
//! adjacent to the hash blob. Never infer ownership from a suffix alone. The
//! application reproduces the legacy output in a private scratch directory,
//! leaving the store independent of the animation renderer.
use super::*;
use crate::markdown::open_source;
use rustix::fs::{AtFlags, Mode, OFlags, openat, statat, unlinkat};
use std::io::Read;
use std::os::unix::fs::PermissionsExt;

const MARKER: &str = ".preview.thorvg";
const MAX_SOURCE: u64 = 128 << 20;
const MAX_PREVIEW: u64 = 64 << 20;

fn changed() -> StoreError {
    StoreError::IntegrityFailed(
        "Animation files changed. Preview cleanup again. · 动画文件已变化，请重新预览。".into(),
    )
}

fn fingerprint(file: File) -> std::io::Result<[u8; 32]> {
    let mut digest = Sha256::new();
    std::io::copy(&mut file.take(MAX_PREVIEW + 1), &mut digest)?;
    Ok(digest.finalize().into())
}

fn candidate(root: &Path, name: &Path) -> Option<(AssetFile, [u8; 32])> {
    let input = open_source(root, name).ok()?;
    let m = input.metadata().ok()?;
    if m.nlink() != 1 || m.len() == 0 || m.len() > MAX_PREVIEW {
        return None;
    }
    let file = AssetFile {
        path: root.join(name),
        bytes: m.len(),
        modified: m.modified().ok()?,
        inode: m.ino(),
    };
    Some((file, fingerprint(input).ok()?))
}

type Evidence = (AssetFile, [u8; 32]);

impl AssetStore {
    fn legacy_animation(
        &self,
        hash: &str,
        render: &impl Fn(&Path) -> bool,
    ) -> Result<Option<Vec<Evidence>>, StoreError> {
        let dir = Path::new(&hash[..2]);
        let name = format!("{hash}{MARKER}");
        let Ok(marker) = open_source(&self.root, &dir.join(&name)) else {
            return Ok(None);
        };
        let mut data = String::new();
        if marker.take(100).read_to_string(&mut data).is_err() {
            return Ok(None);
        }
        let Some(count) = data
            .strip_prefix(&format!("thorvg-v2:{hash}\n"))
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|n| (1..=24).contains(n))
        else {
            return Ok(None);
        };
        // The original may already have moved to its short-hash directory.
        let Some(source) = self.existing_blob(hash)? else {
            return Ok(None);
        };
        let source = open_source(
            &self.root,
            source.strip_prefix(&self.root).map_err(|_| changed())?,
        )?;
        let size = source.metadata()?.len();
        if size > MAX_SOURCE {
            return Ok(None);
        }
        let temp = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()?;
        let copy = temp.path().join(hash);
        if std::io::copy(&mut source.take(size + 1), &mut File::create_new(&copy)?)? != size {
            return Ok(None);
        }
        let mut digest = Sha256::new();
        std::io::copy(&mut File::open(&copy)?, &mut digest)?;
        if format!("{:x}", digest.finalize()) != hash || !render(&copy) {
            return Ok(None);
        }

        // Compare the regenerated completion marker before trusting its count.
        let names = [
            name,
            format!("{hash}.poster.png"),
            format!("{hash}.preview.gif"),
        ]
        .into_iter()
        .chain((0..count).map(|n| format!("{hash}.frame-{n:05}.png")));
        let mut group = Vec::with_capacity(count + 3);
        for name in names {
            let Some((file, digest)) = candidate(&self.root, &dir.join(&name)) else {
                return Ok(None);
            };
            // Includes the renderer version, PNG Software tags, frame count,
            // and the complete encoded GIF (which has no ownership tag).
            let Ok(expected) = open_regular(&temp.path().join(name)) else {
                return Ok(None);
            };
            if file.bytes != expected.metadata()?.len() || digest != fingerprint(expected)? {
                return Ok(None);
            }
            group.push((file, digest));
        }
        Ok(Some(group))
    }

    fn legacy_previews(
        &self,
        render: impl Fn(&Path) -> bool,
    ) -> Result<(AssetCleanup, Vec<[u8; 32]>), StoreError> {
        if !self.root.symlink_metadata()?.is_dir() {
            return Err(StoreError::IntegrityFailed("unsafe asset root".into()));
        }
        let _lease = self.acquire_lease("dotLottie cache check");
        let mut matches = Vec::new();
        for prefix in fs::read_dir(&self.root)? {
            let prefix = prefix?;
            let name = prefix.file_name();
            let Some(name) = name.to_str() else { continue };
            if name.len() != 2
                || !name.bytes().all(|b| b.is_ascii_hexdigit())
                || !prefix.file_type()?.is_dir()
            {
                continue;
            }
            for entry in fs::read_dir(prefix.path())? {
                let entry = entry?;
                let filename = entry.file_name();
                if let Some(hash) = filename.to_str().and_then(|s| s.strip_suffix(MARKER))
                    && valid_hash(hash)
                    && hash.starts_with(name)
                    && entry.file_type()?.is_file()
                    && let Some(group) = self.legacy_animation(hash, &render)?
                {
                    matches.extend(group);
                }
            }
        }
        // Each completion marker comes last within its group.
        matches.sort_by(|a, b| a.0.path.cmp(&b.0.path));
        let (files, digests) = matches.into_iter().unzip();
        Ok((
            AssetCleanup {
                root: self.root.clone(),
                files,
                metadata: vec![],
            },
            digests,
        ))
    }
}

impl WriterStore {
    /// CLI inspection must not open a writer, create a library, or run migrations.
    pub fn preview_dotlottie_cleanup_at(
        root: &Path,
        render: impl Fn(&Path) -> bool,
    ) -> Result<AssetCleanup, StoreError> {
        crate::backup::reject_snapshot_as_vault(root)?;
        if !root.join("FORMAT").symlink_metadata()?.is_file() {
            return Err(StoreError::IntegrityFailed("unsafe vault root".into()));
        }
        let assets = AssetStore::for_vault(root.join("assets"), true)?;
        Ok(assets.legacy_previews(render)?.0)
    }

    /// `render` must validate the v2 archive and regenerate the legacy files
    /// next to its argument, a verified copy outside the vault.
    pub fn preview_dotlottie_cleanup(
        &self,
        render: impl Fn(&Path) -> bool,
    ) -> Result<AssetCleanup, StoreError> {
        self.flush()?;
        Ok(self.assets().legacy_previews(render)?.0)
    }

    pub fn apply_dotlottie_cleanup(
        &self,
        expected: &AssetCleanup,
        render: impl Fn(&Path) -> bool,
    ) -> Result<usize, StoreError> {
        if self.is_read_only() {
            return Err(StoreError::ReadOnly);
        }
        self.flush()?;
        let assets = self.assets();
        // Render before taking the database writer lock. Compare the verified
        // files again under the lock, without blocking note saves on ThorVG.
        let (plan, digests) = assets.legacy_previews(render)?;
        if plan != *expected {
            return Err(changed());
        }
        let leases = assets.leases.lock().unwrap();
        if *leases != 0 {
            return Err(StoreError::VaultBusy);
        }
        let root = assets.open_root()?;
        root.try_lock().map_err(|e| match e {
            fs::TryLockError::WouldBlock => StoreError::VaultBusy,
            fs::TryLockError::Error(e) => StoreError::Io(e),
        })?;
        for (file, digest) in plan.files.iter().zip(digests) {
            let name = file
                .path
                .strip_prefix(&assets.root)
                .map_err(|_| changed())?;
            let Some((current, sha)) = candidate(&assets.root, name) else {
                return Err(changed());
            };
            if &current != file || sha != digest {
                return Err(changed());
            }
            if let Some(hash) = file
                .path
                .file_name()
                .and_then(|s| s.to_str())
                .and_then(|s| s.strip_suffix(MARKER))
                && !assets.verify_blob(hash)?
            {
                return Err(changed());
            }
        }
        // Anchor removal to the locked root, never following a replaced bucket.
        for file in &plan.files {
            let name = file
                .path
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(changed)?;
            let bucket = openat(
                &root,
                &name[..2],
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
                Mode::empty(),
            )
            .map_err(std::io::Error::from)?;
            let stat =
                statat(&bucket, name, AtFlags::SYMLINK_NOFOLLOW).map_err(std::io::Error::from)?;
            if stat.st_ino != file.inode || stat.st_nlink != 1 {
                return Err(changed());
            }
            unlinkat(&bucket, name, AtFlags::empty()).map_err(std::io::Error::from)?;
        }
        Ok(plan.files.len())
    }
}
