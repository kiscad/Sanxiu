//! Opt-in encrypted SSH repositories use their own directory and a distinct
//! endpoint syntax. No read, write, audit or retry can silently fall back to
//! a plain transport when the key, marker or format is unavailable.
mod key;
mod migration;
mod names;
mod stream;

use super::*;
pub(super) use key::Key;
use std::{cell::Cell, ffi::OsString, io::Read};
use tempfile::NamedTempFile;

const INVALID: &str = "Encrypted repository invalid, incomplete, or wrong key · 加密仓库不完整、已损坏或密钥不匹配，已停止同步";
const MISSING: &str =
    "Encrypted repository marker missing · 加密仓库标记缺失，请核对目录、同步名和密钥";
pub(super) const REQUIRED: &str = "Encrypted repository. Use the age+ endpoint · 加密仓库需要使用带 age+ 前缀的 SSH 地址和匹配的密钥";
const ENDPOINT: &str = "Use age+KEY_ID+HOST:/DIR · 加密仓库地址需要正确的密钥指纹和 SSH 目录";

fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn check(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err(CANCELLED.into());
    }
    Ok(())
}

pub(super) fn reserved(name: &str) -> bool {
    name.starts_with("04-") || name.starts_with("05-") || name == migration::SEAL
}

pub(super) fn endpoint(raw: &str) -> Result<(&str, Option<&str>)> {
    let raw = raw.trim();
    if let Some(body) = raw.strip_prefix("age+") {
        let (id, host) = body.split_once('+').ok_or(ENDPOINT)?;
        if !key::fingerprint(id) || host.trim() != host {
            return Err(ENDPOINT.into());
        }
        Ok((host, Some(id)))
    } else {
        Ok((raw, None))
    }
}

pub(super) fn connect(settings: &Settings, cancel: Arc<AtomicBool>) -> Result<Box<dyn Remote>> {
    let (host, id) = endpoint(&settings.endpoint)?;
    let ssh = Vps::new(host, cancel.clone())?;
    if let Some(id) = id {
        let key = Key::load(id)?;
        return Ok(Box::new(Sealed::new(
            ssh,
            key,
            settings.namespace(),
            cancel,
        )));
    }
    Ok(Box::new(ssh))
}

pub(super) struct Sealed<R> {
    pub(super) inner: R,
    pub(super) key: Key,
    space: String,
    cancel: Arc<AtomicBool>,
    verified: Cell<bool>,
}

impl<R: Remote> Sealed<R> {
    pub(super) fn new(inner: R, key: Key, space: String, cancel: Arc<AtomicBool>) -> Self {
        Self {
            inner,
            key,
            space,
            cancel,
            verified: Cell::new(false),
        }
    }

    pub(super) fn initialize(&self) -> Result<()> {
        if !self.inner.list()?.is_empty() {
            return Err("Choose an empty, dedicated directory · 请使用独立的空目录".into());
        }
        let marker = self.key.marker(&self.space);
        let mut file = NamedTempFile::new().map_err(err)?;
        self.key
            .encrypt(&marker, marker.as_bytes(), &mut file, &self.cancel)?;
        self.inner.upload(file.path(), &marker)?;
        self.list().map(|_| ())
    }

    fn require_name(&self, name: &str) -> Result<String> {
        check(&self.cancel)?;
        if !self.verified.get() || names::validate(name)? != self.space {
            return Err(MISSING.into());
        }
        self.key.wire_name(name)
    }
}

impl<R: Remote> Remote for Sealed<R> {
    fn label_publications(&self) -> bool {
        self.inner.label_publications()
    }

