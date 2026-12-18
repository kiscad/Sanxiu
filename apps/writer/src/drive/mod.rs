//! Google Drive transport. Each manual job owns a Drive and, on first use, a
//! process lock protecting this installation's OAuth token from account changes.
//! Do not use rclone's default config, pass secrets in argv, or forward its logs.
use serde_json::Value;
use std::cell::OnceCell;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tempfile::NamedTempFile;
use writer_store::drive::MAX_BUNDLE_BYTES;

const ROOT: &str = "sanxiu:";
const FOLDER: &str = "sanxiu:Sanxiu";
const LIST_LIMIT: u64 = 16 << 20;
const CONFIG_LIMIT: u64 = 128 << 10;
const AUTH_ERROR: &str = "Authorization failed. Check the browser and client_secret.json (Desktop OAuth). · 授权失败，请检查浏览器与桌面 OAuth 客户端文件 client_secret.json。";
const TRANSFER_ERROR: &str = "Drive request failed. Check the network, storage and authorization. · Google Drive 请求失败，请检查网络、空间和授权。";
const CANCELLED: &str = "Operation cancelled · 操作已取消";

pub(super) fn config_dir() -> Result<PathBuf, String> {
    let path = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|p| p.join(".config"))
        })
        .ok_or("No local config directory · 找不到本机配置目录")?;
    Ok(path.join("ulysses-rust/google-drive"))
}

pub(super) struct Drive {
    cancel: Arc<AtomicBool>,
    config: PathBuf,
    binary: PathBuf,
    lock: OnceCell<File>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Item {
    name: String,
    is_dir: bool,
    size: Option<i64>,
}

fn local(e: impl std::fmt::Display) -> String {
    format!("Drive local I/O · 本地读写失败 · {e}")
}

fn valid_name(name: &str) -> bool {
    name.strip_suffix(".bundle").is_some_and(|stem| {
        (1..=240).contains(&stem.len())
            && stem.split('-').all(|part| {
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
            })
    })
}

fn check_name(name: &str) -> Result<(), String> {
    if valid_name(name) {
        Ok(())
    } else {
        Err("Invalid snapshot name · 无效的快照名称".into())
    }
}

// Only private regular files are accepted. Never follow a symlink to a user's
// normal rclone.conf or change the permissions on its target.
fn read_private(path: &Path) -> Result<String, String> {
    let meta = path.symlink_metadata().map_err(local)?;
    if !meta.is_file() || meta.len() > CONFIG_LIMIT {
        return Err("Invalid Drive config · 无效的 Drive 配置".into());
    }
    if meta.permissions().mode() & 0o077 != 0 {
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(local)?;
    }
    fs::read_to_string(path).map_err(local)
}

fn authorized(path: &Path) -> bool {
    let Ok(text) = read_private(path) else {
        return false;
    };
    let mut section = false;
    let (mut drive, mut scope, mut refresh) = (false, false, false);
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            section = line == "[sanxiu]";
        } else if section && let Some((name, value)) = line.split_once('=') {
            match name.trim() {
                "type" => drive = value.trim() == "drive",
                "scope" => scope = value.trim() == "drive.file",
                "token" => {
                    refresh = serde_json::from_str::<Value>(value).is_ok_and(|json| {
                        json["refresh_token"]
                            .as_str()
                            .is_some_and(|token| !token.is_empty())
                    })
                }
                _ => {}
            }
        }
    }
    drive && scope && refresh
}

