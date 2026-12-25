//! Parse before discovering a vault. In particular, a misspelled flag must
//! never create a library, upgrade an old one or authorize a connection.
use super::*;
use std::{ffi::OsString, io::Read};

fn help() {
    println!(
        "{} — local writing workspace
Usage:
  writer                             Launch desktop GUI
  writer --version                   Show build and supported formats
  writer doctor                      Inspect the local environment without opening a vault
  writer update <check|apply|rollback>  Check for, install, or roll back Sanxiu releases
  writer sync-daemon [--port PORT]   Run headless P2P sync peer (for always-on Mac mini / server)
  writer sync-now                    Run one-shot P2P sync with all enabled peers
  writer sync-status                 Show P2P device info, pairing token, peers & Tailscale scan
  writer verify-vault DIR            Check a local vault without editing
  writer restore-drafts COPY DIR     Reopen a recovery copy in a new, unbound vault
  writer clean-dotlottie VAULT [--apply]  Preview or remove verified legacy animation previews
  writer organize-assets VAULT --apply    Move verified attachments into short folders with original names
  writer capture --help              Save, read and transfer local web captures
  writer new-sheet [--group ID]      Insert UTF-8 stdin as a new note
  writer list-sheets [--group ID]    List notes (default group: inbox)
  writer export <SHEET_ID>           Export a note as Markdown
  writer read-note <ID> [--json]     Read one saved note
  writer open <writer-local://...>   Validate and print a deep-link target
  writer import-markdown VAULT DIR [--copies] [--apply]  Preview or import a Markdown folder
  writer export-markdown VAULT NEW [--apply]  Preview or export to a new Markdown folder

SANXIU_PROFILE=dev|daily selects the environment. WRITER_DATA_DIR overrides its vault.",
        brand::BILINGUAL_NAME
    );
}

fn text(arg: &OsString) -> Option<&str> {
    arg.to_str()
        .filter(|s| !s.trim().is_empty() && !s.starts_with('-'))
}

fn usage(reason: &str) -> i32 {
    eprintln!("{reason}");
    2
}

