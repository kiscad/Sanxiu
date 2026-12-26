//! Build a synthetic file library directly using WriterStore.
#[allow(dead_code)]
#[path = "../../../tests/file_library/baseline_samples.rs"]
mod samples;

use samples::Scenario;
use std::{env, fs, os::unix::fs::PermissionsExt, path::Path};
use writer_core::{ByteOffset, TextEdit};
use writer_store::{library::LibraryRepository, writer_queue::WriterStore};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args_os().skip(1);
    let (Some(destination), None) = (args.next(), args.next()) else {
        return Err("usage: file_library_demo NEW_DIRECTORY".into());
    };
    let temp = tempfile::Builder::new()
        .prefix("sanxiu-b02-demo-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()?;
    let store = WriterStore::open_exclusive(Path::new(&destination))?;
    let sheet = Scenario::Tables.seed(0);
    let id = sheet.id.clone();
    store.create_sheet(sheet, 1)?;
    store.create_version(&id, "初稿", 2)?;
    LibraryRepository::new(store.db_path()).add_keyword_to_sheet(
        "notes",
        &id,
        "表格示例",
        "#137b82",
    )?;

    let image = temp.path().join("色卡.png");
    image::RgbImage::from_pixel(32, 32, image::Rgb([19, 123, 130])).save(&image)?;
    let hash = store.import_asset_for_sheet(&id, &image, "image/png", "attachment", 3)?;
    let before = store.load_sheet(&id)?;
    let mut tx = Scenario::Tables.edit(&before);
    tx.edits.push(TextEdit::insert(
        ByteOffset(before.len_bytes()),
        format!("\n![色卡](asset://{}.png)\n", hash.0),
    ));
    store.commit_transaction(id.clone(), tx, 4)?;
    drop(store);
    temp.close()?;
    println!("created demo library at {} (sheet {})", Path::new(&destination).display(), id.0);
    Ok(())
}
