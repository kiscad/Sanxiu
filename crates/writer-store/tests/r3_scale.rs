//! Reproducible read-path comparison. This measures API wall-clock time and
//! loaded sheets. UI layout and presentation are deliberately outside scope.
//! Run with `cargo test --release --locked -p writer-store --test r3_scale -- --ignored --nocapture`.
use std::hint::black_box;
use std::time::{Duration, Instant};
use writer_core::{GroupId, SheetId, SheetSnapshot, rank_quick_open};
use writer_store::{library::LibraryRepository, writer_queue::WriterStore};

fn ms(time: Duration) -> f64 {
    time.as_secs_f64() * 1000.
}
fn percentile(mut values: Vec<Duration>, fraction: usize) -> f64 {
    values.sort_unstable();
    ms(values[(values.len() * fraction).div_ceil(100) - 1])
}

#[test]
#[ignore = "release validation with a temporary 10,000-sheet SQLite vault"]
fn compare_read_paths() {
    if cfg!(debug_assertions) {
        panic!("run with --release");
    }
    let root = tempfile::tempdir().unwrap();
    let store = WriterStore::open(root.path()).unwrap();
    let repo = LibraryRepository::new(store.db_path());
    let group = GroupId("inbox".into());
    let mut n = 0;
    let source = |i: usize| {
        format!(
            "# 草稿 {i:05}\n\n{}",
            "风起时，河岸边有人等过路的船。\nThe river flows.\n".repeat(16)
        )
    };
    let active = source(0);
    assert_eq!(active.len(), 1024);
    println!(
        "R3 scale,header,n,run,list_ms,stream_ms,list_plus_stream_ms,all_open_ms,bounded_stream_ms,incremental_ms,indexed_open_ms"
    );
    for count in [1, 201, 1000, 10_000] {
        while n < count {
            store
                .create_sheet(
                    SheetSnapshot::new(SheetId(format!("s-{n}")), group.clone(), &source(n)),
                    n as i64 + 1,
                )
                .unwrap();
            n += 1;
        }
        let mut indexed = Vec::new();
        let mut summaries = Vec::new();
        let mut full = Vec::new();
        let mut stream = Vec::new();
        let mut list_times = Vec::new();
        for run in 0..=5 {
            let t = Instant::now();
            let groups = repo.list_groups().unwrap();
            let projects = repo.list_projects().unwrap();
            let list = repo.list_sheets_in_group(&group).unwrap();
            let t1 = Instant::now();
            let rows: Vec<_> = list
                .iter()
                .enumerate()
                .map(|(idx, row)| {
                    let text = if idx == 0 {
                        active.clone()
                    } else {
                        store.load_sheet(&row.id).unwrap().text_string()
                    };
                    (row.id.clone(), row.title.clone(), text, row.material)
                })
                .collect();
            let t2 = Instant::now();
            let all = repo.load_all_active_sheets().unwrap();
            let candidates = rank_quick_open(&all, "草稿");
            let t3 = Instant::now();
            assert_eq!(rows.len(), count);
            assert_eq!(candidates.len(), count);
            let window = list
                .iter()
                .skip(1)
                .take(4)
                .map(|s| s.id.clone())
                .collect::<Vec<_>>();
            let start = Instant::now();
            let neighbors = if window.is_empty() {
                Vec::new()
            } else {
                repo.load_for_export(&window).unwrap()
            };
            let t4 = Instant::now();
            let summary = repo.sheet_summary(&list[0].id).unwrap();
            let t5 = Instant::now();
            let sample = repo.quick_open("草稿", 50).unwrap();
            let t6 = Instant::now();
            assert_eq!(sample, &candidates[..count.min(50)]);
            assert_eq!(summary, list[0]);
            assert_eq!(neighbors.len(), (count - 1).min(4));
            black_box((
                groups, projects, list, rows, all, candidates, neighbors, summary, sample,
            ));
            if run > 0 {
                println!(
                    "R3 scale,sample,{count},{run},{:.3},{:.3},{:.3},{:.3},{:.3},{:.3},{:.3}",
                    ms(t1 - t),
                    ms(t2 - t1),
                    ms(t2 - t),
                    ms(t3 - t2),
                    ms(t4 - start),
                    ms(t5 - t4),
                    ms(t6 - t5)
                );
                full.push(t2 - t);
                list_times.push(t1 - t);
                stream.push(t4 - start);
                indexed.push(t6 - t5);
                summaries.push(t5 - t4);
            }
        }
        let mut hot = Vec::new();
        if count == 10_000 {
            for i in 0..100 {
                let query = match i % 4 {
                    0 => "草稿".to_string(),
                    1 => "RIVER".to_string(),
                    2 => format!("草稿 {:05}", (i * 257) % count),
                    _ => "河".to_string(),
                };
                let begin = Instant::now();
                let result = repo.quick_open(&query, 50).unwrap();
                hot.push(begin.elapsed());
                assert!(!result.is_empty());
                black_box(result);
            }
            println!(
                "R3 scale,hot_read_p95_ms,{count},n=100,{:.3}",
                percentile(hot, 95)
            );
        }
        println!(
            "R3 scale,median_ms,{count},list={:.3},legacy_list_and_full_stream={:.3},four_neighbors={:.3},one_summary={:.3},quick_open_50={:.3}",
            percentile(list_times, 50),
            percentile(full, 50),
            percentile(stream, 50),
            percentile(summaries, 50),
            percentile(indexed, 50)
        );
    }
}
