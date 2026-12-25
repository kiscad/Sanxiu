//! Acceptance demos B and C. Follow citations through note operations and
//! two independent vaults using the note wire format and generated test data.
//! No browser, remote service, profile configuration or network is involved.
use base64::{Engine, engine::general_purpose::STANDARD};
use flate2::read::ZlibDecoder;
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Cursor, Read},
    path::Path,
};
use writer_core::{
    ByteOffset, EditTransaction, GroupId, Selection as Caret, SheetId, SheetSnapshot, TextEdit,
    xl::markdown_destinations,
};
use writer_store::{
    backup::{BackupManager, BackupSource, CapturePackage, OpenBackup},
    capture::{Anchor, Block, CaptureInput, CaptureStore, Selection},
    drive::{MAX_BUNDLE_BYTES, VaultBundle},
    library::LibraryRepository,
    writer_queue::{FaultInjector, WriterStore},
};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;
const PROJECT: &str = "circuits";
const URL: &str = "https://capture.invalid/experiment";
const CONTEXT: &str = "未摘录的实验条件。";
const FIRST: &str = "第一次读数是 17。";
const LATER: &str = "第一次读数是 23。";
const COMMENT: &str = "私下核对仪表误差";
const REASON: &str = "周末复现这次测量";

fn chart() -> Result<Vec<u8>> {
    let mut png = Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(7, 5).write_to(&mut png, image::ImageFormat::Png)?;
    Ok(png.into_inner())
}

fn measurement(reading: &str) -> [Selection; 1] {
    [Selection {
        block: 0,
        start: CONTEXT.len(),
        end: CONTEXT.len() + reading.len(),
    }]
}

fn excerpt(citation: &Anchor) -> String {
    format!(
        "\n\n> {}\n\n—— 测量记录 · 实验小组 · {URL}  [回到原句](writer-local://citation/{})",
        citation.quote, citation.id
    )
}

fn material(request: &str, reading: &str, image: &[u8]) -> CaptureInput {
    CaptureInput {
        request_id: request.into(),
        url: URL.into(),
        author: "实验小组".into(),
        title: "测量记录".into(),
        note: REASON.into(),
        scope: "full".into(),
        blocks: vec![
            Block {
                kind: "paragraph".into(),
                text: format!("{CONTEXT}{reading}"),
                ..Default::default()
            },
            Block {
                kind: "image".into(),
                text: "原始读数图".into(),
                image: STANDARD.encode(image),
                ..Default::default()
            },
        ],
        ..Default::default()
    }
}

fn append(store: &WriterStore, note: &SheetId, text: &str) -> Result {
    let sheet = store.load_sheet(note)?;
    let at = sheet.text_string().len();
    let edit = EditTransaction::simple_text(
        &sheet,
        TextEdit::insert(ByteOffset(at), text),
        Caret::caret(ByteOffset(at)),
        Caret::caret(ByteOffset(at + text.len())),
        false,
        "insert",
    );
    store.commit_transaction(note.clone(), edit, 20)?;
    Ok(())
}

// Verify the exact set of currently navigable notes, including creation
// identity. A sheet containing several selected anchors is still one hit.
fn backlinks(store: &WriterStore, anchors: &[&Anchor], expected: &[&SheetId]) -> Result {
    let repo = LibraryRepository::new(store.db_path());
    let ids = anchors.iter().map(|a| a.id.clone()).collect();
    let hits = repo.citation_backlinks(&ids)?;
    assert_eq!(hits.len(), expected.len(), "{hits:?}");
    for note in expected {
        let hit = hits
            .iter()
            .find(|h| &h.link.id == *note)
            .expect("missing backlink");
        let row = repo.resolve_note_link(&hit.link)?;
        assert_eq!(hit.link.created, Some(row.created_at));
    }
    Ok(())
}

