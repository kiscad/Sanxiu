use super::*;
use serde_json::json;

#[derive(Default)]
struct Files {
    blobs: BTreeMap<String, Vec<u8>>,
    writes: usize,
}

impl Files {
    fn put(&mut self, bytes: &[u8]) -> Result<Value> {
        let hash = digest(bytes);
        self.writes += 1;
        self.blobs.insert(hash.clone(), bytes.to_vec());
        Ok(json!({"sha256":hash, "path":format!("receipts/{hash}.json"), "byte_len":bytes.len()}))
    }

    fn save(&mut self, ledger: &mut Ledger) -> Value {
        self.writes = 0;
        ledger.save(|bytes| self.put(bytes)).unwrap()
    }

    fn load(&self, root: &Value) -> Result<Ledger> {
        Ledger::load("local", root, |reference| {
            self.blobs
                .get(reference["sha256"].as_str().unwrap())
                .cloned()
                .ok_or_else(|| invalid("missing receipt page"))
        })
    }
}

fn issue(ledger: &mut Ledger, session: u64, lane: Option<&str>, sequence: u64) -> Receipt {
    let key = ledger.next(session, lane).unwrap();
    let row = Receipt {
        base: if lane.is_none() {
            sequence - 1
        } else {
            key.number - 1
        },
        digest: digest(serde_json::to_vec(&key).unwrap()),
        sequence,
        revisions: BTreeMap::from([(lane.unwrap_or("new-entity").to_owned(), key.number)]),
        created: if lane.is_none() {
            vec!["new-entity".into()]
        } else {
            vec![]
        },
        key,
    };
    assert_eq!(ledger.lookup(&row.key, &row.digest).unwrap(), None);
    ledger.record(row.clone()).unwrap();
    row
}

fn assert_known(ledger: &Ledger, row: &Receipt) {
    assert_eq!(
        ledger.lookup(&row.key, &row.digest).unwrap().as_ref(),
        Some(row)
    );
}

#[test]
fn streams_and_lost_results_survive_restart() {
    let mut ledger = Ledger::new("local");
    let mut files = Files::default();
    let a = ledger.begin().unwrap();
    let b = ledger.begin().unwrap();
    let create = issue(&mut ledger, a, None, 2);
    let one = issue(&mut ledger, a, Some("a"), 3);
    let two = issue(&mut ledger, a, Some("a"), 3);
    let other = issue(&mut ledger, a, Some("b"), 4);
    let parallel = issue(&mut ledger, b, Some("a"), 5);
    assert_eq!(
        [
            create.key.number,
            one.key.number,
            two.key.number,
            other.key.number,
            parallel.key.number
        ],
        [1, 1, 2, 1, 1]
    );
    ledger.ack(&two.key).unwrap();
    ledger.ack(&parallel.key).unwrap();
    ledger.close(b).unwrap();
    assert!(ledger.close(a).is_err());
    let root = files.save(&mut ledger);
    let mut ledger = files.load(&root).unwrap();
    assert_eq!(
        ledger.pending(),
        [create.clone(), one.clone(), other.clone()]
    );
    for row in [&create, &one, &two, &other, &parallel] {
        assert_known(&ledger, row);
        assert!(
            ledger
                .lookup(&row.key, &digest("different preimage"))
                .is_err()
        );
        assert!(ledger.record(row.clone()).is_err());
        ledger.ack(&row.key).unwrap();
    }
    assert!(ledger.next(b, None).is_err());
    ledger.close(a).unwrap();
    assert!(ledger.close(a).is_err());
    let root = files.save(&mut ledger);
    assert_eq!(root["active"], json!({}));
    let mut ledger = files.load(&root).unwrap();
    assert!(ledger.active_sessions().is_empty());
    assert_eq!(ledger.begin().unwrap(), b + 1);
    assert_known(&ledger, &create);
    let mut late = two.key;
    late.number += 1;
    assert!(ledger.lookup(&late, &two.digest).is_err());
}

#[test]
fn failed_requests_do_not_consume_numbers() {
    let mut ledger = Ledger::new("local");
    let session = ledger.begin().unwrap();
    let row = issue(&mut ledger, session, None, 7);
    let next = ledger.next(session, None).unwrap();
    let mut attempt = Receipt {
        key: next.clone(),
        ..row.clone()
    };
    for key in [
        Key {
            instance: "elsewhere".into(),
            ..next.clone()
        },
        Key {
            number: 3,
            ..next.clone()
        },
        Key {
            number: 0,
            ..next.clone()
        },
        Key {
            session: session + 1,
            ..next.clone()
        },
        Key {
            lane: Some(String::new()),
            ..next.clone()
        },
    ] {
        assert!(ledger.lookup(&key, &row.digest).is_err());
        assert!(ledger.ack(&key).is_err());
        assert!(
            ledger
                .record(Receipt {
                    key,
                    ..attempt.clone()
                })
                .is_err()
        );
    }
    assert!(ledger.lookup(&next, "invalid digest").is_err());
    attempt.sequence = 6;
    attempt.base = 5;
    assert!(ledger.record(attempt.clone()).is_err());
    attempt.sequence = 8;
    attempt.base = 0;
    assert!(ledger.record(attempt).is_err());
    assert_eq!(ledger.next(session, None).unwrap(), next);
    assert_eq!(ledger.pending_count(), 1);
}

