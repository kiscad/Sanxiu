use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior};
use thiserror::Error;

pub const CURRENT_SCHEMA_VERSION: i64 = 2;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("core error: {0}")]
    Core(#[from] writer_core::CoreError),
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

pub(crate) fn has_newer_schema(conn: &Connection) -> Result<bool, StoreError> {
    Ok(schema_version(conn)?.is_some_and(|v| v > CURRENT_SCHEMA_VERSION))
}

pub(crate) fn schema_version(conn: &Connection) -> Result<Option<i64>, StoreError> {
    if !conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='schema_meta')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(None);
    }
    let version: Option<String> = conn
        .query_row(
            "SELECT value FROM schema_meta WHERE key='schema_version'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    version
        .map(|v| {
            v.parse()
                .map_err(|_| StoreError::IntegrityFailed("malformed schema version".into()))
        })
        .transpose()
}

/// Check schema compatibility after acquiring the writer lock, including writers
/// opened before another process upgraded this library.
pub(crate) fn write_transaction(conn: &Connection) -> Result<Transaction<'_>, StoreError> {
    let txn = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    if has_newer_schema(&txn)? {
        return Err(StoreError::ReadOnly);
    }
    Ok(txn)
}

pub fn configure_connection(conn: &Connection) -> Result<(), StoreError> {
    if prepare_connection(conn)? {
        // Repository handles open their own connections. Respect the same
        // read-only recovery mode as the editor until upgrade succeeds.
        if schema_version(conn)? == Some(1)
            || (requires_upgrade(conn)? && assets_need_recovery(conn)?)
        {
            conn.execute_batch("PRAGMA query_only = ON")?;
        } else {
            conn.execute_batch("PRAGMA journal_mode = WAL;")?;
        }
    }
    Ok(())
}

fn assets_need_recovery(conn: &Connection) -> Result<bool, StoreError> {
    let root = conn
        .path()
        .and_then(|p| std::path::Path::new(p).parent())
        .unwrap_or_else(|| std::path::Path::new("."));
    let assets = crate::assets::AssetStore::for_vault(root.join("assets"), true)?;
    crate::assets::needs_recovery(conn, &assets)
}

pub(crate) fn requires_upgrade(conn: &Connection) -> Result<bool, StoreError> {
    Ok(match schema_version(conn)? {
        Some(1) => true,
        // Both older projections could include review-only content.
        // Snapshot the vault before replacing these derived documents.
        Some(CURRENT_SCHEMA_VERSION) => conn
            .prepare("SELECT 1 FROM note_documents WHERE format_version IN (1,2) LIMIT 1")?
            .exists([])?,
        _ => false,
    })
}

// Connection-local settings only. Changing the journal mode can write the
// database header, so upgrades must finish their verified backup first.
fn prepare_connection(conn: &Connection) -> Result<bool, StoreError> {
    if has_newer_schema(conn)? {
        conn.execute_batch("PRAGMA query_only = ON")?;
        return Ok(false);
    }
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA synchronous = FULL;
         PRAGMA busy_timeout = 5000;",
    )?;
    Ok(true)
}

pub fn init_schema(conn: &Connection) -> Result<bool, StoreError> {
    Ok(init_schema_with_status(conn, conn.path().map(std::path::Path::new))?.0)
}

