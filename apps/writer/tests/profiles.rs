//! Exercise the shipped resolver without setting global variables in this process.
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Output},
};

fn writer(root: &Path, profile: Option<&str>) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_writer"));
    cmd.env_clear()
        .current_dir(root)
        .env("HOME", root)
        .env("XDG_CONFIG_HOME", root.join(".config"))
        .env("XDG_DATA_HOME", root.join(".local/share"));
    if let Some(name) = profile {
        cmd.env("SANXIU_PROFILE", name);
    }
    cmd
}

fn stdout(out: Output) -> String {
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn sources_default_to_dev_and_daily_builds_keep_the_existing_pointer() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let old = root.join(".local/share/writer");
    let current = root.join(".local/share/ulysses-rust");
    let dev = root.join(".local/share/sanxiu-dev");
    let chosen = root.join("legacy chosen");
    let pointer = root.join(".config/ulysses-rust/vault.json");
    fs::create_dir_all(pointer.parent().unwrap()).unwrap();
    let old_json = serde_json::to_vec(&serde_json::json!({"vault_path":chosen})).unwrap();
    fs::write(&pointer, &old_json).unwrap();
    for vault in [&old, &current] {
        stdout(
            writer(root, Some("daily"))
                .env("WRITER_DATA_DIR", vault)
                .arg("new-sheet")
                .output()
                .unwrap(),
        );
    }
    let note = stdout(
        writer(root, Some("daily"))
            .arg("new-sheet")
            .output()
            .unwrap(),
    );
    assert!(chosen.join("FORMAT").is_file());
    let snapshot = fs::read(chosen.join("FORMAT")).unwrap();
    let draft = stdout(writer(root, Some("dev")).arg("new-sheet").output().unwrap());
    let listing = stdout(writer(root, None).arg("list-sheets").output().unwrap());
    assert_eq!(listing.contains(note.trim()), cfg!(feature = "daily"));
    assert!(dev.join("FORMAT").is_file());
    assert_eq!(dev.metadata().unwrap().permissions().mode() & 0o777, 0o700);
    assert_eq!(fs::read(chosen.join("FORMAT")).unwrap(), snapshot);
    let list = stdout(
        writer(root, Some("daily"))
            .arg("list-sheets")
            .output()
            .unwrap(),
    );
    assert!(list.contains(note.trim()));
    assert!(!list.contains(draft.trim()));
    assert_eq!(fs::read(pointer).unwrap(), old_json);
}

#[test]
fn shared_vault_requires_explicit_consent_and_unknown_profile_fails_closed() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let shared = root.join("shared");
    fs::create_dir(&shared).unwrap();
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o750)).unwrap();
    for bad in ["", "devv"] {
        assert_eq!(
            writer(root, Some(bad))
                .arg("new-sheet")
                .output()
                .unwrap()
                .status
                .code(),
            Some(2)
        );
    }
    assert!(!root.join(".local").exists());
    let mut cmd = writer(root, Some("dev"));
    cmd.env("WRITER_DATA_DIR", &shared).arg("new-sheet");
    let refusal = cmd.output().unwrap();
    assert_eq!(refusal.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&refusal.stderr).contains("SANXIU_ALLOW_SHARED_VAULT"));
    assert!(!shared.join("FORMAT").exists());
    stdout(cmd.env("SANXIU_ALLOW_SHARED_VAULT", "1").output().unwrap());
    assert!(shared.join("FORMAT").is_file());
        assert!(
            matches!(
                shared.metadata().unwrap().permissions().mode() & 0o777,
                0o700 | 0o750
            ),
            "unexpected permissions: {:o}",
            shared.metadata().unwrap().permissions().mode() & 0o777
        );
}

#[test]
#[cfg(target_os = "macos")]
fn finder_and_cli_use_native_paths_without_xdg_and_keep_old_daily_vaults() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let native = root.join("Library/Application Support");
    let run = |profile: &str| {
        stdout(
            writer(root, Some(profile))
                .env_remove("XDG_DATA_HOME")
                .env_remove("XDG_CONFIG_HOME")
                .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
                .arg("new-sheet")
                .output()
                .unwrap(),
        )
    };
    run("dev");
    assert!(native.join("Sanxiu Dev/Vault/FORMAT").is_file());
    let prior = root.join(".local/share/ulysses-rust");
    stdout(
        writer(root, Some("daily"))
            .arg("new-sheet")
            .output()
            .unwrap(),
    );
    let id = run("daily");
    let list = stdout(
        writer(root, Some("daily"))
            .arg("list-sheets")
            .output()
            .unwrap(),
    );
    assert!(list.contains(id.trim()));
    assert!(prior.join("FORMAT").is_file());
    assert!(!native.join("Sanxiu/Vault").exists());
    let other = tempfile::tempdir().unwrap();
    stdout(
        writer(other.path(), Some("daily"))
            .env_remove("XDG_DATA_HOME")
            .env_remove("XDG_CONFIG_HOME")
            .arg("new-sheet")
            .output()
            .unwrap(),
    );
    assert!(
        other
            .path()
            .join("Library/Application Support/Sanxiu/Vault/FORMAT")
            .is_file()
    );
}
