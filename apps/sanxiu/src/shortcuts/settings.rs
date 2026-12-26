//! Portable overrides only. A Mac does not inherit Linux-specific system
//! conflicts, and a new release can add commands absent from an older file.
use super::Cmd;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    path::Path,
};
use sanxiu_core::KeybindingRegistry;

const LIMIT: u64 = 64 * 1024;

#[derive(Serialize, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
struct File {
    version: u32,
    overrides: BTreeMap<String, String>,
}

pub(super) fn valid_chord(chord: &str, mac: bool) -> bool {
    if chord.is_empty() {
        return true;
    }
    let Some(s) = chord.strip_prefix("Ctrl+") else {
        return false;
    };
    let s = s.strip_prefix("Alt+").unwrap_or(s);
    let key = s.strip_prefix("Shift+").unwrap_or(s);
    if key != "Backspace"
        && !(key.len() == 1
            && key
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || ",./[]".contains(c)))
    {
        return false;
    }
    // Protect native clipboard / text controls and OS bindings outside the
    // workspace dispatcher. Super combinations never reach this parser.
    if matches!(
        chord,
        "Ctrl+A" | "Ctrl+C" | "Ctrl+X" | "Ctrl+V" | "Ctrl+Shift+V" | "Ctrl+Q"
    ) {
        return false;
    }
    !mac || !matches!(
        chord,
        "Ctrl+H"
            | "Ctrl+M"
            | "Ctrl+Backspace"
            | "Ctrl+Alt+H"
            | "Ctrl+Shift+3"
            | "Ctrl+Shift+4"
            | "Ctrl+Shift+5"
            | "Ctrl+Shift+6"
    )
}

pub(super) fn check(map: &KeybindingRegistry, mac: bool) -> Result<(), String> {
    if map.bindings.len() != Cmd::ALL.len()
        || Cmd::ALL.iter().any(|cmd| !valid_chord(map.key(*cmd), mac))
    {
        return Err("Unsupported or reserved system key · 快捷键无效或被系统保留".into());
    }
    if let Some(conflict) = map.detect_conflicts().first() {
        let labels = Cmd::ALL
            .iter()
            .filter(|cmd| conflict.actions.iter().any(|id| id == cmd.id()))
            .map(|cmd| format!("{} / {}", cmd.label(false), cmd.label(true)))
            .collect::<Vec<_>>();
        return Err(format!("Conflict · 快捷键冲突 · {}", labels.join(" · ")));
    }
    Ok(())
}

pub(super) fn read(path: &Path, mac: bool) -> Result<KeybindingRegistry, String> {
    let meta = path.symlink_metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() > LIMIT {
        return Err("Select a small JSON file · 请选择小于 64 KiB 的 JSON 文件".into());
    }
    let mut data = Vec::new();
    fs::File::open(path)
        .and_then(|f| f.take(LIMIT + 1).read_to_end(&mut data))
        .map_err(|e| e.to_string())?;
    let bad = "Unsupported shortcut file · 无法识别快捷键文件";
    let settings: File = serde_json::from_slice(&data).map_err(|_| bad)?;
    if settings.version != 1 || data.len() as u64 > LIMIT {
        return Err(bad.into());
    }
    let mut map = KeybindingRegistry::for_platform(mac);
    // The palette was added after custom bindings shipped. Keep a user's
    // existing assignment and leave the new command in the More menu.
    if !settings.overrides.contains_key(Cmd::Palette.id())
        && settings
            .overrides
            .values()
            .any(|v| v == Cmd::Palette.default_key(mac))
    {
        map.rebind(Cmd::Palette.id(), "");
    }
    for (id, chord) in settings.overrides {
        *map.bindings.get_mut(&id).ok_or(bad)? = chord;
    }
    check(&map, mac)?;
    Ok(map)
}

pub(super) fn write(
    path: &Path,
    map: &KeybindingRegistry,
    mac: bool,
    export: bool,
) -> Result<(), String> {
    check(map, mac)?;
    let overrides = Cmd::ALL
        .iter()
        .filter(|cmd| map.key(**cmd) != cmd.default_key(mac))
        .map(|cmd| (cmd.id().into(), map.key(*cmd).into()))
        .collect();
    let payload = serde_json::to_vec_pretty(&File {
        version: 1,
        overrides,
    })
    .map_err(|e| e.to_string())?;
    let parent = path.parent().ok_or("No shortcut directory · 无配置目录")?;
    if !export {
        sanxiu_store::profile::create_private_dir(parent).map_err(|e| e.to_string())?;
    }
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
    file.write_all(&payload)
        .and_then(|_| file.as_file().sync_all())
        .map_err(|e| e.to_string())?;
    if export {
        file.persist_noclobber(path)
            .map_err(|e| e.error.to_string())?;
    } else {
        file.persist(path).map_err(|e| e.error.to_string())?;
    }
    fs::File::open(parent)
        .and_then(|dir| dir.sync_all())
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn files_only_move_overrides_and_never_replace_existing_exports() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("shortcuts.json");
        let mut keys = KeybindingRegistry::for_platform(false);
        keys.rebind(Cmd::Quick.id(), "Ctrl+J");
        write(&file, &keys, false, true).unwrap();
        assert_eq!(read(&file, false).unwrap(), keys);
        let other = read(&file, true).unwrap();
        assert_eq!(other.key(Cmd::Quick), "Ctrl+J");
        assert_eq!(other.key(Cmd::Replace), "Ctrl+Alt+F");
        assert!(write(&file, &other, true, true).is_err());
        assert_eq!(read(&file, false).unwrap(), keys);
        let original = fs::read(&file).unwrap();
        for bad in [
            "Ctrl+S",
            "Ctrl+C",
            "Super+N",
            "Shift+Ctrl+Q",
            "Ctrl+Ctrl+I",
            "Ctrl+😀",
        ] {
            keys.rebind(Cmd::Quick.id(), bad);
            assert!(write(&file, &keys, false, false).is_err());
            assert_eq!(fs::read(&file).unwrap(), original);
        }
        for bad in ["Ctrl+M", "Ctrl+H", "Ctrl+Shift+3", "Ctrl+Backspace"] {
            assert!(!valid_chord(bad, true));
        }
    }

    #[test]
    fn malformed_or_future_files_do_not_silently_reset_shortcuts() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("keys.json");
        for data in [
            r#"{"version":1,"overrides":{"bad":"Ctrl+J"}}"#,
            r#"{"version":1,"overrides":{"sheet.new":"Ctrl+S"}}"#,
            r#"{"version":2,"overrides":{}}"#,
            r#"{"version":1,"overrides":{},"secret":"x"}"#,
            "not json",
        ] {
            fs::write(&path, data).unwrap();
            assert!(read(&path, false).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), data);
        }
        fs::write(&path, vec![b' '; LIMIT as usize + 1]).unwrap();
        assert!(read(&path, false).is_err());
    }
}
