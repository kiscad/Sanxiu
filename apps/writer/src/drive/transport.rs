//! Wire names and private process diagnostics shared by Drive and SSH.
use std::io::{self, Read};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

/// A concurrent fork can briefly retain a writable descriptor for a newly
/// installed executable until exec closes it. ETXTBSY happens before any
/// command runs, so only this specific spawn error is safe to retry.
pub(crate) fn spawn(command: &mut Command) -> io::Result<Child> {
    for _ in 0..3 {
        match command.spawn() {
            Err(e) if e.kind() == io::ErrorKind::ExecutableFileBusy => {
                std::thread::sleep(Duration::from_millis(10));
            }
            result => return result,
        }
    }
    command.spawn()
}

// Keep shell arguments, Drive paths and the per-component name limit identical.
pub(crate) fn valid_name(name: &str) -> bool {
    name.strip_suffix(".bundle")
        .or_else(|| name.strip_suffix(".object"))
        .or_else(|| name.strip_suffix(".origin"))
        .is_some_and(|stem| {
            (1..=240).contains(&stem.len())
                && stem.split('-').all(|part| {
                    !part.is_empty()
                        && part
                            .bytes()
                            .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
                })
        })
}

pub(crate) fn check_name(name: &str) -> Result<(), String> {
    if valid_name(name) {
        Ok(())
    } else {
        Err("Invalid sync file name · 无效的同步文件名".into())
    }
}

pub(crate) const BAD_OBJECT: &str =
    "Remote object missing or corrupt · 远端数据块缺失或校验失败，已停止发布";

/// Verify the wire format before using a name in a batch manifest or
/// treating a substring as the content digest.
pub(crate) fn object_digest(name: &str, size: u64) -> Result<&str, String> {
    let Some((namespace, hash)) = name
        .strip_prefix("02-")
        .and_then(|s| s.strip_suffix(".object"))
        .and_then(|s| s.split_once('-'))
    else {
        return Err(BAD_OBJECT.into());
    };
    if !(1..=writer_store::drive::MAX_BUNDLE_BYTES).contains(&size)
        || namespace.len() != 16
        || hash.len() != 64
        || !namespace
            .bytes()
            .chain(hash.bytes())
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    {
        return Err(BAD_OBJECT.into());
    }
    Ok(hash)
}

/// Never log, persist, or forward a child process's error output. OAuth URLs,
/// tokens, host names and paths may all occur in it. Use a bounded in-memory
/// tail and match only known phrases. Nonblocking reads avoid waiting for EOF
/// from a browser or SSH helper which inherited the descriptor.
pub(crate) struct Diagnostics {
    reader: UnixStream,
    tail: Vec<u8>,
}

impl Diagnostics {
    const LIMIT: usize = 16 * 1024;

    pub(crate) fn pair() -> io::Result<(Self, Stdio)> {
        let (reader, writer) = UnixStream::pair()?;
        reader.set_nonblocking(true)?;
        Ok((
            Self {
                reader,
                tail: Vec::new(),
            },
            Stdio::from(OwnedFd::from(writer)),
        ))
    }

    pub(crate) fn poll(&mut self) {
        let mut buf = [0u8; 8192];
        // Also bound work per GUI cancellation check for a noisy child.
        for _ in 0..64 {
            let n = match self.reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            };
            let discard = (self.tail.len() + n).saturating_sub(Self::LIMIT);
            self.tail.drain(..discard);
            buf[..n].make_ascii_lowercase();
            self.tail.extend_from_slice(&buf[..n]);
        }
    }

    pub(crate) fn contains(&self, needle: &str) -> bool {
        String::from_utf8_lossy(&self.tail).contains(needle)
    }
}
