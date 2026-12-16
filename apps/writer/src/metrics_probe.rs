//! Opt-in, single-window desktop probe used by tests/desktop/scale.py.
//! Read one byte from the harness's private memfd. Snapshot cumulative
//! histograms only at phase boundaries, so a render never clones them per key.
//! No identifiers, content, keystrokes, paths or absolute times are logged.

use gpui_kit::Window;
use std::fmt::Write;
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU8, Ordering};

static SIGNAL: LazyLock<Option<File>> = LazyLock::new(|| {
    let fd = std::env::var("WRITER_FRAME_METRICS_FD")
        .ok()?
        .parse::<u32>()
        .ok()?;
    let path = format!("/proc/self/fd/{fd}");
    if fd < 3
        || !std::fs::read_link(&path)
            .ok()?
            .to_str()?
            .starts_with("/memfd:writer-frames ")
    {
        return None;
    }
    File::open(path).ok()
});

pub(super) fn record(window: &Window, repo: &writer_store::library::LibraryRepository) {
    static LAST: AtomicU8 = AtomicU8::new(0);
    let Some(signal) = SIGNAL.as_ref() else {
        return;
    };
    let mut phase = [0u8];
    if !matches!(signal.read_at(&mut phase, 0), Ok(1))
        || !(1..=3).contains(&phase[0])
        || LAST.swap(phase[0], Ordering::Relaxed) == phase[0]
    {
        return;
    }
    let r = repo.read_stats();
    eprintln!(
        "WRITER_READ_METRICS {} summary_queries={} summary_rows={} sheet_batches={} sheet_reads={} sheet_bytes={} quick_queries={} quick_rows={} search_queries={} search_rows={}",
        phase[0],
        r.summary_queries,
        r.summary_rows,
        r.sheet_batches,
        r.sheet_reads,
        r.sheet_bytes,
        r.quick_queries,
        r.quick_rows,
        r.search_queries,
        r.search_rows
    );
    let snapshot = window.frame_duration_snapshot();
    let mut counts = String::new();
    let mut unmeasured = 0;
    for frame in &snapshot.by_refresh_interval {
        unmeasured += frame.frames_unmeasured;
        for (name, hist) in [
            ("draw", &frame.draw_duration),
            ("work", &frame.work),
            ("input", &frame.input_work),
        ] {
            for bucket in hist.iter_recorded() {
                let _ = write!(
                    counts,
                    " {name}:{}:{}",
                    bucket.value_iterated_to(),
                    bucket.count_at_value()
                );
            }
        }
    }
    eprintln!("WRITER_FRAME_METRICS {} {unmeasured}{counts}", phase[0]);
}
