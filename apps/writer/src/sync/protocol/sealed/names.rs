//! Deterministic authenticated wire names permit immutable block reuse and
//! DAG discovery from a single directory listing. Base32 is case-safe even
//! on a case-insensitive host. No plaintext digest or device label is sent.
use super::*;
use aes_siv::{KeyInit, siv::Aes256Siv};
use data_encoding::{BASE32_NOPAD, HEXLOWER};

pub(super) fn validate(name: &str) -> Result<&str> {
    let (stem, ext) = name.rsplit_once('.').ok_or(INVALID)?;
    if !crate::drive::transport::valid_name(name) {
        return Err(INVALID.into());
    }
    let ns = stem
        .split('-')
        .nth(1)
        .filter(|s| s.len() == 16)
        .ok_or(INVALID)?;
    match ext {
        "bundle" => {
            Tip::parse(name, ns)?;
        }
        "object" => {
            crate::drive::transport::object_digest(name, 1)?;
        }
        "origin" => {
            origin::parse(name).ok_or(INVALID)?;
        }
        _ => return Err(INVALID.into()),
    }
    Ok(ns)
}

// Encode each hexadecimal component with its nibble count. This fits even
// a two-parent commit under the SSH wire limit, without truncating fields.
fn pack(stem: &str) -> Result<Vec<u8>> {
    let mut packed = Vec::new();
    for part in stem.split('-') {
        packed.push(part.len().try_into().map_err(|_| INVALID)?);
        let mut hex = part.to_string();
        if part.len() % 2 == 1 {
            hex.push('0');
        }
        packed.extend(HEXLOWER.decode(hex.as_bytes()).map_err(|_| INVALID)?);
    }
    Ok(packed)
}

fn unpack(mut packed: &[u8]) -> Result<String> {
    let mut parts = Vec::new();
    while let Some((&count, rest)) = packed.split_first() {
        let count = count as usize;
        let (data, remaining) = rest.split_at_checked(count.div_ceil(2)).ok_or(INVALID)?;
        let mut hex = HEXLOWER.encode(data);
        if count == 0 || (count % 2 == 1 && hex.pop() != Some('0')) {
            return Err(INVALID.into());
        }
        parts.push(hex);
        packed = remaining;
    }
    Ok(parts.join("-"))
}

impl Key {
    pub(super) fn siv(&self) -> Aes256Siv {
        Aes256Siv::new((&*self.names).into())
    }

    pub fn wire_name(&self, name: &str) -> Result<String> {
        validate(name)?;
        let (stem, ext) = name.rsplit_once('.').ok_or(INVALID)?;
        let bytes = self
            .siv()
            .encrypt(["Sanxiu 05", ext], &pack(stem)?)
            .map_err(|_| INVALID)?;
        let wire = format!("05-{}.{ext}", BASE32_NOPAD.encode(&bytes));
        if !crate::vps::sealed_name(&wire) {
            return Err(INVALID.into());
        }
        Ok(wire)
    }

    pub fn logical_name(&self, wire: &str) -> Result<String> {
        if !crate::vps::sealed_name(wire) {
            return Err(INVALID.into());
        }
        let (encoded, ext) = wire[3..].rsplit_once('.').ok_or(INVALID)?;
        let encrypted = BASE32_NOPAD
            .decode(encoded.as_bytes())
            .map_err(|_| INVALID)?;
        let bytes = self
            .siv()
            .decrypt(["Sanxiu 05", ext], &encrypted)
            .map_err(|_| INVALID)?;
        let name = format!("{}.{ext}", unpack(&bytes)?);
        validate(&name)?;
        Ok(name)
    }

    pub fn marker(&self, space: &str) -> String {
        format!("04-{space}-{}.bundle", self.id)
    }
}
