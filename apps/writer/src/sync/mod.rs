//! Sync on startup and return, with optional periodic SSH handoff. The UI can keep
//! accepting edits during background transfers. Only a verified, still
//! applicable incoming snapshot briefly takes exclusive control of the UI.
use super::*;
use protocol::enroll::{Details, Mode};
pub(crate) use protocol::offline::browser;
use protocol::{Choice, Decision, Outcome, Result, Review, Settings, Tip, err};
use std::{
    path::Path,
    time::{Duration, Instant},
};
mod appearance;
mod branches;
mod conflicts;
mod leave;
mod protocol;
mod reading;
mod schedule;
mod status;
use status::{Observation, Problem};
mod view;

type Shell = gpui_kit::Stateful<gpui_kit::Div>;
const INTERVAL: Duration = Duration::from_secs(10);
const RETRY_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Clone, Copy)]
enum Action {
    Provider(bool),
    Connect,
    Logout,
    Check,
    Create,
    Local,
    KeepBoth,
    Notes(conflicts::Edit),
    InspectBranch(usize),
    ExportBranch(usize),
    Remote(usize),
    Confirm,
    Back,
    Cancel,
    Auto,
    OnReturn,
    Verify,
    Setup,
    Preferences(appearance::Edit),
}

enum Job {
    Preferences(protocol::appearance::Request),
    Login,
    Verify,
    Logout,
    BeforeClose,
    Preview(Mode),
    Check(Option<Box<Decision>>),
}
enum Reply {
    Preferences(protocol::appearance::Response),
    Auth,
    UnchangedOnClose,
    Preview(Box<(Review, Details)>),
    Transfer(Outcome, Option<PathBuf>),
    Applied(Tip, bool, Option<PathBuf>),
    Verified(usize, usize),
}

struct Running {
    target: Settings,
    cancel: Arc<AtomicBool>,
    applying: bool,
    auto: bool,
    closing: bool,
    sync_job: bool,
}

pub(super) struct Panel {
    settings: Settings,
    appearance: appearance::Picker,
    device: Option<String>,
    observation: Observation,
    // Selection and unsaved fields never affect a background job.
    ssh: bool,
    endpoint: Entity<InputState>,
    channel: Entity<InputState>,
    connected: bool,
    task: Option<Running>,
    leave: Option<leave::Destination>,
    leave_focus: Option<FocusHandle>,
    close_after_job: Option<saving::CloseAction>,
    timer: Option<gpui_kit::Task<()>>,
    review: Option<Review>,
    details: Option<Details>,
    pending: Option<Choice>,
    notes: conflicts::Editor,
    branches: branches::Inspector,
    message: String,
    warning: bool,
    paused: bool,
    retry_at: Option<Instant>,
    pub(super) schedule: schedule::Schedule,
    _activation: gpui_kit::Subscription,
    last_edit: Instant,
}

