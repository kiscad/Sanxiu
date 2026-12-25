//! SQLite WAL storage, single-writer transaction queue, content-addressed assets,
//! versions, online backups, and isolated restore.

pub mod assets;
pub mod backup;
pub mod capture;
pub mod documents;
pub mod drive;
pub mod file_library;
pub mod library;
pub mod m04_ops;
pub mod markdown;
pub mod note_links;
pub mod p2p;
pub mod preferences;
pub mod profile;
pub mod schema;
pub mod space;
pub mod sync_privacy;
mod vault_lock;
pub mod writer_queue;
