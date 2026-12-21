//! The recovery file is a single standard age identity. The application
//! keeps an independent copy per profile, addressed only by fingerprint.
use super::*;
use age::{pq::Identity, secrecy::ExposeSecret};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use zeroize::Zeroizing;

const KEY_ERROR: &str = "Cannot read private age identity (mode 0600) · 密钥缺失、格式或权限错误，请重新导入仅本人可读的恢复密钥";
const EXISTS: &str = "Choose a new key file · 请选择不存在的密钥文件，已有文件不会被替换";

pub(in crate::sync::protocol) struct Key {
    pub identity: Identity,
    pub id: String,
    pub names: Zeroizing<[u8; 64]>,
}

fn directory() -> Result<PathBuf> {
    Ok(crate::drive::config_dir()?.with_file_name("repository-keys"))
}

impl Key {
    pub fn new(identity: Identity) -> Self {
        let id = hash(identity.to_public().to_string())[..32].to_owned();
        let secret = identity.to_string();
        let mut names = Zeroizing::new([0u8; 64]);
        hkdf::Hkdf::<Sha256>::new(None, secret.expose_secret().as_bytes())
            .expand(b"Sanxiu repository 04 / AES-256-SIV filenames", &mut *names)
            .expect("fixed-length HKDF output");
        Self {
            identity,
            id,
            names,
        }
    }

    pub fn generate(path: &Path) -> Result<Self> {
        let key = Self::new(Identity::generate());
        key.write_new(path)?;
        Ok(key)
    }

    fn write_new(&self, path: &Path) -> Result<()> {
        let parent = parent_dir(path);
        let canonical = parent.canonicalize().map_err(err)?;
        if canonical
            .ancestors()
            .any(|dir| dir.join("library.sqlite").symlink_metadata().is_ok())
            || fs::read_dir(&canonical).map_err(err)?.any(|e| {
                e.is_ok_and(|e| {
                    e.file_name().to_str().is_some_and(|s| {
                        crate::drive::transport::valid_name(s) || crate::vps::sealed_name(s)
                    })
                })
            })
        {
            return Err(
                "Keep recovery keys outside repositories and vaults · 密钥不能存放在仓库或文库内"
                    .into(),
            );
        }
        let mut out = tempfile::NamedTempFile::new_in(parent).map_err(err)?;
        writeln!(out, "{}", self.identity.to_string().expose_secret()).map_err(err)?;
        out.as_file().sync_all().map_err(err)?;
        out.persist_noclobber(path).map_err(|_| EXISTS)?;
        File::open(parent).and_then(|d| d.sync_all()).map_err(err)
    }

    pub fn read(path: &Path) -> Result<Self> {
        let file = File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .map_err(|_| KEY_ERROR)?;
        let meta = file.metadata().map_err(|_| KEY_ERROR)?;
        if !meta.is_file() || meta.mode() & 0o077 != 0 || meta.len() > 512 {
            return Err(KEY_ERROR.into());
        }
        let mut input = Zeroizing::new(String::with_capacity(513));
        file.take(513)
            .read_to_string(&mut input)
            .map_err(|_| KEY_ERROR)?;
        if input.len() > 512 {
            return Err(KEY_ERROR.into());
        }
        Ok(Self::new(input.trim().parse().map_err(|_| KEY_ERROR)?))
    }

    pub fn install(&self) -> Result<()> {
        self.install_at(&directory()?)
    }

    pub fn install_at(&self, root: &Path) -> Result<()> {
        writer_store::profile::create_private_dir(root).map_err(err)?;
        let meta = root.symlink_metadata().map_err(err)?;
        if !meta.is_dir() || meta.mode() & 0o077 != 0 {
            return Err(KEY_ERROR.into());
        }
        let path = root.join(&self.id);
        if path.symlink_metadata().is_ok() {
            Self::load_from(root, &self.id)?;
            return Ok(());
        }
        self.write_new(&path)
    }

    pub fn load(id: &str) -> Result<Self> {
        Self::load_from(&directory()?, id)
    }

    pub fn load_from(root: &Path, id: &str) -> Result<Self> {
        if !fingerprint(id) {
            return Err(KEY_ERROR.into());
        }
        let key = Self::read(&root.join(id))?;
        if key.id != id {
            return Err(KEY_ERROR.into());
        }
        Ok(key)
    }
}

pub(super) fn fingerprint(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}
