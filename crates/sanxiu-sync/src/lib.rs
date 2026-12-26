//! Tailscale LAN P2P multi-device sync engine for Sanxiu Plan B vaults.
//!
//! Syncs all 6 data domains deterministically with zero duplicate repositories,
//! zero local block cache bloat, and automatic handoff relay:
//! 1. Notes (`notes/` JSON originals + bounded causal ancestry + conflict copies)
//! 2. Directory & relations (groups, projects, sorting, tags, pins, goals, filters, glue, trash)
//! 3. Named history versions (`history/`) & content-addressed assets (`assets/`)
//! 4. Web captures (`capture-v1` logical SQLite records + content-addressed blobs)
//! 5. Preferences (`preferences.json` field-level LWW)
//! 6. Workspace / handoff relay state (`local/workspace.json` + caret + scroll + layout)
pub mod capture_sync;
pub mod hlc;
pub mod merge;
pub mod model;
pub mod state;
pub mod transport;

pub use hlc::Hlc;
pub use merge::{diff_missing_blobs, merge_and_apply};
pub use model::{
    ApplyResult, DEFAULT_PORT, LocalSyncState, PeerConfig, RelayState, SyncManifest, TailscalePeer,
    VersionVector,
};
pub use state::{
    build_manifest, load_local_state, purge_legacy_demo_conflicts, save_local_state,
    save_user_config, sheet_title, update_local_relay,
};
pub use transport::{
    P2pServer, ServerEvent, SyncError, SyncErrorKind, discover_tailscale_peers,
    normalize_peer_addr, notify_peer, sync_with_peer, sync_with_peer_cancellable,
};
