use super::*;
use crate::sync::protocol::appearance::{self, Fields, Record, Request, Response};
use writer_store::preferences::WriterPreferences;

pub(super) fn handoff(wire: &dyn Remote, sender: &Settings, receiver: &Settings) {
    let cancel = AtomicBool::new(false);
    let p = WriterPreferences::default();
    let fields = Fields {
        theme: true,
        ..Default::default()
    };
    let mut codes = vec![];
    for when in [601, 301] {
        let record = Record::capture(&p, fields, None, when).unwrap();
        let Response::Sent(code) =
            appearance::exchange(sender, wire, Request::Send(record), &cancel).unwrap()
        else {
            panic!()
        };
        codes.push(code);
    }
    let Response::Recent(entries) =
        appearance::exchange(receiver, wire, Request::List, &cancel).unwrap()
    else {
        panic!()
    };
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].code, codes[0]);
    assert_eq!(entries[1].code, codes[1]);
    assert!(entries.iter().all(|e| e.record.fields() == fields));
}

#[test]
fn opt_in_records_survive_recovery_and_never_publish_or_pause_notes() {
    let (remote, mut a, mut b, tip) = pair();
    let cancel = AtomicBool::new(false);
    let ns = a.cfg.namespace();
    let original = remote.list().unwrap();
    handoff(&remote, &a.cfg, &b.cfg);
    let all = remote.list().unwrap();
    let names = all
        .iter()
        .filter(|n| !original.contains(n))
        .collect::<Vec<_>>();
    assert_eq!(names.len(), 2);
    let history = History::read(&remote, &ns).unwrap();
    assert_eq!(history.heads, vec![tip.clone()]);
    assert!(names.iter().all(|n| !history.objects.contains(*n)));
    assert_eq!(a.digest(), tip.digest);
    let archive = b.dir.path().join("archive");
    offline::archive::command(
        "archive-repository",
        &[remote.0.path().into(), archive.clone().into()],
    )
    .unwrap();
    offline::archive::command("verify-archive", &[archive.clone().into()]).unwrap();
    for name in &names {
        assert!(archive.join(name).is_file());
    }
    let mut other = a.cfg.clone();
    other.channel = "unrelated".into();
    assert!(appearance::exchange(&other, &remote, Request::List, &cancel).is_err());
    let record = || {
        Record::capture(
            &WriterPreferences::default(),
            Fields {
                theme: true,
                ..Default::default()
            },
            None,
            900,
        )
        .unwrap()
    };
    for marker in ["04-abc.bundle", "05-abc.object"] {
        fs::write(remote.path(marker), b"encrypted").unwrap();
        assert!(appearance::exchange(&a.cfg, &remote, Request::Send(record()), &cancel).is_err());
        fs::remove_file(remote.path(marker)).unwrap();
    }
    assert_eq!(remote.list().unwrap().len(), all.len());
    fs::write(remote.path(names[0]), b"corrupt").unwrap();
    assert!(appearance::exchange(&a.cfg, &remote, Request::List, &cancel).is_err());
    a.edit("unaffected");
    let latest = a.sync(&remote, None);
    assert_eq!(b.sync(&remote, None), latest);
    assert_eq!(b.body("unaffected"), "unaffected");
}