#[test]
fn demo_b_backlinks_follow_live_note_parts_and_copies_across_restart() -> Result {
    let root = tempfile::tempdir()?;
    let store = WriterStore::open_exclusive(root.path())?;
    let db = CaptureStore::open(root.path())?;
    let image = chart()?;
    let first = db.save(material("before", FIRST, &image))?;
    let old = db.cite(&first.revision_id, &measurement(FIRST))?;
    let revision = db.save(material("after", LATER, &image))?;
    let new = db.cite(&revision.revision_id, &measurement(LATER))?;
    let original = SheetId("measurements".into());
    let left = format!("# 初始测量{}\n\n", excerpt(&old));
    let right = format!("# 复查{}", excerpt(&new));
    store.create_sheet(
        SheetSnapshot::new(original.clone(), GroupId("inbox".into()), &left),
        10,
    )?;
    append(&store, &original, &right)?;
    db.confirm_citation(&old.id)?;
    db.confirm_citation(&new.id)?;
    // Code samples and longer, lookalike IDs pass the SQL substring filter.
    // Neither should produce a backlink at any point in this sequence.
    let control = format!(
        "~~~\n{}\n~~~\n[示例](writer-local://citation/{}-other)",
        excerpt(&old),
        new.id
    );
    store.create_sheet(
        SheetSnapshot::new(SheetId("samples".into()), GroupId("inbox".into()), &control),
        21,
    )?;
    let both = [&old, &new];
    backlinks(&store, &both, &[&original])?;
    let (_, part, _) = store.split_sheet(&original, left.len(), true, 22)?;
    backlinks(&store, &[&old], &[&original])?;
    backlinks(&store, &[&new], &[&part.id])?;

    let repo = LibraryRepository::new(store.db_path());
    let copy = repo.duplicate_sheet(&part.id, 23)?;
    backlinks(&store, &[&new], &[&part.id, &copy])?;
    store.merge_sheets(&original, &part.id, "", 24)?;
    backlinks(&store, &[&old], &[&original])?;
    backlinks(&store, &[&new], &[&original, &copy])?;
    repo.trash_sheet(&original, 25)?;
    backlinks(&store, &[&old], &[])?;
    backlinks(&store, &both, &[&copy])?;
    drop(store);

    let store = WriterStore::open_exclusive(root.path())?;
    let repo = LibraryRepository::new(store.db_path());
    backlinks(&store, &both, &[&copy])?;
    repo.trash_sheet(&copy, 26)?;
    backlinks(&store, &both, &[])?;
    repo.restore_trashed_sheet(&original, 27)?;
    backlinks(&store, &both, &[&original])?;
    // The merged-away member can itself be recovered from Trash.
    repo.restore_trashed_sheet(&part.id, 28)?;
    repo.restore_trashed_sheet(&copy, 29)?;
    drop(store);

    let store = WriterStore::open_exclusive(root.path())?;
    backlinks(&store, &[&old], &[&original])?;
    backlinks(&store, &[&new], &[&original, &part.id, &copy])?;
    let db = CaptureStore::open_existing(root.path())?.unwrap();
    assert_eq!(db.resolve(&old.id)?.1, old);
    assert_eq!(db.resolve(&new.id)?.1, new);
    Ok(())
}

// Resolve the destination parsed from the *received* note, not a cached
// anchor from A. This same probe runs after migration, pull and recovery.
struct Evidence {
    note: SheetId,
    text: String,
    citation: Anchor,
    mark: Anchor,
    latest: String,
    image: Vec<u8>,
}
impl Evidence {
    fn check_wire(&self, path: &Path, quoted: bool) -> Result {
        let bytes = fs::read(path)?;
        // Inspect the uncompressed canonical rows. Searching the compressed
        // file would miss even the quotation that must reach the other vault.
        let payload = bytes.strip_prefix(b"SANXIU-VAULT\x01").unwrap();
        let packed = u64::from_le_bytes(payload[8..16].try_into()?) as usize;
        let expanded = u64::from_le_bytes(payload[16..24].try_into()?) as usize;
        // Only the checksum follows this test's rows. No note attachments
        // were requested, so the transfer must have no object data at all.
        assert_eq!(payload.len(), 24 + packed + 32);
        let mut rows = Vec::new();
        ZlibDecoder::new(&payload[24..24 + packed]).read_to_end(&mut rows)?;
        assert_eq!(rows.len(), expanded);
        let text = String::from_utf8_lossy(&rows);
        assert_eq!(text.contains(FIRST), quoted);
        for private in [CONTEXT, LATER, COMMENT, REASON] {
            assert!(!text.contains(private));
        }
        assert!(!text.contains(&STANDARD.encode(&self.image)));
        assert!(!rows.windows(self.image.len()).any(|w| w == self.image));
        Ok(())
    }