impl Drive {
    pub(super) fn new(cancel: Arc<AtomicBool>) -> Result<Self, String> {
        let binary = std::env::var_os("PATH")
            .and_then(|v| {
                std::env::split_paths(&v)
                    .filter(|dir| dir.is_absolute())
                    .map(|dir| dir.join("rclone"))
                    .find(|p| p.is_file())
            })
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .filter(|p| p.is_absolute())
                    .map(|p| p.join(".local/bin/rclone"))
            })
            .unwrap_or_else(|| PathBuf::from("/usr/bin/rclone"));
        Ok(Self {
            cancel,
            config: config_dir()?.join("rclone.conf"),
            binary,
            lock: OnceCell::new(),
        })
    }

    pub(super) fn connected(&self) -> bool {
        self.config.parent().is_some_and(|dir| {
            dir.symlink_metadata().is_ok_and(|m| m.is_dir()) && authorized(&self.config)
        })
    }

    fn lock(&self) -> Result<(), String> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        if self.lock.get().is_some() {
            return Ok(());
        }
        let dir = self.config.parent().unwrap();
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(local)?;
        if !dir.symlink_metadata().map_err(local)?.is_dir() {
            return Err("Invalid Drive config directory · Drive 配置目录无效".into());
        }
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(local)?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(dir.join(".sync.lock"))
            .map_err(local)?;
        file.try_lock()
            .map_err(|_| "Drive is busy · 另一个任务正在使用 Google Drive")?;
        self.lock.set(file).expect("first lock");
        Ok(())
    }

    /// A dedicated, temporary rclone profile keeps a failed or cancelled login
    /// from replacing a valid session. rclone config update takes the browser
    /// path directly, unlike config reconnect, which needs interactive stdin.
    pub(super) fn connect(&self) -> Result<(), String> {
        self.lock()?;
        let dir = self.config.parent().unwrap();
        let stage = tempfile::tempdir_in(dir).map_err(local)?;
        let profile = stage.path().join("rclone.conf");
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&profile)
            .map_err(local)?;
        writeln!(file, "[sanxiu]\ntype = drive\nscope = drive.file").map_err(local)?;
        let client = dir.join("client_secret.json");
        if client.try_exists().map_err(local)? {
            let raw = read_private(&client)?;
            let data: Value = serde_json::from_str(&raw).map_err(|_| AUTH_ERROR)?;
            for key in ["client_id", "client_secret"] {
                let value = data["installed"][key]
                    .as_str()
                    .filter(|v| {
                        !v.is_empty()
                            && v.bytes()
                                .all(|c| c.is_ascii_alphanumeric() || b"-._".contains(&c))
                    })
                    .ok_or(AUTH_ERROR)?;
                writeln!(file, "{key} = {value}").map_err(local)?;
            }
        }
        drop(file);
        self.run(
            &profile,
            &[
                "config",
                "update",
                "sanxiu",
                "config_is_local=true",
                "config_team_drive=false",
                "--no-output",
            ],
            None,
        )?;
        if !authorized(&profile) {
            return Err(AUTH_ERROR.into());
        }
        File::open(&profile)
            .and_then(|f| f.sync_all())
            .map_err(local)?;
        fs::rename(profile, &self.config).map_err(local)?;
        File::open(dir).and_then(|f| f.sync_all()).map_err(local)
    }

    /// Forget this device. Neither cloud files nor other devices are affected.
    pub(super) fn disconnect(&self) -> Result<(), String> {
        self.lock()?;
        match fs::remove_file(&self.config) {
            Ok(()) => File::open(self.config.parent().unwrap())
                .and_then(|f| f.sync_all())
                .map_err(local),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(local(e)),
        }
    }

    fn entries(&self, remote: &str) -> Result<Vec<Item>, String> {
        let mut output = tempfile::tempfile().map_err(local)?;
        self.run(
            &self.config,
            &[
                "lsjson",
                remote,
                "--max-depth",
                "1",
                "--no-modtime",
                "--no-mimetype",
            ],
            Some((&output, LIST_LIMIT)),
        )?;
        use std::io::Seek;
        output.rewind().map_err(local)?;
        serde_json::from_reader(io::BufReader::new(output.take(LIST_LIMIT)))
            .map_err(|_| "Invalid Drive listing · Google Drive 返回的列表无效".into())
    }

    fn has_folder(&self) -> Result<bool, String> {
        self.lock()?;
        if !self.connected() {
            return Err("Connect Google Drive first · 请先连接 Google Drive".into());
        }
        let items = self.entries(ROOT)?;
        let mut matches = items.iter().filter(|item| item.name == "Sanxiu");
        match (matches.next(), matches.next()) {
            (None, _) => Ok(false),
            (Some(item), None) if item.is_dir => Ok(true),
            _ => Err("Ambiguous Sanxiu folder · Google Drive 中的 Sanxiu 目录重名或不可用".into()),
        }
    }

    fn snapshots(&self) -> Result<Vec<Item>, String> {
        let mut items = self.entries(FOLDER)?;
        items.retain(|entry| valid_name(&entry.name));
        items.sort_by(|a, b| a.name.cmp(&b.name));
        if items.iter().any(|i| i.is_dir) || items.windows(2).any(|ab| ab[0].name == ab[1].name) {
            return Err("Duplicate snapshot names in Drive · 云端存在重名快照".into());
        }
        Ok(items)
    }

    pub(super) fn list(&self) -> Result<Vec<String>, String> {
        if !self.has_folder()? {
            return Ok(Vec::new());
        }
        Ok(self.snapshots()?.into_iter().map(|i| i.name).collect())
    }

    pub(super) fn upload(&self, source: &Path, name: &str) -> Result<(), String> {
        check_name(name)?;
        let meta = source.symlink_metadata().map_err(local)?;
        if !meta.is_file() || meta.len() > MAX_BUNDLE_BYTES {
            return Err("Invalid or oversized snapshot · 快照无效或过大".into());
        }
        let absolute = source.canonicalize().map_err(local)?;
        let path = absolute
            .to_str()
            .ok_or("Invalid snapshot path · 快照路径无效")?;
        if !self.has_folder()? {
            self.run(&self.config, &["mkdir", FOLDER], None)?;
            if !self.has_folder()? {
                return Err(TRANSFER_ERROR.into());
            }
        }
        if self.snapshots()?.iter().any(|i| i.name == name) {
            return Err("Snapshot already exists · 云端已存在此快照".into());
        }
        self.run(
            &self.config,
            &[
                "copyto",
                path,
                &format!("{FOLDER}/{name}"),
                "--immutable",
                "--checksum",
            ],
            None,
        )
    }

    pub(super) fn download(&self, name: &str, dest: &Path, max_bytes: u64) -> Result<(), String> {
        check_name(name)?;
        let limit = max_bytes.min(MAX_BUNDLE_BYTES);
        if limit == 0 || dest.try_exists().map_err(local)? {
            return Err(
                "Invalid download destination or limit · 下载目标已存在或大小限制无效".into(),
            );
        }
        if !self.has_folder()? {
            return Err("Missing Drive folder · 找不到云端目录".into());
        }
        let item = self
            .snapshots()?
            .into_iter()
            .find(|i| i.name == name)
            .ok_or("Missing Drive snapshot · 找不到云端快照")?;
        let expected = item.size.and_then(|n| u64::try_from(n).ok());
        if expected.is_some_and(|n| n > limit) {
            return Err("Snapshot too large · 快照过大".into());
        }
        let mut output =
            NamedTempFile::new_in(dest.parent().unwrap_or(Path::new("."))).map_err(local)?;
        self.run(
            &self.config,
            &[
                "cat",
                &format!("{FOLDER}/{name}"),
                "--count",
                &(limit + 1).to_string(),
            ],
            Some((output.as_file(), limit)),
        )?;
        let actual = output.as_file().metadata().map_err(local)?.len();
        if actual == 0 || expected.is_some_and(|n| n != actual) {
            return Err("Incomplete download · 云端快照下载不完整".into());
        }
        output
            .flush()
            .and_then(|_| output.as_file().sync_all())
            .map_err(local)?;
        output.persist_noclobber(dest).map_err(|e| local(e.error))?;
        Ok(())
    }

    // Direct stdout to a bounded scratch file instead of a pipe that might
    // deadlock while the GUI is polling for cancellation. Discard stderr:
    // rclone can print OAuth URLs, raw configuration, or private file names.
    fn run(
        &self,
        profile: &Path,
        args: &[&str],
        output: Option<(&File, u64)>,
    ) -> Result<(), String> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        let mut cmd = Command::new(&self.binary);
        for (key, _) in std::env::vars_os() {
            if key.as_encoded_bytes().starts_with(b"RCLONE_") {
                cmd.env_remove(key);
            }
        }
        let stdout = match output {
            Some((file, _)) => Stdio::from(file.try_clone().map_err(local)?),
            None => Stdio::null(),
        };
        let mut child = cmd
            .arg("--config")
            .arg(profile)
            .args(args)
            .args([
                "--ask-password=false",
                "--retries=1",
                "--low-level-retries=2",
                "--contimeout=10s",
                "--timeout=90s",
                "--drive-skip-shortcuts",
                "--drive-skip-gdocs",
            ])
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "Install rclone in PATH or ~/.local/bin · 请安装 rclone 并放入 PATH 或 ~/.local/bin")?;
        let auth = args.first() == Some(&"config");
        let deadline = Instant::now() + Duration::from_secs(if auth { 300 } else { 1800 });
        let reason = loop {
            if self.cancel.load(Ordering::Relaxed) {
                break CANCELLED;
            }
            if Instant::now() > deadline {
                break "Drive request timed out · Google Drive 请求超时";
            }
            // Check the file after try_wait so the last chunk is counted too.
            let Ok(status) = child.try_wait() else {
                break TRANSFER_ERROR;
            };
            if let Some((file, limit)) = output
                && !file.metadata().is_ok_and(|m| m.len() <= limit)
            {
                break "Drive download exceeds the limit · 下载内容超过大小限制";
            }
            if let Some(status) = status {
                if status.success() {
                    return Ok(());
                }
                return Err(if auth { AUTH_ERROR } else { TRANSFER_ERROR }.into());
            }
            std::thread::sleep(Duration::from_millis(45));
        };
        let _ = child.kill();
        let _ = child.wait();
        Err(reason.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake(root: &Path) -> Drive {
        let binary = root.join("rclone");
        if !binary.exists() {
            fs::write(
                &binary,
                r#"#!/bin/sh
set -eu
test "$1" = --config
profile=$2
cd "$(dirname "$0")"
shift 2
case " $* " in *--non-interactive*|*dummy-secret*) exit 9;; esac
case "$1" in
config)
    grep -q '^scope = drive.file' "$profile"
    grep -q '^client_secret = dummy-secret$' "$profile"
    printf 'token = {"refresh_token":"abc"}\n' >> "$profile"
    ;;
lsjson)
    if test -f fail; then
        printf 'dummy-secret' >&2
        exit 9
    fi
    if test "$2" = "sanxiu:"; then
        if test -d Sanxiu; then echo '[{"Name":"Sanxiu","IsDir":true}]'; else echo '[]'; fi
    elif test -f duplicate; then
        echo '[{"Name":"ab.bundle","IsDir":false},{"Name":"ab.bundle","IsDir":false}]'
    elif test -f Sanxiu/ab.bundle; then
        echo '[{"Name":"ab.bundle","IsDir":false,"Size":6}]'
    else echo '[]'; fi
    ;;
mkdir) mkdir Sanxiu;;
copyto)
    test "$3" = sanxiu:Sanxiu/ab.bundle
    test "$4" = --immutable
    cp "$2" Sanxiu/ab.bundle;;
