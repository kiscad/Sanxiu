//! Storage error types and format constants.
use thiserror::Error;

pub const CURRENT_SCHEMA_VERSION: i64 = 2;
pub const BUNDLE_VERSION: u32 = 2;
pub const REPOSITORY_INDEX_VERSION: u32 = 2;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("core error: {0}")]
    Core(#[from] sanxiu_core::CoreError),
    #[error(
        "database schema version {found} is newer than supported {supported}; opened read-only"
    )]
    NewerSchemaReadOnly { found: i64, supported: i64 },
    #[error("Vault already open · 文库已在另一个窗口打开，请在那里编辑")]
    VaultBusy,
    #[error("Restore this backup to a new folder before editing · 请先将备份恢复到新目录再编辑")]
    BackupSnapshot,
    #[error("store is read-only")]
    ReadOnly,
    #[error("injected fault at stage '{0}'")]
    InjectedFault(String),
    #[error("integrity verification failed: {0}")]
    IntegrityFailed(String),
    #[error("entity not found: {0}")]
    NotFound(String),
    #[error("a group can have at most three pinned sheets")]
    SheetPinLimit,
}
