//! Immutable files on a Unix SSH host. OpenSSH handles key selection, the
//! agent and jump hosts. No password or private key passes through Sanxiu.
mod preflight;
use crate::drive::transport::{
    BAD_OBJECT, Diagnostics, check_name as check_plain_name, object_digest, spawn,
    valid_name as plain_name,
};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use writer_store::drive::MAX_BUNDLE_BYTES as MAX_BYTES;
pub(crate) const MAX_LIST: u64 = 16 * 1024 * 1024;
const LIST_TIMEOUT: Duration = Duration::from_secs(25);
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const CANCELLED: &str = "SSH sync cancelled · 已取消 SSH 同步";
const TIMED_OUT: &str = "SSH timed out · SSH 同步超时";
const UNAVAILABLE: &str = "SSH failed. Check host key, SSH agent and permissions · SSH 失败，请检查主机密钥、SSH 代理及权限";
const INVALID_LIST: &str =
    "Invalid SSH listing. Check shell startup output · SSH 列表不完整，请检查登录脚本的额外输出";
const NO_HASH: &str =
    "SSH needs sha256sum, shasum, sha256 or openssl · 远端缺少可用的 SHA-256 工具";
const NO_LINK: &str =
    "SSH folder cannot publish hard links · 远端目录无法创建硬链接，请检查文件系统和权限";
const EXISTS: &str = "Remote file already exists · 远端同名文件已存在，请重新同步";
const HOST_KEY: &str = "Verify the SSH host key in a terminal · 请在终端核对 SSH 主机密钥";
const AUTH: &str =
    "SSH key rejected. Check the account and agent · 远端未接受 SSH 密钥，请检查账号和代理";
const SHELL: &str =
    "SSH requires remote shell commands · 远端需支持执行 shell 命令，仅 SFTP 不可用";

