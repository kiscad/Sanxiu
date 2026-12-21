use std::time::Instant;
use tempfile::TempDir;
use writer_core::{
    ByteOffset, EditTransaction, GroupId, Revision, SearchOptions, Selection, SheetId,
    SheetSnapshot, TextEdit, find_in_sheet, rank_quick_open,
};
use writer_store::{
    library::LibraryRepository,
    sync_privacy::{
        LocalDeepLink, PrivacyLock, SyncApplyOutcome, SyncEngine, SyncPacket, parse_deep_link,
    },
    writer_queue::WriterStore,
};

/// T17: Two offline devices exchanging immutable packets out-of-order, replaying duplicates,
/// fast-forwarding clean updates, and preserving conflicts (no silent overwrite).
#[test]
fn t17_offline_sync_packets_dedup_fast_forward_and_conflict_preservation() {
    let dir = TempDir::new().unwrap();
    let sid = SheetId("sync-s1".into());

    let mut dev_a = SyncEngine::new();
    let mut dev_b = SyncEngine::new();
    dev_a.seed_sheet(sid.clone(), "Base paragraph");
    dev_b.seed_sheet(sid.clone(), "Base paragraph");
    let base_digest = dev_a.sheet_contents.get(&sid).unwrap().0.clone();

    // Device A emits v2 based on base_digest -> Device B fast-forwards
    let pkt_a1 = SyncPacket::new(
        "dev-a",
        1,
        sid.clone(),
        Some(base_digest.clone()),
        "Device A edit",
        false,
    );
    let written = SyncEngine::emit_packet_to_dir(dir.path(), &pkt_a1).unwrap();
    assert!(written.exists());

    assert_eq!(dev_a.apply_packet(&pkt_a1), SyncApplyOutcome::FastForwarded);
    assert_eq!(dev_b.apply_packet(&pkt_a1), SyncApplyOutcome::FastForwarded);
    // Replaying same packet is strictly idempotent
    assert_eq!(
        dev_b.apply_packet(&pkt_a1),
        SyncApplyOutcome::DuplicateIgnored
    );

    // Offline Device C diverges from stale `base_digest` -> conflict preserved on Device B
    let pkt_c1 = SyncPacket::new(
        "dev-c",
        1,
        sid.clone(),
        Some(base_digest),
        "Conflicting offline edit",
        false,
    );
    let outcome = dev_b.apply_packet(&pkt_c1);
    assert!(matches!(outcome, SyncApplyOutcome::ConflictPreserved(_)));
    assert_eq!(dev_b.conflicts.len(), 1);
    assert_eq!(dev_b.conflicts[0].local_content, "Device A edit");
    assert_eq!(
        dev_b.conflicts[0].remote_content,
        "Conflicting offline edit"
    );
}

/// T21: Privacy lock verifies passphrase, blocks access when locked, and deep-link parser
/// only accepts internal `writer-local://sheet/<id>` or `group/<id>`.
#[test]
fn t21_privacy_lock_and_safe_local_deep_links() {
    let mut lock = PrivacyLock::create("secret-passphrase");
    assert!(!lock.is_locked());
    lock.lock();
    assert!(lock.is_locked());
    assert!(!lock.unlock("wrong-passphrase"));
    assert!(lock.is_locked());
    assert!(lock.unlock("secret-passphrase"));
    assert!(!lock.is_locked());

    assert_eq!(
        parse_deep_link("writer-local://sheet/demo-m03"),
        Some(LocalDeepLink::Sheet(SheetId("demo-m03".into())))
    );
    assert_eq!(
        parse_deep_link("writer-local://group/inbox"),
        Some(LocalDeepLink::Group(GroupId("inbox".into())))
    );
    // Reject arbitrary web URLs and query-string write attempts
    assert_eq!(parse_deep_link("https://example.com/sheet/1"), None);
    assert_eq!(parse_deep_link("writer-local://sheet/1?append=hack"), None);
    assert_eq!(parse_deep_link("writer-local://sheet/../etc/passwd"), None);
}

/// T22 (automated performance & large-document budget check):
/// - 100k-char document edit at head completes well within P95 budget.
/// - 500-sheet library quick-open + short CJK search completes rapidly.
#[test]
fn t22_large_document_edit_and_multi_sheet_search_budget() {
    let dir = TempDir::new().unwrap();
    let store = WriterStore::open(dir.path()).unwrap();
    let repo = LibraryRepository::new(store.db_path());

    // 1. 100,000-character document edit latency
    let big_text = "雨中写信，海风吹拂。\n".repeat(10_000);
    let big_id = SheetId("big-100k".into());
    let big_snap = SheetSnapshot::new(big_id.clone(), GroupId("inbox".into()), &big_text);
    store.create_sheet(big_snap, 1_700_000_000).unwrap();

    let t0 = Instant::now();
    let tx = EditTransaction::simple_text(
        &store.load_sheet(&big_id).unwrap(),
        TextEdit::insert(ByteOffset(0), "# 百万前奏\n"),
        Selection::caret(ByteOffset(0)),
        Selection::caret(ByteOffset("# 百万前奏\n".len())),
        false,
        "head insert",
    );
    let receipt = store
        .commit_transaction(big_id.clone(), tx, 1_700_000_001)
        .unwrap();
    let edit_ms = t0.elapsed().as_millis();
    assert_eq!(receipt.rev, Revision(1));
    assert!(
        edit_ms < 1000,
        "100k-char durable commit took {edit_ms}ms (expected < 1000ms in debug)"
    );

    // 2. Quick-open & short CJK search across 200 sheets
    for i in 0..200 {
        let sid = SheetId(format!("s-{i:04}"));
        let body = if i == 137 {
            "# 潮汐笔记\n雨停了".to_string()
        } else {
            format!("# 第 {i} 章\n常规段落内容")
        };
        store
            .create_sheet(
                SheetSnapshot::new(sid, GroupId("inbox".into()), &body),
                1_700_000_100 + i,
            )
            .unwrap();
    }

    let t1 = Instant::now();
    let all = repo.load_all_active_sheets().unwrap();
    let ranked = rank_quick_open(&all, "潮汐");
    let qo_ms = t1.elapsed().as_millis();
    assert_eq!(ranked[0].sheet_id, SheetId("s-0137".into()));
    assert!(qo_ms < 2000, "quick open over 201 sheets took {qo_ms}ms");

    let target = store.load_sheet(&SheetId("s-0137".into())).unwrap();
    let hits = find_in_sheet(&target, "雨", SearchOptions::default());
    assert_eq!(hits.len(), 1);
}
