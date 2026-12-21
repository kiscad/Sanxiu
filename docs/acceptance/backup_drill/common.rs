use rusqlite::{Connection, OpenFlags};
use sha2::{Digest, Sha256};
use std::{fs, path::Path};
use writer_core::SheetId;
use writer_store::{library::LibraryRepository, writer_queue::WriterStore};

pub fn image() -> &'static [u8] {
    include_bytes!("pixel.png")
}
pub fn original() -> String {
    format!("初稿\n![图](asset://{:x}.png)", Sha256::digest(image()))
}
pub fn note() -> SheetId {
    SheetId("note".into())
}
pub fn path() -> std::path::PathBuf {
    std::env::args_os().nth(2).expect("isolated root").into()
}
pub fn action() -> String {
    std::env::args().nth(1).expect("action")
}

pub fn verify(store: &WriterStore, version: i64, prefix: &str) {
    let conn =
        Connection::open_with_flags(store.db_path(), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let schema: i64 = conn
        .query_row(
            "SELECT CAST(value AS INTEGER) FROM schema_meta WHERE key='schema_version'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(schema, version);
    let repo = LibraryRepository::new(store.db_path());
    let id = note();
    assert_eq!(
        store.load_sheet(&id).unwrap().text_string(),
        format!("{prefix}{}", original())
    );
    assert_eq!(repo.keywords_for_sheet(&id).unwrap(), vec!["实验"]);
    let versions = repo.list_versions(&id).unwrap();
    assert_eq!(versions.len(), 1);
    assert_eq!(versions[0].2, "改前");
    assert_eq!(
        repo.version_source(&id, &versions[0].0).unwrap(),
        original()
    );
    let trash = repo.list_trashed_sheets().unwrap();
    assert_eq!(trash.len(), 1);
    assert_eq!(trash[0].id.0, "deleted");
    let hash = format!("{:x}", Sha256::digest(image()));
    assert!(store.assets().verify_blob(&hash).unwrap());
    assert_eq!(fs::read(store.assets().path_for(&hash)).unwrap(), image());
}
pub fn only_file(root: &Path, name: &str) -> String {
    fs::read_to_string(root.join(name)).unwrap()
}