enum Command<'a> {
    New(GroupId),
    List(GroupId),
    Export(&'a str),
    Read(&'a str, bool),
    SyncDaemon(Option<u16>),
    SyncNow,
    SyncStatus,
}

pub(super) fn run(args: &[OsString]) -> i32 {
    let (first, rest) = args.split_first().expect("at least one argument");
    let command = match (first.to_str(), rest) {
        (Some("--help" | "-h"), []) => {
            help();
            return 0;
        }
        (Some("--version" | "-V"), []) => {
            println!("{}", build_info::version());
            return 0;
        }
        (Some("doctor"), []) => {
            println!("{}", build_info::doctor());
            return 0;
        }
        (Some("update"), args) => return updater::cli_command(args),
        (Some("sync-daemon"), []) => Command::SyncDaemon(None),
        (Some("sync-daemon"), [flag, port]) if flag == "--port" => {
            let Some(p) = text(port).and_then(|s| s.parse::<u16>().ok()) else {
                return usage("usage: writer sync-daemon [--port PORT]");
            };
            Command::SyncDaemon(Some(p))
        }
        (Some("sync-now"), []) => Command::SyncNow,
        (Some("sync-status"), []) => Command::SyncStatus,
        (Some(cmd @ ("import-markdown" | "export-markdown")), args) => {
            return markdown::command(cmd, args);
        }
        (Some("clean-dotlottie"), args) => return dotlottie_cleanup::command(args),
        (Some("organize-assets"), args) => return dotlottie_cleanup::organize(args),
        (Some("capture"), args) => return capture::command::command(args),
        (Some("verify-vault"), [dir]) => {
            let Some(dir) = text(dir) else {
                return usage("usage: writer verify-vault DIR");
            };
            match WriterStore::verify_integrity_at(std::path::Path::new(dir)) {
                Ok(assets) => {
                    println!("Verified · {assets} assets");
                    return 0;
                }
                Err(e) => {
                    eprintln!("Verification failed · {e}");
                    return 1;
                }
            }
        }
        (Some("restore-drafts"), [copy, dir]) => {
            let (Some(copy), Some(dir)) = (text(copy), text(dir)) else {
                return usage("usage: writer restore-drafts COPY DIR");
            };
            match recovery::restore(std::path::Path::new(copy), std::path::Path::new(dir)) {
                Ok(warning) => {
                    println!("Restored drafts · 已恢复到独立文库{warning}");
                    return 0;
                }
                Err(e) => {
                    eprintln!("Recovery failed · {e}");
                    return 1;
                }
            }
        }
        (Some("open"), [uri]) => {
            if let Some(note) = text(uri).and_then(writer_store::note_links::NoteLink::parse)
                && note.created.is_some()
            {
                println!("{note:?}");
                return 0;
            }
            let Some(target) = text(uri).and_then(writer_store::sync_privacy::parse_deep_link)
            else {
                eprintln!("rejected invalid or unsafe deep-link");
                return 1;
            };
            println!("{target:?}");
            return 0;
        }
        (Some(name @ ("new-sheet" | "list-sheets")), args) => {
            let group = match args {
                [] => Some("inbox"),
                [flag, id] if flag == "--group" => text(id),
                _ => None,
            };
            let Some(group) = group.map(|name| GroupId(name.into())) else {
                return usage("usage: writer new-sheet|list-sheets [--group ID]");
            };
            if name == "new-sheet" {
                Command::New(group)
            } else {
                Command::List(group)
            }
        }
        (Some("export"), args) => {
            let Some(id) = args.first().and_then(text).filter(|_| args.len() == 1) else {
                return usage("usage: writer export <SHEET_ID>");
            };
            Command::Export(id)
        }
        (Some("read-note"), args) => {
            let json = matches!(args, [_, flag] if flag == "--json");
            let Some(id) = args
                .first()
                .and_then(text)
                .filter(|_| args.len() == 1 || json)
            else {
                return usage("usage: writer read-note <ID> [--json]");
            };
            Command::Read(id, json)
        }
        _ => return usage("Unknown command or invalid arguments. Use writer --help"),
    };
    if writer_store::preferences::ambiguous_vaults().is_some() {
        return usage(
            "Two libraries found. Specify WRITER_DATA_DIR or choose a library in Sanxiu.",
        );
    }
    let root = data_dir();
    let db = root.join("FORMAT");
    match command {
        Command::SyncDaemon(port) => return sync::run_daemon_cli(&root, port),
        Command::SyncNow => return sync::run_sync_now_cli(&root),
        Command::SyncStatus => return sync::run_sync_status_cli(&root),
        Command::New(group) => {
            if writer_store::profile::needs_confirmation(&root)
                && std::env::var_os("SANXIU_ALLOW_SHARED_VAULT").as_deref()
                    != Some(std::ffi::OsStr::new("1"))
            {
                return usage(
                    "Other users may access this vault. Review its permissions first or set SANXIU_ALLOW_SHARED_VAULT=1 for this invocation.",
                );
            }
            let mut body = String::new();
            if let Err(e) = std::io::stdin().read_to_string(&mut body) {
                eprintln!("Cannot read UTF-8 input · {e}");
                return 1;
            }
            let sid = SheetId::generate();
            let snap = SheetSnapshot::new(sid.clone(), group, &body);
            match WriterStore::open_exclusive(root)
                .and_then(|store| store.create_sheet_at_start(snap, now_secs()))
            {
                Ok(_) => println!("{}", sid.0),
                Err(err) => {
                    eprintln!("error: {err}");
                    return 1;
                }
            }
        }
        Command::List(group) => match LibraryRepository::read_only(db).list_sheets_in_group(&group)
        {
            Ok(list) => {
                for s in list {
                    let title = if s.title.is_empty() {
                        "Untitled"
                    } else {
                        &s.title
                    };
                    println!("{}\t{}", s.id.0, title);
                }
            }
            Err(err) => {
                eprintln!("error: {err}");
                return 1;
            }
        },
        Command::Export(id) => {
            match delivery::export_cli(&LibraryRepository::read_only(db), SheetId(id.into())) {
                Ok(text) => println!("{text}"),
                Err(err) => {
                    eprintln!("Export failed · {err}");
                    return 1;
                }
            }
        }
        Command::Read(id, json) => return agent::read_note(&db, id, json),
    }
    0
}