// Don't write to live vaults through a local alias or a remote path.
// pwd -P also resolves a symlink in an intermediate component.
const OUTSIDE_VAULT: &str = r#"cursor=$(pwd -P) || exit 21
while [ -n "$cursor" ]; do
    [ ! -e "$cursor/library.sqlite" ] && [ ! -L "$cursor/library.sqlite" ] || exit 32
    cursor=${cursor%/*}
done"#;

// These checks make no changes. Actual link creation only happens during
// an approved upload or an explicit CLI probe, never read-only polling.
const DIGEST_TOOL: &str = r#"command -v wc >/dev/null || exit 27
if command -v sha256sum >/dev/null; then digest() { sha256sum; }
elif command -v shasum >/dev/null; then digest() { shasum -a 256; }
elif command -v sha256 >/dev/null; then digest() { sha256 -q; }
elif command -v openssl >/dev/null; then digest() { openssl dgst -sha256 -r; }
else exit 28
fi"#;
const UPLOAD_TOOLS: &str = r#"for tool in mkdir mktemp cat ln rm rmdir; do
    command -v "$tool" >/dev/null || exit 27
done"#;

pub(super) fn retryable(message: &str) -> bool {
    matches!(message, TIMED_OUT | UNAVAILABLE)
}

/// Only an actual SSH operation may ask the user's launchd for its socket.
/// A custom IdentityAgent or private key can still work without one.
#[cfg(any(target_os = "macos", test))]
fn launch_agent(tool: &Path, timeout: Duration) -> Option<PathBuf> {
    use std::os::unix::fs::FileTypeExt;
    let mut child = spawn(
        Command::new(tool)
            .args(["getenv", "SSH_AUTH_SOCK"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null()),
    )
    .ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return None,
            Ok(None) if started.elapsed() < timeout => thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut socket = String::new();
    child
        .stdout
        .take()?
        .take(4096)
        .read_to_string(&mut socket)
        .ok()?;
    let path = Path::new(socket.strip_suffix('\n').unwrap_or(&socket));
    (path.is_absolute() && path.metadata().ok()?.file_type().is_socket()).then(|| path.to_owned())
}

// Only SSH accepts the encrypted transport's single-case Base32 alphabet.
// Keep Drive's existing hexadecimal allowlist unchanged.
pub(crate) fn sealed_name(name: &str) -> bool {
    let Some((encoded, ext)) = name.strip_prefix("05-").and_then(|s| s.rsplit_once('.')) else {
        return false;
    };
    matches!(ext, "bundle" | "object" | "origin")
        && (26..=237).contains(&encoded.len())
        && encoded
            .bytes()
            .all(|b| b.is_ascii_uppercase() || matches!(b, b'2'..=b'7'))
}

fn valid_name(name: &str) -> bool {
    plain_name(name) || sealed_name(name)
}

fn check_name(name: &str) -> Result<(), String> {
    if sealed_name(name) {
        Ok(())
    } else {
        check_plain_name(name)
    }
}

pub(crate) struct Vps {
    binary: PathBuf,
    host: String,
    // A single POSIX shell word. All remote operations use this form.
    quoted_dir: String,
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
                    && safe_component(s, false)
            })
            || path.len() > 3500
            || !path.starts_with('/')
            || !path[1..].split('/').all(|s| safe_component(s, true))
        {
            return Err(invalid.into());
        }
        Ok(Self {
            binary: if cfg!(target_os = "macos") {
                "/usr/bin/ssh"
            } else {
                "ssh"
            }
            .into(),
            host: host.into(),
            // The allowlist excludes single quotes. Vps::run separately
            // quotes the entire script for the user's login shell.
            quoted_dir: format!("'{path}'"),
            cancel,
        })
    }

    /// Never create a directory while polling. NUL delimiters keep unrelated
    /// files (including names containing newlines) from fabricating a snapshot.
    pub(crate) fn list(&self) -> Result<Vec<String>, String> {
        let script = format!(
            r#"command -v find >/dev/null || exit 29
if [ ! -e {dir} ] && [ ! -L {dir} ]; then
    {UPLOAD_TOOLS}
    {DIGEST_TOOL}
    parent={dir}
    while [ ! -e "$parent" ] && [ ! -L "$parent" ]; do
        parent=${{parent%/*}}
        parent=${{parent:-/}}
    done
    [ -d "$parent" ] && [ -x "$parent" ] && [ -w "$parent" ] && cd "$parent" || exit 21
    {OUTSIDE_VAULT}
    exit 0
fi
[ ! -L {dir} ] && cd {dir} && [ -r . ] && [ -x . ] || exit 21
{OUTSIDE_VAULT}
find . ! -name . -prune -type f \( -name "*.bundle" -o -name "*.object" -o -name "*.origin" \) -print0 || exit 29"#,
            dir = self.quoted_dir
        );
        let mut bytes = Vec::new();
        let result = self.run(&script, Stdio::null(), &mut bytes, MAX_LIST, LIST_TIMEOUT);
        // OpenSSH internal-sftp can print this refusal on stdout.
        if bytes.starts_with(b"This service allows sftp connections only.") {
            return Err(SHELL.into());
        }
        result?;
        if bytes.is_empty() {
            return Ok(Vec::new());
        }
        let mut names = Vec::new();
        for entry in bytes
            .strip_suffix(&[0])
            .ok_or(INVALID_LIST)?
            .split(|b| *b == 0)
        {
            // find prints "./" followed by the actual file name, even on BSD.
            let name = entry.strip_prefix(b"./").ok_or(INVALID_LIST)?;
            if let Ok(name) = std::str::from_utf8(name) {
                if valid_name(name) {
                    names.push(name.to_owned());
                } else if name.starts_with("04-") || name.starts_with("05-") {
                    return Err(INVALID_LIST.into());
                }
            }
        }
        names.sort_unstable();
        Ok(names)
    }

    /// Check a whole batch on the host. Only the count goes in argv, and a
    /// truncated stdin or a forced command that ignores it cannot report success.
    pub(crate) fn verify_objects(&self, expected: &BTreeMap<String, u64>) -> Result<(), String> {
        if expected.is_empty() {
            return Ok(());
        }
        self.check_cancel()?;
        let mut batch = io::BufWriter::new(tempfile::tempfile().map_err(local_error)?);
        for (name, &size) in expected {
            let hash = object_digest(name, size)?;
            let namespace = &name[3..19]; // validated ASCII above
            writeln!(batch, "{namespace} {hash} {size}").map_err(local_error)?;
        }
        batch.rewind().map_err(local_error)?;
        let batch = batch
            .into_inner()
            .map_err(|e| local_error(e.into_error()))?;
        let script = format!(
            r#"{DIGEST_TOOL}
[ ! -L {dir} ] && cd {dir} || exit 21
count=0
while read -r namespace hash size extra; do
    case "$namespace$hash" in *[!0-9a-f]*) exit 31;; esac
    case "$size" in ''|*[!0-9]*) exit 31;; esac
    [ "${{#namespace}}" = 16 ] && [ "${{#hash}}" = 64 ] && [ -z "$extra" ] || exit 31
    file="02-$namespace-$hash.object"
    [ ! -L "$file" ] && [ -f "$file" ] || exit 31
    n=$(wc -c < "$file") && [ "$n" -eq "$size" ] || exit 31
    actual=$(digest < "$file") || exit 28
    [ "${{actual%% *}}" = "$hash" ] || exit 31
    count=$((count+1))
done
[ "$count" -eq {count} ] || exit 31
printf 'checked\n'"#,
            dir = self.quoted_dir,
            count = expected.len(),
        );
        let mut reply = Vec::new();
        self.run(&script, batch.into(), &mut reply, 8, TRANSFER_TIMEOUT)?;
        if reply != b"checked\n" {
            return Err(BAD_OBJECT.into());
        }
        Ok(())
    }

    /// Stream the same opened file that was hashed. The remote shell keeps
    /// the temporary snapshot private until verification, then hard-links it
    /// in the same directory. Concurrent publishers cannot replace a name.
    pub(crate) fn upload(&self, source: &Path, name: &str) -> Result<(), String> {
        check_name(name)?;
        if !source.symlink_metadata().map_err(local_error)?.is_file() {
            return Err("Invalid upload source · 待上传内容必须是普通文件".into());
        }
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
        // Check at the receiving end too. A marker may have appeared after
        // listing (or be a symlink filtered out by find). Never stage a plain
        // file alongside a recognised encrypted repository.
        let isolation = if name.starts_with("04-") {
            r#"for entry in *.bundle *.object *.origin; do
                [ ! -e "$entry" ] && [ ! -L "$entry" ] || exit 39
            done"#
        } else if sealed_name(name) {
            r#"for entry in 06-*.bundle; do
                [ ! -e "$entry" ] && [ ! -L "$entry" ] || exit 39
            done
            found=
            for entry in 04-*.bundle; do
                [ ! -L "$entry" ] && [ -f "$entry" ] || exit 39
                found=1
            done
            [ -n "$found" ] || exit 39"#
        } else {
            r#"for entry in 04-*.bundle 05-*.bundle 05-*.object 05-*.origin 06-*.bundle; do
                [ ! -e "$entry" ] && [ ! -L "$entry" ] || exit 39
            done"#
        };
        // Give the staging file its final basename. POSIX ln source . calls
        // link(2) with ./<basename> as the target, so even a competing symlink
        // to a directory cannot redirect the publication into that directory.
        let script = format!(
            r#"{UPLOAD_TOOLS}
{DIGEST_TOOL}
umask 077
[ ! -L {dir} ] && mkdir -p {dir} && [ ! -L {dir} ] && cd {dir} || exit 21
{OUTSIDE_VAULT}
{isolation}
[ ! -e {name} ] && [ ! -L {name} ] || exit 24
tmp=$(mktemp -d ./.sanxiu-XXXXXXXXXX) || exit 22
file="$tmp/{name}"
trap 'rm -f "$file"; rmdir "$tmp"' 0
trap 'exit 22' HUP INT TERM
cat > "$file" || exit 22
actual=$(digest < "$file") || exit 28
[ "${{actual%% *}}" = "{hash:x}" ] || exit 23
{isolation}
if ! ln "$file" .; then
    if [ -e {name} ] || [ -L {name} ]; then exit 24; fi
    exit 30
fi"#,
            dir = self.quoted_dir,
            hash = hash.finalize()
        );
        self.run(&script, input.into(), &mut io::sink(), 0, TRANSFER_TIMEOUT)?;
        Ok(())
    }

    /// A remote size check avoids oversized transfers. Bound the reader
    /// independently even if the remote file grows or the server is faulty.
    pub(crate) fn download(&self, name: &str, dest: &Path, limit: u64) -> Result<(), String> {
        check_name(name)?;
        if !(1..=MAX_BYTES).contains(&limit) || dest.try_exists().map_err(local_error)? {
            return Err("Invalid download destination or limit · 下载目标已存在或上限无效".into());
        }
        let parent = dest
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut file = tempfile::NamedTempFile::new_in(parent).map_err(local_error)?;
        let script = format!(
            r#"[ ! -L {dir} ] && cd {dir} || exit 21
command -v wc >/dev/null && command -v cat >/dev/null || exit 27
[ -f {name} ] && [ ! -L {name} ] || exit 25
n=$(wc -c < {name}) && [ "$n" -gt 0 ] && [ "$n" -le {limit} ] || exit 26
cat < {name} || exit 25"#,
            dir = self.quoted_dir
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

    fn ssh_command(&self) -> Command {
        let mut ssh = Command::new(&self.binary);
        #[cfg(target_os = "macos")]
        if self.binary == Path::new("/usr/bin/ssh")
            && std::env::var_os("SSH_AUTH_SOCK").is_none()
            && let Some(socket) =
                launch_agent(Path::new("/bin/launchctl"), Duration::from_millis(500))
        {
            ssh.env("SSH_AUTH_SOCK", socket);
        }
        ssh.env("LC_ALL", "C");
        ssh
    }

    fn run(
        &self,
        script: &str,
        input: Stdio,
        output: &mut impl Write,
        limit: u64,
        timeout: Duration,
    ) -> Result<u64, String> {
        self.check_cancel()?;
        let (mut diagnostics, stderr) = Diagnostics::pair().map_err(local_error)?;
        // A proxy may inherit stdout beyond SSH's lifetime. Poll both streams
        // without waiting indefinitely for the last writer to close.
        let (mut stdout, writer) = UnixStream::pair().map_err(local_error)?;
        stdout.set_nonblocking(true).map_err(local_error)?;
        let mut child = spawn(
            self.ssh_command()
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
                .arg(format!(
                    "sh -c 'unset CDPATH; LC_ALL=C; export LC_ALL; {}'",
                    script.replace('\'', "'\\''")
                ))
                .stdin(input)
                .stdout(Stdio::from(OwnedFd::from(writer)))
                .stderr(stderr),
        )
        .map_err(|e| format!("Cannot start OpenSSH · 无法启动 ssh · {e}"))?;
        let started = Instant::now();
        let mut bytes = 0u64;
        let mut buf = [0u8; 64 * 1024];
        let status = loop {
            diagnostics.poll();
            if let Err(e) = self.check_cancel() {
                break Err(e);
            }
            if started.elapsed() >= timeout {
                break Err(TIMED_OUT.into());
            }
            match stdout.read(&mut buf) {
                Ok(0) => match child.try_wait() {
                    Ok(Some(status)) => {
                        diagnostics.poll();
                        break Ok(status);
                    }
                    Ok(None) => thread::sleep(Duration::from_millis(15)),
                    Err(e) => break Err(local_error(e)),
                },
                Ok(n) => {
                    let take = (n as u64).min(limit - bytes) as usize;
                    if let Err(e) = output.write_all(&buf[..take]) {
                        break Err(local_error(e));
                    }
                    if take != n {
                        break Err("SSH response too large · SSH 返回的数据超出上限".into());
                    }
                    bytes += n as u64;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(2))
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => break Err(local_error(e)),
            }
        };
        if status.is_err() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let status = status?;
        if !status.success() {
            return Err(match status.code() {
                    Some(21) => "Check SSH folder and permissions · 请检查远端目录和访问权限，不能使用符号链接作为仓库目录",
                    Some(22) => "SSH write failed · 请检查远端磁盘空间、mktemp 和写入权限",
                    Some(23) => "SSH SHA-256 mismatch · 远端文件校验失败",
                    Some(24) => EXISTS,
                    Some(25) => "Remote file unavailable · 远端文件不可用",
                    Some(26) => "Invalid remote file size · 远端文件大小无效",
                    Some(39) => "Repository type changed · 仓库格式或加密标记已变化，请重新检查",
                    Some(27) => "Check remote tools · 请检查远端的 mkdir、mktemp、cat、ln、rm、rmdir 和 wc",
                    Some(28) => NO_HASH,
                    Some(29) => "SSH listing failed · 请检查目录读取权限及远端 find -print0 支持",
                    Some(30) => NO_LINK,
                    Some(31) => BAD_OBJECT,
                    Some(32) => "Keep repository and vault separate · 仓库和本地文库不能重合或相互嵌套",
                    Some(33) => "Create a private repository directory first · 请先在服务器上创建独立的私有仓库目录",
                    Some(126 | 127) => SHELL,
                    _ if diagnostics.contains("host key verification failed")
                        || diagnostics.contains("remote host identification has changed") => HOST_KEY,
                    _ if diagnostics.contains("permission denied (publickey")
                        || diagnostics.contains("sign_and_send_pubkey: signing failed") => AUTH,
                    _ if diagnostics.contains("sftp connections only")
                        || diagnostics.contains("exec request failed") => SHELL,
                    _ => UNAVAILABLE,
                }
                .into());
        }
        Ok(bytes)
    }
}

fn local_error(e: io::Error) -> String {
    format!("SSH transfer failed · SSH 传输失败 · {e}")
}

fn safe_component(s: &str, allow_spaces: bool) -> bool {
    !matches!(s, "" | "." | "..")
        && s.len() <= 255
        && !s.starts_with(' ')
        && !s.ends_with(' ')
        && s.bytes().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, b'.' | b'_' | b'-')
                || (allow_spaces && c == b' ')
        })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn endpoint(value: &str) -> Result<Vps, String> {
        Vps::new(value, Arc::new(AtomicBool::new(false)))
    }

    fn executable(path: &Path, script: &str) {
        let mut temp = tempfile::NamedTempFile::new_in(path.parent().unwrap()).unwrap();
        writeln!(temp, "#!/bin/sh\nset -eu\n{script}").unwrap();
        let path_to_publish = temp.into_temp_path();
        fs::set_permissions(&path_to_publish, fs::Permissions::from_mode(0o700)).unwrap();
        path_to_publish.persist(path).unwrap();
    }

    #[test]
    fn finder_agent_fallback_only_accepts_a_live_socket_and_bounds_the_lookup() {
        let root = tempfile::tempdir().unwrap();
        let socket = root.path().join("test socket");
        let tool = root.path().join("agent");
        executable(
            &tool,
            &format!(
                r#"test "$1 $2" = "getenv SSH_AUTH_SOCK"
            echo "{}""#,
                socket.display()
            ),
        );
        fs::write(&socket, b"fake").unwrap();
        assert_eq!(launch_agent(&tool, Duration::from_secs(1)), None);
        fs::remove_file(&socket).unwrap();
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        assert_eq!(launch_agent(&tool, Duration::from_secs(1)), Some(socket));
        let blocked = root.path().join("blocked");
        executable(&blocked, "exec sleep 20");
        let start = Instant::now();
        assert_eq!(launch_agent(&blocked, Duration::from_millis(50)), None);
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    pub(crate) fn local_ssh(root: &Path, script: &str) -> Vps {
        let mut vps = endpoint(&format!("alias:{}/snapshots", root.display())).unwrap();
        vps.binary = root.join("local-ssh");
        executable(&vps.binary, script);
        vps
    }

    // The production Mac client resolves /usr/bin/ssh even when PATH is
    // private. Use only the loopback harness's explicit -F wrapper here.
    pub(crate) fn loopback_ssh(root: &Path, repo: &Path) -> Vps {
        assert!(root.is_absolute() && repo.starts_with(root));
        let mut vps = endpoint(&format!("sanxiu-isolated:{}", repo.display())).unwrap();
        for name in ["config", "ssh", "known_hosts"] {
            assert!(root.join(name).symlink_metadata().unwrap().is_file());
        }
        vps.binary = root.join("ssh");
        vps
    }

    // This isolated command path deliberately excludes GNU checksum tools.
    // The wrappers enforce the BSD command forms used by macOS and emulate
    // wc's padded output. The underlying tools process real files.
    fn bsd_ssh(root: &Path) -> Vps {
        let bin = root.join("bsd-bin");
        fs::create_dir(&bin).unwrap();
        for command in ["mkdir", "mktemp", "rm", "rmdir", "sh", "cat"] {
            let program = ["/usr/bin", "/bin"]
                .into_iter()
                .map(|p| Path::new(p).join(command))
                .find(|p| p.exists())
                .unwrap();
            symlink(program, bin.join(command)).unwrap();
        }
        executable(
            &bin.join("find"),
            r#"
case " $* " in *" -printf "*|*" -maxdepth "*) exit 2;; esac
PATH=/usr/bin:/bin exec find "$@""#,
        );
        executable(
            &bin.join("ln"),
            r#"
test "$#" = 2 && test "$2" = . || exit 2
PATH=/usr/bin:/bin exec ln "$@""#,
        );
        executable(
            &bin.join("wc"),
            r#"
test "$1" = -c
printf '  %10d\n' "$(PATH=/usr/bin:/bin wc -c)""#,
        );
        executable(
            &bin.join("shasum"),
            r#"
test "$*" = "-a 256"
PATH=/usr/bin:/bin
if command -v shasum >/dev/null; then exec shasum "$@"; fi
exec sha256sum"#,
        );
        local_ssh(
            root,
            r#"
for arg do :; done
PATH=${0%/*}/bsd-bin
export PATH
exec sh -c "$arg""#,
        )
    }

    #[test]
    fn accepts_aliases_and_rejects_shell_syntax_or_traversal() {
        for valid in [
            "writer-vps:/home/notes",
            "alice@box.test:/srv/sanxiu/",
            "me@127.0.0.1:/data/.vault",
            "alias:/Users/Test Account/Library/Application Support/Sanxiu Notes",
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
            "my host:/data",
            "host:/ /data",
            "host:/a /data",
            "host:/ a/data",
            "host:/a b/../data",
            "host:/a b;ls",
            "host:/a b'c",
            "host:/a b\"c",
            "host:/a b\tc",
            "host:/a\nb",
            "host:/a$(pwd)",
        ] {
            assert!(endpoint(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn accepts_only_protocol_names() {
        assert!(valid_name("0123-a0b0.bundle"));
        assert!(valid_name("02-a0b0.object"));
        for invalid in [
            ".bundle",
            "../a.bundle",
            "a--b.bundle",
            "a;.bundle",
            "a.bundle.tmp",
            "-a.bundle",
            "aa\n00.bundle",
            "../a.object",
            "a.snapshot",
            "a.object.tmp",
            "a;uname.object",
        ] {
            assert!(!valid_name(invalid), "{invalid}");
        }
    }

    #[test]
    fn output_limit_is_enforced_before_writing_and_cancel_stops_before_ssh() {
        let mut bytes = Vec::new();
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        let ssh = local_ssh(temp.path(), "printf abcdef");
        assert!(
            ssh.run(":", Stdio::null(), &mut bytes, 3, LIST_TIMEOUT)
                .unwrap_err()
                .contains("超出上限")
        );
        assert_eq!(&bytes, b"abc");
        let vps = endpoint("alias:/notes").unwrap();
        vps.cancel.store(true, Ordering::Relaxed);
        assert_eq!(vps.list().unwrap_err(), CANCELLED);
    }

    #[test]
    #[ignore = "stream a valid 16 MiB directory listing and one oversized reply"]
    fn repository_listing_scale() {
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        let vps = local_ssh(temp.path(), r#"exec cat "${0%/*}/listing""#);
        let path = temp.path().join("listing");
        let mut listing = io::BufWriter::new(File::create(&path).unwrap());
        let len = 2 + "02-0123456789abcdef-".len() + 64 + ".object".len() + 1;
        let count = MAX_LIST as usize / len;
        for n in 0..count {
            write!(listing, "./02-0123456789abcdef-{n:064x}.object\0").unwrap();
        }
        listing.flush().unwrap();
        assert_eq!(path.metadata().unwrap().len(), (len * count) as u64);
        let start = Instant::now();
        let result = vps.list().unwrap();
        assert_eq!(result.len(), count);
        println!(
            "T31,listing,{count},{},{}ms",
            len * count,
            start.elapsed().as_millis()
        );
        write!(listing, "./02-0123456789abcdef-{count:064x}.object\0").unwrap();
        listing.flush().unwrap();
        let start = Instant::now();
        assert!(vps.list().unwrap_err().contains("超出上限"));
        println!(
            "T31,rejected,{},{},{}ms",
            count + 1,
            len * (count + 1),
            start.elapsed().as_millis()
        );
    }

    #[test]
    fn helper_inheriting_stdout_cannot_hold_a_timed_out_job_open() {
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        let vps = local_ssh(temp.path(), "sleep 3 &\nexit 0");
        let start = Instant::now();
        let err = vps
            .run(
                ":",
                Stdio::null(),
                &mut io::sink(),
                0,
                Duration::from_millis(125),
            )
            .unwrap_err();
        assert_eq!(err, TIMED_OUT);
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn explicit_preflight_is_private_cleans_up_and_rejects_a_vault_even_with_an_alias() {
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        let root = temp.path();
        let vps = local_ssh(root, "for arg do :; done\nexec sh -c \"$arg\"");
        let dir = root.join("snapshots");
        assert!(vps.check_repository().unwrap_err().contains("请先"));
        assert!(!dir.exists());
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let report = vps.check_repository().unwrap();
        assert!(report.contains("0700") && report.contains("SSH OK"));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        fs::create_dir(dir.join("vault")).unwrap();
        fs::write(dir.join("vault/library.sqlite"), "sentinel").unwrap();
        assert!(vps.check_repository().unwrap_err().contains("嵌套"));
        fs::remove_file(dir.join("vault/library.sqlite")).unwrap();
        fs::remove_dir(dir.join("vault")).unwrap();
        fs::write(root.join("library.sqlite"), "sentinel").unwrap();
        assert!(vps.check_repository().unwrap_err().contains("文库"));
        assert!(vps.list().unwrap_err().contains("文库"));
        let file = root.join("test");
        fs::write(&file, "hello").unwrap();
        assert!(vps.upload(&file, "a.bundle").unwrap_err().contains("文库"));
        fs::remove_dir(&dir).unwrap();
        assert!(vps.list().unwrap_err().contains("文库"));
        assert!(!dir.exists());
        assert_eq!(fs::read(root.join("library.sqlite")).unwrap(), b"sentinel");
    }

    #[test]
    fn bsd_commands_use_the_exact_repository_path_with_spaces() {
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        let root = temp.path().join("Test Account/Library/Application Support");
        fs::create_dir_all(&root).unwrap();
        let vps = bsd_ssh(&root);
        let dir = root.join("snapshots");
        let bin = root.join("bsd-bin");
        executable(
            &bin.join("stat"),
            r#"test "$*" = "-f %Lp ."
printf '750\n'"#,
        );
        executable(
            &bin.join("df"),
            r#"test "$*" = "-Pk ."
printf 'Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/disk1s1  4096  1024   3072  25%%  /Volumes/Test Disk\n'"#,
        );
        assert!(vps.list().unwrap().is_empty());
        assert!(!dir.exists());
        let src = root.join("source");
        let bytes = b"macOS fixture";
        fs::write(&src, bytes).unwrap();
        let name = format!("02-aba0123456789def-{:x}.object", Sha256::digest(bytes));
        vps.upload(&src, &name).unwrap();
        assert_eq!(fs::read(dir.join(&name)).unwrap(), bytes);
        assert_eq!(vps.list().unwrap(), [name.as_str()]);
        vps.verify_objects(&BTreeMap::from([(name.clone(), bytes.len() as u64)]))
            .unwrap();
        let dest = root.join("download");
        vps.download(&name, &dest, bytes.len() as u64).unwrap();
        assert_eq!(fs::read(dest).unwrap(), bytes);
        let report = vps.check_repository().unwrap();
        assert!(report.contains("0750 · Review"), "{report}");
        assert!(report.contains("3145728 B"), "{report}");
        assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
        assert!(!temp.path().join("Test").exists());
    }

    #[test]
    fn bsd_preflight_accepts_unknown_space_and_cleans_up_link_and_digest_failures() {
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        let root = temp.path();
        let ssh = bsd_ssh(root);
        let dir = root.join("snapshots");
        fs::create_dir(&dir).unwrap();
        let report = ssh.check_repository().unwrap();
        assert!(report.contains("远端余量 · unknown / 未知"), "{report}");
        executable(&root.join("bsd-bin/shasum"), "printf bad");
        assert!(ssh.check_repository().unwrap_err().contains("校验失败"));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        executable(&root.join("bsd-bin/ln"), "exit 1");
        assert_eq!(ssh.check_repository().unwrap_err(), NO_LINK);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
    }

    #[test]
    fn shell_protocol_round_trip_and_atomic_publication() {
        // Execute the server-side commands against a disposable directory.
        // This test never opens a socket or consults the user's SSH config.
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        let dir = temp.path().join("snapshots");
        let vps = local_ssh(temp.path(), "for arg do :; done\nexec sh -c \"$arg\"");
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

    #[test]
    fn encrypted_ssh_names_remain_isolated_from_plain_publications() {
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        let vps = bsd_ssh(temp.path());
        let input = temp.path().join("ciphertext");
        fs::write(&input, b"fixture").unwrap();
        let marker = "04-0123456789abcdef-0123456789abcdef0123456789abcdef.bundle";
        let object = format!("05-{}.object", "Q7".repeat(99));
        assert!(!crate::drive::transport::valid_name(&object));
        assert!(vps.upload(&input, &object).is_err());
        vps.upload(&input, marker).unwrap();
        assert!(vps.upload(&input, "abc.bundle").is_err());
        vps.upload(&input, &object).unwrap();
        assert_eq!(vps.list().unwrap(), [marker, &object]);
        let out = temp.path().join("readback");
        vps.download(&object, &out, 7).unwrap();
        assert_eq!(fs::read(out).unwrap(), b"fixture");
        fs::remove_file(temp.path().join("snapshots").join(marker)).unwrap();
        assert!(vps.upload(&input, "abc.object").is_err());
        assert!(vps.upload(&input, marker).is_err());
        assert!(vps.upload(&input, "05-../bad.object").is_err());
    }

    #[test]
    fn macos_style_shell_round_trips_objects_without_gnu_options() {
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        let root = temp.path();
        let vps = bsd_ssh(root);
        let dir = root.join("snapshots");
        assert!(vps.list().unwrap().is_empty());
        assert!(!dir.exists());
        let src = root.join("src");
        let content = [0, 0xfe, 0xff, 0x80, 0x0a].repeat(265_000);
        fs::write(&src, &content).unwrap();
        for name in ["01-001-abcdef.bundle", "01-001-abcd.object"] {
            vps.upload(&src, name).unwrap();
            let dest = root.join(name);
            vps.download(name, &dest, content.len() as u64).unwrap();
            assert_eq!(fs::read(&dest).unwrap(), content);
        }
        fs::create_dir(dir.join("aaa.bundle")).unwrap();
        fs::write(dir.join("aaa.bundle/00.object"), "nested").unwrap();
        fs::write(dir.join("a\n00.object"), "unrelated").unwrap();
        symlink(root, dir.join("abc.object")).unwrap();
        assert_eq!(vps.upload(&src, "abc.object").unwrap_err(), EXISTS);
        assert!(!root.join("abc.object").exists());
        assert_eq!(vps.upload(&src, "aaa.bundle").unwrap_err(), EXISTS);
        assert_eq!(
            vps.list().unwrap(),
            ["01-001-abcd.object", "01-001-abcdef.bundle"]
        );
        assert!(
            vps.download("abc.object", &root.join("out"), MAX_BYTES)
                .is_err()
        );
        assert!(
            vps.download("01-001-abcd.object", &root.join("out"), 8)
                .is_err()
        );
        assert!(!root.join("out").exists());
    }

    #[test]
    fn simultaneous_publishers_never_replace_the_winner_or_leave_staging_files() {
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        let root = temp.path();
        let vps = bsd_ssh(root);
        let left = root.join("left");
        let right = root.join("right");
        fs::write(&left, "left").unwrap();
        fs::write(&right, "right").unwrap();
        let name = "face.object";
        thread::scope(|scope| {
            let a = scope.spawn(|| vps.upload(&left, name));
            let b = scope.spawn(|| vps.upload(&right, name));
            let bytes = match (a.join().unwrap(), b.join().unwrap()) {
                (Ok(()), Err(e)) if e == EXISTS => "left",
                (Err(e), Ok(())) if e == EXISTS => "right",
                result => panic!("expected exactly one successful publication: {result:?}"),
            };
            assert_eq!(
                fs::read_to_string(root.join("snapshots").join(name)).unwrap(),
                bytes
            );
        });
        assert_eq!(fs::read_dir(root.join("snapshots")).unwrap().count(), 1);
    }

    #[test]
    fn missing_tools_and_failed_publication_are_actionable_and_non_destructive() {
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        let root = temp.path();
        let vps = bsd_ssh(root);
        let file = root.join("in");
        fs::write(&file, "one").unwrap();
        let bin = root.join("bsd-bin");
        let dir = root.join("snapshots");
        fs::remove_file(bin.join("shasum")).unwrap();
        assert_eq!(vps.list().unwrap_err(), NO_HASH);
        assert_eq!(vps.upload(&file, "a.object").unwrap_err(), NO_HASH);
        assert!(!dir.exists());
        executable(
            &bin.join("sha256"),
            "test \"$1\" = -q\nprintf 'wrong-hash\\n'",
        );
        assert!(
            vps.upload(&file, "a.object")
                .unwrap_err()
                .contains("校验失败")
        );
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        executable(
            &bin.join("sha256"),
            r#"
test "$1" = -q
PATH=/usr/bin:/bin
if command -v shasum >/dev/null; then shasum -a 256 | cut -d' ' -f1; else sha256sum | cut -d' ' -f1; fi"#,
        );
        executable(&bin.join("ln"), "exit 1");
        assert_eq!(vps.upload(&file, "a.object").unwrap_err(), NO_LINK);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        executable(&bin.join("cat"), "exit 1");
        assert!(
            vps.upload(&file, "a.object")
                .unwrap_err()
                .contains("写入权限")
        );
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        executable(&bin.join("find"), "exit 1");
        assert!(vps.list().unwrap_err().contains("find -print0"));
    }

    #[test]
    fn ssh_errors_are_redacted_and_only_transient_failures_retry() {
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        for (diagnostic, expected) in [
            ("Host key verification failed.", HOST_KEY),
            ("Permission denied (publickey).", AUTH),
            ("exec request failed on channel 0", SHELL),
            ("Connection refused", UNAVAILABLE),
        ] {
            let script = format!("echo 'private-host:/private-path {diagnostic}' >&2\nexit 255");
            let vps = local_ssh(temp.path(), &script);
            let err = vps.list().unwrap_err();
            assert_eq!(err, expected);
            assert_eq!(retryable(&err), expected == UNAVAILABLE);
        }
        let vps = local_ssh(
            temp.path(),
            "echo 'This service allows sftp connections only.'\nexit 1",
        );
        assert_eq!(vps.list().unwrap_err(), SHELL);
        let vps = local_ssh(temp.path(), r#"printf 'Login banner\n./abc.bundle\0'"#);
        assert_eq!(vps.list().unwrap_err(), INVALID_LIST);
        let vps = local_ssh(temp.path(), r#"printf './abc.bundle\0./123.object'"#);
        assert_eq!(vps.list().unwrap_err(), INVALID_LIST);
    }

    #[test]
    fn verify_batch_checks_remote_content_and_rejects_unsafe_or_missing_objects() {
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        let root = temp.path();
        let vps = bsd_ssh(root);
        let dir = root.join("snapshots");
        fs::create_dir(&dir).unwrap();
        let mut expected = BTreeMap::new();
        for bytes in [b"left".as_slice(), b"right"] {
            let name = format!("02-aba0123456789def-{:x}.object", Sha256::digest(bytes));
            fs::write(dir.join(&name), bytes).unwrap();
            expected.insert(name, bytes.len() as u64);
        }
        vps.verify_objects(&expected).unwrap();
        let (name, &size) = expected.first_key_value().unwrap();
        let path = dir.join(name);
        let mut wrong_size = expected.clone();
        wrong_size.insert(name.clone(), size + 1);
        assert_eq!(vps.verify_objects(&wrong_size).unwrap_err(), BAD_OBJECT);
        let original = root.join("original");
        fs::rename(&path, &original).unwrap();
        assert_eq!(vps.verify_objects(&expected).unwrap_err(), BAD_OBJECT);
        symlink(&original, &path).unwrap();
        assert_eq!(vps.verify_objects(&expected).unwrap_err(), BAD_OBJECT);
        fs::remove_file(&path).unwrap();
        fs::write(&path, vec![b'x'; size as usize]).unwrap();
        assert_eq!(vps.verify_objects(&expected).unwrap_err(), BAD_OBJECT);
        for invalid in [
            "../a.object",
            "a.object",
            "02-123-456.bundle",
            "02-a;id-x.object",
        ] {
            assert_eq!(
                vps.verify_objects(&BTreeMap::from([(invalid.into(), size)]))
                    .unwrap_err(),
                BAD_OBJECT
            );
        }
        let no_script = local_ssh(root, "exit 0");
        assert_eq!(no_script.verify_objects(&expected).unwrap_err(), BAD_OBJECT);
        fs::remove_file(&no_script.binary).unwrap();
        no_script.verify_objects(&BTreeMap::new()).unwrap();
    }

    #[test]
    fn large_verification_manifest_is_stdin_for_a_single_ssh_session() {
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        let root = temp.path();
        let vps = local_ssh(
            root,
            r#"
test "${#*}" -lt 4096
case "$*" in *"aba0123456789def"*) exit 1;; esac
printf 'session\n' >> "${0%/*}/calls"
test "$(wc -l)" -eq 5000
printf 'checked\n'"#,
        );
        let expected = (0..5000)
            .map(|i| (format!("02-aba0123456789def-{i:064x}.object"), 17))
            .collect();
        vps.verify_objects(&expected).unwrap();
        assert_eq!(fs::read_to_string(root.join("calls")).unwrap(), "session\n");
    }
}
