//! A narrow read-only CLI for tools. No GUI, writer queue, or export expansion.
use std::{
    io::{self, Write},
    path::Path,
};

use writer_core::SheetId;
use writer_store::documents::read_document;

pub(super) fn read_note(path: &Path) -> i32 {
    let mut args = std::env::args_os().skip(2);
    let id = args.next().and_then(|v| v.into_string().ok());
    let json = match args.next() {
        None => Some(false),
        Some(flag) if flag == "--json" => Some(true),
        _ => None,
    };
    let (Some(id), Some(json), None) = (
        id.filter(|id| !id.is_empty() && !id.starts_with('-')),
        json,
        args.next(),
    ) else {
        eprintln!("usage: writer read-note <ID> [--json]");
        return 2;
    };
    let doc = match read_document(path, &SheetId(id)) {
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
