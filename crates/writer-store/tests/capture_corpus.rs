//! Companion to tests/desktop/capture_corpus.py. The public CLI deliberately
//! has no annotation commands. Exercise the same APIs as the reader in two
//! separate processes, with selection coordinates fixed before ingestion.
use serde::Deserialize;
use std::{fs, path::Path};
use writer_store::capture::{self, CaptureStore, Selection};

#[derive(Deserialize)]
struct Check {
    id: String,
    source: String,
    revision: String,
    range: Selection,
    quote: String,
}

#[test]
#[ignore = "run python3 -B tests/desktop/capture_corpus.py target/release/writer"]
fn corpus_annotations() {
    let root = Path::new("WRITER_DATA_DIR");
    assert_eq!(
        root.canonicalize().unwrap(),
        std::env::current_dir().unwrap().join(root)
    );
    assert_eq!(fs::read(".c18").unwrap(), b"disposable capture corpus");
    let jobs: Vec<Check> = serde_json::from_slice(&fs::read("checks.json").unwrap()).unwrap();
    let db = CaptureStore::open_existing(root).unwrap().unwrap();
    let phase = std::env::var("C18_PHASE").unwrap();
    if phase == "create" {
        for job in &jobs {
            let ranges = std::slice::from_ref(&job.range);
            db.mark(&job.revision, ranges, &format!("private-mark-{}", job.id))
                .unwrap();
            let citation = db.cite(&job.revision, ranges).unwrap();
            db.confirm_citation(&citation.id).unwrap();
        }
        return;
    }
    for job in jobs {
        let marks = db.marks(&job.source).unwrap();
        let citations = db.citations(&job.source).unwrap();
        assert_eq!((marks.len(), citations.len()), (1, 1), "{}", job.id);
        assert_eq!(marks[0].comment, format!("private-mark-{}", job.id));
        for entry in [&marks[0], &citations[0]] {
            let result = db.resolve(&entry.id);
            if job.id == "E06" && entry.citation && phase == "corrupt" {
                // A corrupt coordinate must never be relocated by quote alone.
                assert!(result.is_err(), "ambiguous quote accepted");
                continue;
            }
            let (article, anchor) = result.unwrap();
            assert_eq!(&anchor, entry, "{}", job.id);
            assert_eq!(article.summary.source_id, job.source, "{}", job.id);
            assert_eq!(article.summary.revision_id, job.revision, "{}", job.id);
            assert_eq!(
                anchor.ranges,
                std::slice::from_ref(&job.range),
                "{}",
                job.id
            );
            assert_eq!(anchor.quote, job.quote, "{}", job.id);
            let r = &job.range;
            assert_eq!(
                article.blocks[r.block].text.get(r.start..r.end),
                Some(job.quote.as_str()),
                "{}",
                job.id
            );
        }
    }
    if phase == "verify" {
        capture::verify(&root.join("capture-v1")).unwrap();
    }
}
