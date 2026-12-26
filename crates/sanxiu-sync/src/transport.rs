//! Direct Tailscale LAN TCP transport for Sanxiu P2P sync.
//!
//! Single-connection bidirectional sync protocol:
//! - Magic banner `SXPP01` + length-prefixed frames `[kind: u8][len: u32 BE][payload]`
//! - Zero-config private Tailscale WireGuard LAN trust (no pairing token required)
//! - Sub-5ms `summary_digest` short-circuit when both peers are already identical
//! - Zlib-compressed `SyncManifest` exchange + minimal missing-blob streaming with SHA-256 verification
//! - Lock-free network I/O with cancellation support so offline/sleeping peers never block UI or quit
//! - Lightweight `NOTIFY` ping + optional `tailscale status --json` auto-discovery
use super::hlc::physical_now_ms;
use super::merge::{diff_missing_blobs, merge_and_apply_with_options};
use super::model::{ApplyResult, BlobRef, DEFAULT_PORT, SyncManifest, TailscalePeer};
use super::state::{
    P2P_FORMAT_VERSION, build_manifest, load_local_state, read_blob, save_local_state, sha256_hex,
    vault_is_pristine_for_adoption,
};
use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};
use sanxiu_store::schema::StoreError;
use sanxiu_store::writer_queue::WriterStore;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const MAGIC: &[u8; 6] = b"SXPP01";
const PRE_AUTH_MAX_FRAME_BYTES: usize = 64 * 1024;
const MAX_FRAME_BYTES: usize = 256 * 1024 * 1024;
const MAX_DECOMPRESSED_MANIFEST: u64 = 64 * 1024 * 1024;
const MAX_CONCURRENT_CONNS: usize = 16;
const CONNECT_TIMEOUT: Duration = Duration::from_millis(1500);
const IO_TIMEOUT: Duration = Duration::from_secs(15);

/// Classification of sync failures so UI and scheduler can handle offline/sleeping
/// peers silently without alarming the user or blocking shutdown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncErrorKind {
    /// Peer is sleeping, offline, app closed, or unreachable on network.
    Offline,
    /// Peer is briefly busy applying a local commit.
    PeerBusy,
    /// Both peers have non-empty vaults with different `library_id`s.
    LibraryMismatch,
    /// Protocol version mismatch between peers.
    ProtocolMismatch,
    /// Sync was cancelled locally (e.g. app closing or vault switching).
    Cancelled,
    /// Local storage, integrity, or unexpected protocol failure.
    LocalError,
}

#[derive(Clone, Debug)]
pub struct SyncError {
    pub kind: SyncErrorKind,
    pub detail: String,
}

impl SyncError {
    pub fn new(kind: SyncErrorKind, detail: impl Into<String>) -> Self {
        Self {
            kind,
            detail: detail.into(),
        }
    }

    pub fn cancelled() -> Self {
        Self::new(SyncErrorKind::Cancelled, "sync cancelled")
    }

    pub fn is_benign(&self) -> bool {
        matches!(
            self.kind,
            SyncErrorKind::Offline | SyncErrorKind::PeerBusy | SyncErrorKind::Cancelled
        )
    }
}

impl fmt::Display for SyncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.detail)
    }
}

impl std::error::Error for SyncError {}

fn classify_io_err(e: &io::Error) -> SyncErrorKind {
    match e.kind() {
        io::ErrorKind::TimedOut
        | io::ErrorKind::WouldBlock
        | io::ErrorKind::ConnectionRefused
        | io::ErrorKind::ConnectionReset
        | io::ErrorKind::ConnectionAborted
        | io::ErrorKind::NotConnected
        | io::ErrorKind::BrokenPipe
        | io::ErrorKind::UnexpectedEof
        | io::ErrorKind::HostUnreachable
        | io::ErrorKind::NetworkUnreachable
        | io::ErrorKind::AddrNotAvailable
        | io::ErrorKind::NotFound => SyncErrorKind::Offline,
        _ => SyncErrorKind::Offline,
    }
}

impl From<io::Error> for SyncError {
    fn from(e: io::Error) -> Self {
        Self::new(classify_io_err(&e), e.to_string())
    }
}

impl From<serde_json::Error> for SyncError {
    fn from(e: serde_json::Error) -> Self {
        Self::new(SyncErrorKind::LocalError, e.to_string())
    }
}

