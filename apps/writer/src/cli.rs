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
  writer generate-repository-key NEW Write a private offline age recovery key and import it
  writer import-repository-key KEY   Add a recovery key to this local profile
  writer init-encrypted-ssh KEY NAME HOST:/DIR  Initialize a dedicated empty SSH repository
  writer encrypt-repository KEY ARCH NEW   Encrypt a verified plain archive into a new live repository
  writer archive-encrypted-repository KEY COPY NEW  Seal an encrypted snapshot of all channels
  writer verify-encrypted-repository KEY DIR       Check an encrypted live copy
  writer verify-encrypted-archive KEY ARCH         Verify the encrypted archive and its inventory
  writer decrypt-repository KEY ARCH NEW   Recover all versions as a private plaintext archive
  writer rotate-repository-key OLD NEWKEY ARCH NEW  Re-encrypt history into a new live repository
  writer check-ssh HOST:/DIR         Test SSH and temporary writes in an existing directory
  writer new-sheet [--group ID]      Insert UTF-8 stdin as a new note
  writer list-sheets [--group ID]    List notes (default group: inbox)
  writer export <SHEET_ID>           Export a note as Markdown
  writer read-note <ID> [--json]     Read one saved note
  writer open <writer-local://...>   Validate and print a deep-link target
  writer import-markdown VAULT DIR [--copies] [--apply]  Preview or import a Markdown folder
  writer export-markdown VAULT NEW [--apply]  Preview or export to a new Markdown folder
  writer restore-drafts COPY DIR     Reopen a recovery copy in a new, unbound vault
  writer restore-bundle FILE DIR     Verify and restore to an empty directory
  writer export-bundle FILE OUTPUT   Export a self-contained recovery bundle
  writer verify-vault DIR            Check a local vault without editing
  writer recover-assets DIR BACKUP   Repair attachments from a verified backup
  writer list-repository DIR NAME    List snapshots in an offline copy
  writer verify-repository DIR NAME  Verify snapshots in an offline copy
  writer repository-usage DIR        Measure repository files and SSH listing size
  writer archive-repository DIR NEW  Verify and seal all channels in a new directory
  writer verify-archive ARCHIVE      Check a sealed archive, including all branches
  writer migrate-repository ARCH NEW Create a new repository from a sealed archive
  writer compare-repository ARCH DIR Verify a migrated copy against its archive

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
        (Some("check-ssh"), [endpoint]) => {
            let Some(endpoint) = text(endpoint) else {
                return usage("usage: writer check-ssh HOST:/DIR");
            };
            match vps::Vps::new(endpoint, Default::default()).and_then(|vps| vps.check_repository())
            {
                Ok(report) => {
                    println!("{report}");
                    return 0;
                }
                Err(error) => {
                    eprintln!("{error}");
                    return 1;
                }
            }
        }
        (Some(cmd @ ("import-markdown" | "export-markdown")), args) => {
            return markdown::command(cmd, args);
        }
        (Some("doctor"), []) => {
            println!("{}", build_info::doctor());
            return 0;
        }
        (
            Some(
                cmd @ ("restore-drafts"
                | "restore-bundle"
                | "export-bundle"
                | "verify-vault"
                | "recover-assets"
                | "list-repository"
                | "verify-repository"
                | "repository-usage"
                | "archive-repository"
                | "verify-archive"
                | "migrate-repository"
                | "compare-repository"
                | "generate-repository-key"
                | "import-repository-key"
                | "init-encrypted-ssh"
                | "encrypt-repository"
                | "archive-encrypted-repository"
                | "verify-encrypted-repository"
                | "verify-encrypted-archive"
                | "decrypt-repository"
                | "rotate-repository-key"),
            ),
            paths,
        ) => {
            let count = match cmd {
                "verify-vault"
                | "repository-usage"
                | "verify-archive"
                | "generate-repository-key"
                | "import-repository-key" => 1,
                "init-encrypted-ssh"
                | "encrypt-repository"
                | "archive-encrypted-repository"
                | "decrypt-repository" => 3,
                "rotate-repository-key" => 4,
                _ => 2,
            };
            if paths.len() != count
                || paths
                    .iter()
                    .any(|arg| arg.is_empty() || arg.as_encoded_bytes().starts_with(b"-"))
            {
                return usage("Invalid recovery arguments. See writer --help");
            }
            let result = if cmd == "restore-drafts" {
                recovery::restore(
                    std::path::Path::new(&paths[0]),
                    std::path::Path::new(&paths[1]),
                )
                .map(|warning| println!("Restored drafts · 已恢复到独立文库{warning}"))
                .map_err(|e| e.to_string())
            } else {
                sync::recovery_command(cmd, paths)
            };
            if let Err(e) = result {
                eprintln!("Recovery failed · {e}");
                return 1;
            }
            return 0;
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
    let db = root.join("library.sqlite");
    match command {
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
