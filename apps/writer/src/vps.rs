//! Immutable snapshots on a Linux VPS. OpenSSH handles key selection, the
//! agent and jump hosts. No password or private key passes through Sanxiu.
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use writer_store::drive::MAX_BUNDLE_BYTES as MAX_BYTES;
const MAX_LIST: u64 = 16 * 1024 * 1024;
const LIST_TIMEOUT: Duration = Duration::from_secs(25);
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const CANCELLED: &str = "SSH sync cancelled · 已取消 SSH 同步";
const TIMED_OUT: &str = "SSH timed out · SSH 同步超时";
const UNAVAILABLE: &str = "SSH failed. Check host key, SSH agent and permissions · SSH 失败，请检查主机密钥、SSH 代理及权限";

pub(super) fn retryable(message: &str) -> bool {
    matches!(message, TIMED_OUT | UNAVAILABLE)
}

pub(crate) struct Vps {
    binary: PathBuf,
    host: String,
    path: String,
    cancel: Arc<AtomicBool>,
}

impl Vps {
    /// An SSH config alias supports non-standard ports, IPv6 and custom keys.
    /// Neither the host nor the directory can contain shell syntax.
    pub(crate) fn new(endpoint: &str, cancel: Arc<AtomicBool>) -> Result<Self, String> {
        let invalid = "Use ssh-alias:/absolute/path · 请填写 SSH 别名或 user@host 加 :/绝对目录";
        let (host, path) = endpoint.trim().split_once(':').ok_or(invalid)?;
        let path = path.trim_end_matches('/');
        if host.len() > 253
            || host.matches('@').count() > 1
            || !host.split('@').all(|s| {
                s.bytes()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_')
                    && safe_component(s)
            })
            || path.len() > 3500
            || !path.starts_with('/')
            || !path[1..].split('/').all(safe_component)
        {
            return Err(invalid.into());
        }
        Ok(Self {
            binary: "ssh".into(),
            host: host.into(),
            path: path.into(),
            cancel,
        })
    }

    /// Never create a directory while polling. NUL delimiters keep unrelated
    /// files (including names containing newlines) from fabricating a snapshot.
    pub(crate) fn list(&self) -> Result<Vec<String>, String> {
        let script = format!(
            r#"if [ ! -e {dir} ] && [ ! -L {dir} ]; then exit 0; fi
cd {dir} || exit 21
find . -maxdepth 1 -type f -name "*.bundle" -printf "%f\0""#,
            dir = self.path
        );
        let mut bytes = Vec::new();
        self.run(&script, Stdio::null(), &mut bytes, MAX_LIST, LIST_TIMEOUT)?;
        if !bytes.is_empty() && bytes.last() != Some(&0) {
            return Err("Invalid SSH file listing · 远端文件列表不完整".into());
        }
        let mut names: Vec<String> = bytes
            .split(|b| *b == 0)
            .filter_map(|s| std::str::from_utf8(s).ok())
            .filter(|name| valid_name(name))
            .map(str::to_owned)
            .collect();
        names.sort_unstable();
        Ok(names)
    }

    /// Stream the same opened file that was hashed. The remote shell keeps
    /// the temporary snapshot private until verification, then hard-links it
    /// in the same directory. Concurrent publishers cannot replace a name.
    pub(crate) fn upload(&self, source: &Path, name: &str) -> Result<(), String> {
        check_name(name)?;
        let mut input = File::open(source).map_err(local_error)?;
        let metadata = input.metadata().map_err(local_error)?;
        if !metadata.is_file() || !(1..=MAX_BYTES).contains(&metadata.len()) {
            return Err("Invalid snapshot size · 文库快照大小无效".into());
        }
        let mut hash = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        loop {
            self.check_cancel()?;
            let n = input.read(&mut buf).map_err(local_error)?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
        }
        input.rewind().map_err(local_error)?;
        let script = format!(
            r#"umask 077
mkdir -p -- {dir} && cd {dir} || exit 21
tmp=$(mktemp .sanxiu-XXXXXXXXXX) || exit 22
trap 'rm -f -- "$tmp"' EXIT
cat > "$tmp" || exit 22
actual=$(sha256sum < "$tmp") || exit 23
[ "${{actual%% *}}" = "{hash:x}" ] || exit 23
ln -T -- "$tmp" {name} || exit 24"#,
            dir = self.path,
            hash = hash.finalize()
        );
        self.run(&script, input.into(), &mut io::sink(), 0, TRANSFER_TIMEOUT)?;
        Ok(())
    }

