//! Every published name is a commit. A listing is sufficient to detect
//! divergent copies, even if two machines publish at the same instant.
//! No mutable "latest" pointer, clock ordering, remote deletion or live WAL.
pub(super) mod appearance;
pub(super) mod branches;
pub(super) mod enroll;
pub(super) mod offline;
mod origin;
mod recovery;
pub(super) mod sealed;
mod transfer;
use crate::{drive::Drive, now_secs, vps::Vps};
pub(super) use recovery::acknowledged;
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
use transfer::Transfer;
use writer_store::{
    backup::BackupSource,
    drive::{BundleManifest, MAX_BUNDLE_BYTES, MergePolicy, MergeReport, NoteChoices, VaultBundle},
    writer_queue::WriterStore,
};

pub(super) type Result<T> = std::result::Result<T, String>;
const CHANGED: &str = "Versions changed. Check again · 版本已变化，请重新同步";
const FUTURE_FORMAT: &str =
    "Unsupported repository format. Update Sanxiu · 仓库格式暂不支持，请更新散修";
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
    // A saved baseline authorizes startup/resume only on this machine.
    #[serde(default)]
    pub disable_on_return: bool,
    pub bases: BTreeMap<String, Base>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Base {
    pub revision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub digest: String,
    pub when: i64,
}