    fn list(&self) -> Result<Vec<String>> {
        check(&self.cancel)?;
        let was_verified = self.verified.replace(false);
        let raw = self.inner.list()?;
        let marker = self.key.marker(&self.space);
        let mut markers = HashSet::new();
        let mut names = Vec::new();
        for wire in raw {
            check(&self.cancel)?;
            if wire.starts_with("04-") {
                let (_, ns) = bundle_namespace(&wire).ok_or(INVALID)?;
                if wire != self.key.marker(ns) || !markers.insert(ns.to_owned()) {
                    return Err(INVALID.into());
                }
            } else {
                names.push(self.key.logical_name(&wire)?);
            }
        }
        if !markers.contains(&self.space) {
            return Err(MISSING.into());
        }
        // A preferences record is an object in its own time bucket. Only
        // note namespaces have public markers. Names of all objects have
        // already passed authenticated decryption and syntax validation.
        for name in &names {
            if !name.ends_with(".object") && !markers.contains(names::validate(name)?) {
                return Err(INVALID.into());
            }
        }
        if !was_verified {
            let stage = tempfile::tempdir().map_err(err)?;
            let path = stage.path().join("marker");
            self.inner
                .download(&marker, &path, stream::wire_limit(marker.len() as u64))?;
            self.key
                .check_marker(&marker, File::open(path).map_err(err)?, &self.cancel)?;
        }
        self.verified.set(true);
        Ok(names)
    }

    fn upload(&self, path: &Path, name: &str) -> Result<()> {
        let wire = self.require_name(name)?;
        let mut file = NamedTempFile::new().map_err(err)?;
        self.key.encrypt(
            name,
            File::open(path).map_err(err)?,
            &mut file,
            &self.cancel,
        )?;
        self.inner.upload(file.path(), &wire)
    }

    fn download(&self, name: &str, path: &Path, limit: u64) -> Result<()> {
        let wire = self.require_name(name)?;
        if !(1..=MAX_BUNDLE_BYTES).contains(&limit) {
            return Err(INVALID.into());
        }
        let stage = tempfile::tempdir().map_err(err)?;
        let ciphertext = stage.path().join("encrypted");
        self.inner
            .download(&wire, &ciphertext, stream::wire_limit(limit))?;
        let mut out = NamedTempFile::new_in(parent_dir(path)).map_err(err)?;
        self.key.decrypt(
            name,
            File::open(ciphertext).map_err(err)?,
            &mut out,
            limit,
            &self.cancel,
        )?;
        out.as_file().sync_all().map_err(err)?;
        check(&self.cancel)?;
        out.persist_noclobber(path).map_err(err)?;
        Ok(())
    }
}

impl Key {
    fn check_marker(&self, name: &str, input: impl Read, cancel: &AtomicBool) -> Result<()> {
        let mut plain = Vec::new();
        self.decrypt(name, input, &mut plain, name.len() as u64, cancel)?;
        if plain != name.as_bytes() {
            return Err(INVALID.into());
        }
        Ok(())
    }
}

pub(in crate::sync) fn command(command: &str, args: &[OsString]) -> Result<()> {
    let path = Path::new(args.first().ok_or("Missing recovery key path")?);
    let key = match (command, args) {
        ("generate-repository-key", [_]) => Key::generate(path)?,
        ("import-repository-key", [_]) => Key::read(path)?,
        ("init-encrypted-ssh", [_, channel, host]) => {
            let settings = Settings {
                ssh: true,
                channel: channel.to_str().ok_or(INVALID)?.trim().to_owned(),
                endpoint: host.to_str().ok_or(ENDPOINT)?.trim().to_owned(),
                ..Default::default()
            };
            settings.validate()?;
            let key = Key::read(path)?;
            key.install()?;
            let ssh = Vps::new(&settings.endpoint, Arc::default())?;
            let prefix = format!("age+{}+", key.id);
            Sealed::new(ssh, key, settings.namespace(), Arc::default()).initialize()?;
            println!("Encrypted SSH · {prefix}{}", settings.endpoint);
            return Ok(());
        }
        _ => return migration::command(command, args),
    };
    key.install()?;
    println!("SSH prefix · age+{}+", key.id);
    Ok(())
}