    fn note_link(&self, store: &WriterStore) -> Result<String> {
        let text = store.load_sheet(&self.note)?.text_string();
        assert_eq!(text, self.text);
        let destinations = markdown_destinations(&text);
        let [range] = destinations.as_slice() else {
            panic!("expected one citation")
        };
        let id = text[range.clone()]
            .strip_prefix("writer-local://citation/")
            .unwrap();
        let links =
            LibraryRepository::new(store.db_path()).citation_backlinks(&[id.to_owned()].into())?;
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].link.id, self.note);
        Ok(id.into())
    }

    fn offline(&self, store: &WriterStore, with_project: bool) -> Result {
        let link = self.note_link(store)?;
        let db = CaptureStore::open_existing(store.db_path().parent().unwrap())?.unwrap();
        let (old, anchor) = db.resolve(&link)?;
        assert_eq!(anchor, self.citation);
        assert_eq!(old.summary.revision_id, anchor.revision_id);
        assert_eq!(old.blocks[0].text, format!("{CONTEXT}{FIRST}"));
        assert_eq!(fs::read(db.image_path(&old.blocks[1].image)?)?, self.image);
        assert!(old.notes.iter().any(|s| s == REASON));
        assert_eq!(
            db.marks(&anchor.source_id)?.as_slice(),
            std::slice::from_ref(&self.mark)
        );
        let projects = if with_project { vec![PROJECT] } else { vec![] };
        assert_eq!(old.projects, projects);
        let current = db.get(&anchor.source_id, None)?;
        assert_eq!(current.summary.versions, 2);
        assert_eq!(current.summary.revision_id, self.latest);
        assert!(current.blocks[0].text.ends_with(LATER));
        Ok(())
    }
}