cat)
    test "$3" = --count
    if test -f overflow; then printf 'oversize'; else head -c "$4" Sanxiu/ab.bundle; fi;;
*) exit 8;;
esac
"#,
            )
            .unwrap();
            fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
        }
        Drive {
            config: root.join("private/rclone.conf"),
            binary,
            lock: OnceCell::new(),
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }

    #[test]
    fn names_are_flat_lowercase_hex_and_bounded() {
        assert!(valid_name("a1-27-eff.bundle"));
        assert!(valid_name(&format!("{}.bundle", "a".repeat(240))));
        assert!(!valid_name(&format!("{}.bundle", "a".repeat(241))));
        for bad in [
            "../a.bundle",
            "a--b.bundle",
            "A.bundle",
            "-a.bundle",
            ".bundle",
            "a.bundle.tmp",
        ] {
            assert!(!valid_name(bad));
        }
    }

    #[test]
    fn persistent_login_immutable_bundles_and_local_disconnect() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir(root.join("private")).unwrap();
        fs::write(root.join("private/client_secret.json"), r#"{"installed":{"client_id":"id.apps.googleusercontent.com","client_secret":"dummy-secret"}}"#).unwrap();
        let a = fake(root);
        assert!(!a.connected());
        a.connect().unwrap();
        assert!(a.connected());
        assert_eq!(
            root.join("private")
                .metadata()
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            a.config.metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
        let b = fake(root);
        assert!(b.connected());
        assert!(b.disconnect().is_err());
        drop(a);
        assert!(b.list().unwrap().is_empty());
        let input = root.join("input");
        let output = root.join("result");
        fs::write(&input, b"sample").unwrap();
        b.upload(&input, "ab.bundle").unwrap();
        assert_eq!(b.list().unwrap(), ["ab.bundle"]);
        assert!(b.upload(&input, "ab.bundle").is_err());
        assert!(b.download("ab.bundle", &output, 5).is_err());
        assert!(!output.exists());
        b.download("ab.bundle", &output, 6).unwrap();
        assert_eq!(fs::read(&output).unwrap(), b"sample");
        assert!(b.download("ab.bundle", &output, 6).is_err());
        fs::write(root.join("overflow"), "").unwrap();
        let oversized = root.join("oversized");
        assert!(b.download("ab.bundle", &oversized, 6).is_err());
        assert!(!oversized.exists());
        fs::write(root.join("duplicate"), "").unwrap();
        assert!(b.list().is_err());
        fs::write(root.join("fail"), "").unwrap();
        assert_eq!(b.list().unwrap_err(), TRANSFER_ERROR);
        b.disconnect().unwrap();
        assert!(!b.connected());
        assert!(root.join("Sanxiu/ab.bundle").is_file());
    }

    #[test]
    fn cancellation_and_invalid_credentials_never_publish_a_session() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let drive = fake(root);
        fs::create_dir(root.join("private")).unwrap();
        fs::write(
            root.join("private/client_secret.json"),
            r#"{"installed":{"client_id":"id","client_secret":"bad\nvalue"}}"#,
        )
        .unwrap();
        assert_eq!(drive.connect().unwrap_err(), AUTH_ERROR);
        assert!(!drive.config.exists());
        drive.cancel.store(true, Ordering::Relaxed);
        assert_eq!(drive.connect().unwrap_err(), CANCELLED);
    }
}
