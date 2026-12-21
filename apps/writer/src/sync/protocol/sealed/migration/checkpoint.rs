//! A crash can leave private ciphertext checkpoints next to the destination.
//! Reuse an entry only after authenticating the content against the exact
//! source bytes. Never recursively remove a directory we did not just create.
use super::*;
use std::os::unix::fs::DirBuilderExt;

pub(super) struct Checkpoint {
    root: PathBuf,
    linked: Vec<PathBuf>,
}

impl Checkpoint {
    pub fn new(dir: &Path, target: &Path, key: &Key, inventory: &Inventory) -> Result<Self> {
        let seal = key
            .siv()
            .encrypt(
                [
                    "Sanxiu 04 checkpoint".as_bytes(),
                    target.as_os_str().as_encoded_bytes(),
                ],
                inventory.seal().as_bytes(),
            )
            .map_err(|_| INVALID)?;
        let parent = dir.parent().ok_or(NEW)?;
        let root = parent.join(format!(".sanxiu-resume-{}", &hash(seal)[..32]));
        match fs::DirBuilder::new().mode(0o700).create(&root) {
            Ok(()) => File::open(parent).and_then(|f| f.sync_all()).map_err(err)?,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                let meta = root.symlink_metadata().map_err(err)?;
                if !meta.is_dir() || meta.mode() & 0o077 != 0 {
                    return Err(INVALID.into());
                }
            }
            Err(e) => return Err(err(e)),
        }
        Ok(Self {
            root,
            linked: Vec::new(),
        })
    }

    pub fn put(
        &mut self,
        key: &Key,
        name: &str,
        source: &Path,
        dir: &Path,
        cancel: &AtomicBool,
    ) -> Result<()> {
        check(cancel)?;
        let wire = key.wire_name(name)?;
        let cached = self.root.join(&wire);
        if cached.symlink_metadata().is_ok() {
            let mut input = open(source)?;
            let mut expected = Sha256::new();
            let mut actual = Sha256::new();
            let len = io::copy(&mut input, &mut expected).map_err(err)?;
            key.decrypt(name, open(&cached)?, &mut actual, len, cancel)?;
            if actual.finalize() != expected.finalize() {
                return Err(INVALID.into());
            }
        } else {
            let input = open(source)?;
            space::require_output(&self.root, stream::wire_limit(input.limit())).map_err(err)?;
            let mut file = NamedTempFile::new_in(&self.root).map_err(err)?;
            key.encrypt(name, input, &mut file, cancel)?;
            file.as_file().sync_all().map_err(err)?;
            file.persist_noclobber(&cached).map_err(err)?;
            File::open(&self.root)
                .and_then(|f| f.sync_all())
                .map_err(err)?;
        }
        fs::hard_link(&cached, dir.join(&wire)).map_err(err)?;
        self.linked.push(cached);
        Ok(())
    }

    pub fn complete(self, published: &Path) {
        for cached in self.linked {
            if let Some(name) = cached.file_name()
                && let Ok(meta) = cached.symlink_metadata()
                && let Ok(other) = published.join(name).symlink_metadata()
                && meta.is_file()
                && meta.ino() == other.ino()
                && meta.dev() == other.dev()
            {
                let _ = fs::remove_file(cached);
            }
        }
        let _ = fs::remove_dir(&self.root);
    }
}