#[test]
fn demo_c_notes_travel_first_then_their_sources_are_recovered_explicitly() -> Result {
    let temp = tempfile::tempdir()?;
    let file = |name: &str| temp.path().join(name);
    let (left, right) = (file("a"), file("b"));
    let a = WriterStore::open_exclusive(&left)?;
    let note = SheetId("study".into());
    let other = SheetId("unrelated".into());
    for id in [&note, &other] {
        a.create_sheet(
            SheetSnapshot::new(id.clone(), GroupId("inbox".into()), "笔记"),
            1,
        )?;
    }
    a.create_study_project(GroupId(PROJECT.into()), "测量", 2)?;
    let initial = VaultBundle::logical_digest(&a)?;
    let image = chart()?;

    // The first pair of backups predates the citation. Only the local
    // reading library has changed since the initial note digest.
    let db = CaptureStore::open(&left)?;
    let first = db.save(material("first", FIRST, &image))?;
    db.set_project(&first.source_id, PROJECT, true)?;
    let backups = BackupManager::new(left.join("backups"))?;
    let early = backups.backup_captures_if_due(&a, 10)?.unwrap();
    let locked = backups.create_backup(&a, 11, true)?;
    for m in [early, locked] {
        assert_eq!(m.capture.unwrap().revisions, 1);
    }
    let seed = VaultBundle::create(&a, file("initial.notes"), 12)?;
    assert_eq!(seed.digest, initial);
    let b = VaultBundle::restore(file("initial.notes"), &right, MAX_BUNDLE_BYTES)?;
    assert!(!right.join("capture-v1").exists());

    // A cites the original measurement. The author changes the number
    // before B receives the updated note. Private context stays local.
    let selection = measurement(FIRST);
    let mark = db.mark(&first.revision_id, &selection, COMMENT)?;
    let citation = db.cite(&first.revision_id, &selection)?;
    assert_eq!(citation.quote, FIRST);
    let excerpt = excerpt(&citation);
    append(&a, &note, &excerpt)?;
    db.confirm_citation(&citation.id)?;
    let revision = db.save(material("revised", LATER, &image))?;
    let evidence = Evidence {
        note,
        text: format!("笔记{excerpt}"),
        citation,
        mark,
        latest: revision.revision_id,
        image,
    };
    let wire = file("with-quote.notes");
    let quoted = VaultBundle::create(&a, &wire, 21)?;
    evidence.check_wire(&file("initial.notes"), false)?;
    evidence.check_wire(&wire, true)?;
    assert_eq!(quoted.assets, 0);
    VaultBundle::apply(&b, wire, &initial, MAX_BUNDLE_BYTES)?;
    assert_eq!(evidence.note_link(&b)?, evidence.citation.id);
    assert!(CaptureStore::open_existing(&right)?.is_none());

    // The second pair must include the newly committed citation and revision.
    let pooled = backups.backup_captures_if_due(&a, 3611)?.unwrap();
    let manual = backups.create_backup(&a, 3612, true)?;
    let one = WriterStore::open_exclusive(file("one-note"))?;
    let copy = backups.import_sheet_copy(
        &one,
        &manual.id,
        &evidence.note,
        GroupId("inbox".into()),
        22,
    )?;
    assert_eq!(one.load_sheet(&copy.id)?.text_string(), evidence.text);
    assert!(!file("one-note/capture-v1").exists());

    let package = file("reading.capture");
    let exported = CapturePackage::export(&a, &package)?;
    assert_eq!(CapturePackage::preview(&package)?, exported);
    assert!(CapturePackage::import(&b, &package)?);
    assert!(!CapturePackage::import(&b, &package)?);
    drop(b);
    let b = WriterStore::open_exclusive(&right)?;
    evidence.offline(&b, false)?;
    assert_eq!(VaultBundle::logical_digest(&b)?, quoted.digest);

    // Independent restorations must work after the derived note index is
    // cleared. The source links to the project only in whole-vault copies.
    for (backup, path) in [(&pooled, file("automatic")), (&manual, file("standalone"))] {
        OpenBackup::open(&left.join("backups").join(&backup.id))?.restore_to_new(&path)?;
        let index = Connection::open(path.join("library.sqlite"))?;
        assert!(index.execute("DELETE FROM sheet_index", [])? > 0);
        drop(index);
        let copy = WriterStore::open_exclusive(&path)?;
        evidence.offline(&copy, true)?;
    }

    // Build a valid but conflicting package in a disposable restored copy.
    // Both packages carry the same citation ID, bound to different versions.
    let collision = file("standalone");
    let sql = Connection::open(collision.join("capture-v1/catalog.sqlite"))?;
    assert_eq!(
        sql.execute(
            "UPDATE anchors SET revision=?1,quote=?2 WHERE id=?3",
            params![evidence.latest, LATER, evidence.citation.id],
        )?,
        1
    );
    drop(sql);
    let branch = WriterStore::open_exclusive(&collision)?;
    assert_eq!(
        CaptureStore::open(&collision)?
            .resolve(&evidence.citation.id)?
            .1
            .quote,
        LATER
    );
    let conflict = file("conflict.capture");
    CapturePackage::export(&branch, &conflict)?;
    assert_ne!(CapturePackage::preview(&conflict)?.sha256, exported.sha256);
    assert!(CapturePackage::import(&b, &conflict).is_err());
    evidence.offline(&b, false)?;

    // Pull the unrelated change back to A after B has the private originals.
    append(&b, &other, "，来自另一台设备")?;
    let incoming = file("from-b.notes");
    VaultBundle::create(&b, &incoming, 23)?;
    evidence.check_wire(&incoming, true)?;
    VaultBundle::apply(&a, &incoming, &quoted.digest, MAX_BUNDLE_BYTES)?;
    assert_eq!(a.load_sheet(&other)?.text_string(), "笔记，来自另一台设备");
    evidence.offline(&a, true)?;

    // Reproduce the crash window after a remote join committed the new note
    // identity but before physical isolation of the old directory. Even if
    // the old host retries, the original grant cannot write to this vault.
    let original_owner = db.vault_id().to_owned();
    a.set_faults(FaultInjector {
        fail_after_commit_before_ack: true,
        ..Default::default()
    });
    VaultBundle::apply_with_source(
        &a,
        file("initial.notes"),
        &VaultBundle::logical_digest(&a)?,
        MAX_BUNDLE_BYTES,
        BackupSource::BeforeJoin,
    )?;
    drop(a);
    let detached = fs::read_dir(&left)?
        .collect::<std::io::Result<Vec<_>>>()?
        .into_iter()
        .find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(".capture-detached-")
        })
        .unwrap();
    fs::rename(detached.path(), left.join("capture-v1"))?;
    let reopened = WriterStore::open_exclusive(&left)?;
    assert_ne!(VaultBundle::local_id(&left)?, original_owner);
    assert!(db.save(material("late", FIRST, &evidence.image)).is_err());
    assert!(CaptureStore::open_existing(&left)?.is_none());
    assert_eq!(VaultBundle::logical_digest(&reopened)?, initial);

    // The copied vault, including its old citation, stays usable even when
    // the original pool is damaged and the standalone backup loses just
    // its capture manifest section. Its note and capture payloads are intact.
    let hash = format!("{:x}", Sha256::digest(&evidence.image));
    let picture = left
        .join("backups/capture-objects-v1")
        .join(&hash[..2])
        .join(hash);
    fs::write(picture, b"damaged")?;
    let manifest = left.join("backups").join(&manual.id).join("manifest.json");
    let mut edited: serde_json::Value = serde_json::from_slice(&fs::read(&manifest)?)?;
    assert!(edited.as_object_mut().unwrap().remove("capture").is_some());
    fs::write(manifest, serde_json::to_vec(&edited)?)?;
    for m in [pooled, manual] {
        let dest = file("rejected");
        assert!(backups.restore_full_library(&m.id, &dest).is_err());
        assert!(!dest.exists());
    }
    assert_eq!(VaultBundle::logical_digest(&reopened)?, initial);
    evidence.offline(&WriterStore::open_exclusive(file("automatic"))?, true)?;
    evidence.offline(&b, false)
}
