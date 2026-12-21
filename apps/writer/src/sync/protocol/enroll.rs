//! An unbound destination has no permission to upload or resolve a fork.
//! Preview never changes either vault or the user's saved destination.
use super::*;
use branches::Sample;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::sync) enum Mode {
    Create,
    Join,
}

pub(in crate::sync) struct Details {
    pub local: Sample,
    pub remote: Option<Sample>,
}

pub(in crate::sync) fn preview(
    store: &WriterStore,
    settings: &Settings,
    mode: Mode,
    cancel: Arc<AtomicBool>,
) -> Result<(Review, Details)> {
    let remote = connect(settings, cancel.clone())?;
    inspect(store, settings, &*remote, mode, &cancel)
}

pub(super) fn inspect(
    store: &WriterStore,
    settings: &Settings,
    remote: &dyn Remote,
    mode: Mode,
    cancel: &AtomicBool,
) -> Result<(Review, Details)> {
    settings.validate()?;
    if store.is_read_only() || settings.base().is_some() {
        return Err(CHANGED.into());
    }
    if cancel.load(Ordering::Acquire) {
        return Err(CANCELLED.into());
    }
    let space = settings.namespace();
    let history = History::read(remote, &space)?;
    match (mode, history.heads.as_slice()) {
        (Mode::Join, []) => return Err(
            "No snapshot found. Check the account, folder and sync name · 未找到快照，请核对账号、目录和同步名称。本机内容未上传".into(),
        ),
        (Mode::Create, [_, ..]) => return Err(
            "This name is in use. Join the existing repository · 同步名称已存在，请加入已有仓库".into(),
        ),
        (Mode::Join, [_, _, ..]) => return Err(
            "Resolve the branches on a linked computer first · 远端有多个分支，请先在已绑定的设备上处理".into(),
        ),
        _ => {}
    }
    let (local, sheets) = VaultBundle::local_summary(store).map_err(err)?;
    let sample = Sample {
        assets: store.verify_integrity().map_err(err)? as u64,
        titles: VaultBundle::local_titles(store).map_err(err)?,
    };
    let review = Review {
        local,
        sheets,
        heads: history.heads.clone(),
        first: true,
        key: settings.key(),
        merge: None,
        other: None,
    };
    let incoming = if mode == Mode::Join {
        Some(branches::read_branch(
            store, settings, remote, &review, 0, None, cancel,
        )?)
    } else {
        Transfer {
            store,
            remote,
            history: &history,
            space: &space,
            cancel,
        }
        .unchanged()?;
        None
    };
    if VaultBundle::logical_digest(store).map_err(err)? != review.local {
        return Err(CHANGED.into());
    }
    Ok((
        review,
        Details {
            local: sample,
            remote: incoming,
        },
    ))
}