#[test]
fn rejects_mismatched_edit_result_and_reused_session() {
    let mut ledger = Ledger::new("local");
    let session = ledger.begin().unwrap();
    let mut row = issue(&mut ledger, session, Some("note"), 2);
    row.key.number += 1;
    row.sequence += 1;
    row.base = 1;
    assert!(ledger.record(row.clone()).is_err());
    row.revisions = BTreeMap::from([("other".into(), 2)]);
    assert!(ledger.record(row.clone()).is_err());
    row.revisions = BTreeMap::from([("note".into(), 2)]);
    row.created.push("spurious".into());
    assert!(ledger.record(row).is_err());
    let mut files = Files::default();
    for receipt in ledger.pending() {
        ledger.ack(&receipt.key).unwrap();
    }
    ledger.close(session).unwrap();
    let mut root = files.save(&mut ledger);
    root["active"]["1"] = json!({});
    assert!(files.load(&root).is_err());
}

#[test]
fn delayed_ack_outlives_window_and_expired_requests_never_replay() {
    let mut ledger = Ledger::new("local");
    let mut files = Files::default();
    let a = ledger.begin().unwrap();
    let first = issue(&mut ledger, a, Some("a"), 2);
    let stalled = issue(&mut ledger, a, Some("a"), 3);
    ledger.ack(&first.key).unwrap();
    let window = RETAIN_DELIVERED as u64;
    for delivered in 2..=(window + 1) {
        let row = issue(&mut ledger, a, Some("a"), delivered + 2);
        ledger.ack(&row.key).unwrap();
        if delivered == window - 1 || delivered == window || delivered == window + 1 {
            let journal = files.save(&mut ledger);
            ledger = files.load(&journal).unwrap();
            assert_known(&ledger, &stalled);
            assert_known(&ledger, &row);
            assert_eq!(ledger.pending().as_slice(), std::slice::from_ref(&stalled));
            assert_eq!(
                ledger.delivered.len(),
                (delivered as usize).min(RETAIN_DELIVERED)
            );
            if delivered == window + 1 {
                assert!(files.writes <= 2); // Ring head and reused pending tail.
                assert!(ledger.lookup(&first.key, &first.digest).is_err());
                assert!(ledger.ack(&first.key).is_err());
            } else {
                assert_known(&ledger, &first);
            }
        }
    }
    ledger.ack(&stalled.key).unwrap();
    let root = files.save(&mut ledger);
    assert_eq!(root["active"]["1"]["a"]["through"], window + 2);
    assert_eq!(root["pages"].as_array().unwrap().len(), RETAIN_DELIVERED.div_ceil(PAGE));
    ledger.close(a).unwrap();
    let b = ledger.begin().unwrap();
    let _new = issue(&mut ledger, b, Some("a"), 4100);
    let root = files.save(&mut ledger);
    let reopened = files.load(&root).unwrap();
    assert_known(&reopened, &stalled);
    assert!(reopened.lookup(&first.key, &first.digest).is_err());
}

#[test]
fn interrupted_candidate_cannot_replace_saved_pages() {
    let mut files = Files::default();
    let mut original = Ledger::new("local");
    let session = original.begin().unwrap();
    for i in 0..130 {
        issue(&mut original, session, Some("a"), i + 2);
    }
    let before = files.save(&mut original);
    assert_eq!(files.writes, 3);
    let mut candidate = original.clone();
    let victim = &original.pending()[20].key;
    candidate.ack(victim).unwrap();
    let mut count = 0;
    assert!(
        candidate
            .save(|bytes| {
                count += 1;
                if count == 2 {
                    return Err(invalid("interrupted"));
                }
                files.put(bytes)
            })
            .is_err()
    );
    let after = files.save(&mut candidate);
    assert_eq!(files.writes, 3); // Delivered, hole and swapped tail. Middle page unchanged.
    assert_eq!(after["pages"][2], before["pages"][1]);
    assert_eq!(files.load(&before).unwrap().pending_count(), 130);
    assert_eq!(files.load(&after).unwrap().pending_count(), 129);
    assert_eq!(files.save(&mut original), before);
    assert_eq!(files.writes, 0);
}