impl Panel {
    pub(super) fn new(vault: &Path, w: &mut Window, cx: &mut Context<WriterWorkspace>) -> Self {
        let result = Settings::path(vault).and_then(|p| Settings::load(&p));
        let warning = result.is_err();
        let message = result.as_ref().err().cloned().unwrap_or_default();
        let settings = result.unwrap_or_default();
        let mut input = |value: String, hint: &'static str| {
            cx.new(|cx| {
                let mut input = InputState::new(w, cx).placeholder(hint);
                input.set_value(value, w, cx);
                input
            })
        };
        Self {
            ssh: settings.ssh,
            endpoint: input(settings.endpoint.clone(), "user@host:/home/user/sanxiu"),
            channel: input(settings.channel.clone(), "main"),
            connected: connected(),
            device: settings.device_label(vault),
            observation: Observation::default(),
            settings,
            appearance: Default::default(),
            task: None,
            leave: None,
            leave_focus: None,
            close_after_job: None,
            timer: None,
            review: None,
            details: None,
            pending: None,
            notes: Default::default(),
            branches: Default::default(),
            message,
            warning,
            paused: false,
            retry_at: None,
            last_edit: Instant::now() - Duration::from_secs(2),
            schedule: schedule::Schedule::new(),
            _activation: cx.observe_window_activation(w, |s, w, _| {
                if w.is_window_active() {
                    s.sync.schedule.activity();
                }
            }),
        }
    }
    pub(super) fn busy(&self) -> bool {
        self.task.is_some()
    }
    pub(super) fn blocking(&self) -> bool {
        self.waiting_to_leave() || self.task.as_ref().is_some_and(|t| t.applying || t.closing)
    }
    pub(super) fn edited(&mut self) {
        self.last_edit = Instant::now();
        self.observation.invalidate();
    }
    fn auto_enabled(&self) -> bool {
        self.settings.background_allowed(self.connected) && !self.paused
    }
    fn reset(&mut self) {
        self.appearance = Default::default();
        self.review = None;
        self.details = None;
        self.pending = None;
        self.notes = Default::default();
        self.branches = Default::default();
        self.warning = false;
        self.message.clear();
    }
    fn restore_inputs(&mut self, w: &mut Window, cx: &mut Context<WriterWorkspace>) {
        self.ssh = self.settings.ssh;
        for (input, value) in [
            (&self.endpoint, &self.settings.endpoint),
            (&self.channel, &self.settings.channel),
        ] {
            if input.read(cx).value().as_str() != value {
                input.update(cx, |field, cx| field.set_value(value.clone(), w, cx));
            }
        }
    }
    pub(super) fn paused(&self) -> bool {
        self.paused && self.settings.background_allowed(self.connected)
    }
    fn inputs(&self, cx: &Context<WriterWorkspace>) -> Settings {
        let mut next = self.settings.clone();
        next.ssh = self.ssh;
        next.channel = self.channel.read(cx).value().trim().into();
        if next.ssh {
            next.endpoint = self
                .endpoint
                .read(cx)
                .value()
                .trim()
                .trim_end_matches('/')
                .into();
        } else if next.endpoint.starts_with("age+") {
            next.endpoint.clear();
        }
        if next != self.settings {
            next.require_enrollment();
        }
        next
    }
    fn store_settings(
        &mut self,
        vault: &Path,
        next: Settings,
        before_enrollment: Option<&Path>,
    ) -> Result<()> {
        if let Some(old_path) = before_enrollment {
            if let Err(error) = next.save_after_enrollment(vault, &self.settings, old_path) {
                // A first upload may leave this workspace running. Drop the
                // old in-memory binding even if the new settings could not be saved.
                self.settings = Settings::path(vault)
                    .and_then(|path| Settings::load(&path))
                    .unwrap_or_default();
                self.settings.require_enrollment();
                self.device = self.settings.device_label(vault);
                return Err(error);
            }
        } else if next != self.settings {
            let path = Settings::path(vault)?;
            if Settings::load(&path)? != self.settings {
                return Err(
                    "Settings changed. Reopen this vault · 同步设置已改变，请重新打开文库".into(),
                );
            }
            next.save(&path)?;
        } else {
            return Ok(());
        }
        self.device = next.device_label(vault);
        self.settings = next;
        Ok(())
    }
}
fn connected() -> bool {
    drive::Drive::new(Arc::default()).is_ok_and(|d| d.connected())
}

impl WriterWorkspace {
    pub(super) fn open_sync(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.prefs_tab = PrefsTab::Sync;
        self.open_preferences_dialog(w, cx);
    }
    pub(super) fn on_sync_tab(&self) -> bool {
        self.overlay == OverlayMode::PreferencesDialog && self.prefs_tab == PrefsTab::Sync
    }
    pub(super) fn cancel_sync(&mut self, cx: &mut Context<Self>) {
        if let Some(run) = &self.sync.task
            && !run.applying
        {
            run.cancel.store(true, Ordering::Release);
            self.sync.message = self.ui.text("Cancelling transfer…", "正在取消传输…").into();
            cx.notify();
        }
    }
    fn sync_error(&mut self, message: String, cx: &mut Context<Self>) {
        self.sync.reset();
        self.sync.message = message;
        self.sync.warning = true;
        if !self.on_sync_tab() {
            self.status_banner = self.sync.message.clone();
        }
        cx.notify();
    }

