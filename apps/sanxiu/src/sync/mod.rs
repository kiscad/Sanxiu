//! Minimalist Tailscale LAN P2P sync controller for Sanxiu.
//!
//! Responsibilities:
//! - Runs an embedded `P2pServer` on `0.0.0.0:<port>` while the vault is open.
//! - Low-frequency automatic sync (minimum 2-minute interval, 5-minute heartbeat) tailored
//!   for single-user multi-device workflows.
//! - Silently handles sleeping/offline peers with per-peer exponential backoff — never
//!   raises false "Sync issue" alarms and never blocks closing the window or quitting.
mod view;

use super::*;
use crate::saving::CloseAction;
use gpui_kit::{Div, Stateful};
use sanxiu_sync::{
    ApplyResult, DEFAULT_PORT, LocalSyncState, P2pServer, PeerConfig, RelayState, ServerEvent,
    SyncError, SyncErrorKind, TailscalePeer, discover_tailscale_peers, load_local_state,
    normalize_peer_addr, save_local_state, save_user_config, sync_with_peer,
    sync_with_peer_cancellable, update_local_relay,
};
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

const MIN_AUTO_SYNC_INTERVAL_SECS: u64 = 120;
const AWAY_HANDOFF_SECS: u64 = 120;
const SAVE_DEBOUNCE_SECS: u64 = 15;
const HEARTBEAT_SECS: u64 = 300;
const OFFLINE_BACKOFF_BASE_SECS: u64 = 300;
const OFFLINE_BACKOFF_MAX_SECS: u64 = 1800;

#[derive(Clone, Debug)]
pub(crate) enum PeerHealth {
    Online,
    Offline {
        consecutive_failures: u32,
        next_retry_at: Instant,
    },
    LibraryMismatch {
        _detail: String,
    },
    Error {
        _detail: String,
        next_retry_at: Instant,
    },
}

pub(crate) struct Panel {
    pub(crate) config: LocalSyncState,
    config_version: u64,
    pub(crate) sync_lock: Arc<Mutex<()>>,
    server: Option<P2pServer>,
    events: Arc<Mutex<VecDeque<ServerEvent>>>,
    /// Network sync is in flight (cancellable, never blocks UI or app exit).
    pub(crate) network_active: bool,
    /// Brief local atomic vault mutation is in progress.
    pub(crate) applying_local: bool,
    cancel: Arc<AtomicBool>,
    pub(crate) pending_close: Option<CloseAction>,
    pub(crate) message: String,
    pub(crate) warning: bool,
    pub(crate) local_error: bool,
    pub(crate) peer_health: HashMap<String, PeerHealth>,
    pub(crate) last_sync_at: Option<Instant>,
    pub(crate) last_edit: Instant,
    pending_push: bool,
    /// A peer requested a pull; unlike local edits, this is not gated by auto-sync.
    pending_pull: bool,
    /// Active note whose remote replacement is waiting for local edits to settle.
    pending_reload: Option<NoteId>,
    deactivated_at: Option<Instant>,
    pub(crate) allow_handoff: bool,
    pub(crate) discovered: Vec<TailscalePeer>,
    pub(crate) discovering: bool,
    pub(crate) device_name_input: Entity<InputState>,
    pub(crate) port_input: Entity<InputState>,
    pub(crate) peer_addr_input: Entity<InputState>,
    pub(crate) peer_name_input: Entity<InputState>,
    timer: Option<gpui_kit::Task<()>>,
    _activation: gpui_kit::Subscription,
}

