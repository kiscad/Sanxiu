//! Optional provenance for display. A repository operator can remove or
//! forge labels. They never participate in commit identity or authorization.
use super::*;

pub(super) fn parse(name: &str) -> Option<(&str, &str, &str)> {
    let body = name.strip_prefix("03-")?.strip_suffix(".origin")?;
    let (space, rest) = body.split_once('-')?;
    let (revision, device) = rest.split_once('-')?;
    for (part, len) in [(space, 16), (revision, 32), (device, 12)] {
        if part.len() != len
            || !part
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        {
            return None;
        }
    }
    Some((space, revision, device))
}

pub(super) fn device(vault: &Path, space: &str) -> Result<String> {
    // The local binding key includes the vault UUID, its path digest and inode.
    // Scope the label to a sync name. Never publish a login, hostname or path.
    let id = VaultBundle::sync_origin_id(vault).map_err(err)?;
    let binding = Settings::binding_key(vault, &id)?;
    Ok(hash(format!("sanxiu-origin-v1/{space}/{binding}"))[..12].to_owned())
}

pub(super) fn publish(tx: &Transfer<'_>, tip: &Tip) -> Result<()> {
    let id = device(tx.store.db_path().parent().ok_or(DAMAGED)?, tx.space)?;
    let name = format!("03-{}-{}-{id}.origin", tx.space, tip.id());
    let mut marker = tempfile::NamedTempFile::new().map_err(err)?;
    marker.write_all(name.as_bytes()).map_err(err)?;
    tx.remote.upload(marker.path(), &name)
}

impl Settings {
    pub(in crate::sync) fn device_label(&self, vault: &Path) -> Option<String> {
        device(vault, &self.namespace()).ok()
    }
}