    fn sync_action(&mut self, action: Action, w: &mut Window, cx: &mut Context<Self>) {
        if matches!(action, Action::Cancel) {
            self.cancel_sync(cx);
            return;
        }
        if self.sync.busy() || !self.on_sync_tab() {
            return;
        }
        w.focus(&self.shell_focus, cx);
        match action {
            Action::Preferences(edit) => self.preference_action(edit, w, cx),
            Action::Provider(ssh) => {
                self.sync.ssh = ssh;
                self.sync.reset();
            }
            Action::Setup => {
                let dir = drive::config_dir();
                match dir.and_then(|dir| {
                    use std::os::unix::fs::DirBuilderExt;
                    std::fs::DirBuilder::new()
                        .recursive(true)
                        .mode(0o700)
                        .create(&dir)
                        .map_err(err)?;
                    Ok(dir)
                }) {
                    Ok(dir) => cx.open_with_system(&dir),
                    Err(e) => self.sync_error(e, cx),
                }
            }
            Action::Connect => self.start_job(Job::Login, false, w, cx),
            Action::Logout => self.start_job(Job::Logout, false, w, cx),
            Action::Back if self.sync.pending.is_some() => self.sync.pending = None,
            Action::Back => self.sync.reset(),
            Action::Notes(edit) => self.sync.edit_conflicts(edit),
            Action::InspectBranch(index) => self.inspect_branch(index, None, cx),
            Action::ExportBranch(index) => self.export_branch(index, cx),
            Action::KeepBoth => self.sync.pending = Some(Choice::KeepBoth),
            Action::Local => self.sync.pending = Some(Choice::Local),
            Action::Remote(i) => self.sync.pending = Some(Choice::Cloud(i)),
            Action::Verify => self.start_job(Job::Verify, false, w, cx),
            Action::Auto | Action::OnReturn => {
                let mut prefs = self.sync.settings.clone();
                if self.sync.inputs(cx) != prefs
                    || prefs.base().is_none()
                    || (matches!(action, Action::Auto) && !prefs.ssh)
                {
                    self.sync_error(
                        self.ui
                            .text("Sync this destination first", "请先手动同步一次此目标")
                            .into(),
                        cx,
                    );
                    return;
                }
                if matches!(action, Action::Auto) {
                    prefs.automatic = !prefs.automatic;
                } else {
                    prefs.disable_on_return = !prefs.disable_on_return;
                    if prefs.disable_on_return {
                        prefs.automatic = false;
                    } else {
                        self.sync.schedule.request();
                    }
                }
                match self.sync.store_settings(&self.data_root, prefs, None) {
                    Ok(()) => {
                        self.sync.retry_at = None;
                        self.sync.reset();
                        self.start_sync_timer(w, cx);
                    }
                    Err(e) => self.sync_error(e, cx),
                }
            }
            Action::Check | Action::Create | Action::Confirm => {
                let decision = if matches!(action, Action::Confirm) {
                    let (Some(review), Some(choice)) =
                        (self.sync.review.clone(), self.sync.pending.clone())
                    else {
                        return;
                    };
                    Some(Box::new(Decision(review, choice)))
                } else {
                    None
                };
                let next = self.sync.inputs(cx);
                if let Err(e) = next.validate() {
                    self.sync_error(e, cx);
                    return;
                }
                let job = if decision.is_none() && next.base().is_none() {
                    Job::Preview(if matches!(action, Action::Create) {
                        Mode::Create
                    } else {
                        Mode::Join
                    })
                } else if matches!(action, Action::Create) {
                    return;
                } else {
                    Job::Check(decision)
                };
                self.after_save(w, cx, move |s, w, cx| {
                    if s.on_sync_tab() && s.sync.inputs(cx) == next {
                        s.start_job(job, false, w, cx)
                    }
                });
            }
            Action::Cancel => {}
        }
        cx.notify();
    }

