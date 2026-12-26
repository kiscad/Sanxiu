//! Exercise the installed CLI contract through the real binary. Each invocation
//! gets a disposable user profile. Never mutate the test runner's environment.
use rusqlite::Connection;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};
use tempfile::TempDir;
use sanxiu_core::{FolderId, NoteId, NoteSnapshot};
use sanxiu_store::{library::LibraryRepository, writer_queue::WriterStore};

const USER_DIRS: [(&str, &str); 6] = [
    ("HOME", "home"),
    ("XDG_CONFIG_HOME", "config"),
    ("XDG_DATA_HOME", "data"),
    ("XDG_CACHE_HOME", "cache"),
    ("XDG_STATE_HOME", "state"),
    ("TMPDIR", "tmp"),
];

struct Profile {
    root: TempDir,
    legacy: PathBuf,
    current: PathBuf,
    pointer: PathBuf,
}

impl Profile {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        for (_, dir) in USER_DIRS {
            fs::create_dir(root.path().join(dir)).unwrap();
        }
        Self {
            legacy: root.path().join("data/writer"),
            current: root.path().join("data/ulysses-rust"),
            pointer: root.path().join("config/ulysses-rust/vault.json"),
            root,
        }
    }

    fn run(&self, vault: Option<&Path>, args: &[&str], input: &[u8]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_sanxiu"));
        command
            .current_dir(self.root.path())
            .args(args)
            .env_clear()
            .env("SANXIU_PROFILE", "daily")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (key, dir) in USER_DIRS {
            command.env(key, self.root.path().join(dir));
        }
        if let Some(dir) = vault {
            command.env("WRITER_DATA_DIR", dir);
        }
        let mut child = command.spawn().unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        child.wait_with_output().unwrap()
    }

    fn create(&self, body: &[u8]) -> String {
        let out = self.run(None, &["new-sheet"], body);
        let reply = String::from_utf8(success(out)).unwrap();
        let id = reply.strip_suffix('\n').expect("one ID line");
        assert!(!id.is_empty() && !id.chars().any(char::is_whitespace));
        id.to_owned()
    }

    fn export(&self, id: &str) -> Output {
        self.run(None, &["export", id], b"")
    }

    fn corrupt(&self, id: &str) {
        let notes = self.current.join("notes");
        let mut found = false;
        for bucket in fs::read_dir(&notes).unwrap() {
            let bucket = bucket.unwrap().path();
            if !bucket.is_dir() {
                continue;
            }
            for entry in fs::read_dir(&bucket).unwrap() {
                let path = entry.unwrap().path();
                let Ok(bytes) = fs::read(&path) else {
                    continue;
                };
                if let Ok(doc) = serde_json::from_slice::<serde_json::Value>(&bytes)
                    && doc.get("id").and_then(|v| v.as_str()) == Some(id)
                {
                    fs::write(&path, b"BROKEN").unwrap();
                    found = true;
                }
            }
        }
        assert!(found, "note {id} not found under {}", notes.display());
    }
}

fn success(out: Output) -> Vec<u8> {
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
    out.stdout
}

