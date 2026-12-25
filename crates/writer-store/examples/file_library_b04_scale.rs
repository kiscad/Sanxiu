//! B04.14 S04 10,000-note storage & index benchmark on the exact B01 trajectory.
//! Measures fast-start first-writable (with & without index), index rebuild,
//! 100 quick-open queries, sidebar pagination, 1,000 edits + index catch-up,
//! and space breakdown. Real desktop window pixel latency is explicitly `null`.
#[allow(dead_code)]
#[path = "../../../tests/file_library/baseline_samples.rs"]
mod samples;

use samples::{SECOND_GROUP, Scenario, query};
use serde_json::{Value, json};
use std::{
    fs,
    sync::atomic::AtomicBool,
    time::Instant,
};
use writer_store::file_library::{
    Action, Request, Writer,
    fast::FastView,
    index::{IndexReader, IndexUpdater, RebuildJob, quick_open, remove_index},
    operations::{NewNote, Operation},
    space::inspect_space,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn elapsed_us(t: Instant) -> u64 {
    t.elapsed().as_micros() as u64
}

fn stats(values: &[u64]) -> Value {
    if values.is_empty() {
        return Value::Null;
    }
    let mut s = values.to_vec();
    s.sort_unstable();
    let p = |n: usize| s[(s.len() * n).div_ceil(100) - 1];
    json!({"n": s.len(), "p50": p(50), "p95": p(95), "p99": p(99), "max": p(100)})
}

fn proc_write_bytes() -> Option<u64> {
    fs::read_to_string("/proc/self/io").ok()?.lines().find_map(|line| {
        line.strip_prefix("write_bytes:")?
            .split_whitespace()
            .next()?
            .parse()
            .ok()
    })
}

fn main() -> Result<()> {
    let tmp = tempfile::Builder::new().prefix("sanxiu-b04-s04-").tempdir()?;
    let path = tmp.path().join("library");

    // 1. Seed 10,000 notes matching B01 S04 exactly.
    let t_seed = Instant::now();
    let w = Writer::create(&path)?;
    let s = w.begin()?;
    let k_grp = w.next(s, None)?;
    w.commit(&[Request {
        key: k_grp.clone(),
        now: 1,
        action: Action::Structure {
            base: w.snapshot()?.seq(),
            op: Operation::CreateGroup {
                id: SECOND_GROUP.into(),
                parent: None,
                name: "Other".into(),
            },
        },
        assets: vec![],
    }])?;
    w.ack(&k_grp)?;

    let mut notes = Vec::with_capacity(Scenario::Scale.size());
    for i in 0..Scenario::Scale.size() {
        let snap = Scenario::Scale.seed(i);
        notes.push(NewNote {
            id: snap.id.0.clone(),
            group: snap.group_id.0.clone(),
            source: snap.text_string(),
            objects: snap.objects.clone(),
            assets: vec![],
        });
    }
    let k_imp = w.next(s, None)?;
    w.commit(&[Request {
        key: k_imp.clone(),
        now: 2,
        action: Action::Structure {
            base: w.snapshot()?.seq(),
            op: Operation::Import { notes },
        },
        assets: vec![],
    }])?;
    w.ack(&k_imp)?;
    let seed_ms = t_seed.elapsed().as_millis() as u64;

    // 2. First-writable open WITHOUT index (B04.01).
    remove_index(&path)?;
    let t_no_idx = Instant::now();
    let view_no_idx = FastView::open(&path)?;
    let active_no_idx = view_no_idx.open_active(Some("s-00000"))?;
    let first_writable_no_index_us = elapsed_us(t_no_idx);
    assert_eq!(active_no_idx.sheet.as_ref().unwrap().id.0, "s-00000");
    let no_idx_access = view_no_idx.access_stats();

    // 3. Full index rebuild (B04.05) on 10,000 notes.
    let t_rebuild = Instant::now();
    let job = RebuildJob::start(&view_no_idx, Some("inbox"), &["s-00000".into()])?;
    let db_path = job.finish(&view_no_idx)?;
    let rebuild_ms = t_rebuild.elapsed().as_millis() as u64;
    let index_bytes = fs::metadata(&db_path)?.len();
    drop(view_no_idx);

    // 4. First-writable open WITH healthy index.
    let t_with_idx = Instant::now();
    let view = FastView::open(&path)?;
    let active = view.open_active(Some("s-00000"))?;
    let first_writable_with_index_us = elapsed_us(t_with_idx);
    assert_eq!(active.sheet.as_ref().unwrap().id.0, "s-00000");
    let with_idx_access = view.access_stats();

    let idx = IndexReader::open_for(&view)?.expect("healthy index");
    assert!(idx.is_clean_for(&view)?);

    // 5. Sidebar visible slice (50 rows out of 5,000 in inbox) with healthy index.
    let cancel = AtomicBool::new(false);
    let t_sb = Instant::now();
    let sb = view.sidebar_page("inbox", 0..50, Some(&idx), &cancel)?;
    let sidebar_with_index_us = elapsed_us(t_sb);
    assert!(sb.used_index);
    assert_eq!(sb.total, 5_000);
    assert_eq!(sb.cards.len(), 50);

    // 6. 100 Quick-Open queries matching B01 S04 exactly.
    let mut qo_times = Vec::with_capacity(Scenario::Scale.queries());
    for i in 0..Scenario::Scale.queries() {
        let (term, expected_ids) = query(i);
        let t = Instant::now();
        let page = quick_open(&view, Some(&idx), &term, 50)?;
        qo_times.push(elapsed_us(t));
        let got_ids: Vec<String> = page.hits.into_iter().map(|h| h.sheet_id).collect();
        assert_eq!(got_ids, expected_ids, "S04 query {i} ({term}) mismatch");
    }
    drop(idx);
    drop(view);

    // 7. 1,000 edits on s-00000 (batched in 50 batches of 20) + incremental index catch-up.
    let w_before = proc_write_bytes();
    let t_edits = Instant::now();
    let mut sheet = w.snapshot()?.load("s-00000")?;
    for _ in 0..50 {
        let mut batch = Vec::with_capacity(20);
        let mut key = w.next(s, Some("s-00000"))?;
        for _ in 0..20 {
            let tx = Scenario::Scale.edit(&sheet);
            (sheet, _) = writer_core::apply_transaction(&sheet, &tx)?;
            batch.push(Request {
                key: key.clone(),
                now: 100 + sheet.rev.0 as i64,
                action: Action::Edit {
                    created_at: sheet.created_at.unwrap_or(1),
                    tx,
                },
                assets: vec![],
            });
            key.number += 1;
        }
        let replies = w.commit(&batch)?;
        let keys: Vec<_> = replies.into_iter().map(|r| r.key).collect();
        w.ack_many(&keys)?;
    }
    let edits_ms = t_edits.elapsed().as_millis() as u64;

    let t_catchup = Instant::now();
    let view_after = FastView::open(&path)?;
    let mut updater = IndexUpdater::open_or_create(&view_after)?;
    updater.catch_up(&view_after)?;
    drop(updater);
    let catchup_ms = t_catchup.elapsed().as_millis() as u64;
    let w_after = proc_write_bytes();
    let edit_and_index_write_bytes = w_after.zip(w_before).map(|(a, b)| a - b);

    // Verify s-00000 matches expected rev 1000.
    let loaded = view_after.load_note("s-00000")?;
    assert_eq!(loaded.rev.0, 1_000);
    assert_eq!(loaded.content_id(), Scenario::Scale.expected(0, 1_000).content_id());
    drop(view_after);

    let space = inspect_space(&path, None, Some(&w))?;
    w.close(s)?;
    drop(w);

    let out = json!({
        "scenario": "s04-b04",
        "release": !cfg!(debug_assertions),
        "notes": Scenario::Scale.size(),
        "seed_ms": seed_ms,
        "first_writable_no_index_us": first_writable_no_index_us,
        "first_writable_no_index_files": no_idx_access,
        "first_writable_with_index_us": first_writable_with_index_us,
        "first_writable_with_index_files": with_idx_access,
        "index_rebuild_10k_ms": rebuild_ms,
        "index_bytes": index_bytes,
        "sidebar_50_of_5000_us": sidebar_with_index_us,
        "quick_open_100_us": stats(&qo_times),
        "edits_1000_ms": edits_ms,
        "index_catchup_ms": catchup_ms,
        "edit_and_index_process_write_bytes": edit_and_index_write_bytes,
        "space": space,
        "hardware_write_bytes": null,
        "ui_key_to_pixel": null,
        "real_window": false,
    });
    println!("{}", serde_json::to_string_pretty(&out)?);
    Ok(())
}
