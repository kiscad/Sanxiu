//! A synthetic protocol trial, independent of SSH accounts or a running GUI.
use super::*;
use std::{
    cell::Cell,
    process::Command,
    thread,
    time::{Duration, Instant},
};

#[derive(Default)]
struct Traffic {
    requests: u64,
    listings: u64,
    sent: u64,
    received: u64,
    verified: u64,
}

struct Link<'a> {
    remote: &'a Folder,
    wait: Duration,
    traffic: Cell<Traffic>,
    interrupt_after: Cell<Option<u32>>,
}

impl Link<'_> {
    fn request(&self, measure: impl FnOnce(&mut Traffic)) {
        let mut traffic = self.traffic.take();
        traffic.requests += 1;
        measure(&mut traffic);
        self.traffic.set(traffic);
        thread::sleep(self.wait);
    }
    fn transfer(&self) -> Result<()> {
        match self.interrupt_after.get() {
            Some(0) => return Err("simulated disconnection".into()),
            Some(n) => self.interrupt_after.set(Some(n - 1)),
            None => {}
        }
        Ok(())
    }
}

impl Remote for Link<'_> {
    fn list(&self) -> Result<Vec<String>> {
        let names = self.remote.list()?;
        self.request(|t| t.listings += names.iter().map(|n| n.len() as u64 + 3).sum::<u64>());
        Ok(names)
    }
    fn upload(&self, path: &Path, name: &str) -> Result<()> {
        self.transfer()?;
        self.request(|t| t.sent += path.metadata().unwrap().len());
        self.remote.upload(path, name)
    }
    fn download(&self, name: &str, path: &Path, limit: u64) -> Result<()> {
        self.transfer()?;
        self.request(|t| t.received += self.remote.path(name).metadata().unwrap().len());
        self.remote.download(name, path, limit)
    }
    fn verify_objects(&self, expected: &BTreeMap<String, u64>) -> Result<()> {
        // Model SSH batch verification, not a download of reused objects.
        self.request(|t| t.verified += expected.values().sum::<u64>());
        self.remote.verify_objects(expected)
    }
}

fn bytes(path: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let meta = entry.metadata().ok()?;
            Some(if meta.is_dir() {
                bytes(&entry.path())
            } else {
                meta.len()
            })
        })
        .sum()
}

impl Link<'_> {
    fn measure<T>(&self, phase: &str, operation: impl FnOnce() -> T) -> T {
        let _ = self.traffic.take();
        let before = bytes(self.remote.0.path());
        let done = AtomicBool::new(false);
        let temp = std::env::temp_dir();
        let start = Instant::now();
        let (value, peak) = thread::scope(|scope| {
            let sample = scope.spawn(|| {
                let mut peak = 0;
                while !done.load(Ordering::Relaxed) {
                    peak = peak.max(bytes(&temp));
                    thread::sleep(Duration::from_millis(5));
                }
                peak
            });
            let value = std::panic::catch_unwind(std::panic::AssertUnwindSafe(operation));
            done.store(true, Ordering::Relaxed);
            (
                value.unwrap_or_else(|e| std::panic::resume_unwind(e)),
                sample.join().unwrap(),
            )
        });
        let t = self.traffic.take();
        let total = bytes(self.remote.0.path());
        println!(
            "T31,{phase},{},{},{},{},{},{},{},{},{}",
            start.elapsed().as_millis(),
            t.requests,
            t.listings,
            t.sent,
            t.received,
            t.verified,
            peak,
            total - before,
            total
        );
        value
    }
}