    pub(super) fn start_sync_timer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync.timer = None;
        if self.sync.settings.base().is_none() || self.store.is_read_only() {
            return;
        }
        self.sync.timer = Some(cx.spawn_in(window, async move |this, cx| {
            let mut initial = true;
            loop {
                if !initial {
                    cx.background_executor().timer(schedule::TICK).await;
                }
                initial = false;
                let keep = cx
                    .update(|w, cx| {
                        this.update(cx, |s, cx| {
                            if s.sync.settings.base().is_none() {
                                return false;
                            }
                            s.inspect_local(cx);
                            if !s.sync.auto_enabled() {
                                return true;
                            }
                            let due = s.sync.schedule.due(
                                !s.sync.settings.disable_on_return,
                                s.sync.settings.automatic,
                                s.sync.retry_at,
                            );
                            if due && !s.sync.busy() && !s.sync.blocking() && s.sync_idle(cx) {
                                s.start_job(Job::Check(None), true, w, cx);
                            }
                            true
                        })
                        .unwrap_or(false)
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        }));
    }

    fn sync_idle(&self, cx: &Context<Self>) -> bool {
        self.overlay == OverlayMode::None
            && !self.ui.more
            && !self.ui.diagnostics
            && self.context_menu.is_none()
            && self.renaming_group.is_none()
            && !self.dashboard.editing_keyword()
            && !self.waiting_for_save
            && !self.saves.pending()
            && !self.unsubmitted_transactions(cx)
            && self.save_error.is_none()
            && !self.has_child(cx)
            && !self.backup_busy
            && !self.importing_attachments()
            && self.sync.last_edit.elapsed() >= Duration::from_secs(2)
    }

    fn start_job(&mut self, job: Job, auto: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.sync.busy() {
            return;
        }
        if matches!(job, Job::Preview(_) | Job::Check(_) | Job::BeforeClose)
            && (self.has_child(cx)
                || self.dashboard.editing_keyword()
                || self.renaming_group.is_some()
                || self.backup_busy
                || self.store.is_read_only()
                || !self.saved(cx))
        {
            self.sync_error(
                self.ui
                    .text(
                        "Finish edits and backups in a writable vault before syncing",
                        "请在可写文库中完成编辑与备份后再同步",
                    )
                    .into(),
                cx,
            );
            return;
        }
        if matches!(job, Job::Check(_) | Job::BeforeClose) {
            self.sync.schedule.checked();
            self.sync.retry_at = None;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        if auto {
            // A background conflict must show the destination that was
            // actually compared, even if an earlier dialog left a draft.
            self.sync.restore_inputs(window, cx);
        }
        let persisted = self.sync.settings.clone();
        let settings = if !auto && matches!(job, Job::Preview(_) | Job::Check(_)) {
            self.sync.inputs(cx)
        } else {
            persisted.clone()
        };
        self.sync.reset();
        self.sync.task = Some(Running {
            target: settings.clone(),
            cancel: cancel.clone(),
            applying: false,
            auto,
            closing: matches!(job, Job::BeforeClose),
            sync_job: matches!(job, Job::Verify | Job::Check(_)),
        });
        self.sync.message = match job {
            Job::Preferences(_) => self
                .ui
                .text("Transferring selected preferences…", "正在交接偏好…"),
            Job::Verify => self.ui.text(
                "Checking this vault and remote data…",
                "正在校验本机文库和远端数据…",
            ),
            Job::Login => self.ui.text(
                "Finish signing in with your browser…",
                "请在浏览器中完成 Google 授权…",
            ),
            Job::Logout => self.ui.text("Disconnecting…", "正在断开连接…"),
            Job::BeforeClose => self.ui.text(
                "Syncing before closing… Esc to cancel",
                "正在同步最后的更改，按 Esc 取消关闭…",
            ),
            Job::Preview(_) => self.ui.text(
                "Checking the destination without uploading…",
                "正在核对仓库，不会上传本机内容…",
            ),
            Job::Check(_) => self
                .ui
                .text("Comparing and verifying snapshots…", "正在比对并校验快照…"),
        }
        .into();
        let store = self.store.clone();
        let root = self.data_root.clone();
        let generation = self.generation;
        let task = cx.background_spawn(async move {
            match job {
                Job::Preferences(request) => {
                    protocol::appearance::run(&root, &settings, request, cancel)
                        .map(Reply::Preferences)
                }
                Job::Verify => {
                    if Settings::load(&Settings::path(&root)?)? != settings {
                        return Err("Sync settings changed · 同步设置已改变".into());
                    }
                    let (local, heads) = protocol::audit(&store, &settings, cancel)?;
                    Ok(Reply::Verified(local, heads))
                }
                Job::Login => drive::Drive::new(cancel)?.connect().map(|_| Reply::Auth),
                Job::Logout => drive::Drive::new(cancel)?.disconnect().map(|_| Reply::Auth),
                Job::Preview(_) | Job::Check(_) | Job::BeforeClose => {
                    let path = Settings::path(&root)?;
                    if persisted != Settings::load(&path)? {
                        return Err("Reopen the vault · 请重新打开文库".into());
                    }
                    if let Job::Preview(mode) = job {
                        return protocol::enroll::preview(&store, &settings, mode, cancel)
                            .map(|data| Reply::Preview(Box::new(data)));
                    }
                    let decision = if let Job::Check(decision) = job {
                        decision.map(|d| *d)
                    } else {
                        let local = writer_store::drive::VaultBundle::logical_digest(&store)
                            .map_err(err)?;
                        if settings.base().is_some_and(|b| b.digest == local) {
                            return Ok(Reply::UnchangedOnClose);
                        }
                        None
                    };
                    let previous = settings.base().is_none().then_some(path);
                    protocol::run(&store, &settings, decision, cancel)
                        .map(|outcome| Reply::Transfer(outcome, previous))
                }
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let reply = task.await;
            let _ = cx.update(|w, cx| {
                this.update(cx, |s, cx| {
                    if generation == s.generation {
                        s.finish_job(reply, w, cx);
                    }
                })
            });
        })
        .detach();
        cx.notify();
    }

    fn finish_job(&mut self, reply: Result<Reply>, w: &mut Window, cx: &mut Context<Self>) {
        let queued = self.sync.close_after_job;
        self.finish_reply(reply, w, cx);
        if let Some(action) = queued
            && !self.sync.busy()
        {
            self.sync.close_after_job = None;
            self.restore_leave_focus(w, cx);
            self.close_when_safe(action, w, cx);
        }
    }

    fn finish_reply(&mut self, reply: Result<Reply>, w: &mut Window, cx: &mut Context<Self>) {
        let Some(mut run) = self.sync.task.take() else {
            return;
        };
        let auto = run.auto;
        if run.closing && run.cancel.load(Ordering::Acquire) {
            self.sync.leave = None;
            self.restore_leave_focus(w, cx);
            self.sync.schedule.request();
            self.sync_error(
                self.ui
                    .text(
                        "Close cancelled · saved locally",
                        "已取消离开，文稿已存本机",
                    )
                    .into(),
                cx,
            );
            return;
        }
        let mut reload = false;
        let mut notice = true;
        self.sync.reset();
        match reply {
            Err(mut e) => {
                if run.closing {
                    let offline = vps::retryable(&e) || drive::retryable(&e);
                    self.sync.observation.problem = Some(if offline {
                        Problem::Offline
                    } else {
                        Problem::Failed
                    });
                    if offline || protocol::retryable(&e) {
                        self.sync.retry_at = Some(Instant::now() + RETRY_INTERVAL);
                    } else {
                        self.sync.paused = true;
                    }
                    w.focus(&self.shell_focus, cx);
                } else if auto && run.applying {
                    self.focus_editor(w, cx);
                }
                if run.sync_job
                    && !run.closing
                    && run.target == self.sync.settings
                    && !run.cancel.load(Ordering::Acquire)
                {
                    let offline = vps::retryable(&e) || drive::retryable(&e);
                    self.sync.observation.problem = Some(if offline {
                        Problem::Offline
                    } else {
                        Problem::Failed
                    });
                    if offline || protocol::retryable(&e) {
                        if auto {
                            if protocol::retryable(&e) {
                                self.sync.schedule.request();
                                self.sync.retry_at = Some(Instant::now() + Duration::from_secs(5));
                                e.push_str(
                                    self.ui
                                        .text(" · Rechecking after edits", " · 编辑结束后重新核对"),
                                );
                            } else {
                                self.sync.retry_at = Some(Instant::now() + RETRY_INTERVAL);
                                e.push_str(self.ui.text(" · Retrying in 30s", " · 30 秒后重试"));
                            }
                        }
                    } else {
                        self.sync.paused = true;
                    }
                }
                self.sync_error(e, cx);
                return;
            }
            Ok(Reply::Preferences(reply)) => {
                if !run.cancel.load(Ordering::Acquire)
                    && self.on_sync_tab()
                    && run.target == self.sync.inputs(cx)
                {
                    self.finish_preferences(reply);
                }
            }
            Ok(Reply::UnchangedOnClose) => {
                self.continue_leave(w, cx);
                return;
            }
            Ok(Reply::Preview(data)) => {
                if !run.cancel.load(Ordering::Acquire)
                    && self.on_sync_tab()
                    && run.target == self.sync.inputs(cx)
                {
                    let (review, details) = *data;
                    self.sync.review = Some(review);
                    self.sync.details = Some(details);
                }
            }
            Ok(Reply::Verified(local, heads)) => {
                self.sync.message = format!(
                    "{} · {} {local} · {} {heads}",
                    self.ui.text("Integrity verified", "完整性校验通过"),
                    self.ui.text("Local assets", "本机附件"),
                    self.ui.text("Remote versions checked", "已校验远端版本数")
                );
            }
            Ok(Reply::Auth) => {
                self.sync.connected = connected();
                self.start_sync_timer(w, cx);
                self.sync.message = if self.sync.connected {
                    self.ui.text("Connected on this computer", "已在本机登录")
                } else {
                    self.ui.text(
                        "Signed out locally. Remote files kept.",
                        "本机已退出，云端文件已保留",
                    )
                }
                .into();
            }
            Ok(Reply::Transfer(Outcome::Review(review), _)) => {
                self.sync.retry_at = None;
                self.sync.observation.problem = Some(Problem::Conflict);
                self.sync.warning = !review.first || review.heads.len() > 1;
                self.sync.paused = true;
                self.sync.review = Some(review);
                self.sync.message = format!(
                    "{} · {}",
                    self.ui
                        .text("Sync paused · choose a version", "同步已暂停，请选择版本"),
                    keys::label(Cmd::Sync, cx)
                );
                if run.closing {
                    self.sync.leave = None;
                    self.sync.leave_focus = None;
                    self.focus_editor(w, cx);
                    self.open_sync(w, cx);
                }
            }
            Ok(Reply::Transfer(Outcome::Incoming(incoming), previous)) => {
                if run.cancel.load(Ordering::Acquire)
                    || (auto && !run.closing && !self.sync_idle(cx))
                    || self.unsubmitted_transactions(cx)
                    || self.has_child(cx)
                    || self.dashboard.editing_keyword()
                    || self.renaming_group.is_some()
                    || self.backup_busy
                    || !self.saved(cx)
                {
                    if auto && !run.cancel.load(Ordering::Acquire) {
                        self.sync.schedule.request();
                    }
                    if run.closing {
                        self.sync.leave = None;
                        self.restore_leave_focus(w, cx);
                    }
                    self.sync.message = self
                        .ui
                        .text("Download postponed while editing", "正在编辑，本次下载暂缓")
                        .into();
                    cx.notify();
                    return;
                }
                // Keep the editor and current transaction in agreement. Do not
                // allow edits or vault switches between the digest check and reload.
                run.applying = true;
                self.sync.task = Some(run);
                self.sync.message = self
                    .ui
                    .text(
                        "Backing up this vault and applying the verified version…",
                        "正在备份本地文库并应用已验证的版本…",
                    )
                    .into();
                self.save_state(cx);
                w.focus(&self.shell_focus, cx);
                let store = self.store.clone();
                let merged = incoming.merged;
                let task = cx.background_spawn(async move {
                    incoming
                        .apply(&store)
                        .map(|tip| Reply::Applied(tip, merged, previous))
                });
                cx.spawn_in(w, async move |this, cx| {
                    let result = task.await;
                    let _ = cx.update(|w, cx| this.update(cx, |s, cx| s.finish_job(result, w, cx)));
                })
                .detach();
                cx.notify();
                return;
            }
            Ok(outcome) => {
                self.sync.retry_at = None;
                let (tip, text, before_enrollment) = match outcome {
                    Reply::Transfer(Outcome::Current(t), previous) => {
                        notice = false;
                        (t, self.ui.text("Already in sync", "已是最新版本"), previous)
                    }
                    Reply::Transfer(Outcome::Published(t), previous) => (
                        t,
                        self.ui
                            .text("Uploaded a verified snapshot", "已上传文库快照"),
                        previous,
                    ),
                    Reply::Applied(t, merged, previous) => {
                        reload = true;
                        (
                            t,
                            if merged {
                                self.ui.text(
                                    "Notes merged · local backup saved",
                                    "已合并笔记，原文库已备份",
                                )
                            } else {
                                self.ui.text(
                                    "Updated from remote · local backup saved",
                                    "已应用远端版本，原文库已备份",
                                )
                            },
                            previous,
                        )
                    }
                    _ => unreachable!(),
                };
                self.sync.message = text.into();
                let previous = self.sync.settings.clone();
                let mut cfg = run.target;
                // Avoid writing local settings on every unchanged polling cycle.
                if cfg.base().is_none_or(|base| {
                    base.revision != tip.id()
                        || base.source != tip.source
                        || now_secs().saturating_sub(base.when) >= 60
                }) {
                    cfg.record(&tip);
                }
                if let Err(e) =
                    self.sync
                        .store_settings(&self.data_root, cfg, before_enrollment.as_deref())
                {
                    self.sync.paused = true;
                    if run.closing {
                        w.focus(&self.shell_focus, cx);
                    }
                    self.sync.observation.problem = Some(Problem::Failed);
                    let warning = if before_enrollment.is_some() {
                        self.ui.text(
                            "Check the sync destination again before publishing",
                            "同步绑定未确认，发布前请重新核对目标",
                        )
                    } else {
                        text
                    };
                    self.sync_error(format!("{warning} · {e}"), cx);
                } else {
                    self.sync.observation.reset_after_transfer();
                    if !run.closing && !reload {
                        self.inspect_local(cx);
                    }
                    if previous != self.sync.settings
                        && previous.same_destination(&self.sync.settings)
                    {
                        protocol::acknowledged(&self.store, &previous);
                    }
                    if run.closing {
                        if reload {
                            self.reload_replaced_vault(true, w, cx);
                        }
                        self.sync.paused = false;
                        self.continue_leave(w, cx);
                        return;
                    }
                    if self.sync.paused || self.sync.timer.is_none() {
                        self.sync.paused = false;
                        self.start_sync_timer(w, cx);
                    }
                }
            }
        }
        if reload {
            self.reload_replaced_vault(auto, w, cx);
        }
        if auto && notice {
            self.status_banner = self.sync.message.clone();
        }
        cx.notify();
    }

    // Rebuild both editors, their observers and undo histories even if all
    // sheet IDs and revision counters happen to match the previous vault.
    pub(super) fn reload_replaced_vault(
        &mut self,
        auto: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let generation = self.generation + 1;
        let message = self.sync.message.clone();
        let failed = self.sync.warning;
        self.delivery.cancel();
        self.sidebar_sync_task = None;
        let mut next = Self::from_store(
            self.store.clone(),
            self.repo.clone(),
            self.backups.clone(),
            self.data_root.clone(),
            false,
            w,
            cx,
        );
        next.generation = generation;
        next.restore_reading(self, w, cx);
        next.sync_continuous_stream(cx);
        next.sync.leave = self.sync.leave.take();
        if next.sync.leave.is_some() {
            w.focus(&next.shell_focus, cx);
        }
        next.sync.message = message;
        next.sync.warning = failed;
        next.sync.paused = failed;
        next.sync.schedule.checked();
        if !auto {
            next.open_sync(w, cx);
        }
        *self = next;
    }
}

// Offline commands run before any application state or active vault is opened.
pub(super) fn recovery_command(command: &str, args: &[std::ffi::OsString]) -> Result<()> {
    use protocol::offline;
    match (command, args) {
        (
            "generate-repository-key"
            | "import-repository-key"
            | "init-encrypted-ssh"
            | "encrypt-repository"
            | "archive-encrypted-repository"
            | "verify-encrypted-repository"
            | "verify-encrypted-archive"
            | "decrypt-repository"
            | "rotate-repository-key",
            args,
        ) => {
            protocol::sealed::command(command, args)?;
        }
        (
            "repository-usage" | "archive-repository" | "verify-archive" | "migrate-repository"
            | "compare-repository",
            args,
        ) => {
            offline::archive::command(command, args)?;
        }
        ("restore-bundle", [file, dir]) => {
            let db = offline::restore(Path::new(file), Path::new(dir))?;
            println!("Restored · {}", db.display());
        }
        ("export-bundle", [file, out]) => offline::export(Path::new(file), Path::new(out))?,
        ("verify-vault", [dir]) => {
            let n = WriterStore::verify_integrity_at(dir).map_err(err)?;
            println!("Verified · {n} assets");
        }
        ("recover-assets", [vault, backup]) => {
            let backup = Path::new(backup);
            let id = backup
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or("Invalid backup directory")?;
            let source =
                BackupManager::for_vault(backup.parent().ok_or("Invalid backup directory")?, true)
                    .map_err(err)?;
            let count = source.recover_vault_assets(id, vault).map_err(err)?;
            println!("Recovered · {count} assets");
        }
        ("verify-repository" | "list-repository", [dir, name]) => {
            let entries = offline::inspect(
                Path::new(dir),
                name.to_str().ok_or("Invalid sync name")?,
                command == "verify-repository",
            )?;
            for entry in entries {
                println!("{entry}");
            }
        }
        _ => return Err("Invalid recovery arguments. See writer --help".into()),
    }
    Ok(())
}
