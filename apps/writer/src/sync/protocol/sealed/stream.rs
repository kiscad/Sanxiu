//! age v1 is the complete payload format. The decrypted prefix binds each
//! randomised envelope to its authenticated logical name. The existing
//! protocol also verifies the exact snapshot or block hash before use.
use super::*;
use std::io::{self, BufReader};

const HEADER_LIMIT: u64 = 8192;

pub(super) fn wire_limit(limit: u64) -> u64 {
    // One native recipient, a short filename, and 16 bytes per 64 KiB chunk.
    (limit + HEADER_LIMIT + 512 + (limit / 65536 + 2) * 16).min(MAX_BUNDLE_BYTES)
}

// Cap the unauthenticated age header independently of the payload size.
struct HeaderBound<'a, R> {
    source: R,
    header: &'a Cell<bool>,
    left: u64,
}
impl<R: Read> Read for HeaderBound<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if !self.header.get() {
            return self.source.read(buf);
        }
        let n = (&mut self.source).take(self.left).read(buf)?;
        self.left -= n as u64;
        Ok(n)
    }
}

fn copy(mut input: impl Read, mut output: impl Write, max: u64, cancel: &AtomicBool) -> Result<()> {
    let mut buf = [0; 65536];
    let mut total = 0;
    loop {
        check(cancel)?;
        let n = input.read(&mut buf).map_err(|_| INVALID)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > max {
            return Err(INVALID.into());
        }
        output.write_all(&buf[..n]).map_err(err)?;
    }
    if total == 0 {
        return Err(INVALID.into());
    }
    Ok(())
}

impl Key {
    pub fn encrypt(
        &self,
        name: &str,
        input: impl Read,
        mut output: impl Write,
        cancel: &AtomicBool,
    ) -> Result<()> {
        let recipient = self.identity.to_public();
        let enc = age::Encryptor::with_recipients(std::iter::once(&recipient as _))
            .map_err(|_| INVALID)?;
        let mut stream = enc.wrap_output(&mut output).map_err(err)?;
        writeln!(stream, "Sanxiu 04 {name}").map_err(err)?;
        copy(input, &mut stream, MAX_BUNDLE_BYTES, cancel)?;
        stream.finish().map_err(err)?;
        Ok(())
    }

    pub fn decrypt(
        &self,
        name: &str,
        input: impl Read,
        output: impl Write,
        limit: u64,
        cancel: &AtomicBool,
    ) -> Result<()> {
        let header = Cell::new(true);
        let bounded = HeaderBound {
            source: input,
            header: &header,
            left: HEADER_LIMIT,
        };
        let dec = age::Decryptor::new_buffered(BufReader::new(bounded)).map_err(|_| INVALID)?;
        header.set(false);
        let mut stream = dec
            .decrypt(std::iter::once(&self.identity as &dyn age::Identity))
            .map_err(|_| INVALID)?;
        let expected = format!("Sanxiu 04 {name}\n");
        let mut actual = vec![0; expected.len()];
        stream.read_exact(&mut actual).map_err(|_| INVALID)?;
        if actual != expected.as_bytes() {
            return Err(INVALID.into());
        }
        copy(stream, output, limit, cancel)
    }
}
