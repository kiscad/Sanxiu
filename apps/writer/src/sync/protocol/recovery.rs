//! A write-ahead receipt is local only. A receipt alone authorizes nothing:
//! it must match the bound base, unmodified local digest and actual remote tip.
use super::*;

#[derive(Serialize, Deserialize, PartialEq)]
struct Receipt {
    key: String,
    base: String,
    local: String,
    name: String,
}

fn path(store: &WriterStore, settings: &Settings, base: &Base) -> Result<PathBuf> {
    let vault = store.db_path().parent().ok_or(DAMAGED)?;
    #[cfg(test)]
    let config = vault.join("test-receipt.json");
    #[cfg(not(test))]
    let config = Settings::path(vault)?;
    Ok(config.with_extension(format!(
        "{}.{}.pending",
        hash(settings.key()),
        base.revision
    )))
}

pub fn record(store: &WriterStore, settings: &Settings, local: &str, tip: &Tip) -> Result<()> {
    let file = path(store, settings, settings.base().ok_or(CHANGED)?)?;
    let record = Receipt {
        key: settings.key(),
        base: settings.base().ok_or(CHANGED)?.revision.clone(),
        local: local.into(),
        name: tip.name.clone(),
    };
    use std::os::unix::fs::DirBuilderExt;
    let dir = file.parent().ok_or(DAMAGED)?;
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(dir)
        .map_err(err)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(err)?;
    serde_json::to_writer(&mut tmp, &record).map_err(err)?;
    tmp.as_file().sync_all().map_err(err)?;
    tmp.persist(&file).map_err(err)?;
    File::open(dir).and_then(|f| f.sync_all()).map_err(err)
}

pub fn matches(
    store: &WriterStore,
    settings: &Settings,
    base: &Base,
    local: &str,
    history: &History,
) -> Result<bool> {
    let file = path(store, settings, base)?;
    // A stale or unreadable receipt can never grant permission to import
    // a version. Re-run the regular comparison and offer review if needed.
    let Some(receipt) = file
        .symlink_metadata()
        .ok()
        .filter(|m| m.is_file() && m.len() <= 32 * 1024)
        .and_then(|_| fs::read(file).ok())
        .and_then(|raw| serde_json::from_slice::<Receipt>(&raw).ok())
    else {
        return Ok(false);
    };
    Ok(receipt.key == settings.key()
        && receipt.base == base.revision
        && receipt.local == local
        && history.heads.len() == 1
        && history.descends_from(&hash(&receipt.name)[..32])
        && history
            .revisions
            .get(&hash(&receipt.name)[..32])
            .is_some_and(|t| t.name == receipt.name))
}

// The old base was just replaced durably. Failure to remove this optional
// receipt is harmless, since the next sync will use a different base.
pub(in crate::sync) fn acknowledged(store: &WriterStore, previous: &Settings) {
    if let Some(base) = previous.base()
        && let Ok(file) = path(store, previous, base)
    {
        let _ = fs::remove_file(file);
    }
}
