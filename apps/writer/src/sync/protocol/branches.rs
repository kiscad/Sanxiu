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
