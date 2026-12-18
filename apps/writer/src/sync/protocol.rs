//! Every published name is a commit. A listing is sufficient to detect
//! divergent copies, even if two machines publish at the same instant.
//! No mutable "latest" pointer, clock ordering, remote deletion or live WAL.
use crate::{drive::Drive, now_secs, vps::Vps};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use writer_store::{
    drive::{BundleManifest, MAX_BUNDLE_BYTES, VaultBundle},
    writer_queue::WriterStore,
};

pub(super) type Result<T> = std::result::Result<T, String>;
const CHANGED: &str = "Versions changed. Check again · 版本已变化，请重新同步";
const DAMAGED: &str = "Invalid snapshot history · 快照记录不完整或重复，已暂停同步";
const CANCELLED: &str = "Sync cancelled · 同步已取消";

pub(super) fn hash(data: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(data))
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub(super) struct Settings {
    pub ssh: bool,
    pub endpoint: String,
    pub channel: String,
    pub automatic: bool,
    pub bases: BTreeMap<String, Base>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Base {
    pub revision: String,
    pub digest: String,
    pub when: i64,
}

impl Settings {
    pub fn path(vault: &Path) -> Result<PathBuf> {
        // Only the local user's config can opt into background SSH. Merely
        // opening a downloaded Vault must never initiate a connection.
        use std::os::unix::fs::MetadataExt;
        let vault = vault.canonicalize().map_err(err)?;
        let db = vault.join("library.sqlite").metadata().map_err(err)?;
        let id = VaultBundle::local_id(&vault).map_err(err)?;
        let key = format!(
            "{}-{}-{}",
            hash(vault.as_os_str().as_encoded_bytes()),
            db.ino(),
            id
        );
        Ok(crate::drive::config_dir()?
            .with_file_name("sync")
            .join(format!("{}.json", hash(key))))
    }
    pub fn load(path: &Path) -> Result<Self> {
        match fs::read(path) {
            Ok(raw) => {
                const INVALID: &str = "Invalid local sync settings · 本机同步设置损坏";
                let cfg: Self = serde_json::from_slice(&raw).map_err(|_| INVALID)?;
                if cfg.bases.values().any(|base| {
                    base.digest.len() != 64
                        || base.revision.len() != 32
                        || !base
                            .digest
                            .bytes()
                            .chain(base.revision.bytes())
                            .all(|b| b.is_ascii_hexdigit())
                }) || (cfg.automatic && (!cfg.ssh || cfg.base().is_none()))
                {
                    return Err(INVALID.into());
                }
                cfg.validate()?;
                Ok(cfg)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self {
                channel: "main".into(),
                ..Default::default()
            }),
            Err(e) => Err(err(e)),
        }
    }
    pub fn save(&self, path: &Path) -> Result<()> {
        use std::os::unix::fs::DirBuilderExt;
        let parent = path.parent().ok_or("No configuration directory")?;
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(parent)
            .map_err(err)?;
        let mut file = tempfile::NamedTempFile::new_in(parent).map_err(err)?;
        file.write_all(&serde_json::to_vec_pretty(self).map_err(err)?)
            .map_err(err)?;
        file.as_file().sync_all().map_err(err)?;
        file.persist(path).map_err(err)?;
        File::open(parent).and_then(|f| f.sync_all()).map_err(err)
    }
    fn namespace(&self) -> String {
        hash(self.channel.as_bytes())[..16].to_owned()
    }
    fn key(&self) -> String {
        format!(
            "{}:{}",
            if self.ssh {
                self.endpoint.as_str()
            } else {
                "drive"
            },
            self.namespace()
        )
    }
    pub fn base(&self) -> Option<&Base> {
        self.bases.get(&self.key())
    }
    pub fn record(&mut self, tip: &Tip) {
        self.bases.insert(
            self.key(),
            Base {
                revision: tip.id(),
                digest: tip.digest.clone(),
                when: now_secs(),
            },
        );
    }
    pub fn validate(&self) -> Result<()> {
        if self.channel.trim().is_empty()
            || self.channel.len() > 128
            || self.channel.chars().any(char::is_control)
        {
            return Err("Enter a sync name (1–128 bytes) · 请填写同步名称（1–128 字节）".into());
        }
        if self.ssh {
            Vps::new(&self.endpoint, Arc::default())?;
        }
        Ok(())
    }
}

pub(super) fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub(super) trait Remote {
    fn list(&self) -> Result<Vec<String>>;
    fn upload(&self, path: &Path, name: &str) -> Result<()>;
    fn download(&self, name: &str, path: &Path, limit: u64) -> Result<()>;
}
macro_rules! transport {
    ($ty:ty) => {
        impl Remote for $ty {
            fn list(&self) -> Result<Vec<String>> {
                self.list()
            }
            fn upload(&self, path: &Path, name: &str) -> Result<()> {
                self.upload(path, name)
            }
            fn download(&self, name: &str, path: &Path, limit: u64) -> Result<()> {
                self.download(name, path, limit)
            }
        }
    };
}
transport!(Drive);
transport!(Vps);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Tip {
    pub name: String,
    parents: Vec<String>,
    pub digest: String,
    sha: String,
    pub when: i64,
    pub sheets: u64,
}
impl Tip {
    pub fn id(&self) -> String {
        hash(&self.name)[..32].to_owned()
    }
    fn parse(name: &str, space: &str) -> Result<Self> {
        let stem = name.strip_suffix(".bundle").ok_or(DAMAGED)?;
        let parts = stem.split('-').collect::<Vec<_>>();
        let ["01", ns, parents, digest, sha, time, count] = parts.as_slice() else {
            return Err(DAMAGED.into());
        };
        if *ns != space
            || stem.len() > 240
            || digest.len() != 64
            || sha.len() != 64
            || parts.iter().any(|p| {
                p.is_empty()
                    || !p
                        .bytes()
                        .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
            })
            || !(*parents == "0" || parents.len() == 32 || parents.len() == 64)
        {
            return Err(DAMAGED.into());
        }
        let parents = match parents.len() {
            1 => vec![],
            32 => vec![parents.to_string()],
            _ => vec![parents[..32].to_owned(), parents[32..].to_owned()],
        };
        Ok(Self {
            name: name.into(),
            parents,
            digest: digest.to_string(),
            sha: sha.to_string(),
            when: i64::from_str_radix(time, 16).map_err(|_| DAMAGED)?,
            sheets: u64::from_str_radix(count, 16).map_err(|_| DAMAGED)?,
        })
    }
    fn build(space: &str, meta: &BundleManifest, parents: &[Self]) -> Result<Self> {
        let links = if parents.is_empty() {
            "0".into()
        } else {
            parents.iter().map(Self::id).collect::<String>()
        };
        Self::parse(
            &format!(
                "01-{space}-{links}-{}-{}-{:x}-{:x}.bundle",
                meta.digest, meta.sha256, meta.created_at_secs, meta.sheets
            ),
            space,
        )
    }
}

struct History {
    revisions: BTreeMap<String, Tip>,
    heads: Vec<Tip>,
}
impl History {
    fn read(remote: &dyn Remote, space: &str) -> Result<Self> {
        let prefix = format!("01-{space}-");
        let mut revisions = BTreeMap::new();
        let mut parents = HashSet::new();
        for name in remote.list()? {
            if !name.starts_with(&prefix) {
                continue;
            }
            let tip = Tip::parse(&name, space)?;
            parents.extend(tip.parents.iter().cloned());
            if revisions.insert(tip.id(), tip).is_some() {
                return Err(DAMAGED.into());
            }
        }
        let heads = revisions
            .iter()
            .filter(|(id, _)| !parents.contains(*id))
            .map(|(_, tip)| tip.clone())
            .collect::<Vec<_>>();
        if (!revisions.is_empty() && heads.is_empty())
            || parents.iter().any(|parent| !revisions.contains_key(parent))
            || heads.len() > 32
        {
            return Err(DAMAGED.into());
        }
        Ok(Self { revisions, heads })
    }
    fn descends_from(&self, id: &str) -> bool {
        let mut seen = HashSet::new();
        let mut stack = self.heads.iter().collect::<Vec<_>>();
        while let Some(tip) = stack.pop() {
            if !seen.insert(&tip.name) {
                continue;
            }
            if tip.id() == id {
                return true;
            }
            stack.extend(tip.parents.iter().filter_map(|p| self.revisions.get(p)));
        }
        false
    }
}

/// An approval refers to exact preflight versions, never "whatever is there later".
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Review {
    pub local: String,
    pub sheets: u64,
    pub heads: Vec<Tip>,
    pub first: bool,
    pub key: String,
}
#[derive(Clone, Debug)]
pub(super) enum Choice {
    Local,
    Cloud(usize),
}
#[derive(Clone, Debug)]
pub(super) struct Decision(pub Review, pub Choice);

pub(super) enum Outcome {
    Current(Tip),
    Published(Tip),
    Incoming(Incoming),
    Review(Review),
}
pub(super) struct Incoming {
    staging: tempfile::TempDir,
    pub tip: Tip,
    expected: String,
}
impl Incoming {
    pub fn apply(self, store: &WriterStore) -> Result<Tip> {
        VaultBundle::apply(
            store,
            self.staging.path().join("snapshot"),
            &self.expected,
            MAX_BUNDLE_BYTES,
        )
        .map_err(err)?;
        Ok(self.tip)
    }
}

pub(super) fn run(
    store: &WriterStore,
    settings: &Settings,
    decision: Option<Decision>,
    cancel: Arc<AtomicBool>,
) -> Result<Outcome> {
    let remote: Box<dyn Remote> = if settings.ssh {
        Box::new(Vps::new(&settings.endpoint, cancel.clone())?)
    } else {
        Box::new(Drive::new(cancel.clone())?)
    };
    exchange(store, settings, &*remote, decision, &cancel)
}

fn exchange(
    store: &WriterStore,
    settings: &Settings,
    remote: &dyn Remote,
    decision: Option<Decision>,
    cancel: &AtomicBool,
) -> Result<Outcome> {
    if store.is_read_only() {
        return Err("Read-only vault · 文库只读".into());
    }
    settings.validate()?;
    let check = || {
        if cancel.load(Ordering::Acquire) {
            Err(CANCELLED.to_owned())
        } else {
            Ok(())
        }
    };
    check()?;
    let space = settings.namespace();
    let history = History::read(remote, &space)?;
    let (local, sheets) = VaultBundle::local_summary(store).map_err(err)?;
    let base = settings.base();
    let review = Review {
        local: local.clone(),
        sheets,
        heads: history.heads.clone(),
        first: base.is_none(),
        key: settings.key(),
    };
    if let Some(base) = base
        && (!history.descends_from(&base.revision)
            || history
                .revisions
                .get(&base.revision)
                .is_none_or(|t| t.digest != base.digest))
    {
        return Err("Last snapshot missing. Check account, folder or sync name · 上次同步的版本不可见，请检查账号、目录或同步名称".into());
    }
    let choice = if let Some(Decision(expected, choice)) = decision {
        if review != expected {
            return Err(CHANGED.into());
        }
        choice
    } else if let [head] = review.heads.as_slice()
        && head.digest == local
    {
        return Ok(Outcome::Current(head.clone()));
    } else if let (Some(base), [head]) = (base, review.heads.as_slice()) {
        if head.id() == base.revision {
            Choice::Local
        } else if local == base.digest {
            Choice::Cloud(0)
        } else {
            return Ok(Outcome::Review(review));
        }
    } else {
        return Ok(Outcome::Review(review));
    };
    check()?;
    let dir = tempfile::tempdir().map_err(err)?;
    let file = dir.path().join("snapshot");
    let (meta, selected) = match choice {
        Choice::Local => {
            let m = VaultBundle::create(store, &file, now_secs()).map_err(err)?;
            if m.digest != local {
                return Err(CHANGED.into());
            }
            (m, None)
        }
        Choice::Cloud(i) => {
            let tip = review.heads.get(i).ok_or(CHANGED)?;
            remote.download(&tip.name, &file, MAX_BUNDLE_BYTES)?;
            check()?;
            let m = VaultBundle::verify(&file, MAX_BUNDLE_BYTES).map_err(err)?;
            if m.sha256 != tip.sha
                || m.digest != tip.digest
                || m.sheets != tip.sheets
                || m.created_at_secs != tip.when
            {
                return Err("Snapshot integrity check failed · 快照校验失败".into());
            }
            (m, Some(tip.clone()))
        }
    };
    check()?;
    if History::read(remote, &space)?.heads != review.heads {
        return Err(CHANGED.into());
    }
    let tip = if let Some(selected) = selected
        && review.heads.len() == 1
    {
        selected
    } else {
        // Merge at most two branches per publication to stay below NAME_MAX.
        // More simultaneous writers get another explicit review on the next pass.
        let mut parents = review.heads;
        if let Choice::Cloud(i) = choice {
            parents.swap(0, i);
        }
        parents.truncate(2);
        parents.sort_by_key(Tip::id);
        let tip = Tip::build(&space, &meta, &parents)?;
        check()?;
        remote.upload(&file, &tip.name)?;
        let latest = History::read(remote, &space)?;
        if latest.heads != [tip.clone()] {
            return Err("Concurrent uploads retained. Sync again to choose a version · 已保留并发版本，请再次同步并选择".into());
        }
        tip
    };
    check()?;
    if matches!(choice, Choice::Cloud(_)) && tip.digest != local {
        Ok(Outcome::Incoming(Incoming {
            staging: dir,
            tip,
            expected: local,
        }))
    } else {
        Ok(Outcome::Published(tip))
    }
}
#[cfg(test)]
mod tests;
