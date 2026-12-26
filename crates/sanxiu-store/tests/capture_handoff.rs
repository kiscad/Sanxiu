//! Acceptance demos B and C. Follow citations through note operations and
//! two independent vaults using the note wire format and generated test data.
//! No browser, remote service, profile configuration or network is involved.
use base64::{Engine, engine::general_purpose::STANDARD};
use std::io::Cursor;
use sanxiu_core::{
    ByteOffset, EditTransaction, GroupId, Selection as Caret, SheetId, SheetSnapshot, TextEdit,
};
use sanxiu_store::{
    capture::{Anchor, Block, CaptureInput, CaptureStore, Selection},
    library::LibraryRepository,
    writer_queue::WriterStore,
};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;
const URL: &str = "https://capture.invalid/experiment";
const CONTEXT: &str = "未摘录的实验条件。";
const FIRST: &str = "第一次读数是 17。";
const LATER: &str = "第一次读数是 23。";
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
