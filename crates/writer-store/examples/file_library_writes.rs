//! B03 storage-only replay. Both paths take synthetic inputs in new tempdirs.
#[allow(dead_code)]
#[path = "../../../tests/file_library/baseline_samples.rs"]
mod samples;

use samples::{Probe, Scenario};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    env, fs,
    os::unix::fs::MetadataExt,
    path::Path,
    thread,
    time::{Duration, Instant},
};
use writer_core::{Revision, SheetSnapshot, apply_transaction};
use writer_store::{
    file_library::{
        Action, Request, Writer,
        editor::{Editor, Purpose, WaitStatus},
        operations::Operation,
    },
    writer_queue::WriterStore,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const PRESS: u64 = 25_000;
const IDLE: u64 = 150_000;
const CONTINUOUS: u64 = 500_000;
const SAMPLE: Scenario = Scenario::Rewrite;

fn expected(bytes: usize, rev: u64) -> SheetSnapshot {
    let mut sheet = SAMPLE.expected(0, rev);
    let len = sheet.rope.len_chars();
    sheet.rope.insert(len, &"x".repeat(bytes - len));
    sheet
}

fn check(actual: &SheetSnapshot, bytes: usize, rev: u64) {
    let expected = expected(bytes, rev);
    assert_eq!(actual.id, expected.id);
    assert_eq!(actual.created_at, expected.created_at);
    assert_eq!(actual.group_id, expected.group_id);
    assert_eq!(actual.markup, expected.markup);
    assert_eq!(actual.rev, expected.rev);
    assert_eq!(actual.content_id(), expected.content_id());
}

fn size(path: &Path) -> Result<Value> {
    fn visit(dir: &Path, total: &mut [u64; 3]) -> Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let meta = entry.metadata()?;
            if meta.is_dir() {
                visit(&entry.path(), total)?;
            } else if meta.is_file() {
                total[0] += 1;
                total[1] += meta.len();
                total[2] += meta.blocks() * 512;
            } else {
                return Err("unexpected entry in synthetic library".into());
            }
        }
        Ok(())
    }
    let mut areas = BTreeMap::<String, [u64; 3]>::new();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let meta = entry.metadata()?;
        if meta.is_dir() {
            visit(
                &entry.path(),
                areas
                    .entry(entry.file_name().into_string().unwrap())
                    .or_default(),
            )?;
        } else {
            let counts = areas.entry("root".into()).or_default();
            counts[0] += 1;
            counts[1] += meta.len();
            counts[2] += meta.blocks() * 512;
        }
    }
    let total = areas
        .values()
        .fold([0, 0, 0], |a, b| [a[0] + b[0], a[1] + b[1], a[2] + b[2]]);
    Ok(json!({"files":total[0],"bytes":total[1],"allocated":total[2],"areas":areas}))
}

fn counter(path: &str, key: &str) -> Option<u64> {
    fs::read_to_string(path).ok()?.lines().find_map(|line| {
        line.strip_prefix(key)?
            .split_whitespace()
            .next()?
            .parse()
            .ok()
    })
}

fn writes() -> Option<u64> {
    counter("/proc/self/io", "write_bytes:")
}

fn elapsed(start: Instant) -> u64 {
    start.elapsed().as_micros() as u64
}