impl From<StoreError> for SyncError {
    fn from(e: StoreError) -> Self {
        match &e {
            StoreError::Io(ioe) => Self::new(classify_io_err(ioe), e.to_string()),
            _ => Self::new(SyncErrorKind::LocalError, e.to_string()),
        }
    }
}

fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|c| c.load(Ordering::Acquire))
}

const FRAME_HELLO: u8 = 1;
const FRAME_HELLO_ACK: u8 = 2;
const FRAME_MANIFEST: u8 = 3;
const FRAME_NEED_BLOBS: u8 = 4;
const FRAME_BLOB_DATA: u8 = 5;
const FRAME_BLOBS_DONE: u8 = 6;
const FRAME_NOTIFY: u8 = 7;
const FRAME_NOTIFY_ACK: u8 = 8;
const FRAME_ERR: u8 = 9;

#[derive(Debug, Serialize, Deserialize)]
struct HelloMsg {
    format: u32,
    library_id: String,
    device_id: String,
    device_name: String,
    summary_digest: String,
    #[serde(default)]
    empty_vault: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct HelloAckMsg {
    ok: bool,
    #[serde(default)]
    error: String,
    library_id: String,
    device_id: String,
    device_name: String,
    summary_digest: String,
    up_to_date: bool,
    #[serde(default)]
    empty_vault: bool,
}

struct ConnGuard(Arc<AtomicUsize>);

impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct NotifyMsg {
    device_id: String,
    device_name: String,
    summary_digest: String,
}

/// Events emitted by the background P2P TCP server to the GUI or `sync-daemon`.
#[derive(Clone, Debug)]
pub enum ServerEvent {
    /// A peer completed a bidirectional sync session with us.
    Synced(ApplyResult),
    /// A peer sent a lightweight change notification (`NOTIFY`).
    Notify {
        device_id: String,
        device_name: String,
        summary_digest: String,
        peer_ip: String,
    },
    /// Non-fatal protocol/auth/network error on an incoming connection.
    Error(String),
}

/// Background TCP listener handling incoming peer sync sessions and `NOTIFY` pings.
pub struct P2pServer {
    local_addr: SocketAddr,
    stop: Arc<AtomicBool>,
    sync_lock: Arc<Mutex<()>>,
    handle: Option<JoinHandle<()>>,
}

impl P2pServer {
    /// Bind and start the P2P TCP listener on `bind_addr` (e.g. `"0.0.0.0:47321"` or `"127.0.0.1:0"`).
    pub fn start(
        bind_addr: &str,
        store: Arc<WriterStore>,
        sync_lock: Arc<Mutex<()>>,
        on_event: Arc<dyn Fn(ServerEvent) + Send + Sync>,
    ) -> Result<Self, StoreError> {
        let listener = TcpListener::bind(bind_addr)?;
        listener.set_nonblocking(true)?;
        let local_addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let lock_clone = Arc::clone(&sync_lock);
        let active_conns = Arc::new(AtomicUsize::new(0));

        let handle = thread::Builder::new()
            .name("sanxiu-p2p-server".into())
            .spawn(move || {
                let mut idle_sleep_ms: u64 = 10;
                while !stop_flag.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, peer_addr)) => {
                            idle_sleep_ms = 10;
                            let acquired = active_conns
                                .try_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                                    (cur < MAX_CONCURRENT_CONNS).then_some(cur + 1)
                                })
                                .is_ok();
                            if !acquired {
                                drop(stream);
                                continue;
                            }
                            let guard = ConnGuard(Arc::clone(&active_conns));
                            let st = Arc::clone(&store);
                            let lk = Arc::clone(&lock_clone);
                            let cb = Arc::clone(&on_event);
                            let peer_ip = peer_addr.ip().to_string();
                            let _ = thread::Builder::new()
                                .name("sanxiu-p2p-conn".into())
                                .spawn(move || {
                                    let _conn_guard = guard;
                                    if let Err(err) =
                                        handle_incoming(stream, &peer_ip, &st, &lk, &cb)
                                    {
                                        cb(ServerEvent::Error(format!("{peer_ip}: {err}")));
                                    }
                                });
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(idle_sleep_ms));
                            idle_sleep_ms = (idle_sleep_ms * 2).min(200);
                        }
                        Err(e) => {
                            if !stop_flag.load(Ordering::Relaxed) {
                                on_event(ServerEvent::Error(format!("accept error: {e}")));
                                thread::sleep(Duration::from_millis(200));
                            }
                        }
                    }
                }
            })?;

        Ok(Self {
            local_addr,
            stop,
            sync_lock,
            handle: Some(handle),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn sync_lock(&self) -> Arc<Mutex<()>> {
        Arc::clone(&self.sync_lock)
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for P2pServer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Normalize a user-supplied peer address (`"mac-mini"` -> `"mac-mini:47321"`).
pub fn normalize_peer_addr(raw: &str) -> String {
    let s = raw.trim();
    if s.is_empty() {
        return String::new();
    }
    if s.starts_with('[') {
        if s.contains("]:") {
            return s.to_owned();
        }
        return format!("{s}:{DEFAULT_PORT}");
    }
    if s.contains(':') {
        s.to_owned()
    } else {
        format!("{s}:{DEFAULT_PORT}")
    }
}

fn connect_timeout(addr: &str, cancel: Option<&AtomicBool>) -> Result<TcpStream, SyncError> {
    if is_cancelled(cancel) {
        return Err(SyncError::cancelled());
    }
    let norm = normalize_peer_addr(addr);
    let addrs: Vec<SocketAddr> = norm
        .to_socket_addrs()
        .map_err(|e| SyncError::new(SyncErrorKind::Offline, format!("resolve {norm}: {e}")))?
        .collect();
    if addrs.is_empty() {
        return Err(SyncError::new(
            SyncErrorKind::Offline,
            format!("no address resolved for {norm}"),
        ));
    }
    let mut last_err = None;
    for sa in addrs {
        if is_cancelled(cancel) {
            return Err(SyncError::cancelled());
        }
        match TcpStream::connect_timeout(&sa, CONNECT_TIMEOUT) {
            Ok(stream) => {
                let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
                let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
                let _ = stream.set_nodelay(true);
                return Ok(stream);
            }
            Err(e) => last_err = Some(e),
        }
    }
    Err(SyncError::new(
        SyncErrorKind::Offline,
        last_err
            .map(|e| e.to_string())
            .unwrap_or_else(|| format!("connect {norm} failed")),
    ))
}

/// Perform a full bidirectional P2P sync with a remote peer at `addr`.
pub fn sync_with_peer(
    store: &WriterStore,
    addr: &str,
    sync_lock: &Mutex<()>,
) -> Result<ApplyResult, SyncError> {
    sync_with_peer_cancellable(store, addr, sync_lock, None)
}

/// Perform a full bidirectional P2P sync with a remote peer at `addr`, supporting
/// cooperative cancellation and holding `sync_lock` ONLY for brief local snapshots/commits.
pub fn sync_with_peer_cancellable(
    store: &WriterStore,
    addr: &str,
    sync_lock: &Mutex<()>,
    cancel: Option<&AtomicBool>,
) -> Result<ApplyResult, SyncError> {
    if is_cancelled(cancel) {
        return Err(SyncError::cancelled());
    }
    let vault = store.vault_root();

    // Phase 1: brief lock to snapshot local state & build manifest.
    let (local_manifest, local_empty) = {
        let _guard = sync_lock.lock().unwrap_or_else(|e| e.into_inner());
        let (_st, manifest) = build_manifest(store)?;
        let empty = vault_is_pristine_for_adoption(store, &manifest);
        (manifest, empty)
    };

    if is_cancelled(cancel) {
        return Err(SyncError::cancelled());
    }

    // Phase 2: lock-free network I/O (connect, handshake, manifest & blob exchange).
    let mut stream = connect_timeout(addr, cancel)?;
    stream.write_all(MAGIC)?;

    let hello = HelloMsg {
        format: P2P_FORMAT_VERSION,
        library_id: local_manifest.library_id.clone(),
        device_id: local_manifest.device_id.clone(),
        device_name: local_manifest.device_name.clone(),
        summary_digest: local_manifest.summary_digest.clone(),
        empty_vault: local_empty,
    };
    write_json_frame(&mut stream, FRAME_HELLO, &hello)?;

    if is_cancelled(cancel) {
        return Err(SyncError::cancelled());
    }

    let (kind, payload) = read_frame_bounded(&mut stream, PRE_AUTH_MAX_FRAME_BYTES)?;
    if kind == FRAME_ERR {
        let msg = String::from_utf8_lossy(&payload).into_owned();
        return Err(SyncError::new(
            SyncErrorKind::LocalError,
            format!("peer rejected: {msg}"),
        ));
    }
    if kind != FRAME_HELLO_ACK {
        return Err(SyncError::new(
            SyncErrorKind::LocalError,
            format!("unexpected frame {kind} waiting for HELLO_ACK"),
        ));
    }
    let ack: HelloAckMsg = serde_json::from_slice(&payload)?;
    if !ack.ok {
        let lower = ack.error.to_lowercase();
        let err_kind = if lower.contains("busy") {
            SyncErrorKind::PeerBusy
        } else if lower.contains("library_id") {
            SyncErrorKind::LibraryMismatch
        } else if lower.contains("协议版本") || lower.contains("format") {
            SyncErrorKind::ProtocolMismatch
        } else {
            SyncErrorKind::LocalError
        };
        return Err(SyncError::new(
            err_kind,
            format!("peer handshake failed: {}", ack.error),
        ));
    }

    let mut adopted_library_id: Option<String> = None;
    let mut adopting_remote = false;
    if !local_manifest.library_id.is_empty()
        && !ack.library_id.is_empty()
        && local_manifest.library_id != ack.library_id
    {
        if local_empty && !ack.empty_vault {
            adopted_library_id = Some(ack.library_id.clone());
            adopting_remote = true;
        } else if local_empty && ack.empty_vault {
            if local_manifest.library_id > ack.library_id {
                adopted_library_id = Some(ack.library_id.clone());
                adopting_remote = true;
            }
        } else if !ack.empty_vault {
            return Err(SyncError::new(
                SyncErrorKind::LibraryMismatch,
                "library_id mismatch: refusing to merge unrelated vaults",
            ));
        }
    }

    if ack.up_to_date {
        let _guard = sync_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut local_state = load_local_state(vault)?;
        if let Some(lid) = adopted_library_id {
            local_state.synced_library_id = Some(lid);
        }
        update_peer_sync_stats(&mut local_state, addr, &ack.device_id);
        save_local_state(vault, &local_state)?;
        return Ok(ApplyResult {
            peer_device_id: ack.device_id,
            peer_device_name: ack.device_name,
            already_up_to_date: true,
            ..Default::default()
        });
    }

    if is_cancelled(cancel) {
        return Err(SyncError::cancelled());
    }

    // Exchange compressed manifests.
    write_compressed_manifest(&mut stream, &local_manifest)?;
    let remote_manifest = read_compressed_manifest(&mut stream)?;

    if is_cancelled(cancel) {
        return Err(SyncError::cancelled());
    }

    // Exchange needed blob lists.
    let client_needs = diff_missing_blobs(vault, &local_manifest, &remote_manifest);
    write_json_frame(&mut stream, FRAME_NEED_BLOBS, &client_needs)?;
    let server_needs: Vec<BlobRef> = read_json_frame(&mut stream, FRAME_NEED_BLOBS)?;

    // Stream blobs requested by server.
    let mut blobs_sent = 0usize;
    for bref in &server_needs {
        if is_cancelled(cancel) {
            return Err(SyncError::cancelled());
        }
        if let Ok(bytes) = read_blob(vault, bref) {
            write_blob_frame(&mut stream, &bref.sha256, &bytes)?;
            blobs_sent += 1;
        }
    }
    write_frame(&mut stream, FRAME_BLOBS_DONE, &[])?;

    // Receive blobs requested from server.
    let received_blobs = read_blob_stream(&mut stream)?;

    if is_cancelled(cancel) {
        return Err(SyncError::cancelled());
    }

    // Phase 3: brief lock to re-snapshot latest local state and apply merge atomically.
    let _guard = sync_lock.lock().unwrap_or_else(|e| e.into_inner());
    let (mut fresh_state, fresh_manifest) = build_manifest(store)?;
    if let Some(lid) = adopted_library_id {
        fresh_state.synced_library_id = Some(lid);
    }
    let mut res = merge_and_apply_with_options(
        store,
        &mut fresh_state,
        &fresh_manifest,
        &remote_manifest,
        &received_blobs,
        adopting_remote,
    )?;
    res.blobs_sent = blobs_sent;
    update_peer_sync_stats(&mut fresh_state, addr, &remote_manifest.device_id);
    save_local_state(vault, &fresh_state)?;
    Ok(res)
}

/// Send a lightweight `NOTIFY` ping to a peer so it knows our vault has fresh edits.
pub fn notify_peer(store: &WriterStore, addr: &str) -> Result<(), SyncError> {
    let vault = store.vault_root();
    let local_state = load_local_state(vault)?;
    let mut stream = connect_timeout(addr, None)?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    stream.write_all(MAGIC)?;
    let msg = NotifyMsg {
        device_id: local_state.device_id,
        device_name: local_state.device_name,
        summary_digest: String::new(),
    };
    write_json_frame(&mut stream, FRAME_NOTIFY, &msg)?;
    let (kind, _) = read_frame(&mut stream)?;
    if kind != FRAME_NOTIFY_ACK {
        return Err(SyncError::new(
            SyncErrorKind::LocalError,
            format!("unexpected notify ack frame {kind}"),
        ));
    }
    Ok(())
}

fn handle_incoming(
    mut stream: TcpStream,
    peer_ip: &str,
    store: &WriterStore,
    sync_lock: &Mutex<()>,
    on_event: &Arc<dyn Fn(ServerEvent) + Send + Sync>,
) -> Result<(), StoreError> {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_nodelay(true);

    let mut magic = [0u8; 6];
    stream.read_exact(&mut magic)?;
    if &magic != MAGIC {
        let _ = write_frame(&mut stream, FRAME_ERR, b"invalid protocol banner");
        return Err(StoreError::IntegrityFailed("invalid protocol banner".into()));
    }

    let (kind, payload) = read_frame_bounded(&mut stream, PRE_AUTH_MAX_FRAME_BYTES)?;
    match kind {
        FRAME_NOTIFY => {
            let msg: NotifyMsg = serde_json::from_slice(&payload)?;
            write_frame(&mut stream, FRAME_NOTIFY_ACK, &[])?;
            on_event(ServerEvent::Notify {
                device_id: msg.device_id,
                device_name: msg.device_name,
                summary_digest: msg.summary_digest,
                peer_ip: peer_ip.to_owned(),
            });
            Ok(())
        }
        FRAME_HELLO => {
            let hello: HelloMsg = serde_json::from_slice(&payload)?;
            if hello.format != P2P_FORMAT_VERSION {
                let _ = write_json_frame(
                    &mut stream,
                    FRAME_HELLO_ACK,
                    &HelloAckMsg {
                        ok: false,
                        error: format!("不支持的协议版本 {}", hello.format),
                        library_id: String::new(),
                        device_id: String::new(),
                        device_name: String::new(),
                        summary_digest: String::new(),
                        up_to_date: false,
                        empty_vault: false,
                    },
                );
                return Err(StoreError::IntegrityFailed("unsupported p2p format".into()));
            }

            let vault = store.vault_root();
            // Phase 1: brief lock to snapshot server manifest.
            let (srv_manifest, srv_empty) = {
                let deadline = std::time::Instant::now() + Duration::from_millis(500);
                let _guard = loop {
                    match sync_lock.try_lock() {
                        Ok(guard) => break guard,
                        Err(std::sync::TryLockError::Poisoned(e)) => break e.into_inner(),
                        Err(std::sync::TryLockError::WouldBlock) => {
                            if std::time::Instant::now() >= deadline {
                                let _ = write_json_frame(
                                    &mut stream,
                                    FRAME_HELLO_ACK,
                                    &HelloAckMsg {
                                        ok: false,
                                        error: "peer busy syncing, retry shortly".into(),
                                        library_id: String::new(),
                                        device_id: String::new(),
                                        device_name: String::new(),
                                        summary_digest: String::new(),
                                        up_to_date: false,
                                        empty_vault: false,
                                    },
                                );
                                return Ok(());
                            }
                            thread::sleep(Duration::from_millis(25));
                        }
                    }
                };
                let (_st, manifest) = build_manifest(store)?;
                let empty = vault_is_pristine_for_adoption(store, &manifest);
                (manifest, empty)
            };

            let mut adopted_library_id: Option<String> = None;
            let mut adopting_remote = false;
            if !srv_manifest.library_id.is_empty()
                && !hello.library_id.is_empty()
                && srv_manifest.library_id != hello.library_id
            {
                if srv_empty && !hello.empty_vault {
                    adopted_library_id = Some(hello.library_id.clone());
                    adopting_remote = true;
                } else if srv_empty && hello.empty_vault {
                    if srv_manifest.library_id > hello.library_id {
                        adopted_library_id = Some(hello.library_id.clone());
                        adopting_remote = true;
                    }
                } else if !hello.empty_vault {
                    let _ = write_json_frame(
                        &mut stream,
                        FRAME_HELLO_ACK,
                        &HelloAckMsg {
                            ok: false,
                            error: "library_id mismatch: refusing to merge unrelated vaults".into(),
                            library_id: String::new(),
                            device_id: String::new(),
                            device_name: String::new(),
                            summary_digest: String::new(),
                            up_to_date: false,
                            empty_vault: false,
                        },
                    );
                    return Err(StoreError::IntegrityFailed(
                        "library_id mismatch: refusing to merge unrelated vaults".into(),
                    ));
                }
            }

            let up_to_date = !adopting_remote
                && srv_empty == hello.empty_vault
                && srv_manifest.library_id == hello.library_id
                && hello.summary_digest == srv_manifest.summary_digest;
            write_json_frame(
                &mut stream,
                FRAME_HELLO_ACK,
                &HelloAckMsg {
                    ok: true,
                    error: String::new(),
                    library_id: srv_manifest.library_id.clone(),
                    device_id: srv_manifest.device_id.clone(),
                    device_name: srv_manifest.device_name.clone(),
                    summary_digest: srv_manifest.summary_digest.clone(),
                    up_to_date,
                    empty_vault: srv_empty,
                },
            )?;

            if up_to_date {
                let _guard = sync_lock.lock().unwrap_or_else(|e| e.into_inner());
                if let Ok(mut srv_state) = load_local_state(vault) {
                    let now = physical_now_ms();
                    srv_state
                        .peer_watermarks
                        .insert(hello.device_id.clone(), now);
                    update_peer_sync_stats_by_id(&mut srv_state, &hello.device_id, peer_ip);
                    let _ = save_local_state(vault, &srv_state);
                }
                return Ok(());
            }

            // Phase 2: lock-free manifest & blob exchange.
            let client_manifest = read_compressed_manifest(&mut stream)?;
            write_compressed_manifest(&mut stream, &srv_manifest)?;

            // Exchange needed blob lists.
            let client_needs: Vec<BlobRef> = read_json_frame(&mut stream, FRAME_NEED_BLOBS)?;
            let srv_needs = diff_missing_blobs(vault, &srv_manifest, &client_manifest);
            write_json_frame(&mut stream, FRAME_NEED_BLOBS, &srv_needs)?;

            // Receive blobs sent by client.
            let received_blobs = read_blob_stream(&mut stream)?;

            // Stream blobs requested by client.
            let mut blobs_sent = 0usize;
            for bref in &client_needs {
                if let Ok(bytes) = read_blob(vault, bref) {
                    write_blob_frame(&mut stream, &bref.sha256, &bytes)?;
                    blobs_sent += 1;
                }
            }
            write_frame(&mut stream, FRAME_BLOBS_DONE, &[])?;

            // Phase 3: brief lock to re-snapshot latest server state and apply atomically.
            let res = {
                let _guard = sync_lock.lock().unwrap_or_else(|e| e.into_inner());
                let (mut fresh_state, fresh_manifest) = build_manifest(store)?;
                if let Some(lid) = adopted_library_id {
                    fresh_state.synced_library_id = Some(lid);
                }
                let mut res = merge_and_apply_with_options(
                    store,
                    &mut fresh_state,
                    &fresh_manifest,
                    &client_manifest,
                    &received_blobs,
                    adopting_remote,
                )?;
                res.blobs_sent = blobs_sent;
                update_peer_sync_stats_by_id(&mut fresh_state, &client_manifest.device_id, peer_ip);
                save_local_state(vault, &fresh_state)?;
                res
            };
            on_event(ServerEvent::Synced(res));
            Ok(())
        }
        other => {
            let _ = write_frame(&mut stream, FRAME_ERR, b"unexpected initial frame");
            Err(StoreError::IntegrityFailed(format!(
                "unexpected initial frame {other}"
            )))
        }
    }
}

fn update_peer_sync_stats(state: &mut super::model::LocalSyncState, addr: &str, peer_dev_id: &str) {
    let now = physical_now_ms();
    let norm = normalize_peer_addr(addr);
    for peer in &mut state.peers {
        if normalize_peer_addr(&peer.address) == norm {
            peer.last_sync_ms = now;
            peer.last_peer_device_id = Some(peer_dev_id.to_owned());
        }
    }
}

fn update_peer_sync_stats_by_id(
    state: &mut super::model::LocalSyncState,
    peer_dev_id: &str,
    peer_ip: &str,
) {
    let now = physical_now_ms();
    for peer in &mut state.peers {
        let matches_id = peer.last_peer_device_id.as_deref() == Some(peer_dev_id);
        let matches_ip = !peer_ip.is_empty()
            && peer
                .address
                .split(':')
                .next()
                .is_some_and(|host| host == peer_ip);
        if matches_id || matches_ip {
            peer.last_sync_ms = now;
            peer.last_peer_device_id = Some(peer_dev_id.to_owned());
        }
    }
}

fn write_frame(stream: &mut TcpStream, kind: u8, payload: &[u8]) -> Result<(), StoreError> {
    if payload.len() > MAX_FRAME_BYTES {
        return Err(StoreError::IntegrityFailed("frame exceeds max size".into()));
    }
    let mut header = [0u8; 5];
    header[0] = kind;
    header[1..5].copy_from_slice(&(payload.len() as u32).to_be_bytes());
    stream.write_all(&header)?;
    if !payload.is_empty() {
        stream.write_all(payload)?;
    }
    stream.flush()?;
    Ok(())
}

fn read_frame(stream: &mut TcpStream) -> Result<(u8, Vec<u8>), StoreError> {
    read_frame_bounded(stream, MAX_FRAME_BYTES)
}

fn read_frame_bounded(
    stream: &mut TcpStream,
    max_bytes: usize,
) -> Result<(u8, Vec<u8>), StoreError> {
    let mut header = [0u8; 5];
    stream.read_exact(&mut header)?;
    let kind = header[0];
    let len = u32::from_be_bytes([header[1], header[2], header[3], header[4]]) as usize;
    if len > max_bytes {
        return Err(StoreError::IntegrityFailed(format!(
            "incoming frame too large: {len} (limit {max_bytes})"
        )));
    }
    let mut buf = vec![0u8; len];
    if len > 0 {
        stream.read_exact(&mut buf)?;
    }
    Ok((kind, buf))
}

fn write_json_frame<T: Serialize>(
    stream: &mut TcpStream,
    kind: u8,
    value: &T,
) -> Result<(), StoreError> {
    let bytes = serde_json::to_vec(value)?;
    write_frame(stream, kind, &bytes)
}

fn read_json_frame<T: for<'de> Deserialize<'de>>(
    stream: &mut TcpStream,
    expected_kind: u8,
) -> Result<T, StoreError> {
    let (kind, payload) = read_frame(stream)?;
    if kind == FRAME_ERR {
        let msg = String::from_utf8_lossy(&payload).into_owned();
        return Err(StoreError::IntegrityFailed(format!("peer error: {msg}")));
    }
    if kind != expected_kind {
        return Err(StoreError::IntegrityFailed(format!(
            "expected frame {expected_kind}, got {kind}"
        )));
    }
    Ok(serde_json::from_slice(&payload)?)
}

fn write_compressed_manifest(
    stream: &mut TcpStream,
    manifest: &SyncManifest,
) -> Result<(), StoreError> {
    let raw = serde_json::to_vec(manifest)?;
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(&raw)?;
    let compressed = enc.finish()?;
    write_frame(stream, FRAME_MANIFEST, &compressed)
}

fn read_compressed_manifest(stream: &mut TcpStream) -> Result<SyncManifest, StoreError> {
    let (kind, payload) = read_frame(stream)?;
    if kind == FRAME_ERR {
        let msg = String::from_utf8_lossy(&payload).into_owned();
        return Err(StoreError::IntegrityFailed(format!("peer error: {msg}")));
    }
    if kind != FRAME_MANIFEST {
        return Err(StoreError::IntegrityFailed(format!(
            "expected MANIFEST frame, got {kind}"
        )));
    }
    let dec = ZlibDecoder::new(payload.as_slice());
    let mut raw = Vec::new();
    dec.take(MAX_DECOMPRESSED_MANIFEST + 1)
        .read_to_end(&mut raw)?;
    if raw.len() as u64 > MAX_DECOMPRESSED_MANIFEST {
        return Err(StoreError::IntegrityFailed(format!(
            "decompressed manifest exceeds limit ({MAX_DECOMPRESSED_MANIFEST} bytes)"
        )));
    }
    Ok(serde_json::from_slice(&raw)?)
}

fn write_blob_frame(stream: &mut TcpStream, sha256: &str, bytes: &[u8]) -> Result<(), StoreError> {
    if sha256.len() != 64 {
        return Err(StoreError::IntegrityFailed("invalid blob sha256 len".into()));
    }
    let mut buf = Vec::with_capacity(64 + bytes.len());
    buf.extend_from_slice(sha256.as_bytes());
    buf.extend_from_slice(bytes);
    write_frame(stream, FRAME_BLOB_DATA, &buf)
}

fn read_blob_stream(stream: &mut TcpStream) -> Result<BTreeMap<String, Vec<u8>>, StoreError> {
    let mut out = BTreeMap::new();
    loop {
        let (kind, payload) = read_frame(stream)?;
        match kind {
            FRAME_BLOBS_DONE => break,
            FRAME_ERR => {
                let msg = String::from_utf8_lossy(&payload).into_owned();
                return Err(StoreError::IntegrityFailed(format!("peer blob error: {msg}")));
            }
            FRAME_BLOB_DATA => {
                if payload.len() < 64 {
                    return Err(StoreError::IntegrityFailed("truncated blob frame".into()));
                }
                let sha = std::str::from_utf8(&payload[..64])
                    .map_err(|_| StoreError::IntegrityFailed("invalid blob sha utf8".into()))?
                    .to_owned();
                let data = payload[64..].to_vec();
                if sha256_hex(&data) != sha {
                    return Err(StoreError::IntegrityFailed(format!(
                        "received blob checksum mismatch for {sha}"
                    )));
                }
                out.insert(sha, data);
            }
            other => {
                return Err(StoreError::IntegrityFailed(format!(
                    "unexpected frame {other} in blob stream"
                )));
            }
        }
    }
    Ok(out)
}

fn tailscale_cli_candidates() -> Vec<&'static str> {
    let mut list = vec!["tailscale"];
    if cfg!(target_os = "macos") {
        // Finder-launched .app bundles do not inherit Homebrew or Tailscale.app in PATH.
        list.push("/Applications/Tailscale.app/Contents/MacOS/Tailscale");
        list.push("/opt/homebrew/bin/tailscale");
        list.push("/usr/local/bin/tailscale");
    } else {
        list.push("/usr/bin/tailscale");
        list.push("/usr/local/bin/tailscale");
    }
    list
}

/// Discover peer machines on the user's Tailscale tailnet via `tailscale status --json`.
/// Returns an empty list gracefully if `tailscale` is unavailable or not logged in.
pub fn discover_tailscale_peers() -> Vec<TailscalePeer> {
    let mut output = None;
    for bin in tailscale_cli_candidates() {
        if bin.starts_with('/') && !std::path::Path::new(bin).is_file() {
            continue;
        }
        if let Ok(out) = std::process::Command::new(bin)
            .args(["status", "--json"])
            .output()
            && out.status.success()
        {
            output = Some(out);
            break;
        }
    }
    let Some(out) = output else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(&out.stdout) else {
        return Vec::new();
    };
    let Some(peers_obj) = val.get("Peer").and_then(|p| p.as_object()) else {
        return Vec::new();
    };
    let mut peers = Vec::new();
    for peer in peers_obj.values() {
        let hostname = peer["HostName"].as_str().unwrap_or_default().to_owned();
        let dns_name = peer["DNSName"]
            .as_str()
            .unwrap_or_default()
            .trim_end_matches('.')
            .to_owned();
        let ip = peer["TailscaleIPs"]
            .as_array()
            .and_then(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str())
                    .find(|s| s.contains('.'))
                    .or_else(|| arr.first().and_then(|v| v.as_str()))
            })
            .unwrap_or_default()
            .to_owned();
        if ip.is_empty() && dns_name.is_empty() {
            continue;
        }
        let os = peer["OS"].as_str().unwrap_or_default().to_owned();
        let online = peer["Online"].as_bool().unwrap_or(false);
        peers.push(TailscalePeer {
            hostname,
            dns_name,
            ip,
            os,
            online,
        });
    }
    peers.sort_by(|a, b| b.online.cmp(&a.online).then_with(|| a.hostname.cmp(&b.hostname)));
    peers
}