impl Panel {
    pub(crate) fn new(
        data_root: &Path,
        window: &mut Window,
        cx: &mut Context<WriterWorkspace>,
    ) -> Self {
        let config = load_local_state(data_root).unwrap_or_default();
        let device_name_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("设备名称 (e.g. MacBook Pro)");
            s.set_value(config.device_name.clone(), window, cx);
            s
        });
        let port_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder(DEFAULT_PORT.to_string());
            s.set_value(config.listen_port.to_string(), window, cx);
            s
        });
        let peer_addr_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Tailscale 主机名或 IP (如 mac-mini:47321)")
        });
        let peer_name_input = cx.new(|cx| InputState::new(window, cx).placeholder("设备备注名"));

        let activation = cx.observe_window_activation(window, |ws, w, cx| {
            if w.is_window_active() {
                let away = ws
                    .sync
                    .deactivated_at
                    .take()
                    .map(|t| t.elapsed())
                    .unwrap_or_default();
                let min_interval_ok = ws.sync.last_sync_at.is_none_or(|t| {
                    t.elapsed() >= Duration::from_secs(MIN_AUTO_SYNC_INTERVAL_SECS)
                });
                if away >= Duration::from_secs(AWAY_HANDOFF_SECS)
                    && min_interval_ok
                    && ws.sync.config.auto_sync
                    && ws.sync.has_enabled_peers()
                    && ws.background_sync_ready(cx)
                    && ws.sync.last_edit.elapsed() >= Duration::from_secs(SAVE_DEBOUNCE_SECS)
                {
                    ws.sync.reset_offline_backoff();
                    ws.sync.allow_handoff = true;
                    ws.trigger_p2p_sync(false, cx);
                }
            } else {
                ws.sync.deactivated_at = Some(Instant::now());
            }
        });

        Self {
            config,
            config_version: 0,
            sync_lock: Arc::new(Mutex::new(())),
            server: None,
            events: Arc::new(Mutex::new(VecDeque::new())),
            network_active: false,
            applying_local: false,
            cancel: Arc::new(AtomicBool::new(false)),
            pending_close: None,
            message: String::new(),
            warning: false,
            local_error: false,
            peer_health: HashMap::new(),
            last_sync_at: None,
            last_edit: Instant::now(),
            pending_push: false,
            pending_pull: false,
            pending_reload: None,
            deactivated_at: None,
            allow_handoff: true,
            discovered: Vec::new(),
            discovering: false,
            device_name_input,
            port_input,
            peer_addr_input,
            peer_name_input,
            timer: None,
            _activation: activation,
        }
    }

    /// True ONLY when a brief local vault commit is in progress (never true for network waits).
    pub(crate) fn busy(&self) -> bool {
        self.applying_local
    }

    /// True when either network sync or local apply is active (for UI status indicators).
    pub(crate) fn syncing(&self) -> bool {
        self.network_active || self.applying_local
    }

    /// Cooperatively cancel any in-flight network sync immediately.
    pub(crate) fn cancel_network(&mut self) {
        self.cancel.store(true, Ordering::Release);
        self.network_active = false;
    }

    pub(crate) fn reset_offline_backoff(&mut self) {
        let now = Instant::now();
        for health in self.peer_health.values_mut() {
            match health {
                PeerHealth::Offline { next_retry_at, .. }
                | PeerHealth::Error { next_retry_at, .. } => {
                    *next_retry_at = now;
                }
                _ => {}
            }
        }
    }

    pub(crate) fn blocking(&self) -> bool {
        false
    }

    pub(crate) fn waiting_to_leave(&self) -> bool {
        self.pending_close.is_some()
    }

    pub(crate) fn has_enabled_peers(&self) -> bool {
        self.config.peers.iter().any(|p| p.enabled)
    }

    pub(crate) fn edited(&mut self) {
        self.last_edit = Instant::now();
        self.pending_push = true;
        self.allow_handoff = false;
    }

    pub(crate) fn saved(&mut self) {
        self.pending_push = true;
    }

    pub(crate) fn activity(&mut self) {
        self.allow_handoff = false;
    }

    pub(crate) fn server_port(&self) -> Option<u16> {
        self.server.as_ref().map(|s| s.local_addr().port())
    }
}

