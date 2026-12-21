//! Shared, privacy-safe CLI and F12 information. No vault inspection, helper
//! execution, network access, font cache creation or environment value dumps.
use std::{
    env, fs,
    os::unix::fs::{FileTypeExt, PermissionsExt},
    path::{Path, PathBuf},
};
use writer_store::{
    drive::{BUNDLE_VERSION, repository::INDEX_VERSION},
    profile::Profile,
    schema::CURRENT_SCHEMA_VERSION,
};

pub(super) fn version() -> String {
    format!(
        "Sanxiu {} · {} · {} · {}\nsource {}\nbuild {} · {}\nschema 1..={} (write {}) · repository {}..={}",
        env!("CARGO_PKG_VERSION"),
        Profile::current().label(),
        env!("SANXIU_TARGET"),
        env!("SANXIU_MODE"),
        env!("SANXIU_SOURCE_ID"),
        env!("SANXIU_BUILD_ID"),
        env!("SANXIU_RUSTC"),
        CURRENT_SCHEMA_VERSION,
        CURRENT_SCHEMA_VERSION,
        BUNDLE_VERSION,
        INDEX_VERSION
    )
}

fn executable(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

fn on_path(name: &str) -> bool {
    env::var_os("PATH").is_some_and(|dirs| {
        env::split_paths(&dirs).any(|dir| dir.is_absolute() && executable(&dir.join(name)))
    })
}

fn font_files(dir: &Path, depth: u8, found: &mut (u32, bool), budget: &mut usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for item in entries.flatten() {
        if *budget == 0 {
            break;
        }
        *budget -= 1;
        let Ok(kind) = item.file_type() else {
            continue;
        };
        if kind.is_dir() && depth > 0 {
            font_files(&item.path(), depth - 1, found, budget);
        } else if kind.is_file() {
            let name = item.file_name().to_string_lossy().to_ascii_lowercase();
            if [".ttf", ".ttc", ".otf", ".otc"]
                .iter()
                .any(|ext| name.ends_with(ext))
            {
                found.0 += 1;
                found.1 |= [
                    "cjk",
                    "pingfang",
                    "sourcehan",
                    "wenquanyi",
                    "wqy-",
                    "notosanssc",
                    "hiragino",
                    "songti",
                ]
                .iter()
                .any(|hint| name.contains(hint));
            }
        }
    }
}

fn present(yes: bool) -> &'static str {
    if yes { "detected" } else { "not detected" }
}

pub(super) fn doctor() -> String {
    let set = |key| env::var_os(key).is_some_and(|s| !s.is_empty());
    let graphics = match (
        cfg!(target_os = "macos"),
        set("WAYLAND_DISPLAY"),
        set("DISPLAY"),
    ) {
        (true, _, _) => "macOS",
        (_, true, true) => "Wayland and X11",
        (_, true, _) => "Wayland",
        (_, _, true) => "X11",
        _ => "no display detected",
    };
    let socket = env::var_os("SSH_AUTH_SOCK")
        .is_some_and(|p| fs::metadata(p).is_ok_and(|meta| meta.file_type().is_socket()));
    let mut dirs = if cfg!(target_os = "macos") {
        vec![
            PathBuf::from("/Library/Fonts"),
            PathBuf::from("/System/Library/Fonts"),
        ]
    } else {
        vec![
            PathBuf::from("/usr/share/fonts"),
            PathBuf::from("/usr/local/share/fonts"),
        ]
    };
    if let Some(home) = env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        if cfg!(target_os = "macos") {
            dirs.push(home.join("Library/Fonts"));
        } else {
            dirs.push(home.join(".fonts"));
            let data = env::var_os("XDG_DATA_HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| home.join(".local/share"));
            dirs.push(data.join("fonts"));
        }
    }
    let mut fonts = (0, false);
    let mut budget = 10_000;
    for dir in dirs {
        font_files(&dir, 4, &mut fonts, &mut budget);
    }
    let rclone = crate::drive::rclone_binary();
    format!(
        "{}\ngraphics (environment only) · {graphics}\nfonts (file survey) · {}{} · CJK filename hint {} · fc-list {}\nssh {} · SSH agent socket {} · optional rclone {}\nNo vault opened. No connection or key test performed.",
        version(),
        fonts.0,
        if budget == 0 { "+" } else { "" },
        present(fonts.1),
        present(on_path("fc-list")),
        present(if cfg!(target_os = "macos") {
            executable(Path::new("/usr/bin/ssh"))
        } else {
            on_path("ssh")
        }),
        present(socket),
        present(executable(&rclone))
    )
}