// Run in an isolated child so TMPDIR contains only measured scratch files.
// Vault, cache, fixture, backups and repository all live outside that tree.
#[test]
#[ignore = "10k notes, lengthy history, interrupted transfers and 25ms per request"]
fn repository_scale() {
    if std::env::var_os("SANXIU_SCALE_CHILD").is_none() {
        let dir = tempfile::tempdir().unwrap();
        let scratch = dir.path().join("scratch");
        fs::create_dir(&scratch).unwrap();
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "repository_scale",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("SANXIU_SCALE_CHILD", "1")
            .env("XDG_CONFIG_HOME", dir.path().join("config"))
            .env("TMPDIR", &scratch)
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let root = std::env::temp_dir().parent().unwrap().to_owned();
    let peer = || {
        let dir = tempfile::tempdir_in(&root).unwrap();
        Peer {
            store: WriterStore::open(dir.path().join("vault")).unwrap(),
            cfg: Settings {
                channel: "main".into(),
                ..Settings::default()
            },
            dir,
        }
    };
    let (mut a, mut b) = (peer(), peer());
    let remote = Folder(tempfile::tempdir_in(&root).unwrap());
    let mut link = Link {
        remote: &remote,
        wait: Duration::ZERO,
        traffic: Cell::default(),
        interrupt_after: Cell::default(),
    };
    println!(
        "T31,phase,ms,requests,list_bytes,up_bytes,down_bytes,server_verified_bytes,scratch_sample_bytes,growth_bytes,total_bytes"
    );
    let round = |p: &Peer, link: &Link, choice: Option<Decision>| {
        exchange(&p.store, &p.cfg, link, choice, &AtomicBool::new(false))
    };
    a.edit("s0");
    link.measure("history128", || {
        for n in 0..128 {
            a.add_text("s0", &format!("{n}\n"));
            a.store
                .create_version(&SheetId("s0".into()), "旧稿", n + 200)
                .unwrap();
            let decision = (n == 0).then(|| Decision(a.review(&remote), Choice::Local));
            let Outcome::Published(tip) = round(&a, &link, decision).unwrap() else {
                panic!()
            };
            a.cfg.record(&tip);
        }
    });
    for i in 1..10_000 {
        let body = format!(
            "# 草稿 {i:05}\n\n{}",
            "风起时，河岸边有人等过路的船。\nThe river flows.\n".repeat(16)
        );
        assert_eq!(body.len(), 1024);
        a.store
            .create_sheet(
                SheetSnapshot::new(SheetId(format!("s{i}")), GroupId("inbox".into()), &body),
                i + 500,
            )
            .unwrap();
    }
    for i in 1..=3 {
        let path = a.dir.path().join(format!("asset{i}"));
        fs::write(&path, vec![i; 4 * 1024 * 1024 + 8192]).unwrap();
        a.store
            .import_asset_for_sheet(
                &SheetId(format!("s{i}")),
                &path,
                "application/octet-stream",
                "attachment",
                12000,
            )
            .unwrap();
    }
    link.wait = Duration::from_millis(25);
    link.interrupt_after.set(Some(2));
    let prior = History::read(&remote, &a.cfg.namespace()).unwrap().heads;
    link.measure("interrupted_push", || {
        assert!(round(&a, &link, None).is_err())
    });
    assert_eq!(
        History::read(&remote, &a.cfg.namespace()).unwrap().heads,
        prior
    );
    link.interrupt_after.set(None);
    let head = link.measure("retry_push", || {
        let Outcome::Published(head) = round(&a, &link, None).unwrap() else {
            panic!()
        };
        head
    });
    assert_eq!(head.sheets, 10_000);
    a.cfg.record(&head);
    let empty = b.digest();
    link.interrupt_after.set(Some(3));
    link.measure("interrupted_join", || {
        let decision = Decision(b.review(&remote), Choice::Cloud(0));
        assert!(round(&b, &link, Some(decision)).is_err());
    });
    assert_eq!(b.digest(), empty);
    link.interrupt_after.set(None);
    link.measure("retry_join", || {
        let decision = Decision(b.review(&remote), Choice::Cloud(0));
        let Outcome::Incoming(copy) = round(&b, &link, Some(decision)).unwrap() else {
            panic!()
        };
        b.cfg.record(&copy.apply(&b.store).unwrap());
    });
    assert_eq!(b.digest(), head.digest);
    assert_eq!(b.store.verify_integrity().unwrap(), 3);
    a.add_text("s5000", "一行编辑\n");
    link.measure("edit_push", || {
        let Outcome::Published(tip) = round(&a, &link, None).unwrap() else {
            panic!()
        };
        a.cfg.record(&tip);
    });
    link.measure("edit_pull", || {
        let Outcome::Incoming(copy) = round(&b, &link, None).unwrap() else {
            panic!()
        };
        b.cfg.record(&copy.apply(&b.store).unwrap());
    });
    assert_eq!(a.digest(), b.digest());
    link.measure("unchanged", || {
        assert!(matches!(round(&b, &link, None), Ok(Outcome::Current(_))))
    });
}