impl WriterWorkspace {
    pub(super) fn open_sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.prefs_tab = PrefsTab::Sync;
        self.open_preferences_dialog(window, cx);
        self.refresh_tailscale_discovery(cx);
    }

    pub(crate) fn sync_shield(&self, root: Stateful<Div>, _cx: &Context<Self>) -> Stateful<Div> {
        root
    }

    pub(super) fn delivery_label(&self) -> String {
        if self.sync.syncing() {
            return self.ui.text("Syncing…", "正在同步…").into();
        }
        let enabled = self.sync.config.peers.iter().filter(|p| p.enabled).count();
        if enabled == 0 {
            return self.ui.text("Local", "本地").into();
        }
        if self.sync.local_error {
            return self.ui.text("Sync issue", "同步异常").into();
        }
        if self.ui.chinese {
            format!("P2P · {enabled} 台")
        } else {
            format!("P2P · {enabled}")
        }
    }

    /// Start the embedded P2P TCP server and low-frequency background auto-sync loop.
    pub(super) fn start_sync_timer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync.timer = None;
        self.restart_p2p_server();
        if self.store.is_read_only() {
            return;
        }
        self.sync.timer = Some(cx.spawn_in(window, async move |this, cx| {
            // Brief settle delay, then run startup sync (with handoff enabled until user interacts).
            cx.background_executor()
                .timer(Duration::from_millis(500))
                .await;
            let _ = this.update(cx, |s, cx| {
                if s.sync.config.auto_sync
                    && s.sync.has_enabled_peers()
                    && s.background_sync_ready(cx)
                {
                    s.trigger_p2p_sync(false, cx);
                }
            });

            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let ok = cx.update(|w, cx| {
                    this.update(cx, |s, cx| {
                        if let Some(action) = s.sync.pending_close
                            && !s.sync.busy()
                        {
                            s.sync.pending_close = None;
                            s.close_when_safe(action, w, cx);
                            return;
                        }
                        s.apply_pending_p2p_reload(cx);
                        s.drain_p2p_server_events(cx);

                        if s.sync.syncing()
                            || s.sync.pending_close.is_some()
                            || !s.sync.has_enabled_peers()
                            || (!s.sync.config.auto_sync && !s.sync.pending_pull)
                        {
                            return;
                        }
                        let min_interval_ok = s.sync.last_sync_at.is_none_or(|t| {
                            t.elapsed() >= Duration::from_secs(MIN_AUTO_SYNC_INTERVAL_SECS)
                        });
                        if !min_interval_ok {
                            return;
                        }
                        let idle_for_sync = s.sync.last_edit.elapsed()
                            >= Duration::from_secs(SAVE_DEBOUNCE_SECS)
                            && s.background_sync_ready(cx);
                        let pull_due = s.sync.pending_pull && idle_for_sync;
                        let push_due =
                            s.sync.config.auto_sync && s.sync.pending_push && idle_for_sync;
                        let heartbeat_due = s.sync.config.auto_sync
                            && idle_for_sync
                            && s.sync
                                .last_sync_at
                                .is_none_or(|t| t.elapsed() >= Duration::from_secs(HEARTBEAT_SECS));
                        if pull_due || push_due || heartbeat_due {
                            s.sync.pending_push = false;
                            s.trigger_p2p_sync(false, cx);
                        }
                    })
                });
                if ok.is_err() || ok.as_ref().is_ok_and(|inner| inner.is_err()) {
                    break;
                }
            }
        }));
    }

    pub(super) fn restart_p2p_server(&mut self) {
        self.sync.server = None;
        if self.store.is_read_only() {
            return;
        }
        let port = self.sync.config.listen_port;
        let bind_addr = format!("0.0.0.0:{port}");
        let events = Arc::clone(&self.sync.events);
        let cb = Arc::new(move |ev: ServerEvent| {
            if let Ok(mut q) = events.lock() {
                q.push_back(ev);
            }
        });
        match P2pServer::start(
            &bind_addr,
            Arc::clone(&self.store),
            Arc::clone(&self.sync.sync_lock),
            cb,
        ) {
            Ok(srv) => {
                self.sync.server = Some(srv);
                self.sync.local_error = false;
            }
            Err(err) => {
                tracing::warn!(%bind_addr, %err, "p2p listener failed to bind");
                self.sync.local_error = true;
                self.sync.warning = true;
                self.sync.message = if self.ui.chinese {
                    format!("端口 {port} 监听失败：{err}")
                } else {
                    format!("Failed to listen on port {port}: {err}")
                };
            }
        }
    }

    fn drain_p2p_server_events(&mut self, cx: &mut Context<Self>) {
        let mut drained = Vec::new();
        if let Ok(mut q) = self.sync.events.lock() {
            while let Some(ev) = q.pop_front() {
                drained.push(ev);
            }
        }
        if drained.is_empty() {
            return;
        }
        let mut trigger_pull = false;
        for ev in drained {
            match ev {
                ServerEvent::Synced(res) => {
                    self.sync.last_sync_at = Some(Instant::now());
                    self.sync.reset_offline_backoff();
                    if let Ok(cfg) = load_local_state(&self.data_root) {
                        self.sync.config = cfg;
                    }
                    self.apply_p2p_result(res, cx);
                }
                ServerEvent::Notify { .. } => {
                    self.sync.reset_offline_backoff();
                    trigger_pull = true;
                }
                ServerEvent::Error(e) => {
                    tracing::debug!(error = %e, "p2p incoming connection error");
                }
            }
        }
        if trigger_pull && !self.sync.syncing() && self.sync.has_enabled_peers() {
            let min_interval_ok = self.sync.last_sync_at.is_none_or(|t| {
                t.elapsed() >= Duration::from_secs(MIN_AUTO_SYNC_INTERVAL_SECS)
            });
            if min_interval_ok
                && self.background_sync_ready(cx)
                && self.sync.last_edit.elapsed() >= Duration::from_secs(SAVE_DEBOUNCE_SECS)
            {
                self.trigger_p2p_sync(false, cx);
            } else {
                self.sync.pending_pull = true;
            }
        }
    }

    pub(super) fn trigger_p2p_sync(&mut self, manual: bool, cx: &mut Context<Self>) {
        if self.sync.syncing() || self.store.is_read_only() || self.sync.pending_close.is_some() {
            return;
        }
        if manual {
            self.sync.reset_offline_backoff();
        }
        let now = Instant::now();
        let all_enabled: Vec<PeerConfig> = self
            .sync
            .config
            .peers
            .iter()
            .filter(|p| p.enabled)
            .cloned()
            .collect();
        if all_enabled.is_empty() {
            if manual {
                self.sync.warning = true;
                self.sync.message = self
                    .ui
                    .text(
                        "Add at least one peer device first",
                        "请先添加至少一台同步设备",
                    )
                    .into();
                cx.notify();
            }
            return;
        }

        let peers: Vec<PeerConfig> = if manual {
            all_enabled
        } else {
            all_enabled
                .into_iter()
                .filter(|p| {
                    let key = normalize_peer_addr(&p.address);
                    match self.sync.peer_health.get(&key) {
                        None | Some(PeerHealth::Online) => true,
                        Some(PeerHealth::LibraryMismatch { .. }) => false,
                        Some(PeerHealth::Offline { next_retry_at, .. })
                        | Some(PeerHealth::Error { next_retry_at, .. }) => now >= *next_retry_at,
                    }
                })
                .collect()
        };
        if peers.is_empty() {
            // All enabled peers are in quiet backoff or paused; nothing to do right now.
            self.sync.last_sync_at = Some(now);
            return;
        }

        self.sync.pending_pull = false;

        // Capture latest workspace relay in memory; persist it on the background thread
        // so the UI thread never blocks on writer locks or fsync during editing.
        let relay_snapshot = self
            .current_workspace_state(cx)
            .map(|ws| (ws, self.layout_snapshot(cx)));

        let cancel = Arc::new(AtomicBool::new(false));
        self.sync.cancel = Arc::clone(&cancel);
        self.sync.network_active = true;
        if manual {
            self.sync.warning = false;
            self.sync.message = self.ui.text("Syncing with peers…", "正在与局域网设备同步…").into();
        }
        cx.notify();

        let store = Arc::clone(&self.store);
        let lock = Arc::clone(&self.sync.sync_lock);
        let generation = self.generation;
        let config_version = self.sync.config_version;
        let chinese = self.ui.chinese;

        let cancel_bg = Arc::clone(&cancel);
        cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_spawn(async move {
                    if cancel_bg.load(Ordering::Acquire) {
                        return (Vec::new(), None);
                    }
                    if let Some((ws, extras)) = relay_snapshot {
                        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                        let _ = update_local_relay(&store, &ws, Some(&extras));
                    }
                    // Run peer syncs concurrently so one sleeping/offline peer never delays online peers.
                    let outcomes: Vec<(String, String, Result<ApplyResult, SyncError>)> =
                        std::thread::scope(|scope| {
                            let handles: Vec<_> = peers
                                .iter()
                                .map(|peer| {
                                    let store = Arc::clone(&store);
                                    let lock = Arc::clone(&lock);
                                    let cancel = Arc::clone(&cancel_bg);
                                    let addr = peer.address.clone();
                                    let name = peer.name.clone();
                                    scope.spawn(move || {
                                        let res = sync_with_peer_cancellable(
                                            &store,
                                            &addr,
                                            &lock,
                                            Some(&cancel),
                                        );
                                        (normalize_peer_addr(&addr), name, res)
                                    })
                                })
                                .collect();
                            handles
                                .into_iter()
                                .filter_map(|h| h.join().ok())
                                .collect()
                        });
                    let refreshed = if cancel_bg.load(Ordering::Acquire) {
                        None
                    } else {
                        load_local_state(store.vault_root()).ok()
                    };
                    (outcomes, refreshed)
                })
                .await;

            let _ = this.update(cx, |s, cx| {
                if s.generation != generation {
                    return;
                }
                let was_cancelled = cancel.load(Ordering::Acquire);
                s.sync.network_active = false;
                if was_cancelled {
                    cx.notify();
                    return;
                }
                let (outcomes, refreshed) = outcome;
                let now = Instant::now();
                s.sync.last_sync_at = Some(now);
                if let Some(cfg) = refreshed
                    && s.sync.config_version == config_version
                {
                    s.sync.config = cfg;
                }

                let mut total_changes = 0usize;
                let mut succeeded = 0usize;
                let mut offline_names: Vec<String> = Vec::new();
                let mut serious_error: Option<(String, String)> = None;

                for (norm_addr, peer_name, res) in outcomes {
                    match res {
                        Ok(apply) => {
                            succeeded += 1;
                            s.sync.peer_health.insert(norm_addr, PeerHealth::Online);
                            if apply.any_local_change() {
                                total_changes += 1;
                            }
                            s.sync.applying_local = true;
                            s.apply_p2p_result(apply, cx);
                            s.sync.applying_local = false;
                        }
                        Err(err) => match err.kind {
                            SyncErrorKind::Cancelled => {}
                            SyncErrorKind::Offline | SyncErrorKind::PeerBusy => {
                                let prev_fails = match s.sync.peer_health.get(&norm_addr) {
                                    Some(PeerHealth::Offline {
                                        consecutive_failures, ..
                                    }) => *consecutive_failures,
                                    _ => 0,
                                };
                                let fails = prev_fails.saturating_add(1);
                                let shift = (fails - 1).min(3);
                                let delay = (OFFLINE_BACKOFF_BASE_SECS << shift)
                                    .min(OFFLINE_BACKOFF_MAX_SECS);
                                s.sync.peer_health.insert(
                                    norm_addr,
                                    PeerHealth::Offline {
                                        consecutive_failures: fails,
                                        next_retry_at: now + Duration::from_secs(delay),
                                    },
                                );
                                offline_names.push(peer_name);
                            }
                            SyncErrorKind::LibraryMismatch => {
                                s.sync.peer_health.insert(
                                    norm_addr,
                                    PeerHealth::LibraryMismatch {
                                        _detail: err.detail.clone(),
                                    },
                                );
                                if serious_error.is_none() {
                                    serious_error = Some((peer_name, err.detail));
                                }
                            }
                            SyncErrorKind::ProtocolMismatch | SyncErrorKind::LocalError => {
                                s.sync.peer_health.insert(
                                    norm_addr,
                                    PeerHealth::Error {
                                        _detail: err.detail.clone(),
                                        next_retry_at: now + Duration::from_secs(HEARTBEAT_SECS),
                                    },
                                );
                                if serious_error.is_none() {
                                    serious_error = Some((peer_name, err.detail));
                                }
                            }
                        },
                    }
                }

                // Never mark toolbar as "Sync issue" just because a peer is sleeping/offline!
                if let Some((name, detail)) = serious_error {
                    s.sync.warning = true;
                    s.sync.message = if chinese {
                        format!("{name} 同步受阻：{detail}")
                    } else {
                        format!("{name} sync blocked: {detail}")
                    };
                } else if succeeded > 0 {
                    s.sync.warning = false;
                    s.sync.message = if total_changes > 0 {
                        if chinese {
                            "同步完成 · 已更新本地文库".into()
                        } else {
                            "Sync complete · updated local vault".into()
                        }
                    } else if manual {
                        if chinese {
                            "已是最新状态".into()
                        } else {
                            "Already up to date".into()
                        }
                    } else {
                        String::new()
                    };
                } else if manual && !offline_names.is_empty() {
                    s.sync.warning = false;
                    s.sync.message = if chinese {
                        format!("{} 当前离线或休眠，上线后将自动同步", offline_names[0])
                    } else {
                        format!("{} is offline or asleep; will sync when back online", offline_names[0])
                    };
                } else {
                    s.sync.warning = false;
                    if !manual {
                        s.sync.message.clear();
                    }
                }
                // After startup sync finishes once, don't keep auto-handoff armed indefinitely.
                s.sync.allow_handoff = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn current_workspace_state(&self, cx: &Context<Self>) -> Option<WorkspaceState> {
        let caret_byte = self.editor_session.read(cx).selection.head.0;
        Some(WorkspaceState {
            active_group_id: self.active_group_id.clone(),
            active_sheet_id: self.active_sheet_id.clone(),
            caret_byte,
            show_library: self
                .hidden_restore_stack
                .as_ref()
                .map_or(self.show_library, |s| s.show_library),
            show_sheet_list: self
                .hidden_restore_stack
                .as_ref()
                .map_or(self.show_sheet_list, |s| s.show_sheet_list),
        })
    }

    /// Surgically hot-reload changed domains in place without destroying the workspace,
    /// and apply automatic handoff ONLY when `allow_handoff` is true (launch / >= 30s away).
    fn apply_p2p_result(&mut self, res: ApplyResult, cx: &mut Context<Self>) {
        if res.any_local_change() {
            self.refresh_lists();
            self.rebuild_project_layouts();
            self.invalidate_quick_open();

            // Hot-reload active sheet in place if it changed remotely. If the
            // user resumed typing while the network request was in flight, keep
            // the exact note ID and retry without ever flushing on the UI thread.
            if let Some(active_id) = self.active_sheet_id.clone()
                && res.notes_changed.iter().any(|id| id == &active_id.0)
            {
                self.sync.pending_reload = Some(active_id);
            }
            self.apply_pending_p2p_reload(cx);

            self.sync_continuous_stream(cx);

            if res.prefs_changed {
                self.prefs = WriterPreferences::load_from_vault(&self.data_root);
                self.apply_preferences_to_ui(false, cx);
            }

            if !res.conflicts_created.is_empty() {
                let n = res.conflicts_created.len();
                self.status_banner = if self.ui.chinese {
                    format!("同步保留了 {n} 份冲突副本，未丢失任何内容")
                } else {
                    format!("Preserved {n} conflict copy(ies) without data loss")
                };
            }
        }

        // Automatic handoff ONLY on launch or return after >= 30s away (never forcibly switch while working!).
        if let Some(relay) = res.relay_update
            && self.sync.allow_handoff
            && self.background_sync_ready(cx)
            && !self.has_child(cx)
            && self.overlay == OverlayMode::None
        {
            self.sync.allow_handoff = false;
            self.apply_handoff_relay(relay, cx);
        }

        cx.notify();
    }

    fn apply_pending_p2p_reload(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.sync.pending_reload.clone() else {
            return;
        };
        if self.active_sheet_id.as_ref() != Some(&id) {
            // Opening another note already loaded its latest committed snapshot.
            self.sync.pending_reload = None;
            return;
        }
        if self.sync.applying_local
            || !self.background_sync_ready(cx)
            || self.editor_session.read(cx).has_pending_input()
        {
            return;
        }

        // This is a one-shot refresh. A later remote update will enqueue it again
        // if storage cannot currently provide a readable snapshot.
        self.sync.pending_reload = None;
        if let Ok(fresh) = self.store.load_sheet(&id) {
            let old_caret = self.editor_session.read(cx).selection.head.0;
            self.editor_session.update(cx, |sess, cx| {
                sess.switch_sheet(fresh);
                let clamped = sess
                    .snapshot
                    .text_string()
                    .floor_char_boundary(old_caret.min(sess.snapshot.len_bytes()));
                sess.selection = Selection::caret(ByteOffset(clamped));
                cx.notify();
            });
            self.sync_continuous_stream(cx);
        }
    }

    fn apply_handoff_relay(&mut self, relay: RelayState, cx: &mut Context<Self>) {
        let Some(target_sheet) = relay.workspace.active_sheet_id.clone() else {
            return;
        };
        if self.store.load_sheet(&target_sheet).is_err() {
            return;
        }
        let target_group = relay.workspace.active_group_id.clone();
        if self.groups.iter().any(|g| g.id == target_group) {
            self.active_group_id = target_group.clone();
            self.library_view = LibraryFilterView::Group(target_group);
            self.sheet_filter_off();
            self.refresh_lists();
        }
        self.open_sheet(target_sheet.clone(), cx);
        self.editor_session.update(cx, |sess, cx| {
            let valid_exact = relay
                .active_content_id
                .is_none_or(|cid| cid == sess.snapshot.content_id());
            if valid_exact {
                let pos = sess
                    .snapshot
                    .text_string()
                    .floor_char_boundary(relay.workspace.caret_byte.min(sess.snapshot.len_bytes()));
                sess.selection = Selection::caret(ByteOffset(pos));
                cx.notify();
            }
        });
        if let Some(extras) = relay.extras {
            self.restore_layout(extras, cx);
        }
        let title = if relay.active_title.trim().is_empty() {
            sanxiu_sync::sheet_title(&self.store, &target_sheet)
        } else {
            relay.active_title
        };
        self.status_banner = if self.ui.chinese {
            format!("已接力自 {} · 《{}》", relay.device_name, title)
        } else {
            format!("Handed off from {} · {}", relay.device_name, title)
        };
    }

    pub(super) fn refresh_tailscale_discovery(&mut self, cx: &mut Context<Self>) {
        if self.sync.discovering {
            return;
        }
        self.sync.discovering = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let peers = cx
                .background_spawn(async move { discover_tailscale_peers() })
                .await;
            let _ = this.update(cx, |s, cx| {
                s.sync.discovered = peers;
                s.sync.discovering = false;
                cx.notify();
            });
        })
        .detach();
    }

    /// Persist only user-editable sync settings without clobbering causal state
    /// (`notes`, `groups`, `tombstones`, `synced_library_id`) updated by background sync.
    /// Never blocks the UI thread if `sync_lock` is currently held.
    fn persist_p2p_user_config(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        self.sync.config_version = self.sync.config_version.wrapping_add(1);
        let version = self.sync.config_version;
        let root = self.data_root.clone();
        let snapshot = self.sync.config.clone();
        if let Ok(_guard) = self.sync.sync_lock.try_lock() {
            let merged = save_user_config(&root, &snapshot).map_err(|e| e.to_string())?;
            self.sync.config = merged;
            return Ok(());
        }
        let lock = Arc::clone(&self.sync.sync_lock);
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            let saved = cx
                .background_spawn(async move {
                    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                    save_user_config(&root, &snapshot).ok()
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                if s.generation == generation
                    && s.sync.config_version == version
                    && let Some(merged) = saved
                {
                    s.sync.config = merged;
                    cx.notify();
                }
            });
        })
        .detach();
        Ok(())
    }

    pub(super) fn save_p2p_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self
            .sync
            .device_name_input
            .read(cx)
            .value()
            .trim()
            .to_owned();
        let port_raw = self.sync.port_input.read(cx).value().trim().to_owned();

        let port = port_raw.parse::<u16>().unwrap_or(DEFAULT_PORT);
        if !name.is_empty() {
            self.sync.config.device_name = name;
        }
        let port_changed = self.sync.config.listen_port != port;
        self.sync.config.listen_port = port;
        if let Err(err) = self.persist_p2p_user_config(cx) {
            self.sync.warning = true;
            self.sync.message = format!("保存同步配置失败：{err}");
        } else {
            self.sync.warning = false;
            self.sync.message = self.ui.text("Sync settings saved", "同步配置已保存").into();
            if port_changed || self.sync.server.is_none() {
                self.restart_p2p_server();
            }
            self.sync.port_input.update(cx, |i, cx| {
                i.set_value(port.to_string(), window, cx);
            });
        }
        cx.notify();
    }

    pub(super) fn toggle_p2p_auto_sync(&mut self, cx: &mut Context<Self>) {
        self.sync.config.auto_sync = !self.sync.config.auto_sync;
        let _ = self.persist_p2p_user_config(cx);
        cx.notify();
    }

    pub(super) fn add_p2p_peer(
        &mut self,
        raw_addr: String,
        raw_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let addr = normalize_peer_addr(&raw_addr);
        if addr.is_empty() {
            self.sync.warning = true;
            self.sync.message = self
                .ui
                .text("Enter a Tailscale hostname or IP", "请输入 Tailscale 主机名或 IP")
                .into();
            cx.notify();
            return;
        }
        if self
            .sync
            .config
            .peers
            .iter()
            .any(|p| normalize_peer_addr(&p.address) == addr)
        {
            self.sync.message = self.ui.text("Peer already added", "该设备已在列表中").into();
            cx.notify();
            return;
        }
        let name = if raw_name.trim().is_empty() {
            addr.split(':').next().unwrap_or(&addr).to_owned()
        } else {
            raw_name.trim().to_owned()
        };
        self.sync.config.peers.push(PeerConfig {
            address: addr,
            name,
            enabled: true,
            last_sync_ms: 0,
            last_peer_device_id: None,
        });
        let _ = self.persist_p2p_user_config(cx);
        self.sync
            .peer_addr_input
            .update(cx, |i, cx| i.set_value(String::new(), window, cx));
        self.sync
            .peer_name_input
            .update(cx, |i, cx| i.set_value(String::new(), window, cx));
        self.sync.warning = false;
        self.sync.message = self.ui.text("Peer added", "已添加设备").into();
        cx.notify();
        self.after_save(window, cx, |s, _, cx| {
            s.trigger_p2p_sync(true, cx);
        });
    }

    pub(super) fn toggle_p2p_peer(&mut self, idx: usize, cx: &mut Context<Self>) {
        if let Some(peer) = self.sync.config.peers.get_mut(idx) {
            peer.enabled = !peer.enabled;
            let _ = self.persist_p2p_user_config(cx);
            cx.notify();
        }
    }

    pub(super) fn remove_p2p_peer(&mut self, idx: usize, cx: &mut Context<Self>) {
        if idx < self.sync.config.peers.len() {
            self.sync.config.peers.remove(idx);
            let _ = self.persist_p2p_user_config(cx);
            cx.notify();
        }
    }
}

