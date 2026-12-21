//! Google Drive transport. Each sync job owns a Drive and, on first use, a
//! process lock protecting this installation's OAuth token from account changes.
//! Do not use rclone's default config, pass secrets in argv, or forward its logs.
mod errors;
pub(crate) mod transport;

pub(crate) use errors::retryable;
use errors::{AUTH_ERROR, TRANSFER_ERROR};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::cell::{OnceCell, Ref, RefCell};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tempfile::NamedTempFile;
use transport::{BAD_OBJECT, Diagnostics, check_name, object_digest, valid_name};
use writer_store::drive::MAX_BUNDLE_BYTES;

const ROOT: &str = "sanxiu:";
const FOLDER: &str = "sanxiu:Sanxiu";
const LIST_LIMIT: u64 = 16 << 20;
const CONFIG_LIMIT: u64 = 128 << 10;
const CANCELLED: &str = "Operation cancelled · 操作已取消";
type FileIndex = BTreeMap<String, FileInfo>;

struct FileInfo {
    size: Option<u64>,
    sha256: Option<String>,
}

pub(super) fn config_dir() -> Result<PathBuf, String> {
    writer_store::profile::Profile::current()
        .config_dir()
        .map(|root| root.join("google-drive"))
        .ok_or_else(|| "No local config directory · 找不到本机配置目录".into())
}

pub(super) struct Drive {
    cancel: Arc<AtomicBool>,
    config: PathBuf,
    binary: PathBuf,
    lock: OnceCell<File>,
    // One Drive lives for one exchange. Only immutable objects may reuse this
    // index. A list or a commit always goes back to the server.
    files: RefCell<Option<FileIndex>>,
}