    /// A remote size check avoids oversized transfers. Bound the reader
    /// independently even if the remote file grows or the server is faulty.
    pub(crate) fn download(&self, name: &str, dest: &Path, limit: u64) -> Result<(), String> {
        check_name(name)?;
        if !(1..=MAX_BYTES).contains(&limit) || dest.exists() {
            return Err("Invalid download destination or limit · 下载目标已存在或上限无效".into());
        }
        let parent = dest
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut file = tempfile::NamedTempFile::new_in(parent).map_err(local_error)?;
        let script = format!(
            r#"cd {dir} || exit 21
[ -f {name} ] && [ ! -L {name} ] || exit 25
n=$(wc -c < {name}) && [ "$n" -gt 0 ] && [ "$n" -le {limit} ] || exit 26
cat -- {name}"#,
            dir = self.path
        );
        let bytes = self.run(
            &script,
            Stdio::null(),
            file.as_file_mut(),
            limit,
            TRANSFER_TIMEOUT,
        )?;
        if bytes == 0 {
            return Err("Empty snapshot · 远端快照为空".into());
        }
        file.as_file().sync_all().map_err(local_error)?;
        self.check_cancel()?;
        file.persist_noclobber(dest)
            .map_err(|e| local_error(e.error))?;
        Ok(())
    }

    fn check_cancel(&self) -> Result<(), String> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        Ok(())
    }

    fn run(
        &self,
        script: &str,
        input: Stdio,
        output: &mut (impl Write + Send),
        limit: u64,
        timeout: Duration,
    ) -> Result<u64, String> {
        self.check_cancel()?;
        let mut child = Command::new(&self.binary)
            .args([
                "-T",
                "-a",
                "-x",
                "-oBatchMode=yes",
                "-oStrictHostKeyChecking=yes",
                "-oUpdateHostKeys=no",
                "-oPreferredAuthentications=publickey",
                "-oConnectTimeout=8",
                "-oServerAliveInterval=5",
                "-oServerAliveCountMax=2",
                "-oClearAllForwardings=yes",
                "-oPermitLocalCommand=no",
                "-oControlPath=none",
                "-oStdinNull=no",
                "-oForkAfterAuthentication=no",
                "--",
                &self.host,
            ])
            // The user's login shell sees only a single quoted sh script.
            .arg(format!("sh -c '{}'", script.replace('\'', "'\\''")))
            .stdin(input)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Cannot start OpenSSH · 无法启动 ssh · {e}"))?;
        let stdout = child.stdout.take().expect("piped SSH output");
        let started = Instant::now();
        thread::scope(|scope| {
            let reader = scope.spawn(move || copy_bounded(stdout, output, limit));
            let status = loop {
                if let Err(e) = self.check_cancel() {
                    break Err(e);
                }
                if started.elapsed() >= timeout {
                    break Err(TIMED_OUT.into());
                }
                match child.try_wait() {
                    Ok(Some(status)) => break Ok(status),
                    Ok(None) => thread::sleep(Duration::from_millis(40)),
                    Err(e) => break Err(local_error(e)),
                }
            };
            if status.is_err() {
                let _ = child.kill();
                let _ = child.wait();
            }
            let copied = reader
                .join()
                .map_err(|_| "SSH reader failed · 读取 SSH 数据失败")?;
            let status = status?;
            let bytes = copied.map_err(local_error)?;
            if !status.success() {
                return Err(match status.code() {
                    Some(21) => "Check VPS directory access · 请检查 VPS 目录权限",
                    Some(22) => "VPS write failed · 请检查 VPS 磁盘空间及写入权限",
                    Some(23) => "VPS SHA-256 verification failed · 远端快照校验失败",
                    Some(24) => {
                        "Snapshot exists or hard linking failed · 快照已存在或无法创建硬链接"
                    }
                    Some(25) => "Remote snapshot unavailable · 远端快照不可用",
                    Some(26) => "Invalid remote snapshot size · 远端快照大小无效",
                    _ => UNAVAILABLE,
                }
                .into());
            }
            Ok(bytes)
        })
    }
}

fn copy_bounded(mut input: impl Read, output: &mut impl Write, limit: u64) -> io::Result<u64> {
    let size = io::copy(&mut input.by_ref().take(limit), output)?;
    if input.read(&mut [0; 1])? != 0 {
        return Err(io::Error::other(
            "SSH response too large · SSH 返回的数据超出上限",
        ));
    }
    Ok(size)
}