impl Settings {
    pub fn path(vault: &Path) -> Result<PathBuf> {
        // Only the local user's config can opt into background SSH. Merely
        // opening a downloaded Vault must never initiate a connection.
        let binding = Self::binding_key(vault, &VaultBundle::local_id(vault).map_err(err)?)?;
        Ok(crate::drive::config_dir()?
            .with_file_name("sync")
            .join(format!("{binding}.json")))
    }
    fn binding_key(vault: &Path, id: &str) -> Result<String> {
        use std::os::unix::fs::MetadataExt;
        let vault = vault.canonicalize().map_err(err)?;
        let db = vault.join("library.sqlite").metadata().map_err(err)?;
        Ok(hash(format!(
            "{}-{}-{}",
            hash(vault.as_os_str().as_encoded_bytes()),
            db.ino(),
            id
        )))
    }
    pub fn load(path: &Path) -> Result<Self> {
        match fs::read(path) {
            Ok(raw) => {
                const INVALID: &str = "Invalid local sync settings · 本机同步设置损坏";
                let cfg: Self = serde_json::from_slice(&raw).map_err(|_| INVALID)?;
                if cfg.bases.values().any(|base| {
                    base.source.as_deref().is_some_and(|id| {
                        id.len() != 12 || !id.bytes().all(|b| b.is_ascii_hexdigit())
                    }) || base.digest.len() != 64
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
        self.write(path, false)
    }
    /// A committed enrollment has a fresh local identity. Keep the previous
    /// settings check even though the destination path has changed.
    pub fn save_after_enrollment(
        &self,
        vault: &Path,
        previous: &Self,
        old_path: &Path,
    ) -> Result<()> {
        let path = Self::path(vault)?;
        if old_path == path || &Self::load(old_path)? != previous || self.base().is_none() {
            return Err(CHANGED.into());
        }
        self.write(&path, true)
    }
    fn write(&self, path: &Path, fresh: bool) -> Result<()> {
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
        if fresh {
            file.persist_noclobber(path).map_err(err)?;
        } else {
            file.persist(path).map_err(err)?;
        }
        File::open(parent).and_then(|f| f.sync_all()).map_err(err)
    }
    fn namespace(&self) -> String {
        hash(self.channel.as_bytes())[..16].to_owned()
    }
    pub(super) fn key(&self) -> String {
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
    pub fn background_allowed(&self, connected: bool) -> bool {
        self.base().is_some()
            && (self.ssh || connected)
            && (!self.disable_on_return || (self.ssh && self.automatic))
    }
    pub fn same_destination(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
    pub fn require_enrollment(&mut self) {
        self.automatic = false;
        // The draft must not carry any prior destination's publishing
        // authority into the new binding, even on a subsequent switch back.
        self.bases.clear();
    }
    pub fn base(&self) -> Option<&Base> {
        self.bases.get(&self.key())
    }
    pub fn record(&mut self, tip: &Tip) {
        self.bases.insert(
            self.key(),
            Base {
                revision: tip.id(),
                source: tip.source.clone(),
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
            Vps::new(sealed::endpoint(&self.endpoint)?.0, Arc::default())?;
        } else if self.endpoint.trim().starts_with("age+") {
            return Err(sealed::REQUIRED.into());
        }
        Ok(())
    }
}

pub(super) fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub(super) trait Remote {
    fn label_publications(&self) -> bool {
        false
    }
    fn list(&self) -> Result<Vec<String>>;
    fn verify_objects(&self, expected: &BTreeMap<String, u64>) -> Result<()> {
        let temp = tempfile::tempdir().map_err(err)?;
        for (name, len) in expected {
            let path = temp.path().join(name);
            self.download(name, &path, *len)?;
            let bytes = fs::read(path).map_err(err)?;
            if bytes.len() as u64 != *len || !name.ends_with(&format!("-{}.object", hash(bytes))) {
                return Err(DAMAGED.into());
            }
        }
        Ok(())
    }
    fn upload(&self, path: &Path, name: &str) -> Result<()>;
    fn download(&self, name: &str, path: &Path, limit: u64) -> Result<()>;
}
macro_rules! transport {
    ($ty:ty) => {
        impl Remote for $ty {
            fn label_publications(&self) -> bool {
                true
            }
            fn list(&self) -> Result<Vec<String>> {
                self.list()
            }
            fn verify_objects(&self, expected: &BTreeMap<String, u64>) -> Result<()> {
                self.verify_objects(expected)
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

#[derive(Clone, Debug)]
pub(super) struct Tip {
    pub name: String,
    pub source: Option<String>,
    parents: Vec<String>,
    pub digest: String,
    sha: String,
    indexed: bool,
    pub when: i64,
    pub sheets: u64,
}
// The immutable filename commits to all protocol data. A separate, optional
// device hint can appear or disappear without changing a reviewed revision.
impl PartialEq for Tip {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}
impl Eq for Tip {}
impl Tip {
    pub fn id(&self) -> String {
        hash(&self.name)[..32].to_owned()
    }
    fn parse(name: &str, space: &str) -> Result<Self> {
        let stem = name.strip_suffix(".bundle").ok_or(DAMAGED)?;
        let parts = stem.split('-').collect::<Vec<_>>();
        // Keep the v1 prefix. Older clients must reject an unknown index
        // rather than mistake this repository for an empty one.
        let (indexed, ns, parents, digest, sha, time, count) = match parts.as_slice() {
            ["01", ns, parents, digest, sha, time, count] => {
                (false, ns, parents, digest, sha, time, count)
            }
            ["01", ns, "02", parents, digest, sha, time, count] => {
                (true, ns, parents, digest, sha, time, count)
            }
            ["01", _, version, ..] if parts.len() == 8 && version.len() == 2 => {
                return Err(FUTURE_FORMAT.into());
            }
            _ => return Err(DAMAGED.into()),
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
            source: None,
            indexed,
            parents,
            digest: digest.to_string(),
            sha: sha.to_string(),
            when: i64::from_str_radix(time, 16).map_err(|_| DAMAGED)?,
            sheets: u64::from_str_radix(count, 16).map_err(|_| DAMAGED)?,
        })
    }
    fn build(space: &str, meta: &BundleManifest, parents: &[Self], indexed: bool) -> Result<Self> {
        let links = if parents.is_empty() {
            "0".into()
        } else {
            parents.iter().map(Self::id).collect::<String>()
        };
        Self::parse(
            &format!(
                "01-{space}-{}{links}-{}-{}-{:x}-{:x}.bundle",
                if indexed { "02-" } else { "" },
                meta.digest,
                meta.sha256,
                meta.created_at_secs,
                meta.sheets
            ),
            space,
        )
    }
}

// A future publisher must keep the namespace and file suffix visible. A
// client that cannot interpret its commits must not infer an empty channel.
fn bundle_namespace(name: &str) -> Option<(&str, &str)> {
    let (format, rest) = name.strip_suffix(".bundle")?.split_once('-')?;
    let (namespace, _) = rest.split_once('-')?;
    (format.len() == 2
        && namespace.len() == 16
        && format
            .bytes()
            .chain(namespace.bytes())
            .all(|c| c.is_ascii_hexdigit()))
    .then_some((format, namespace))
}

struct History {
    objects: HashSet<String>,
    revisions: BTreeMap<String, Tip>,
    heads: Vec<Tip>,
}
impl History {
    fn read(remote: &dyn Remote, space: &str) -> Result<Self> {
        Self::from_names(remote.list()?, space)
    }
    fn from_names(names: Vec<String>, space: &str) -> Result<Self> {
        let prefix = format!("01-{space}-");
        let mut revisions = BTreeMap::new();
        let mut parents = HashSet::new();
        let mut objects = HashSet::new();
        let object_prefix = format!("02-{space}-");
        let mut labels = BTreeMap::new();
        for name in names {
            if sealed::reserved(&name) {
                return Err(sealed::REQUIRED.into());
            }
            if name.ends_with(".origin") {
                if let Some((ns, revision, label)) = origin::parse(&name)
                    && ns == space
                {
                    labels
                        .entry(revision.to_owned())
                        .and_modify(|v| *v = None)
                        .or_insert_with(|| Some(label.to_owned()));
                }
                continue;
            }
            if name.starts_with(&object_prefix) && name.ends_with(".object") {
                if !objects.insert(name) {
                    return Err(DAMAGED.into());
                }
                continue;
            }
            if !name.starts_with(&prefix) {
                if bundle_namespace(&name).is_some_and(|(_, ns)| ns == space) {
                    return Err(FUTURE_FORMAT.into());
                }
                continue;
            }
            let tip = Tip::parse(&name, space)?;
            parents.extend(tip.parents.iter().cloned());
            if revisions.insert(tip.id(), tip).is_some() {
                return Err(DAMAGED.into());
            }
        }
        for (revision, source) in labels {
            if let Some(tip) = revisions.get_mut(&revision) {
                tip.source = source;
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
        Ok(Self {
            revisions,
            heads,
            objects,
        })
    }
    // Only a unique lowest common ancestor is safe for a three-way merge.
    fn common(&self, a: &Tip, b: &Tip) -> Option<&Tip> {
        let ancestors = |head: &Tip| {
            let mut seen = HashSet::new();
            let mut stack = vec![head.id()];
            while let Some(id) = stack.pop() {
                if seen.insert(id.clone()) {
                    stack.extend(self.revisions[&id].parents.iter().cloned());
                }
            }
            seen
        };
        let mut both = ancestors(a);
        let right = ancestors(b);
        both.retain(|id| right.contains(id));
        let mut candidates = both.clone();
        for id in &both {
            for parent in &self.revisions[id].parents {
                candidates.remove(parent);
            }
        }
        if candidates.len() != 1 {
            return None;
        }
        self.revisions.get(candidates.iter().next()?)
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
    pub merge: Option<MergeReport>,
    pub other: Option<usize>,
}
#[derive(Clone, Debug)]
pub(super) enum Choice {
    Local,
    Cloud(usize),
    KeepBoth,
    ByNote(NoteChoices),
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
    pub merged: bool,
    backup_source: BackupSource,
    staging: tempfile::TempDir,
    pub tip: Tip,
    expected: String,
}
impl Incoming {
    pub fn apply(self, store: &WriterStore) -> Result<Tip> {
        VaultBundle::apply_with_source(
            store,
            self.staging.path().join("snapshot"),
            &self.expected,
            MAX_BUNDLE_BYTES,
            self.backup_source,
        )
        .map_err(err)?;
        Ok(self.tip)
    }
}

pub(super) fn retryable(e: &str) -> bool {
    e == CHANGED || e == RACE
}
const RACE: &str = "Concurrent uploads retained. Sync again · 已保留并发版本，请再次同步";
fn connect(settings: &Settings, cancel: Arc<AtomicBool>) -> Result<Box<dyn Remote>> {
    settings.validate()?;
    if settings.ssh {
        sealed::connect(settings, cancel)
    } else {
        Ok(Box::new(Drive::new(cancel)?))
    }
}
pub(super) fn audit(
    store: &WriterStore,
    settings: &Settings,
    cancel: Arc<AtomicBool>,
) -> Result<(usize, usize)> {
    let remote = connect(settings, cancel.clone())?;
    audit_remote(store, settings, &*remote, &cancel)
}
fn audit_remote(
    store: &WriterStore,
    settings: &Settings,
    remote: &dyn Remote,
    cancel: &AtomicBool,
) -> Result<(usize, usize)> {
    let local = store.verify_integrity().map_err(err)?;
    let space = settings.namespace();
    let history = History::read(remote, &space)?;
    let tx = Transfer {
        store,
        history: &history,
        space: &space,
        remote,
        cancel,
    };
    let base = settings.base().ok_or(CHANGED)?;
    if !history.descends_from(&base.revision)
        || history.revisions[&base.revision].digest != base.digest
    {
        return Err(DAMAGED.into());
    }
    for head in &history.heads {
        let dir = tempfile::tempdir().map_err(err)?;
        tx.download(head, &dir.path().join("snapshot"), true)?;
    }
    tx.unchanged()?;
    Ok((local, history.heads.len()))
}
pub(super) fn run(
    store: &WriterStore,
    settings: &Settings,
    decision: Option<Decision>,
    cancel: Arc<AtomicBool>,
) -> Result<Outcome> {
    if settings.base().is_none() && decision.is_none() {
        return Err(CHANGED.into());
    }
    let remote = connect(settings, cancel.clone())?;
    exchange(store, settings, &*remote, decision, &cancel)
}

fn exchange(
    store: &WriterStore,
    settings: &Settings,
    remote: &dyn Remote,
    decision: Option<Decision>,
    cancel: &AtomicBool,
) -> Result<Outcome> {
    let enrolling = settings.base().is_none() && decision.is_some();
    let outcome = transfer_snapshot(store, settings, remote, decision, cancel)?;
    // Incoming joins switch identity in the same commit as their content.
    // Do this on the worker before reporting success for a first upload
    // or a join that didn't have to replace any content.
    if enrolling && matches!(outcome, Outcome::Published(_) | Outcome::Current(_)) {
        VaultBundle::renew_sync_identity(store).map_err(err)?;
    }
    Ok(outcome)
}

fn transfer_snapshot(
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
    if cancel.load(Ordering::Acquire) {
        return Err(CANCELLED.into());
    }
    let space = settings.namespace();
    let history = History::read(remote, &space)?;
    let (local, sheets) = VaultBundle::local_summary(store).map_err(err)?;
    let base = settings.base();
    let transfer = Transfer {
        remote,
        history: &history,
        space: &space,
        store,
        cancel,
    };
    let mut review = Review {
        local: local.clone(),
        sheets,
        heads: history.heads.clone(),
        first: base.is_none(),
        key: settings.key(),
        merge: None,
        other: None,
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
    let approved = decision.as_ref().map(|Decision(_, choice)| choice.clone());
    if let Some(Decision(expected, _)) = &decision
        && (expected.local != local
            || expected.heads != review.heads
            || expected.key != review.key
            || expected.first != review.first)
    {
        return Err(CHANGED.into());
    }
    if base.is_none()
        && let Some(choice) = &approved
        && !matches!(
            (choice, review.heads.as_slice()),
            (Choice::Local, []) | (Choice::Cloud(0), [_])
        )
    {
        return Err(CHANGED.into());
    }
    transfer.check()?;
    let dir = tempfile::tempdir().map_err(err)?;
    let file = dir.path().join("snapshot");
    let incoming = |tip: Tip, merged: bool, replayed: bool| {
        Outcome::Incoming(Incoming {
            staging: dir,
            expected: local.clone(),
            backup_source: if base.is_none() {
                BackupSource::BeforeJoin
            } else if decision.is_some() || replayed {
                // A previously published merge may be replayed after a crash.
                // We cannot prove that no conflict was resolved on that path.
                BackupSource::BeforeConflict
            } else {
                BackupSource::Sync
            },
            tip,
            merged,
        })
    };
    if let [head] = history.heads.as_slice() {
        if head.digest == local && approved.is_none() {
            // Never bind an unfamiliar repository solely on a filename.
            if base.is_none_or(|b| b.revision != head.id()) {
                store.verify_integrity().map_err(err)?;
                transfer.download(head, &file, true)?;
                transfer.unchanged()?;
            }
            return Ok(Outcome::Current(head.clone()));
        }
        // A successful merge can outlive the upload process or UI. When the
        // original local state is unchanged, finish that exact import once.
        if let Some(base) = base
            && approved.is_none()
            && recovery::matches(store, settings, base, &local, &history)?
        {
            transfer.download(head, &file, false)?;
            transfer.unchanged()?;
            return Ok(incoming(head.clone(), true, true));
        }
    }
    // Keep the two-party path for a participant who can preview and
    // resolve note-level differences. A third device cannot label either
    // remote branch as its local edit.
    if let Some(base) = base
        && decision.is_none()
        && history.heads.len() >= 2
        && (history.heads.len() > 2 || !history.heads.iter().any(|h| h.digest == local))
    {
        if let Some(meta) = branches::reconcile(&transfer, base, &local, &file)? {
            let tip = transfer.publish(&file, &meta, &history.heads, &local, |tip| {
                recovery::record(store, settings, &local, tip)
            })?;
            return Ok(incoming(tip, true, false));
        }
        transfer.unchanged()?;
        return Ok(Outcome::Review(review));
    }
    // A single published descendant vs. offline edits, or two concurrent
    // publications where this machine already holds one complete branch.
    let pair = match (base, history.heads.as_slice()) {
        (Some(b), [r]) if b.revision != r.id() && b.digest != local && local != r.digest => {
            Some((&history.revisions[&b.revision], 0))
        }
        (Some(_), [a, b]) if a.digest == local || b.digest == local => history
            .common(a, b)
            .map(|ancestor| (ancestor, usize::from(a.digest == local))),
        _ => None,
    };
    if let Some((ancestor, other)) = pair {
        let parent = file.with_file_name("ancestor");
        let ours = file.with_file_name("ours");
        let theirs = file.with_file_name("theirs");
        let tip = &history.heads[other];
        transfer.download(ancestor, &parent, false)?;
        transfer.download(tip, &theirs, false)?;
        if history.heads.len() == 2 {
            transfer.download(
                &history.heads[1 - other],
                &file.with_file_name("matched"),
                true,
            )?;
        }
        let m = VaultBundle::create(store, &ours, now_secs()).map_err(err)?;
        if m.digest != local {
            return Err(CHANGED.into());
        }
        transfer.check()?;
        let whole = decision
            .as_ref()
            .and_then(|d| d.0.merge.as_ref())
            .is_some_and(|m| m.structural_conflict);
        let policy = match approved {
            _ if whole => MergePolicy::Auto,
            None => MergePolicy::Auto,
            Some(Choice::Local) => MergePolicy::PreferLocal,
            Some(Choice::Cloud(i)) if i == other => MergePolicy::PreferRemote,
            Some(Choice::KeepBoth) => MergePolicy::KeepBoth,
            Some(Choice::ByNote(ref choices)) => MergePolicy::ByNote(choices.clone()),
            _ => MergePolicy::Auto,
        };
        let mut report =
            VaultBundle::merge(&parent, &ours, &theirs, &file, now_secs(), policy).map_err(err)?;
        if approved.is_some() && report.structural_conflict && !whole {
            return Err(
                "Linked changes prevent this merge · 关联结构无法安全合并，已保留双方原稿".into(),
            );
        }
        let merged = report.merged.take();
        review.other = Some(other);
        review.merge = Some(report);
        if let Some(Decision(expected, _)) = &decision
            && *expected != review
        {
            return Err(CHANGED.into());
        }
        if let Some(meta) = merged {
            let parents = &history.heads;
            let tip = if parents.len() == 1 && meta.digest == tip.digest {
                transfer.unchanged()?;
                tip.clone()
            } else {
                transfer.publish(&file, &meta, parents, &local, |tip| {
                    recovery::record(store, settings, &local, tip)
                })?
            };
            if meta.digest == local {
                return Ok(Outcome::Published(tip));
            }
            return Ok(incoming(tip, true, false));
        }
        if approved.is_none() {
            transfer.unchanged()?;
            return Ok(Outcome::Review(review));
        }
        if !review.merge.as_ref().is_some_and(|r| r.structural_conflict)
            || matches!(approved, Some(Choice::KeepBoth | Choice::ByNote(_)))
        {
            return Err(
                "Cannot safely copy this conflict · 无法安全生成冲突副本，请保留两端并手动处理"
                    .into(),
            );
        }
    }
    if let Some(Decision(expected, _)) = &decision
        && *expected != review
    {
        return Err(CHANGED.into());
    }
    let choice = if let Some(choice) = approved {
        choice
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
    transfer.check()?;
    let (meta, selected) = match choice {
        Choice::KeepBoth | Choice::ByNote(_) => return Err(CHANGED.into()),
        Choice::Local => {
            let m = VaultBundle::create(store, &file, now_secs()).map_err(err)?;
            if m.digest != local {
                return Err(CHANGED.into());
            }
            (m, None)
        }
        Choice::Cloud(i) => {
            let tip = review.heads.get(i).ok_or(CHANGED)?;
            (
                transfer.download(tip, &file, base.is_none())?,
                Some(tip.clone()),
            )
        }
    };
    let tip = if let Some(selected) = selected
        && review.heads.len() == 1
    {
        transfer.unchanged()?;
        selected
    } else {
        let mut parents = review.heads;
        if let Choice::Cloud(i) = choice {
            parents.swap(0, i);
        }
        // Verify the losing versions before incorporating them. In the
        // normal fast path the sole parent is our established base.
        if decision.is_some() {
            for (i, head) in parents.iter().enumerate() {
                if i == 0 && matches!(choice, Choice::Cloud(_)) {
                    continue;
                }
                let tmp = tempfile::tempdir().map_err(err)?;
                transfer.download(head, &tmp.path().join("retained"), true)?;
            }
        }
        transfer.publish(&file, &meta, &parents, &local, |tip| {
            if meta.digest != local && base.is_some() {
                recovery::record(store, settings, &local, tip)?;
            }
            Ok(())
        })?
    };
    if matches!(choice, Choice::Cloud(_)) && tip.digest != local {
        Ok(incoming(tip, false, false))
    } else if base.is_none() && matches!(choice, Choice::Cloud(_)) {
        // An approved join with identical content did not upload anything.
        Ok(Outcome::Current(tip))
    } else {
        Ok(Outcome::Published(tip))
    }
}

#[cfg(test)]
mod tests;