impl Drop for Drive {
    fn drop(&mut self) {
        // A concurrently spawning process may still have a copy of the file
        // descriptor until exec. Release the lock when this exchange ends.
        if let Some(file) = self.lock.get() {
            let _ = file.unlock();
        }
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Item {
    name: String,
    is_dir: bool,
    size: Option<i64>,
    hashes: Option<Hashes>,
}

#[derive(serde::Deserialize)]
struct Hashes {
    #[serde(alias = "SHA-256", alias = "SHA256", alias = "sha-256")]
    sha256: Option<String>,
}

fn local(e: impl std::fmt::Display) -> String {
    format!("Drive local I/O · 本地读写失败 · {e}")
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

fn find_rclone(
    path: Option<&std::ffi::OsStr>,
    home: Option<&Path>,
    extras: &[&str],
) -> Option<PathBuf> {
    path.into_iter()
        .flat_map(std::env::split_paths)
        .chain(home.map(|dir| dir.join(".local/bin")))
        .chain(extras.iter().map(PathBuf::from))
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("rclone"))
        .find(|p| {
            p.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

pub(super) fn rclone_binary() -> PathBuf {
    // Finder does not source shell startup files. Do not run a shell or
    // change the ambient PATH just to find an optional Homebrew executable.
    let extras: &[&str] = if cfg!(target_os = "macos") {
        &["/opt/homebrew/bin", "/usr/local/bin"]
    } else {
        &[]
    };
    find_rclone(
        std::env::var_os("PATH").as_deref(),
        std::env::var_os("HOME").as_deref().map(Path::new),
        extras,
    )
    .unwrap_or_else(|| PathBuf::from("/usr/bin/rclone"))
}

impl Drive {
    pub(super) fn new(cancel: Arc<AtomicBool>) -> Result<Self, String> {
        Ok(Self {
            cancel,
            config: config_dir()?.join("rclone.conf"),
            binary: rclone_binary(),
            lock: OnceCell::new(),
            files: RefCell::default(),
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
        let has_client = match client.symlink_metadata() {
            Ok(_) => true,
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(_) => return Err(errors::CLIENT_FILE.into()),
        };
        if has_client {
            let raw = read_private(&client).map_err(|_| errors::CLIENT_FILE)?;
            let data: Value = serde_json::from_str(&raw).map_err(|_| errors::CLIENT_FILE)?;
            if !data["installed"].is_object() {
                return Err(errors::DESKTOP_CLIENT.into());
            }
            for key in ["client_id", "client_secret"] {
                let value = data["installed"][key]
                    .as_str()
                    .filter(|v| {
                        !v.is_empty()
                            && v.bytes()
                                .all(|c| c.is_ascii_alphanumeric() || b"-._".contains(&c))
                    })
                    .ok_or(errors::CLIENT_FILE)?;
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
        )
        .map_err(|err| {
            if !has_client && (err == AUTH_ERROR || err == errors::CLIENT_REJECTED) {
                errors::NO_CLIENT.to_owned()
            } else {
                err
            }
        })?;
        if !authorized(&profile) {
            return Err(errors::MISSING_TOKEN.into());
        }
        File::open(&profile)
            .and_then(|f| f.sync_all())
            .map_err(local)?;
        if self.cancel.load(Ordering::Acquire) {
            return Err(CANCELLED.into());
        }
        fs::rename(profile, &self.config).map_err(local)?;
        self.files.take();
        File::open(dir).and_then(|f| f.sync_all()).map_err(local)
    }

    /// Forget this device. Neither cloud files nor other devices are affected.
    pub(super) fn disconnect(&self) -> Result<(), String> {
        self.lock()?;
        self.files.take();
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
        let mut args = vec![
            "lsjson",
            remote,
            "--max-depth",
            "1",
            "--no-modtime",
            "--no-mimetype",
        ];
        if remote == FOLDER {
            // Modern Drive backends already receive the digest in the file
            // listing. Older rclone versions can expose only MD5.
            args.extend(["--hash", "--hash-type", "SHA-256"]);
        }
        if let Err(err) = self.run(&self.config, &args, Some((&output, LIST_LIMIT))) {
            if remote != FOLDER || err != errors::HASH_UNSUPPORTED {
                return Err(err);
            }
            args.truncate(args.len() - 2);
            output.set_len(0).map_err(local)?;
            output.rewind().map_err(local)?;
            self.run(&self.config, &args, Some((&output, LIST_LIMIT)))?;
        }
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

    fn refresh(&self, create: bool) -> Result<(), String> {
        self.files.take();
        if !self.has_folder()? {
            if !create {
                return Ok(());
            }
            self.run(&self.config, &["mkdir", FOLDER], None)?;
            if !self.has_folder()? {
                return Err(TRANSFER_ERROR.into());
            }
        }
        let mut files = FileIndex::new();
        for item in self.entries(FOLDER)? {
            if !valid_name(&item.name) {
                continue;
            }
            let info = FileInfo {
                size: item.size.and_then(|n| u64::try_from(n).ok()),
                sha256: item.hashes.and_then(|h| h.sha256).filter(|s| !s.is_empty()),
            };
            if item.is_dir || files.insert(item.name, info).is_some() {
                return Err("Ambiguous Drive file · 云端存在重名文件或同名目录".into());
            }
        }
        self.files.replace(Some(files));
        Ok(())
    }

    fn files_for(&self, name: &str, create: bool) -> Result<Ref<'_, FileIndex>, String> {
        if !name.ends_with(".object") || self.files.borrow().is_none() {
            self.refresh(create)?;
        }
        Ref::filter_map(self.files.borrow(), Option::as_ref)
            .map_err(|_| "Missing Drive folder · 找不到云端目录".into())
    }

    pub(super) fn list(&self) -> Result<Vec<String>, String> {
        self.refresh(false)?;
        Ok(self
            .files
            .borrow()
            .iter()
            .flat_map(|files| files.keys().cloned())
            .collect())
    }

    /// Publication calls this immediately after the final pre-commit list.
    /// Require a positive, exact length and a digest. With an older backend,
    /// read back only the objects for which Drive did not supply SHA-256.
    pub(crate) fn verify_objects(&self, expected: &BTreeMap<String, u64>) -> Result<(), String> {
        if expected.is_empty() {
            return Ok(());
        }
        self.lock()?;
        if self.files.borrow().is_none() {
            self.refresh(false)?;
        }
        let index = self.files.borrow();
        let files = index.as_ref().ok_or(BAD_OBJECT)?;
        for (name, &size) in expected {
            if self.cancel.load(Ordering::Acquire) {
                return Err(CANCELLED.into());
            }
            let hash = object_digest(name, size)?;
            let file = files.get(name).ok_or(BAD_OBJECT)?;
            if file.size != Some(size) {
                return Err(BAD_OBJECT.into());
            }
            if let Some(sha) = &file.sha256 {
                if !sha.eq_ignore_ascii_case(hash) {
                    return Err(BAD_OBJECT.into());
                }
            } else {
                self.verify_readback(name, size, hash)?;
            }
        }
        Ok(())
    }

    fn verify_readback(&self, name: &str, size: u64, hash: &str) -> Result<(), String> {
        let mut tmp = tempfile::tempfile().map_err(local)?;
        self.read_remote(name, &tmp, size, Some(size))?;
        tmp.rewind().map_err(local)?;
        let mut digest = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        loop {
            if self.cancel.load(Ordering::Acquire) {
                return Err(CANCELLED.into());
            }
            let n = tmp.read(&mut buf).map_err(local)?;
            if n == 0 {
                break;
            }
            digest.update(&buf[..n]);
        }
        if format!("{:x}", digest.finalize()) != hash {
            return Err(BAD_OBJECT.into());
        }
        Ok(())
    }

    pub(super) fn upload(&self, source: &Path, name: &str) -> Result<(), String> {
        check_name(name)?;
        let meta = source.symlink_metadata().map_err(local)?;
        if !meta.is_file() || !(1..=MAX_BUNDLE_BYTES).contains(&meta.len()) {
            return Err("Invalid or oversized snapshot · 快照无效或过大".into());
        }
        let absolute = source.canonicalize().map_err(local)?;
        let path = absolute
            .to_str()
            .ok_or("Invalid snapshot path · 快照路径无效")?;
        if self.files_for(name, true)?.contains_key(name) {
            return Err("Remote file already exists · 云端已存在同名文件，请重新同步".into());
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
        )?;
        if let Some(files) = self.files.borrow_mut().as_mut() {
            files.insert(
                name.into(),
                FileInfo {
                    size: Some(meta.len()),
                    sha256: None,
                },
            );
        }
        Ok(())
    }

    pub(super) fn download(&self, name: &str, dest: &Path, max_bytes: u64) -> Result<(), String> {
        check_name(name)?;
        let limit = max_bytes.min(MAX_BUNDLE_BYTES);
        if limit == 0 || dest.try_exists().map_err(local)? {
            return Err(
                "Invalid download destination or limit · 下载目标已存在或大小限制无效".into(),
            );
        }
        let expected = self
            .files_for(name, false)?
            .get(name)
            .ok_or("Missing Drive file · 找不到云端文件")?
            .size;
        if expected.is_some_and(|n| n > limit) {
            return Err("Snapshot too large · 快照过大".into());
        }
        let mut output =
            NamedTempFile::new_in(dest.parent().unwrap_or(Path::new("."))).map_err(local)?;
        self.read_remote(name, output.as_file(), limit, expected)?;
        output
            .flush()
            .and_then(|_| output.as_file().sync_all())
            .map_err(local)?;
        if self.cancel.load(Ordering::Acquire) {
            return Err(CANCELLED.into());
        }
        output.persist_noclobber(dest).map_err(|e| local(e.error))?;
        Ok(())
    }

    fn read_remote(
        &self,
        name: &str,
        output: &File,
        limit: u64,
        expected: Option<u64>,
    ) -> Result<(), String> {
        // Request one extra byte to detect growth since the listing. The
        // child and the final file must stay within the original budget.
        self.run(
            &self.config,
            &[
                "cat",
                &format!("{FOLDER}/{name}"),
                "--count",
                &(limit + 1).to_string(),
            ],
            Some((output, limit)),
        )?;
        let actual = output.metadata().map_err(local)?.len();
        if actual == 0 || expected.is_some_and(|n| n != actual) {
            return Err("Incomplete download · 云端快照下载不完整".into());
        }
        Ok(())
    }

    // Only fixed messages may reach the GUI. rclone can print OAuth URLs,
    // raw configuration and private file names, even during a normal login.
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
        let (mut diagnostics, stderr) = Diagnostics::pair().map_err(local)?;
        cmd.arg("--config")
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
            .stderr(stderr);
        let mut child = transport::spawn(&mut cmd).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => errors::MISSING_RCLONE,
            io::ErrorKind::PermissionDenied => errors::RCLONE_PERMISSIONS,
            _ => errors::START_RCLONE,
        })?;
        let auth = args.first() == Some(&"config");
        let deadline = Instant::now() + Duration::from_secs(if auth { 300 } else { 1800 });
        let reason = loop {
            if self.cancel.load(Ordering::Relaxed) {
                break CANCELLED;
            }
            // Check the file after try_wait so the last chunk is counted too.
            let Ok(status) = child.try_wait() else {
                break TRANSFER_ERROR;
            };
            diagnostics.poll();
            if let Some((file, limit)) = output
                && !file.metadata().is_ok_and(|m| m.len() <= limit)
            {
                break "Drive download exceeds the limit · 下载内容超过大小限制";
            }
            if let Some(status) = status {
                if status.success() {
                    return Ok(());
                }
                return Err(errors::classify(&diagnostics, auth).into());
            }
            // When opening the browser fails rclone keeps waiting for a code
            // at a sensitive URL which we deliberately do not display.
            if auth && diagnostics.contains("failed to open browser automatically") {
                break errors::BROWSER;
            }
            if Instant::now() > deadline {
                break if auth {
                    errors::AUTH_TIMEOUT
                } else {
                    errors::REQUEST_TIMEOUT
                };
            }
            std::thread::sleep(Duration::from_millis(45));
        };
        let _ = child.kill();
        let _ = child.wait();
        Err(reason.into())
    }
}

#[cfg(test)]
pub(crate) mod tests;