fn local_error(e: io::Error) -> String {
    format!("SSH transfer failed · SSH 传输失败 · {e}")
}

fn safe_component(s: &str) -> bool {
    !matches!(s, "" | "." | "..")
        && s.len() <= 255
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

fn valid_name(name: &str) -> bool {
    name.strip_suffix(".bundle").is_some_and(|stem| {
        !stem.is_empty()
            && stem.len() <= 240
            && !stem.starts_with('-')
            && !stem.ends_with('-')
            && !stem.contains("--")
            && stem
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c) || c == b'-')
    })
}

fn check_name(name: &str) -> Result<(), String> {
    if valid_name(name) {
        Ok(())
    } else {
        Err("Invalid snapshot name · 无效的文库快照名称".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn endpoint(value: &str) -> Result<Vps, String> {
        Vps::new(value, Arc::new(AtomicBool::new(false)))
    }

    #[test]
    fn accepts_aliases_and_rejects_shell_syntax_or_traversal() {
        for valid in [
            "writer-vps:/home/notes",
            "alice@box.test:/srv/sanxiu/",
            "me@127.0.0.1:/data/.vault",
        ] {
            assert!(endpoint(valid).is_ok(), "{valid}");
        }
        for invalid in [
            "-oProxyCommand=x:/data",
            "host:relative",
            "host:/",
            "host:/tmp/../data",
            "host:/a;ls",
            "me@@host:/notes",
            "me@:/.notes",
            "host:/a b",
            "host:/a\nb",
            "host:/a$(pwd)",
        ] {
            assert!(endpoint(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn accepts_only_protocol_names() {
        assert!(valid_name("0123-a0b0.bundle"));
        for invalid in [
            ".bundle",
            "../a.bundle",
            "a--b.bundle",
            "a;.bundle",
            "a.bundle.tmp",
            "-a.bundle",
            "aa\n00.bundle",
        ] {
            assert!(!valid_name(invalid), "{invalid}");
        }
    }

    #[test]
    fn output_limit_is_enforced_before_writing_and_cancel_stops_before_ssh() {
        let mut bytes = Vec::new();
        assert!(copy_bounded(b"abcdef".as_slice(), &mut bytes, 3).is_err());
        assert_eq!(&bytes, b"abc");
        let vps = endpoint("alias:/notes").unwrap();
        vps.cancel.store(true, Ordering::Relaxed);
        assert_eq!(vps.list().unwrap_err(), CANCELLED);
    }

    #[test]
    fn shell_protocol_round_trip_and_atomic_publication() {
        use std::fs;
        use std::os::unix::fs::{PermissionsExt, symlink};
        // Execute the server-side commands against a disposable directory.
        // This test never opens a socket or consults the user's SSH config.
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        let script = temp.path().join("local-ssh");
        fs::write(
            &script,
            "#!/bin/sh\nfor arg do :; done\nexec sh -c \"$arg\"\n",
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
        let dir = temp.path().join("snapshots");
        let mut vps = endpoint(&format!("alias:{}", dir.display())).unwrap();
        vps.binary = script;
        assert!(vps.list().unwrap().is_empty());
        assert!(!dir.exists());

        let input = temp.path().join("source");
        let output = temp.path().join("download");
        let content = [0, 255, 27, 0, 56].repeat(100_000);
        let name = "dead-beef.bundle";
        fs::write(&input, &content).unwrap();
        vps.upload(&input, name).unwrap();
        fs::write(&input, "changed").unwrap();
        assert!(vps.upload(&input, name).is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        assert_eq!(
            fs::metadata(dir.join(name)).unwrap().permissions().mode() & 0o777,
            0o600
        );
        symlink(dir.join(name), dir.join("cafe.bundle")).unwrap();
        fs::write(dir.join("ignore\n123.bundle"), "unrelated").unwrap();
        assert_eq!(vps.list().unwrap(), [name]);
        assert!(vps.download("cafe.bundle", &output, MAX_BYTES).is_err());
        assert!(vps.download(name, &output, 5).is_err());
        assert!(!output.exists());
        vps.download(name, &output, content.len() as u64).unwrap();
        assert!(vps.download(name, &output, MAX_BYTES).is_err());
        assert_eq!(fs::read(output).unwrap(), content);
    }
}