#[test]
fn damaged_journal_or_payload_fails_closed() {
    let mut files = Files::default();
    let mut ledger = Ledger::new("local");
    let session = ledger.begin().unwrap();
    let one = issue(&mut ledger, session, None, 2);
    let two = issue(&mut ledger, session, None, 3);
    let before = files.save(&mut ledger);
    for (path, value) in [
        ("/format", json!(2)),
        ("/instance", json!("foreign")),
        ("/issued", json!(0)),
        ("/active/1//through", json!(1)),
        ("/active/1//pending", json!(1)),
        ("/last_sequence", json!(2)),
        ("/pages", json!([])),
        ("/pages/0/path", json!("../other")),
        ("/pages/0/byte_len", json!(1)),
    ] {
        let mut damaged = before.clone();
        *damaged.pointer_mut(path).unwrap() = value;
        assert!(files.load(&damaged).is_err(), "{path}");
    }
    let mut damaged = before.clone();
    let mut missing_lane = json!([one, two]);
    missing_lane[0]["key"]
        .as_object_mut()
        .unwrap()
        .remove("lane");
    for rows in [json!([one, one]), json!([one]), missing_lane] {
        damaged["pages"][0] = files.put(&serde_json::to_vec(&rows).unwrap()).unwrap();
        assert!(files.load(&damaged).is_err());
    }
    let hash = before["pages"][0]["sha256"].as_str().unwrap();
    files.blobs.get_mut(hash).unwrap()[3] ^= 1;
    assert!(files.load(&before).is_err());
    files.blobs.remove(hash);
    assert!(files.load(&before).is_err());
}

#[test]
fn legacy_4096_window_journal_loads_and_compacts_to_current_window() {
    let mut files = Files::default();
    let mut ledger = Ledger::new("local");
    let session = ledger.begin().unwrap();
    let mut all_delivered = Vec::new();
    for seq in 2..=151u64 {
        let receipt = issue(&mut ledger, session, Some("s1"), seq);
        ledger.ack(&receipt.key).unwrap();
        all_delivered.push(receipt);
    }
    let pending_a = issue(&mut ledger, session, Some("s1"), 152);
    let pending_b = issue(&mut ledger, session, Some("s1"), 153);
    let mut legacy_root = files.save(&mut ledger);

    // Replace the compacted 1-page delivered list with legacy 3-page delivered list (150 entries: 64 + 64 + 22)
    // plus the existing pending page, matching what v0.1.0 / v0.1.1 wrote on disk.
    let pending_page = legacy_root["pages"].as_array().unwrap().last().unwrap().clone();
    let mut legacy_pages = Vec::new();
    for chunk in all_delivered.chunks(PAGE) {
        let bytes = serde_json::to_vec(chunk).unwrap();
        legacy_pages.push(files.put(&bytes).unwrap());
    }
    legacy_pages.push(pending_page);
    assert_eq!(legacy_pages.len(), 4);
    legacy_root["pages"] = Value::Array(legacy_pages);

    // Loading the legacy 4096-window journal must succeed and keep the 64 most recent delivered receipts.
    let mut loaded = files.load(&legacy_root).unwrap();
    assert_eq!(loaded.pending_count(), 2);
    assert!(loaded.lookup(&all_delivered[0].key, &all_delivered[0].digest).is_err());
    let newest = all_delivered.last().unwrap();
    assert_eq!(
        loaded.lookup(&newest.key, &newest.digest).unwrap(),
        Some(newest.clone())
    );
    let oldest_kept = &all_delivered[all_delivered.len() - RETAIN_DELIVERED];
    assert_eq!(
        loaded.lookup(&oldest_kept.key, &oldest_kept.digest).unwrap(),
        Some(oldest_kept.clone())
    );

    // Saving compacts down to 1 delivered page + 1 pending page, and subsequent ack() evicts oldest_kept first.
    let compacted = files.save(&mut loaded);
    assert_eq!(compacted["pages"].as_array().unwrap().len(), 2);
    let mut reloaded = files.load(&compacted).unwrap();
    reloaded.ack(&pending_a.key).unwrap();
    assert!(reloaded.lookup(&oldest_kept.key, &oldest_kept.digest).is_err());
    assert_eq!(
        reloaded.lookup(&pending_a.key, &pending_a.digest).unwrap(),
        Some(pending_a)
    );
    assert_eq!(reloaded.pending_count(), 1);
    reloaded.ack(&pending_b.key).unwrap();
    assert_eq!(reloaded.pending_count(), 0);
}
