//! Offline v1 snapshot probe. See SYNC_MEASUREMENTS.zh-CN.md for the isolated build.
use rusqlite::{Connection, OpenFlags};
use std::{fs, io::Read, path::Path, time::Instant};
use writer_core::{
    ByteOffset, EditTransaction, GroupId, Revision, Selection, SheetId, SheetSnapshot, TextEdit,
    TransactionId,
};
use writer_store::{
    backup::BackupManager,
    drive::{MAX_BUNDLE_BYTES, VaultBundle},
    library::{LibraryRepository, WorkspaceState},
    schema::{CURRENT_SCHEMA_VERSION, StoreError},
    writer_queue::WriterStore,
};

const ROUNDS: u64 = 7;
pub const T0: i64 = 1_700_000_000;
const KIB: usize = 1024;
const MIB: usize = 1024 * KIB;

fn timed<T>(f: impl FnOnce() -> Result<T, StoreError>) -> Result<(T, f64), StoreError> {
    let start = Instant::now();
    let value = f()?;
    Ok((value, start.elapsed().as_secs_f64() * 1000.0))
}

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_unstable_by(f64::total_cmp);
    values[values.len() / 2]
}

// Deterministic bytes, independent of the random local vault and backup IDs.
pub fn next(seed: &mut u64) -> u64 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    *seed
}

pub fn note(i: u64) -> String {
    let mut seed = i + 1;
    let mut text = format!("甲地，第 {i} 篇\n");
    while text.len() + 100 <= 4 * KIB {
        text.push_str(&format!(
            "河岸的柳树刚刚发芽。今天的观测记录为 {:016x}。\n",
            next(&mut seed)
        ));
    }
    text.push_str(&".".repeat(4 * KIB - text.len()));
    text
}

pub fn edit(store: &WriterStore, rev: u64) -> Result<(), StoreError> {
    let letter = if rev.is_multiple_of(2) { "乙" } else { "甲" };
    let mut tx = EditTransaction::simple_text(
        Revision(rev),
        TextEdit::replace(ByteOffset(0), ByteOffset(3), letter),
        Selection::caret(ByteOffset(0)),
        Selection::caret(ByteOffset(3)),
        false,
        "replace",
    );
    let mut seed = rev + 1;
    tx.id = TransactionId(uuid::Uuid::from_u64_pair(next(&mut seed), next(&mut seed)).to_string());
    let receipt = store.commit_transaction(SheetId("s0".into()), tx, T0 + rev as i64 + 1)?;
    assert_eq!(receipt.rev.0, rev + 1);
    Ok(())
}

fn sizes(path: &Path, assets: usize, blob_size: usize) -> std::io::Result<(u64, u64, u64)> {
    let mut head = [0; 37];
    fs::File::open(path)?.read_exact(&mut head)?;
    assert_eq!(&head[..13], b"SANXIU-VAULT\x01");
    let packed = u64::from_le_bytes(head[21..29].try_into().unwrap());
    let expanded = u64::from_le_bytes(head[29..37].try_into().unwrap());
    let bytes = fs::metadata(path)?.len();
    assert_eq!(bytes, 37 + packed + (assets * (8 + blob_size)) as u64 + 32);
    Ok((bytes, packed, expanded))
}

fn file_bytes(path: &Path) -> std::io::Result<u64> {
    let mut total = 0;
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            total += file_bytes(&entry.path())?;
        } else {
            total += entry.metadata()?.len();
        }
    }
    Ok(total)
}

