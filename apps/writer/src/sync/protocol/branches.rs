//! Only compose branches if every pair identifies the same unique common
//! ancestor. Do not publish a successful prefix while later branches may fail.
use super::*;

impl History {
    fn shared_fork(&self) -> Option<&Tip> {
        let [first, second, ..] = self.heads.as_slice() else {
            return None;
        };
        let common = self.common(first, second)?;
        for (i, right) in self.heads.iter().enumerate().skip(2) {
            for left in &self.heads[..i] {
                if self.common(left, right)? != common {
                    return None;
                }
            }
        }
        Some(common)
    }
}

pub(super) fn reconcile(
    transfer: &Transfer<'_>,
    base: &Base,
    local: &str,
    output: &Path,
) -> Result<Option<BundleManifest>> {
    let history = transfer.history;
    let Some(ancestor) = history.shared_fork() else {
        return Ok(None);
    };
    // An unseen third writer can contribute its own offline work only if
    // that work started at the same fork. A previously published participant
    // may also reconcile when its exact reviewed head is still present.
    let published = history
        .heads
        .iter()
        .any(|t| t.id() == base.revision && t.digest == local);
    if !published && ancestor.id() != base.revision {
        return Ok(None);
    }
    let root = output.with_file_name("ancestor");
    transfer.download(ancestor, &root, true)?;
    let left = output.with_file_name("left");
    let mut heads = history.heads.iter();
    if !published && local != ancestor.digest {
        let meta = VaultBundle::create(transfer.store, &left, now_secs()).map_err(err)?;
        if meta.digest != local {
            return Err(CHANGED.into());
        }
    } else {
        transfer.download(heads.next().ok_or(DAMAGED)?, &left, true)?;
    }
    let right = output.with_file_name("right");
    // Heads are already sorted by immutable ID. All decisions are made by
    // three-way comparison; timestamps and arrival order never select a winner.
    while let Some(next) = heads.next() {
        transfer.download(next, &right, true)?;
        transfer.check()?;
        let result =
            VaultBundle::merge(&root, &left, &right, output, now_secs(), MergePolicy::Auto)
                .map_err(err)?;
        let Some(meta) = result.merged else {
            return Ok(None);
        };
        if heads.len() == 0 {
            return Ok(Some(meta));
        }
        // Bound disk use to one accumulated result and one new input.
        fs::rename(output, &left).map_err(err)?;
        fs::remove_file(&right).map_err(err)?;
    }
    Err(DAMAGED.into())
}

impl Tip {
    pub(in crate::sync) fn parent_labels(&self) -> Vec<&str> {
        self.parents.iter().map(|id| &id[..8]).collect()
    }
}

/// No Debug implementation: these verified titles can contain private text.
pub(in crate::sync) struct Sample {
    pub assets: u64,
    pub titles: Vec<String>,
}

pub(in crate::sync) fn inspect(
    store: &WriterStore,
    settings: &Settings,
    review: &Review,
    index: usize,
    output: Option<&Path>,
    cancel: Arc<AtomicBool>,
) -> Result<Sample> {
    let remote = connect(settings, cancel.clone())?;
    read_branch(store, settings, &*remote, review, index, output, &cancel)
}

pub(super) fn read_branch(
    store: &WriterStore,
    settings: &Settings,
    remote: &dyn Remote,
    review: &Review,
    index: usize,
    output: Option<&Path>,
    cancel: &AtomicBool,
) -> Result<Sample> {
    settings.validate()?;
    if settings.key() != review.key {
        return Err(CHANGED.into());
    }
    let space = settings.namespace();
    let history = History::read(remote, &space)?;
    if history.heads != review.heads {
        return Err(CHANGED.into());
    }
    let tip = history.heads.get(index).ok_or(CHANGED)?;
    let transfer = Transfer {
        store,
        remote,
        history: &history,
        space: &space,
        cancel,
    };
    transfer.check()?;
    let stage = if let Some(path) = output {
        let dir = path.parent().ok_or(DAMAGED)?;
        if path.try_exists().map_err(err)? {
            return Err("Choose a new filename · 请选择不存在的文件名".into());
        }
        if dir.canonicalize().map_err(err)?.starts_with(
            store
                .db_path()
                .parent()
                .ok_or(DAMAGED)?
                .canonicalize()
                .map_err(err)?,
        ) {
            return Err("Save outside the active vault · 请将独立包保存在当前文库之外".into());
        }
        tempfile::tempdir_in(dir).map_err(err)?
    } else {
        tempfile::tempdir().map_err(err)?
    };
    let full = stage.path().join("standalone");
    // Verify the data at the repository itself. A local dedup cache must not
    // make a damaged, otherwise unselected branch appear recoverable.
    let meta = transfer.download(tip, &full, true)?;
    let titles = VaultBundle::title_sample(&full, MAX_BUNDLE_BYTES).map_err(err)?;
    transfer.unchanged()?;
    if let Some(path) = output {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&full, fs::Permissions::from_mode(0o600)).map_err(err)?;
        File::open(&full).and_then(|f| f.sync_all()).map_err(err)?;
        transfer.check()?;
        // Same-volume no-clobber publication even if another process
        // populated the picked destination during the download.
        fs::hard_link(&full, path).map_err(err)?;
        File::open(stage.path().parent().ok_or(DAMAGED)?)
            .and_then(|d| d.sync_all())
            .map_err(err)?;
    }
    Ok(Sample {
        assets: meta.assets,
        titles,
    })
}
