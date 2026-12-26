//! A narrow read-only CLI for tools. No GUI, writer queue, or export expansion.
use std::{
    io::{self, Write},
    path::Path,
};

use sanxiu_core::SheetId;
use sanxiu_store::documents::read_document;

pub(super) fn read_note(path: &Path, id: &str, json: bool) -> i32 {
    let doc = match read_document(path, &SheetId(id.into())) {
        Ok(doc) => doc,
        Err(e) => {
            eprintln!("Cannot read saved note · {e}");
            return 1;
        }
    };
    let mut out = io::stdout().lock();
    let result = if json {
        serde_json::to_writer(&mut out, &doc)
            .map_err(io::Error::other)
            .and_then(|_| out.write_all(b"\n"))
    } else {
        out.write_all(doc.markdown.as_bytes())
    };
    if let Err(e) = result.and_then(|_| out.flush()) {
        eprintln!("Cannot write note to stdout · {e}");
        return 1;
    }
    0
}