/// CLI helper: `writer sync-daemon [--port PORT]`
pub(crate) fn run_daemon_cli(vault: &Path, port_override: Option<u16>) -> i32 {
    let store = match WriterStore::open_exclusive(vault) {
        Ok(s) => Arc::new(s),
        Err(err) => {
            eprintln!("Failed to open vault {}: {err}", vault.display());
            return 1;
        }
    };
    let mut cfg = load_local_state(store.vault_root()).unwrap_or_default();
    if let Some(p) = port_override {
        cfg.listen_port = p;
        let _ = save_local_state(store.vault_root(), &cfg);
    }
    let bind = format!("0.0.0.0:{}", cfg.listen_port);
    let lock = Arc::new(Mutex::new(()));
    let notify_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let nf_clone = Arc::clone(&notify_flag);
    let _server = match P2pServer::start(
        &bind,
        Arc::clone(&store),
        Arc::clone(&lock),
        Arc::new(move |ev| match ev {
            ServerEvent::Synced(res) => {
                println!(
                    "[sync-daemon] synced with {} (notes={}, prefs={}, captures={}, blobs_in={}, blobs_out={})",
                    res.peer_device_name,
                    res.notes_changed.len(),
                    res.prefs_changed,
                    res.captures_changed,
                    res.blobs_received,
                    res.blobs_sent,
                );
            }
            ServerEvent::Notify { device_name, .. } => {
                println!("[sync-daemon] notify from {device_name}");
                nf_clone.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            ServerEvent::Error(e) => {
                eprintln!("[sync-daemon] incoming error: {e}");
            }
        }),
    ) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("Failed to start P2P daemon on {bind}: {err}");
            return 1;
        }
    };

    println!(
        "Sanxiu P2P sync-daemon listening on {bind}\n  vault: {}\n  device: {} ({})\n  peers: {}",
        store.vault_root().display(),
        cfg.device_name,
        cfg.device_id,
        cfg.peers.len()
    );

    let mut last_poll = Instant::now() - Duration::from_secs(HEARTBEAT_SECS);
    loop {
        let triggered = notify_flag.swap(false, std::sync::atomic::Ordering::Relaxed);
        if triggered || last_poll.elapsed() >= Duration::from_secs(HEARTBEAT_SECS) {
            last_poll = Instant::now();
            if let Ok(state) = load_local_state(store.vault_root()) {
                for peer in state.peers.iter().filter(|p| p.enabled) {
                    match sync_with_peer(&store, &peer.address, &lock) {
                        Ok(res) if !res.already_up_to_date => {
                            println!(
                                "[sync-daemon] pulled from {} ({}): notes={}, prefs={}, captures={}",
                                peer.name,
                                peer.address,
                                res.notes_changed.len(),
                                res.prefs_changed,
                                res.captures_changed
                            );
                        }
                        Ok(_) => {}
                        Err(err) => {
                            eprintln!(
                                "[sync-daemon] peer {} ({}) unreachable: {err}",
                                peer.name, peer.address
                            );
                        }
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// CLI helper: `writer sync-now`
pub(crate) fn run_sync_now_cli(vault: &Path) -> i32 {
    let store = match WriterStore::open_exclusive(vault) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("Failed to open vault {}: {err}", vault.display());
            return 1;
        }
    };
    let cfg = load_local_state(store.vault_root()).unwrap_or_default();
    let enabled: Vec<_> = cfg.peers.iter().filter(|p| p.enabled).collect();
    if enabled.is_empty() {
        println!("No enabled peers configured in {}", vault.display());
        return 0;
    }
    let lock = Mutex::new(());
    let mut exit_code = 0;
    for peer in enabled {
        match sync_with_peer(&store, &peer.address, &lock) {
            Ok(res) if res.already_up_to_date => {
                println!("✓ {} ({}) — already up to date", peer.name, peer.address);
            }
            Ok(res) => {
                println!(
                    "✓ {} ({}) — notes:{}, groups:{}, prefs:{}, captures:{}, conflicts:{}, blobs_in:{}, blobs_out:{}",
                    peer.name,
                    peer.address,
                    res.notes_changed.len(),
                    res.groups_changed,
                    res.prefs_changed,
                    res.captures_changed,
                    res.conflicts_created.len(),
                    res.blobs_received,
                    res.blobs_sent,
                );
            }
            Err(err) => {
                eprintln!("✗ {} ({}) — {err}", peer.name, peer.address);
                exit_code = 1;
            }
        }
    }
    exit_code
}

/// CLI helper: `writer sync-status`
pub(crate) fn run_sync_status_cli(vault: &Path) -> i32 {
    let cfg = load_local_state(vault).unwrap_or_default();
    println!("Vault:       {}", vault.display());
    println!("Device:      {} ({})", cfg.device_name, cfg.device_id);
    println!("Listen port: {}", cfg.listen_port);
    println!("Auto sync:   {}", cfg.auto_sync);
    println!("Peers ({}):", cfg.peers.len());
    for p in &cfg.peers {
        println!(
            "  - [{}] {} ({})",
            if p.enabled { "on" } else { "off" },
            p.name,
            p.address
        );
    }
    let ts = discover_tailscale_peers();
    if !ts.is_empty() {
        println!("Tailscale peers discovered ({}):", ts.len());
        for t in ts {
            println!(
                "  - [{}] {} ({} · {})",
                if t.online { "online" } else { "offline" },
                t.hostname,
                t.ip,
                t.os
            );
        }
    }
    0
}