fn stats(values: &[u64]) -> Value {
    if values.is_empty() {
        return Value::Null;
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    let p = |n: usize| sorted[(sorted.len() * n).div_ceil(100) - 1];
    json!({"n":sorted.len(),"p50":p(50),"p95":p(95),"p99":p(99),"max":p(100)})
}

#[derive(Default)]
struct Report {
    sizes: Vec<Value>,
    commits: Vec<u64>,
    idle: Vec<u64>,
    age: Vec<u64>,
    raw: Vec<Value>,
    retries: u64,
    // A deterministic arrival clock. No sleeps or claims about actual UI latency.
    next_us: u64,
    free_us: u64,
    prior_confirmation_us: u64,
}

impl Report {
    fn sample(&mut self, path: &Path, rev: u64, event: &str) -> Result<()> {
        self.sizes.push(json!([rev, event, size(path)?]));
        Ok(())
    }

    fn batch(&mut self, rev: u64, n: u64, mode: &str, commit: u64, ack: u64) {
        let first = self.next_us;
        let last = first + (n - 1) * PRESS;
        let trigger = match mode {
            "continuous" => first + CONTINUOUS,
            "idle" => last + IDLE,
            _ => last,
        };
        let confirmed = trigger.max(self.free_us) + commit;
        self.next_us = trigger.max(last + PRESS);
        if mode == "idle" {
            self.idle.push(confirmed - last);
        } else if mode == "continuous" {
            let start = first.max(self.prior_confirmation_us).div_ceil(PRESS) * PRESS;
            for t in (start..confirmed).step_by(PRESS as usize) {
                self.age.push(t - first);
            }
        }
        self.prior_confirmation_us = confirmed;
        self.free_us = confirmed + ack;
        self.commits.push(commit);
        self.raw
            .push(json!([rev, n, mode, commit, ack, confirmed - first]));
    }

    fn finish(&self, bytes: usize, rev: u64, start: Option<u64>, backend: &str) -> Value {
        let written = writes().zip(start).map(|(end, start)| end - start);
        json!({
            "backend":backend, "release":!cfg!(debug_assertions), "source_bytes":bytes,
            "source_sha256":format!("{:x}",Sha256::digest(expected(bytes,rev).text_string())),
            "committed_batches":self.commits.len(),"edit_intents":rev,"verified_edit_receipts":rev,
            "lost_ack_retries":self.retries, "edit_process_write_bytes":written,
            "process_peak_rss_kib":counter("/proc/self/status","VmHWM:"),
            "hardware_write_bytes":null,"ui_key_to_pixel":null,
            "receipt_us":stats(&self.commits),"modeled_idle_us":stats(&self.idle),
            "modeled_oldest_age_us":stats(&self.age),
            "batch_fields":["last_revision","size","trigger","commit_us","ack_us","modeled_first_to_receipt_us"],
            "batches":self.raw,"area_fields":["files","bytes","allocated"],
            "samples":self.sizes
        })
    }
}

// B01's actual writer with two automatic checkpoints and the change log.
// The SQLite API commits each intent independently.
fn sqlite(path: &Path, bytes: usize, edits: u64) -> Result<Value> {
    let mut report = Report::default();
    let store = WriterStore::open_exclusive(path)?;
    let mut sheet = expected(bytes, 0);
    store.create_sheet(sheet.clone(), 1)?;
    drop(store);
    report.sample(path, 0, "seed")?;
    let store = WriterStore::open_exclusive(path)?;
    let start = writes();
    for rev in 1..=edits {
        let tx = SAMPLE.edit(&sheet);
        let (next, _) = apply_transaction(&sheet, &tx)?;
        let t = Instant::now();
        let row = store.commit_transaction(sheet.id.clone(), tx, (10_000 + rev) as i64)?;
        let commit = elapsed(t);
        assert_eq!(row.sheet_id, sheet.id);
        assert_eq!(row.rev, Revision(rev));
        report.batch(rev, 1, "direct", commit, 0);
        sheet = next;
        if rev.is_multiple_of(20) {
            report.sample(path, rev, "open")?;
        }
    }
    drop(store);
    report.sample(path, edits, "closed")?;
    let data = report.finish(bytes, edits, start, "sqlite");
    let store = WriterStore::open_exclusive(path)?;
    check(&store.load_sheet(&sheet.id)?, bytes, edits);
    Ok(data)
}

fn seed(path: &Path, sheet: &SheetSnapshot) -> Result<()> {
    let writer = Writer::create(path)?;
    let session = writer.begin()?;
    let key = writer.next(session, None)?;
    let action = Action::Structure {
        base: writer.snapshot()?.seq(),
        op: Operation::Create {
            id: sheet.id.0.clone(),
            group: sheet.group_id.0.clone(),
            source: sheet.text_string(),
            objects: sheet.objects.clone(),
        },
    };
    writer.commit(&[Request {
        action,
        key: key.clone(),
        now: 1,
        assets: vec![],
    }])?;
    writer.ack_many(&[key])?;
    writer.close(session)?;
    Ok(())
}

fn collect(writer: &Writer) -> Result<()> {
    writer.collect(&writer.preview()?, false)?;
    Ok(())
}

#[derive(Copy, Clone, PartialEq)]
enum Mode {
    // S03 pressure test, and S05 continuous batches.
    Batch,
    // Same B01 probes but no forced collection in the edit loop.
    Automatic,
    Direct,
}

fn files(path: &Path, bytes: usize, edits: u64, mode: Mode) -> Result<Value> {
    let direct = mode == Mode::Direct;
    let automatic = mode == Mode::Automatic;
    let interval = if automatic { 100 } else { 1000 };
    let boundary = |rev: u64| SAMPLE.probe(rev).is_some() || rev % interval == 1;
    let mut report = Report::default();
    let mut sheet = expected(bytes, 0);
    let id = sheet.id.0.clone();
    seed(path, &sheet)?;
    let mut writer = Writer::open(path)?;
    check(&writer.snapshot()?.load(&id)?, bytes, 0);
    collect(&writer)?;
    report.sample(path, 0, "seed")?;
    let start = writes();
    let mut session = writer.begin()?;
    let mut reader = None;
    let mut rev = 0;
    while rev < edits {
        let first = rev + 1;
        let probe = if bytes == 1024 {
            SAMPLE.probe(first)
        } else {
            None
        };
        match probe {
            Some(Probe::HoldReader) => reader = Some(writer.snapshot()?),
            Some(Probe::ReleaseReader) => {
                check(&reader.as_ref().unwrap().load(&id)?, bytes, rev - 512);
                assert!(matches!(
                    writer.collect(&writer.preview()?, false),
                    Err(writer_store::schema::StoreError::VaultBusy)
                ));
                report.sample(path, rev, "reader-held")?;
                drop(reader.take());
                if !automatic {
                    collect(&writer)?;
                }
                report.sample(path, rev, "reader-released")?;
            }
            Some(Probe::Restart) => {
                writer.close(session)?;
                drop(writer);
                writer = Writer::open(path)?;
                check(&writer.snapshot()?.load(&id)?, bytes, rev);
                session = writer.begin()?;
            }
            _ => {}
        }
        match first % 10_000 {
            5001 if !automatic => {
                collect(&writer)?;
                report.sample(path, rev, "before-pause")?;
                writer.pause_gc(true);
            }
            6001 if !automatic => {
                report.sample(path, rev, "paused")?;
                writer.pause_gc(false);
                collect(&writer)?;
                report.sample(path, rev, "resumed")?;
            }
            _ => {}
        }
        let idle = !direct && first % interval == 1;
        let limit = if direct {
            1
        } else if idle {
            4
        } else {
            CONTINUOUS / PRESS
        };
        let mut batch = Vec::new();
        let mut key = writer.next(session, Some(&id))?;
        loop {
            let tx = SAMPLE.edit(&sheet);
            (sheet, _) = apply_transaction(&sheet, &tx)?;
            rev += 1;
            batch.push(Request {
                key: key.clone(),
                now: (10_000 + rev) as i64,
                action: Action::Edit { created_at: 1, tx },
                assets: vec![],
            });
            if rev == edits || rev - first + 1 == limit || (bytes == 1024 && boundary(rev + 1)) {
                break;
            }
            key.number += 1;
        }
        let t = Instant::now();
        let mut results = writer.commit(&batch)?;
        if matches!(probe, Some(Probe::LoseReceiptAndRetry)) {
            drop(writer);
            writer = Writer::open(path)?;
            let replay = writer.commit(&batch)?;
            assert_eq!(results, replay);
            results = replay;
            report.retries += 1;
        }
        let commit = elapsed(t);
        assert_eq!(batch.len(), results.len());
        for (i, (request, row)) in batch.iter().zip(&results).enumerate() {
            assert_eq!(row.key, request.key);
            assert_eq!(row.revisions[&id], first + i as u64);
            assert_eq!(row.sequence, results[0].sequence);
        }
        let keys = results.into_iter().map(|r| r.key).collect::<Vec<_>>();
        let t = Instant::now();
        writer.ack_many(&keys)?;
        let ack = elapsed(t);
        if matches!(probe, Some(Probe::LoseReceiptAndRetry)) {
            writer.close(session)?;
            session = writer.begin()?;
        }
        let n = rev - first + 1;
        let mode = if direct {
            "direct"
        } else if idle {
            "idle"
        } else if n == limit {
            "continuous"
        } else {
            "flush"
        };
        report.batch(rev, n, mode, commit, ack);
        let sample_step = if bytes == 1024 {
            1000
        } else if direct {
            20
        } else {
            1
        };
        if rev.is_multiple_of(sample_step) || rev == edits {
            report.sample(path, rev, "open")?;
        }
    }
    writer.close(session)?;
    collect(&writer)?;
    drop(writer);
    report.sample(path, rev, "closed")?;
    let data = report.finish(
        bytes,
        rev,
        start,
        match mode {
            Mode::Batch => "files",
            Mode::Automatic => "files-auto",
            Mode::Direct => "files-direct",
        },
    );
    let writer = Writer::open(path)?;
    check(&writer.snapshot()?.load(&id)?, bytes, rev);
    Ok(data)
}

// Use the actual save worker, its timer and delivery channel. Here we enable
// mergeable edits and leave the caret at the start of the next replacement.
fn paced(path: &Path) -> Result<Value> {
    let initial = expected(1024, 0);
    seed(path, &initial)?;
    let mut editor = Editor::new(Writer::open(path)?)?;
    let id = initial.id.0;
    let pane = editor.attach(&id)?;
    let press = |editor: &mut Editor| -> Result<Instant> {
        let t = Instant::now();
        let mut tx = SAMPLE.edit(editor.snapshot(&pane)?);
        tx.mergeable = true;
        tx.selection_after = tx.selection_before;
        editor.edit(&pane, tx, vec![], 10_000)?;
        Ok(t)
    };
    let mut confirmed = 0;
    let mut batches = 0;
    let mut last_sequence = 0;
    let mut receive = |editor: &mut Editor| -> Result<u64> {
        for receipt in editor.poll()? {
            confirmed += 1;
            assert_eq!(receipt.revisions[&id], confirmed);
            if receipt.sequence != last_sequence {
                last_sequence = receipt.sequence;
                batches += 1;
            }
        }
        Ok(confirmed)
    };
    let (mut idle, mut age, mut manual) = (Vec::new(), Vec::new(), Vec::new());
    for rev in 1..=100 {
        let t = press(&mut editor)?;
        while receive(&mut editor)? < rev {
            if t.elapsed() > Duration::from_secs(10) {
                return Err("idle save timed out".into());
            }
            thread::sleep(Duration::from_millis(2));
        }
        idle.push(elapsed(t));
    }
    let start = Instant::now();
    let mut pressed = Vec::new();
    for i in 0..600 {
        thread::sleep(
            (start + Duration::from_micros(i * PRESS)).saturating_duration_since(Instant::now()),
        );
        pressed.push(press(&mut editor)?);
        let next = (receive(&mut editor)? - 100) as usize;
        age.push(pressed.get(next).copied().map_or(0, elapsed));
    }
    let tail = Instant::now();
    while receive(&mut editor)? < 700 {
        if tail.elapsed() > Duration::from_secs(10) {
            return Err("continuous save timed out".into());
        }
        thread::sleep(Duration::from_millis(2));
    }
    for rev in 701..=800 {
        press(&mut editor)?;
        let t = Instant::now();
        let wait = editor.barrier(Purpose::Save)?;
        assert!(matches!(editor.wait(&wait)?, WaitStatus::Ready { .. }));
        manual.push(elapsed(t));
        assert_eq!(receive(&mut editor)?, rev);
    }
    editor.finish()?;
    drop(editor);
    check(&Writer::open(path)?.snapshot()?.load(&id)?, 1024, 800);
    Ok(json!({"backend":"files","release":!cfg!(debug_assertions),
        "edit_intents":800,"verified_edit_receipts":confirmed,"committed_batches":batches,
        "idle_us":stats(&idle),"oldest_age_us":stats(&age),"manual_us":stats(&manual),
        "idle_samples":idle,"age_samples":age,"manual_samples":manual,
        "press_us":pressed.into_iter().map(|t| t.duration_since(start).as_micros()).collect::<Vec<_>>(),
        "ui_key_to_pixel":null}))
}

fn main() -> Result<()> {
    let args = env::args().skip(1).collect::<Vec<_>>();
    let tmp = tempfile::Builder::new().prefix("sanxiu-b03-").tempdir()?;
    let path = tmp.path().join("library");
    let report =
        match args.as_slice() {
            [s] if s == "s03" => files(&path, 1024, 10_000, Mode::Batch)?,
            [s] if s == "s03-long" => files(&path, 1024, 100_000, Mode::Batch)?,
            [s] if s == "s03-auto" => files(&path, 1024, 10_000, Mode::Automatic)?,
            [s] if s == "s03-paced" => paced(&path)?,
            [s, backend, kib] if s == "s05" => {
                let kib = kib.parse::<usize>()?;
                if !matches!(kib, 64 | 1024 | 2048) {
                    return Err("expected 64, 1024, or 2048 KiB".into());
                }
                match backend.as_str() {
                    "files" => files(&path, kib * 1024, 100, Mode::Batch)?,
                    "files-long" => files(&path, kib * 1024, 1000, Mode::Batch)?,
                    "files-direct" => files(&path, kib * 1024, 100, Mode::Direct)?,
                    "sqlite" => sqlite(tmp.path(), kib * 1024, 100)?,
                    _ => return Err("expected files, files-long, files-direct or sqlite".into()),
                }
            }
            _ => return Err(
                "use s03, s03-long, s03-auto, s03-paced, or s05 <files|files-long|files-direct|sqlite> <64|1024|2048>"
                    .into(),
            ),
        };
    println!("{report}");
    Ok(())
}