fn failure(out: Output, code: i32, diagnostics: &[&str]) {
    assert_eq!(out.status.code(), Some(code), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    let message = String::from_utf8(out.stderr).unwrap();
    for part in diagnostics {
        assert!(message.contains(part), "{part:?} missing from {message:?}");
    }
}

// Seed independently from the CLI path resolver. Reuse the same IDs in the
// two vaults to catch a command that opens the wrong one yet finds its target.
fn seed(path: &Path, prefix: &str, n: usize) {
    let store = WriterStore::open(path).unwrap();
    for i in 1..=n {
        let snapshot = NoteSnapshot::new(
            NoteId(format!("id-{i}")),
            FolderId("inbox".into()),
            &format!("{prefix} {i}"),
        );
        store.create_sheet(snapshot, 1).unwrap();
    }
}

#[test]
fn help_identifies_sanxiu_and_commands() {
    let profile = Profile::new();
    let help = String::from_utf8(success(profile.run(None, &["--help"], b""))).unwrap();
    assert!(help.starts_with("散修 Sanxiu"));
    assert!(help.contains("sanxiu export <NOTE_ID>"));
    assert!(help.contains("sanxiu://"));
    assert!(help.contains("SANXIU_DATA_DIR"));
}

#[test]
fn new_sheet_prepends_only_in_its_destination_group() {
    let profile = Profile::new();
    seed(&profile.current, "旧稿", 2);
    LibraryRepository::new(profile.current.join("FORMAT"))
        .create_group(FolderId("outline".into()), "Outline", None)
        .unwrap();
    let older = profile.create(b"older");
    let newer = profile.create(b"newer");
    for body in [b"one", b"two"] {
        success(profile.run(None, &["new-sheet", "--group", "outline"], body));
    }
    let inbox = String::from_utf8(success(profile.run(None, &["list-sheets"], b""))).unwrap();
    assert_eq!(
        inbox,
        format!("{newer}\tnewer\n{older}\tolder\nid-1\t旧稿 1\nid-2\t旧稿 2\n")
    );
    let outline = String::from_utf8(success(profile.run(
        None,
        &["list-sheets", "--group", "outline"],
        b"",
    )))
    .unwrap();
    assert_eq!(
        outline
            .lines()
            .map(|line| line.split_once('\t').unwrap().1)
            .collect::<Vec<_>>(),
        ["two", "one"]
    );
}

#[test]
fn legacy_only_finds_all_twelve_sheets_without_seeding_a_new_vault() {
    let profile = Profile::new();
    seed(&profile.legacy, "旧稿", 12);
    let output = success(profile.run(None, &["list-sheets"], b""));
    let listing = String::from_utf8(output).unwrap();
    assert_eq!(listing.lines().count(), 12, "{listing}");
    for i in 1..=12 {
        let row = format!("id-{i}\t旧稿 {i}");
        assert!(listing.lines().any(|line| line == row), "{listing}");
    }
    // Restart without a pointer. The legacy location remains usable in place.
    assert_eq!(success(profile.export("id-12")), "旧稿 12\n".as_bytes());
    assert!(!profile.current.exists());
    assert!(!profile.pointer.exists());
}

#[test]
fn ambiguous_vaults_refuse_both_read_and_write_without_touching_either() {
    let profile = Profile::new();
    seed(&profile.legacy, "旧稿", 12);
    seed(&profile.current, "新稿", 1);
    let paths = [&profile.legacy, &profile.current];
    let before = paths.map(|dir| fs::read(dir.join("FORMAT")).unwrap());
    for cmd in ["list-sheets", "new-sheet"] {
        failure(
            profile.run(None, &[cmd], b""),
            2,
            &["Two libraries", "WRITER_DATA_DIR"],
        );
    }
    for (path, bytes) in paths.into_iter().zip(before) {
        assert_eq!(fs::read(path.join("FORMAT")).unwrap(), bytes);
    }
    assert!(!profile.pointer.exists());
}

#[test]
fn explicit_vault_wins_over_conflicting_defaults_and_saved_choice() {
    let profile = Profile::new();
    seed(&profile.legacy, "旧稿", 12);
    seed(&profile.current, "新稿", 1);
    let args = ["export", "id-1"];
    assert_eq!(
        success(profile.run(Some(&profile.legacy), &args, b"")),
        "旧稿 1\n".as_bytes()
    );
    fs::create_dir_all(profile.pointer.parent().unwrap()).unwrap();
    // The CLI's working directory is the temporary profile root.
    let pointer = br#"{"vault_path":"data/writer"}"#;
    fs::write(&profile.pointer, pointer).unwrap();
    assert_eq!(success(profile.export("id-1")), "旧稿 1\n".as_bytes());
    assert_eq!(
        success(profile.run(Some(&profile.current), &args, b"")),
        "新稿 1\n".as_bytes()
    );
    assert_eq!(fs::read(&profile.pointer).unwrap(), pointer);
    assert_eq!(success(profile.export("id-1")), "旧稿 1\n".as_bytes());
}

#[test]
fn export_ignores_unrelated_damage_but_rejects_a_corrupt_target() {
    let profile = Profile::new();
    let good = profile.create(b"GOOD\n");
    let aux = profile.create(b"AUX\n");
    let before = success(profile.export(&good));
    assert_eq!(before, b"GOOD\n\n");
    profile.corrupt(&aux);
    assert_eq!(success(profile.export(&good)), before);
        failure(
            profile.export(&aux),
            1,
            &["Export failed", "integrity verification failed"],
        );
}

#[test]
fn export_missing_target_and_missing_argument_are_not_empty_successes() {
    let profile = Profile::new();
    profile.create(b"Other sheet");
    failure(
        profile.export("missing-id"),
        1,
        &["Export failed", "not found", "missing-id"],
    );
    failure(
        profile.run(None, &["export"], b""),
        2,
        &["usage: writer export <SHEET_ID>"],
    );
}

#[test]
fn export_explicit_empty_sheet_preserves_the_cli_line_terminator() {
    let profile = Profile::new();
    let empty = profile.create(b"");
    assert_eq!(success(profile.export(&empty)), b"\n");
}

#[test]
fn export_corrupt_glued_dependency_never_writes_partial_success() {
    let profile = Profile::new();
    let head = profile.create("序章".as_bytes());
    let tail = profile.create("尾声".as_bytes());
    WriterStore::open(&profile.current)
        .unwrap()
        .glue_sheets(&[NoteId(head.clone()), NoteId(tail.clone())])
        .unwrap();
    assert_eq!(success(profile.export(&head)), "序章\n\n尾声\n".as_bytes());
    profile.corrupt(&tail);
    failure(
        profile.export(&head),
        1,
        &["Export failed", "integrity verification failed"],
    );
}

#[test]
fn read_note_is_read_only_and_returns_exactly_one_saved_document() {
    let profile = Profile::new();
    success(profile.run(None, &["--help"], b""));
    failure(
        profile.run(None, &["read-note", "absent"], b""),
        1,
        &["Cannot read"],
    );
    for args in [
        &["read-note"][..],
        &["read-note", "--json"],
        &["read-note", "id", "--edit"],
        &["read-note", "id", "--json", "junk"],
    ] {
        failure(profile.run(None, args, b""), 2, &["usage:"]);
    }
    assert!(!profile.current.exists());
    let id = profile.create("# 记忆\n写下**自己的答案**。++私人评论++".as_bytes());
    profile.create(b"another note");
    let db = profile.current.join("FORMAT");
    let before = fs::read(&db).unwrap();
    let md = String::from_utf8(success(profile.run(None, &["read-note", &id], b""))).unwrap();
    let raw = success(profile.run(None, &["read-note", &id, "--json"], b""));
    let doc: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    assert!(md.contains("自己的答案"));
    assert!(!md.contains("私人评论") && !md.contains("another note"));
    assert_eq!(
        doc,
        serde_json::json!({
            "format_version":3, "kind":"note", "id":id, "title":"记忆",
            "markdown":md, "tags":[], "revision":0
        })
    );
    assert_eq!(fs::read(&db).unwrap(), before);
    profile.corrupt(&id);
    failure(
        profile.run(None, &["read-note", &id], b""),
        1,
        &["integrity verification failed"],
    );
}

#[test]
fn final_output_isolates_links_from_private_comment_and_deletion_markers() {
    let profile = Profile::new();
    for source in [
        "[Example](https://host/a_b) ++private_data++",
        "[Example](https://host/a_b) ||private_data||",
        "_[Example](https://host/a_b) ++private_data++_",
        "![Example](a_b.png) ||private_data||",
        "![](a_b.png) ++private_data++",
        "[Example](https://host/a_b) ++[link](https://host/c++) private_data++",
        "[Example](https://host/a_b) ++`c++` private_data++",
        "[Example](https://host/a_b) ++private ](private_data++)",
        "[Example ++private [nested](c++) private_data++](https://host/a_b)",
    ] {
        let id = profile.create(source.as_bytes());
        let doc = success(profile.run(None, &["read-note", &id, "--json"], b""));
        let final_text = profile.run(None, &["export", &id], b"");
        assert!(final_text.status.success(), "{final_text:?}");
        for output in [doc, final_text.stdout] {
            let text = String::from_utf8(output).unwrap();
            assert!(!text.contains("private"), "{source} -> {text}");
            assert!(text.contains("a_b"), "{source} -> {text}");
        }
    }
}

#[test]
fn information_and_bad_arguments_never_open_or_migrate_a_vault() {
    use std::os::unix::ffi::OsStringExt;
    let profile = Profile::new();
    let root = profile.root.path();
    let missing = root.join("missing vault");
    let old = root.join("old vault");
    fs::create_dir(&old).unwrap();
    let file = old.join("library.sqlite");
    let db = Connection::open(&file).unwrap();
    db.execute_batch("CREATE TABLE schema_meta(key TEXT PRIMARY KEY, value TEXT); INSERT INTO schema_meta VALUES('schema_version','1')").unwrap();
    drop(db);
    let bytes = fs::read(&file).unwrap();
    for vault in [&missing, &old] {
        for args in [
            &["--version"][..],
            &["-V"],
            &["--help"],
            &["doctor"],
            &["open", "writer-local://sheet/item"],
        ] {
            success(profile.run(Some(vault), args, b""));
        }
        for args in [
            &["bogus"][..],
            &["--version", "extra"],
            &["--help", "extra"],
            &["doctor", "--fix"],
            &["list-sheets", "--group"],
            &["new-sheet", "--group", ""],
            &["new-sheet", "--group", "--group"],
            &["new-sheet", "--group", "id", "junk"],
            &["new-sheet", "--unknown"],
            &["export"],
            &["export", "id", "junk"],
            &["read-note", "--json"],
            &["open", "writer-local://sheet/item", "junk"],
            &["restore-bundle", "missing"],
            &["recover-assets", "--bad", "backup"],
        ] {
            failure(profile.run(Some(vault), args, b""), 2, &[]);
        }
        let malformed = Command::new(env!("CARGO_BIN_EXE_sanxiu"))
            .env_clear()
            .env("WRITER_DATA_DIR", vault)
            .arg("new-sheet")
            .arg("--group")
            .arg(std::ffi::OsString::from_vec(vec![255]))
            .output()
            .unwrap();
        failure(malformed, 2, &["usage:"]);
        assert!(!missing.exists());
        assert_eq!(fs::read(&file).unwrap(), bytes);
        assert_eq!(fs::read_dir(&old).unwrap().count(), 1);
        assert!(!profile.pointer.exists());
    }
}

#[test]
fn doctor_never_runs_helpers_or_prints_private_values() {
    use std::os::unix::{fs::PermissionsExt, net::UnixListener};
    let profile = Profile::new();
    let root = profile.root.path();
    let dir = root.join("confidential");
    fs::create_dir(&dir).unwrap();
    let sock = dir.join("socket");
    let _listener = UnixListener::bind(&sock).unwrap();
    let flag = root.join("executed");
    for helper in ["ssh", "fc-list"] {
        let file = dir.join(helper);
        fs::write(&file, "#!/bin/sh\necho ran >executed\n").unwrap();
        fs::set_permissions(file, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let version = String::from_utf8(success(profile.run(None, &["--version"], b""))).unwrap();
    for part in [
        env!("CARGO_PKG_VERSION"),
        "source ",
        "build ",
        "schema ",
        "repository ",
        "daily",
    ] {
        assert!(version.contains(part), "{version}");
    }
    let out = Command::new(env!("CARGO_BIN_EXE_sanxiu"))
        .env_clear()
        .current_dir(root)
        .env("HOME", &dir)
        .env("PATH", &dir)
        .env("SANXIU_PROFILE", "daily")
        .env("WRITER_DATA_DIR", dir.join("vault"))
        .env("SSH_AUTH_SOCK", &sock)
        .env("DISPLAY", "private-token")
        .env("WAYLAND_DISPLAY", "private-token")
        .arg("doctor")
        .output()
        .unwrap();
    let report = String::from_utf8(success(out)).unwrap();
    assert!(report.starts_with(&version));
    for part in [
        "SSH agent socket detected",
        "fonts",
        "graphics",
    ] {
        assert!(report.contains(part), "{report}");
    }
    for part in [root.to_str().unwrap(), "confidential", "private-token"] {
        assert!(!report.contains(part), "{report}");
    }
    assert!(!flag.exists());
    assert!(!dir.join("vault").exists());
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 3);
}

#[test]
fn markdown_batch_preview_apply_and_copy_use_explicit_directories_only() {
    let p = Profile::new();
    let root = p.root.path();
    fs::create_dir(root.join("source")).unwrap();
    fs::write(root.join("source/note.md"), "# Test\n\nBody").unwrap();
    let run = |args: &[&str]| -> serde_json::Value {
        serde_json::from_slice(&success(p.run(None, args, b""))).unwrap()
    };
    assert_eq!(run(&["import-markdown", "library", "source"])["notes"], 1);
    assert!(!root.join("library").exists());
    assert_eq!(
        run(&["import-markdown", "library", "source", "--apply"])["notes"],
        1
    );
    assert_eq!(
        run(&["import-markdown", "library", "source", "--apply"])["skipped"],
        1
    );
    assert_eq!(
        run(&[
            "import-markdown",
            "library",
            "source",
            "--copies",
            "--apply"
        ])["notes"],
        1
    );
    assert_eq!(run(&["export-markdown", "library", "portable"])["notes"], 2);
    assert!(!root.join("portable").exists());
    assert_eq!(
        run(&["export-markdown", "library", "portable", "--apply"])["notes"],
        2
    );
    assert!(root.join("portable/Inbox/Test.md").is_file());
    assert!(root.join("portable/Inbox/Test (2).md").is_file());
    assert!(root.join("portable/.sanxiu-report.json").is_file());
    assert!(!p.pointer.exists() && !p.current.exists());
    let bad = p.run(
        None,
        &["import-markdown", "source/bad", "source", "--apply"],
        b"",
    );
    assert!(!bad.status.success());
    assert!(!root.join("source/bad").exists());
}