/// Return (read_only, newly_initialized). Check this under the same write
/// lock as the DDL so two simultaneous opens cannot both seed the library.
pub(crate) fn init_schema_with_status(
    conn: &Connection,
    db: Option<&std::path::Path>,
) -> Result<(bool, bool), StoreError> {
    if !prepare_connection(conn)? {
        return Ok((true, false));
    }
    let transaction = write_transaction(conn)?;
    let fresh: bool = transaction.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table')",
        [],
        |r| r.get(0),
    )?;
    match schema_version(&transaction)? {
        None if fresh => (),
        Some(1 | CURRENT_SCHEMA_VERSION) => (),
        _ => {
            return Err(StoreError::IntegrityFailed(
                "unsupported vault schema".into(),
            ));
        }
    }
    let upgrading = requires_upgrade(&transaction)?;
    let old_uris = !fresh
        && schema_version(&transaction)? == Some(CURRENT_SCHEMA_VERSION)
        && !crate::assets::tracks_unbound(&transaction)?;
    if upgrading {
        let path = db.filter(|p| !p.as_os_str().is_empty()).ok_or_else(|| {
            StoreError::IntegrityFailed("a file-backed vault is required for upgrade".into())
        })?;
        if let Err(error) = crate::backup::BackupManager::before_replacement(
            path,
            crate::backup::BackupSource::BeforeUpgrade,
        ) {
            // Do not strand old notes when their attachments were removed by
            // legacy GC. No DDL or journal-mode changes before a good backup.
            if assets_need_recovery(&transaction)? {
                transaction.rollback()?;
                conn.execute_batch("PRAGMA query_only = ON")?;
                tracing::warn!("Attachments require recovery before the vault can be upgraded");
                return Ok((true, false));
            }
            return Err(error);
        }
    }
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_meta (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );",
    )?;

    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS spaces (
            id TEXT PRIMARY KEY,
            kind TEXT NOT NULL,
            name TEXT NOT NULL,
            sort_order INTEGER NOT NULL DEFAULT 0
        );

        CREATE TABLE IF NOT EXISTS nodes (
            id TEXT PRIMARY KEY,
            space_id TEXT NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
            parent_id TEXT REFERENCES nodes(id) ON DELETE CASCADE,
            kind TEXT NOT NULL,
            name TEXT NOT NULL,
            manual_order INTEGER NOT NULL DEFAULT 0,
            sort_mode TEXT NOT NULL DEFAULT 'manual',
            archived INTEGER NOT NULL DEFAULT 0,
            deleted INTEGER NOT NULL DEFAULT 0
        );

        CREATE TABLE IF NOT EXISTS sheets (
            id TEXT PRIMARY KEY,
            group_id TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
            manual_order INTEGER NOT NULL DEFAULT 0,
            markup TEXT NOT NULL DEFAULT 'xl-v1',
            material INTEGER NOT NULL DEFAULT 0,
            favorite INTEGER NOT NULL DEFAULT 0,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,
            head_rev INTEGER NOT NULL DEFAULT 0,
            checkpoint_rev INTEGER NOT NULL DEFAULT 0,
            deleted INTEGER NOT NULL DEFAULT 0
        );

        CREATE TABLE IF NOT EXISTS checkpoints (
            sheet_id TEXT NOT NULL REFERENCES sheets(id) ON DELETE CASCADE,
            rev INTEGER NOT NULL,
            source TEXT NOT NULL,
            objects_json TEXT NOT NULL,
            checksum TEXT NOT NULL,
            PRIMARY KEY (sheet_id, rev)
        );

        -- An unresolvable source link at the time of the edit is literal
        -- text. Never infer ownership from an unrelated file on disk.
        CREATE TABLE IF NOT EXISTS unbound_asset_uris (
            sheet_id TEXT NOT NULL,
            rev INTEGER NOT NULL,
            sha256 TEXT NOT NULL,
            PRIMARY KEY (sheet_id, rev, sha256),
            FOREIGN KEY (sheet_id, rev) REFERENCES checkpoints(sheet_id, rev) ON DELETE CASCADE
        );

        -- A single current reading copy, independent of the editor's lossless
        -- checkpoints. Keywords remain normalized in sheet_keywords.
        CREATE TABLE IF NOT EXISTS note_documents (
            sheet_id TEXT PRIMARY KEY NOT NULL REFERENCES sheets(id) ON DELETE CASCADE,
            rev INTEGER NOT NULL,
            format_version INTEGER NOT NULL,
            markdown TEXT NOT NULL,
            metadata_json TEXT NOT NULL,
            source_checksum TEXT NOT NULL,
            checksum TEXT NOT NULL
        );
        DROP INDEX IF EXISTS legacy_note_documents;
        CREATE INDEX IF NOT EXISTS pre_v3_note_documents ON note_documents(format_version)
            WHERE format_version IN (1,2);
        CREATE TRIGGER IF NOT EXISTS remove_trashed_note_document
        AFTER UPDATE OF deleted ON sheets WHEN NEW.deleted <> 0
        BEGIN
            DELETE FROM note_documents WHERE sheet_id = NEW.id;
        END;

        CREATE TABLE IF NOT EXISTS changes (
            sheet_id TEXT NOT NULL REFERENCES sheets(id) ON DELETE CASCADE,
            rev INTEGER NOT NULL,
            base_rev INTEGER NOT NULL,
            tx_id TEXT NOT NULL UNIQUE,
            tx_json TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            PRIMARY KEY (sheet_id, rev)
        );

        CREATE TABLE IF NOT EXISTS versions (
            id TEXT PRIMARY KEY,
            sheet_id TEXT NOT NULL REFERENCES sheets(id) ON DELETE CASCADE,
            rev INTEGER NOT NULL,
            label TEXT NOT NULL,
            source TEXT NOT NULL,
            objects_json TEXT NOT NULL,
            created_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS objects (
            id TEXT PRIMARY KEY,
            sheet_id TEXT NOT NULL REFERENCES sheets(id) ON DELETE CASCADE,
            start_byte INTEGER NOT NULL,
            end_byte INTEGER NOT NULL,
            kind TEXT NOT NULL,
            payload_json TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS assets (
            sha256 TEXT PRIMARY KEY,
            mime TEXT NOT NULL,
            byte_len INTEGER NOT NULL,
            original_name TEXT NOT NULL,
            created_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS asset_refs (
            sha256 TEXT NOT NULL REFERENCES assets(sha256) ON DELETE RESTRICT,
            owner_kind TEXT NOT NULL,
            owner_id TEXT NOT NULL,
            role TEXT NOT NULL,
            PRIMARY KEY (sha256, owner_kind, owner_id, role)
        );

        CREATE TABLE IF NOT EXISTS glue_members (
            chain_id TEXT NOT NULL,
            group_id TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
            sheet_id TEXT NOT NULL UNIQUE REFERENCES sheets(id) ON DELETE CASCADE,
            seq INTEGER NOT NULL,
            PRIMARY KEY (chain_id, seq)
        );

        CREATE TABLE IF NOT EXISTS trash (
            entity_id TEXT PRIMARY KEY,
            entity_kind TEXT NOT NULL,
            original_parent_id TEXT,
            original_order INTEGER NOT NULL DEFAULT 0,
            batch_id TEXT NOT NULL,
            deleted_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS workspace_state (
            scope TEXT PRIMARY KEY,
            payload_json TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS keywords (
            id TEXT PRIMARY KEY,
            scope_id TEXT NOT NULL,
            name TEXT NOT NULL,
            match_key TEXT NOT NULL,
            color TEXT NOT NULL DEFAULT '#3b82f6',
            favorite INTEGER NOT NULL DEFAULT 0,
            UNIQUE(scope_id, match_key)
        );

        CREATE TABLE IF NOT EXISTS sheet_goals (
            sheet_id TEXT PRIMARY KEY REFERENCES sheets(id) ON DELETE CASCADE,
            words INTEGER NOT NULL CHECK (words > 0),
            direction TEXT NOT NULL CHECK (direction IN ('at_least','about','at_most'))
        );

        -- A pin is group-local metadata. Slots enforce the cap even for
        -- concurrent writers. Their numbers have no bearing on display order.
        CREATE TABLE IF NOT EXISTS sheet_pins (
            sheet_id TEXT PRIMARY KEY NOT NULL REFERENCES sheets(id) ON DELETE CASCADE,
            group_id TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
            slot INTEGER NOT NULL CHECK (slot IN (1,2,3)),
            UNIQUE (group_id, slot)
        );
        CREATE TRIGGER IF NOT EXISTS clear_departing_sheet_pin
        AFTER UPDATE OF group_id, deleted ON sheets
        WHEN NEW.group_id <> OLD.group_id OR NEW.deleted <> 0
        BEGIN
            DELETE FROM sheet_pins WHERE sheet_id = OLD.id;
        END;

        CREATE TABLE IF NOT EXISTS sheet_keywords (
            sheet_id TEXT NOT NULL REFERENCES sheets(id) ON DELETE CASCADE,
            keyword_id TEXT NOT NULL REFERENCES keywords(id) ON DELETE CASCADE,
            PRIMARY KEY (sheet_id, keyword_id)
        );

        CREATE INDEX IF NOT EXISTS sheet_order ON sheets(group_id,manual_order);
        CREATE INDEX IF NOT EXISTS node_parent ON nodes(parent_id);
        CREATE INDEX IF NOT EXISTS owner_refs ON asset_refs(owner_kind,owner_id);
        CREATE INDEX IF NOT EXISTS version_dates ON versions(sheet_id,created_at DESC);
        CREATE TABLE IF NOT EXISTS sheet_index(
            sheet_id TEXT PRIMARY KEY REFERENCES sheets(id) ON DELETE CASCADE,
            rev INTEGER NOT NULL,
            title TEXT NOT NULL,
            preview TEXT NOT NULL,
            title_folded TEXT NOT NULL,
            body_folded TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS filters (
            id TEXT PRIMARY KEY,
            parent_group_id TEXT REFERENCES nodes(id) ON DELETE CASCADE,
            name TEXT NOT NULL,
            definition_json TEXT NOT NULL
        );
        ",
    )?;

    conn.execute(
        "INSERT OR REPLACE INTO schema_meta (key, value) VALUES ('schema_version', ?1)",
        [CURRENT_SCHEMA_VERSION.to_string()],
    )?;
    // A new database at a previously used path must never inherit a grant to
    // upload automatically. This identifier is deliberately absent from bundles.
    conn.execute(
        "INSERT OR IGNORE INTO schema_meta (key, value) VALUES ('local_id', ?1)",
        [uuid::Uuid::new_v4().to_string()],
    )?;

    // Seed default local spaces (Notes + Projects) + Inbox group if empty.
    conn.execute(
        "INSERT OR IGNORE INTO spaces (id, kind, name, sort_order) VALUES ('notes', 'local', 'Notes', 0)",
        [],
    )?;
    conn.execute(
        "INSERT OR IGNORE INTO spaces (id, kind, name, sort_order) VALUES ('projects', 'project_root', 'Projects', 1)",
        [],
    )?;
    conn.execute(
        "INSERT OR IGNORE INTO nodes (id, space_id, parent_id, kind, name, manual_order, sort_mode)
         VALUES ('inbox', 'notes', NULL, 'group', 'Inbox', 0, 'manual')",
        [],
    )?;

    if old_uris {
        crate::assets::backfill_unbound(&transaction)?;
    }
    crate::library::backfill(&transaction)?;
    crate::documents::backfill(&transaction, upgrading)?;
    transaction.commit()?;
    conn.execute_batch("PRAGMA journal_mode = WAL;")?;
    Ok((false, fresh))
}
