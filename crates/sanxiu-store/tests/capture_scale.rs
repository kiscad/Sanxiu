//! Destructive operations are confined to a synthetic, temporary vault.
//! cargo test -p writer-store --test capture_scale -- --ignored --nocapture
use std::time::Instant;
use sanxiu_store::{
    capture::{CaptureInput, CaptureStore, Filter},
    writer_queue::WriterStore,
};

fn measure(label: &str, mut run: impl FnMut()) {
    let mut samples = Vec::new();
    let start = Instant::now();
    run();
    let first = start.elapsed();
    for _ in 0..30 {
        let start = Instant::now();
        run();
        samples.push(start.elapsed());
    }
    samples.sort();
    println!(
        "{label}: first={first:?} median={:?} p95={:?}",
        samples[14], samples[28]
    );
}

#[test]
#[ignore = "10,020 synthetic materials, time and disk benchmark"]
fn inbox_and_search_ten_thousand() {
    let temp = tempfile::tempdir().unwrap();
    let _notes = WriterStore::open(temp.path()).unwrap();
    let db = CaptureStore::open(temp.path()).unwrap();
    let mut long_id = String::new();
    let start = Instant::now();
    for i in 0..10020 {
        let mut text = if i < 10000 {
            let mut p = "小样本实验，先记下判断条件，再核对原文与数据。\n".repeat(128);
            let mut end = 8150;
            while !p.is_char_boundary(end) {
                end -= 1;
            }
            p.truncate(end);
            p
        } else {
            "甲乙丙丁戊己庚辛壬癸".repeat(10000)
        };
        if i < 20 {
            text.push_str("断网回查");
        }
        let r = db
            .save(CaptureInput {
                request_id: format!("perf-{i}"),
                url: format!("https://journal.example/{i}"),
                author: format!("作者-{}", i % 100),
                title: format!("文集 {i:05}"),
                scope: "full".into(),
                text,
                ..Default::default()
            })
            .unwrap();
        long_id = r.source_id;
    }
    let size = temp
        .path()
        .join("capture-v1/catalog.sqlite")
        .metadata()
        .unwrap()
        .len();
    println!("written={:?} size_bytes={size}", start.elapsed());
    measure_library(temp.path(), &long_id);
}

fn measure_library(root: &std::path::Path, long_id: &str) {
    let db = CaptureStore::open_existing(root).unwrap().unwrap();
    for (label, query, expected) in [
        ("inbox", "", ""),
        ("title", "文集 000", ""),
        ("author", "作者-35", ""),
        ("text", "断网回查", "断网回查"),
        ("miss", "根本不存在的词", ""),
    ] {
        let filter = Filter {
            query: query.into(),
            limit: 20,
            ..Default::default()
        };
        measure(label, || {
            let rows = db.list(&filter).unwrap();
            assert_eq!(rows.len(), if label == "miss" { 0 } else { 20 });
            if !expected.is_empty() {
                assert!(
                    rows.iter()
                        .all(|s| s.hit.is_some() && s.preview.contains(expected))
                );
            }
        });
    }
    measure("long", || {
        let doc = db.get(long_id, None).unwrap();
        assert_eq!(doc.blocks[0].text.len(), 300000);
    });
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let cancelled = Arc::new(AtomicBool::new(false));
    let token = cancelled.clone();
    let task = std::thread::spawn(move || {
        db.list_cancellable(
            &Filter {
                query: "正文检索取消测试".into(),
                ..Default::default()
            },
            token,
        )
    });
    std::thread::sleep(std::time::Duration::from_millis(50));
    let cancel_start = Instant::now();
    cancelled.store(true, Ordering::Release);
    let result = task.join().unwrap();
    assert!(result.is_err() || result.unwrap().is_empty());
    println!("cancel_to_stop={:?}", cancel_start.elapsed());
    #[cfg(target_os = "linux")]
    if let Ok(status) = std::fs::read_to_string("/proc/self/status")
        && let Some(peak) = status.lines().find(|s| s.starts_with("VmHWM:"))
    {
        println!("{peak}");
    }
}
