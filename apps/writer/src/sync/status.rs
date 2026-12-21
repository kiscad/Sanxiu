//! A delivery receipt covers a particular logical vault, never the editor's
//! current contents by implication. Recheck locally even with networking off.
use super::*;
use writer_store::drive::VaultBundle;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Problem {
    Offline,
    Conflict,
    Failed,
}

#[derive(Default)]
pub(super) struct Observation {
    pub problem: Option<Problem>,
    local: Option<String>,
    probe: Option<Instant>,
    epoch: u64,
    inspecting: bool,
    unreadable: bool,
    unconfirmed: bool,
}

impl Observation {
    pub fn invalidate(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.unconfirmed = true;
        self.probe = None;
    }

    pub fn reset_after_transfer(&mut self) {
        self.problem = None;
        self.epoch = self.epoch.wrapping_add(1);
        self.probe = None;
        self.local = None;
        self.unconfirmed = false;
    }

    fn observe(&mut self, result: Result<String>) {
        self.unreadable = result.is_err();
        self.local = result.ok();
        self.unconfirmed = false;
    }

    fn pending(&self, confirmed: &str) -> Option<bool> {
        if self.unconfirmed {
            Some(true)
        } else {
            self.local.as_ref().map(|digest| digest != confirmed)
        }
    }
}

impl WriterWorkspace {
    pub(super) fn inspect_local(&mut self, cx: &mut Context<Self>) {
        if self.sync.busy()
            || self.saves.pending()
            || self.save_error.is_some()
            || self.backup_busy
            || self.waiting_for_save
            || self.sync.observation.inspecting
            || self
                .sync
                .observation
                .probe
                .is_some_and(|time| time.elapsed() < Duration::from_secs(2))
        {
            return;
        }
        let generation = self.generation;
        let observation = &mut self.sync.observation;
        observation.probe = Some(Instant::now());
        observation.inspecting = true;
        let epoch = observation.epoch;
        let store = self.store.clone();
        let task =
            cx.background_spawn(async move { VaultBundle::logical_digest(&store).map_err(err) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                if s.generation != generation {
                    return;
                }
                let obs = &mut s.sync.observation;
                obs.inspecting = false;
                if epoch != obs.epoch {
                    return;
                }
                let different = obs.local.as_ref() != result.as_ref().ok();
                if let Ok(local) = &result
                    && let Some(base) = s.sync.settings.base()
                {
                    if local == &base.digest {
                        s.sync.schedule.clean();
                    } else if different
                        && !obs.unconfirmed
                        && (obs.local.is_some() || !s.sync.schedule.launch_pending())
                    {
                        s.sync.schedule.saved();
                    }
                }
                let changed = different || obs.unconfirmed || obs.unreadable != result.is_err();
                obs.observe(result);
                if changed {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn delivery_label(&self) -> &'static str {
        let tr = |en, zh| self.ui.text(en, zh);
        let panel = &self.sync;
        if self.save_error.is_some() {
            return tr("Unsaved", "未保存");
        }
        if self.saves.pending() {
            return tr("Saving…", "保存中…");
        }
        if self.store.is_read_only() {
            return tr("Read only", "只读");
        }
        if panel.busy() {
            return tr("Syncing…", "同步中…");
        }
        let Some(base) = panel.settings.base() else {
            return tr("Local only", "仅存本机");
        };
        let obs = &panel.observation;
        if obs.unreadable {
            return tr("Cannot check local copy", "本机版本校验失败");
        }
        if !panel.settings.ssh && !panel.connected {
            return tr("Signed out · local only", "已退出登录 · 仅存本机");
        }
        match obs.problem {
            Some(Problem::Conflict) => return tr("Conflict · review", "冲突待处理"),
            Some(Problem::Failed) => return tr("Sync failed · retry", "同步失败 · 重试"),
            Some(Problem::Offline) => return tr("Offline · saved locally", "离线 · 已存本机"),
            None => {}
        }
        if panel.paused {
            return tr("Sync paused", "同步已暂停");
        }
        match obs.pending(&base.digest) {
            Some(true) => tr("Upload pending", "待上传"),
            Some(false) => tr("Remote confirmed", "远端已确认"),
            None => tr("Checking local copy…", "核对本机版本…"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_confirm_the_exact_durable_content_and_forget_stale_probes() {
        let mut state = Observation::default();
        assert_eq!(state.pending("A"), None);
        state.observe(Ok("A".into()));
        assert_eq!(state.pending("A"), Some(false));
        let epoch = state.epoch;
        state.invalidate();
        assert_ne!(epoch, state.epoch);
        assert_eq!(state.pending("A"), Some(true));
        state.observe(Ok("B".into()));
        state.reset_after_transfer();
        assert_eq!(state.pending("A"), None);
        state.observe(Ok("B".into()));
        assert_eq!(state.pending("A"), Some(true));
        state.observe(Err("database unavailable".into()));
        assert!(state.unreadable);
        assert_eq!(state.pending("B"), None);
    }
}