fn run(name: &str, sheets: u64, prior: u64, n: usize, size: usize) -> Result<(), StoreError> {
    let tmp = tempfile::tempdir()?;
    let a = WriterStore::open(tmp.path().join("A"))?;
    for i in 0..sheets {
        let sheet = SheetSnapshot::new(SheetId(format!("s{i}")), GroupId("inbox".into()), &note(i));
        a.create_sheet(sheet, T0)?;
    }
    let mut seed = 0x123456789abcdef;
    for i in 0..n {
        let path = tmp.path().join(format!("{i}.bin"));
        let mut bytes = vec![0; size];
        for chunk in bytes.as_chunks_mut::<8>().0 {
            chunk.copy_from_slice(&next(&mut seed).to_le_bytes());
        }
        fs::write(&path, bytes)?;
        a.import_asset_for_sheet(
            &SheetId("s1".into()),
            &path,
            "application/octet-stream",
            "attachment",
            T0,
        )?;
        fs::remove_file(path)?;
    }
    for rev in 0..prior {
        edit(&a, rev)?;
    }

    let base = tmp.path().join("base.bundle");
    let initial = VaultBundle::create(&a, &base, T0 + prior as i64)?;
    let b_root = tmp.path().join("B");
    let b = VaultBundle::restore(&base, &b_root, MAX_BUNDLE_BYTES)?;
    let mut previous = VaultBundle::logical_digest(&b)?;
    assert_eq!(initial.digest, previous);
    assert_eq!(VaultBundle::logical_digest(&a)?, previous);
    let db = Connection::open_with_flags(a.db_path(), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let pages: u64 = db.query_row("PRAGMA page_count", [], |r| r.get(0))?;
    let page_size: u64 = db.query_row("PRAGMA page_size", [], |r| r.get(0))?;
    let checkpoints: u64 = db.query_row("SELECT count(*) FROM checkpoints", [], |r| r.get(0))?;
    assert_eq!(checkpoints, sheets + prior);
    drop(db);
    println!(
        "base {name} pages={pages} page_size={page_size} checkpoints={checkpoints} bytes={}",
        initial.bytes
    );

    let mut idle_us = Vec::new();
    let mut samples = Vec::new();
    let mut sent = 0;
    let repo = LibraryRepository::new(a.db_path());
    for round in 1..=ROUNDS {
        for _ in 0..101 {
            let ((digest, _), ms) = timed(|| VaultBundle::local_summary(&a))?;
            assert_eq!(digest, previous);
            idle_us.push(ms * 1000.0);
        }
        repo.save_workspace_state(&WorkspaceState {
            show_library: round.is_multiple_of(2),
            ..Default::default()
        })?;
        let ((unchanged, _), layout) = timed(|| VaultBundle::local_summary(&a))?;
        assert_eq!(unchanged, previous);
        edit(&a, prior + round - 1)?;
        let ((digest, count), changed) = timed(|| VaultBundle::local_summary(&a))?;
        assert_ne!(digest, previous);
        assert_eq!(count, sheets);
        let path = tmp.path().join(format!("{round}.bundle"));
        let now = T0 + (prior + round) as i64;
        let (m, create) = timed(|| VaultBundle::create(&a, &path, now))?;
        let (bytes, packed, expanded) = sizes(&path, n, size)?;
        assert_eq!((m.bytes, m.assets, &m.digest), (bytes, n as u64, &digest));
        let (verified, verify) = timed(|| VaultBundle::verify(&path, MAX_BUNDLE_BYTES))?;
        let (applied, apply) =
            timed(|| VaultBundle::apply(&b, &path, &previous, MAX_BUNDLE_BYTES))?;
        assert_eq!(verified, m);
        assert_eq!(applied, m);
        assert_eq!(VaultBundle::logical_digest(&b)?, digest);
        previous = digest;
        sent += bytes;
        let row = [
            bytes as f64,
            packed as f64,
            expanded as f64,
            layout,
            changed,
            create,
            verify,
            apply,
            verify + apply,
        ];
        println!("round {name} {round} {row:.4?}");
        samples.push(row);
    }
    let backups = b_root.join("backups");
    let saved = BackupManager::new(&backups)?.list_backups()?;
    assert_eq!(saved.len() as u64, ROUNDS);
    assert!(saved.iter().all(|m| m.manual_locked && m.assets.len() == n));
    let medians: Vec<_> = (0..samples[0].len())
        .map(|i| median(samples.iter().map(|row| row[i]).collect()))
        .collect();
    println!(
        "median {name} {medians:.4?} idle_us={:.3} sent_B={sent} backup_B={}",
        median(idle_us),
        file_bytes(&backups)?
    );
    Ok(())
}

fn main() -> Result<(), StoreError> {
    println!(
        "SQLite {} schema {CURRENT_SCHEMA_VERSION}",
        rusqlite::version()
    );
    println!(
        "[bundle_B, packed_B, expanded_B, layout_ms, changed_ms, create_ms, verify_ms, apply_ms, receive_ms]"
    );
    run("text", 100, 0, 0, 0)?;
    run("one16", 100, 0, 1, 16 * MIB)?;
    run("many16", 100, 0, 128, 128 * KIB)?;
    run("one64", 100, 0, 1, 64 * MIB)?;
    run("history", 100, 900, 0, 0)?;
    run("notes", 1000, 0, 0, 0)
}
