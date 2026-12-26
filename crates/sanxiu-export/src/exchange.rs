//! I03 TextBundle v1/v2 reader/writer & I06 Native Lossless Library Exchange Bundle
//! with path-traversal protection, asset SHA-256 verification, and per-field fidelity reporting (T14).

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Component, Path, PathBuf};
use thiserror::Error;
use sanxiu_core::{GroupId, InlineObject, Revision, SheetId, SheetSnapshot, model::AssetMetadata};
pub mod markdown;

#[derive(Debug, Error)]
pub enum ExchangeError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unsafe path rejected: {0}")]
    UnsafePath(String),
    #[error("missing required file in bundle: {0}")]
    MissingFile(String),
    #[error("asset checksum mismatch for {0}")]
    ChecksumMismatch(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FidelityStatus {
    Exact,
    Transformed,
    SourceAbsent,
    Skipped,
    Unsupported,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportItemReport {
    pub source_id: String,
    pub status: FidelityStatus,
    pub details: Vec<String>,
}

fn validate_safe_relative_path(rel: &Path) -> Result<(), ExchangeError> {
    if rel.is_absolute() {
        return Err(ExchangeError::UnsafePath(rel.display().to_string()));
    }
    for comp in rel.components() {
        match comp {
            Component::Normal(_) => {}
            _ => return Err(ExchangeError::UnsafePath(rel.display().to_string())),
        }
    }
    Ok(())
}

/// I06: Native Lossless Library Exchange Bundle (`manifest.json`, `sheets/<id>.json`, `assets/<sha256>`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExchangeManifest {
    pub schema: u32,
    pub source_library_id: String,
    pub sheet_order: Vec<String>,
    #[serde(default)]
    pub sheet_checksums: BTreeMap<String, String>,
    pub asset_checksums: BTreeMap<String, usize>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub asset_metadata: BTreeMap<String, AssetMetadata>,
    /// Populated from the checksummed sheet records only.
    #[serde(skip)]
    pub unbound_asset_uris: BTreeMap<SheetId, Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExchangeSheetRecord {
    pub id: SheetId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<i64>,
    pub group_id: GroupId,
    pub rev: Revision,
    pub markup: String,
    pub material: bool,
    pub favorite: bool,
    pub source: String,
    pub objects: Vec<InlineObject>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unbound_asset_uris: Vec<String>,
}

/// I06: Export sheets + binary assets into a lossless exchange directory bundle.
pub fn export_native_exchange_bundle(
    out_dir: impl AsRef<Path>,
    source_library_id: &str,
    sheets: &[SheetSnapshot],
    assets: &HashMap<String, Vec<u8>>,
) -> Result<ExchangeManifest, ExchangeError> {
    export_native_exchange_bundle_with_metadata(
        out_dir,
        source_library_id,
        sheets,
        assets,
        BTreeMap::new(),
        BTreeMap::new(),
    )
}

/// Metadata is optional for legacy exports and pending editor attachments.
/// Blobs are always addressed by their verified content hash.
pub fn export_native_exchange_bundle_with_metadata(
    out_dir: impl AsRef<Path>,
    source_library_id: &str,
    sheets: &[SheetSnapshot],
    assets: &HashMap<String, Vec<u8>>,
    asset_metadata: BTreeMap<String, AssetMetadata>,
    unbound_asset_uris: BTreeMap<SheetId, Vec<String>>,
) -> Result<ExchangeManifest, ExchangeError> {
    if let Some(hash) = asset_metadata.keys().find(|k| !assets.contains_key(*k)) {
        return Err(ExchangeError::MissingFile(hash.clone()));
    }
    let root = out_dir.as_ref();
    fs::create_dir_all(root.join("sheets"))?;
    fs::create_dir_all(root.join("assets"))?;

    let mut sheet_order = Vec::with_capacity(sheets.len());
    let mut sheet_checksums = BTreeMap::new();
    for snap in sheets {
        let rec = ExchangeSheetRecord {
            id: snap.id.clone(),
            created_at: snap.created_at,
            group_id: snap.group_id.clone(),
            rev: snap.rev,
            markup: snap.markup.clone(),
            material: snap.material,
            favorite: snap.favorite,
            source: snap.text_string(),
            objects: snap.objects.clone(),
            unbound_asset_uris: unbound_asset_uris
                .get(&snap.id)
                .cloned()
                .unwrap_or_default(),
        };
        let filename = format!("{}.json", snap.id.0);
        validate_safe_relative_path(Path::new(&filename))?;
        let data = serde_json::to_vec_pretty(&rec)?;
        if snap.id.0.is_empty()
            || Path::new(&filename).components().count() != 1
            || sheet_checksums
                .insert(snap.id.0.clone(), sha256_hex(&data))
                .is_some()
        {
            return Err(ExchangeError::UnsafePath(filename));
        }
        fs::write(root.join("sheets").join(filename), data)?;
        sheet_order.push(snap.id.0.clone());
    }

    let mut asset_checksums = BTreeMap::new();
    for (sha, bytes) in assets {
        validate_safe_relative_path(Path::new(sha))?;
        let actual = sha256_hex(bytes);
        if &actual != sha {
            return Err(ExchangeError::ChecksumMismatch(sha.clone()));
        }
        fs::write(root.join("assets").join(sha), bytes)?;
        asset_checksums.insert(sha.clone(), bytes.len());
    }

    let manifest = ExchangeManifest {
        schema: 1,
        source_library_id: source_library_id.to_string(),
        sheet_order,
        sheet_checksums,
        asset_checksums,
        asset_metadata,
        unbound_asset_uris,
    };
    fs::write(
        root.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest)?,
    )?;
    Ok(manifest)
}

pub type ImportedExchangeBundle = (
    ExchangeManifest,
    Vec<SheetSnapshot>,
    HashMap<String, Vec<u8>>,
);

/// I06: Import a native lossless exchange bundle, verifying all asset SHA-256 hashes and order.
pub fn import_native_exchange_bundle(
    in_dir: impl AsRef<Path>,
) -> Result<ImportedExchangeBundle, ExchangeError> {
    let root = in_dir.as_ref();
    let read = |path: PathBuf| -> Result<Vec<u8>, ExchangeError> {
        if !path.symlink_metadata()?.is_file() {
            return Err(ExchangeError::UnsafePath(path.display().to_string()));
        }
        Ok(fs::read(path)?)
    };
    let mut manifest: ExchangeManifest =
        serde_json::from_slice(&read(root.join("manifest.json"))?)?;
    if manifest.schema != 1
        || manifest
            .asset_metadata
            .keys()
            .any(|k| !manifest.asset_checksums.contains_key(k))
        || !root.join("sheets").symlink_metadata()?.is_dir()
        || !root.join("assets").symlink_metadata()?.is_dir()
        || (!manifest.sheet_checksums.is_empty()
            && manifest.sheet_checksums.len() != manifest.sheet_order.len())
    {
        return Err(ExchangeError::UnsafePath(
            "invalid exchange manifest or directory".into(),
        ));
    }
    let mut seen = std::collections::HashSet::new();

    let mut sheets = Vec::with_capacity(manifest.sheet_order.len());
    for sid in &manifest.sheet_order {
        let rel = PathBuf::from(format!("{sid}.json"));
        validate_safe_relative_path(&rel)?;
        if sid.is_empty() || rel.components().count() != 1 || !seen.insert(sid) {
            return Err(ExchangeError::UnsafePath(sid.clone()));
        }
        let raw = read(root.join("sheets").join(rel))?;
        if !manifest.sheet_checksums.is_empty()
            && manifest.sheet_checksums.get(sid) != Some(&sha256_hex(&raw))
        {
            return Err(ExchangeError::ChecksumMismatch(sid.clone()));
        }
        let rec: ExchangeSheetRecord = serde_json::from_slice(&raw)?;
        if &rec.id.0 != sid {
            return Err(ExchangeError::ChecksumMismatch(sid.clone()));
        }
        if !rec.unbound_asset_uris.is_empty() {
            if manifest.sheet_checksums.is_empty() {
                return Err(ExchangeError::ChecksumMismatch(sid.clone()));
            }
            manifest
                .unbound_asset_uris
                .insert(rec.id.clone(), rec.unbound_asset_uris);
        }
        let mut snap = SheetSnapshot::new(rec.id, rec.group_id, &rec.source);
        snap.created_at = rec.created_at;
        snap.rev = rec.rev;
        snap.markup = rec.markup;
        snap.material = rec.material;
        snap.favorite = rec.favorite;
        snap.objects = rec.objects;
        sheets.push(snap);
    }

    let mut assets = HashMap::new();
    for (sha, expected_len) in &manifest.asset_checksums {
        validate_safe_relative_path(Path::new(sha))?;
        if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ExchangeError::UnsafePath(sha.clone()));
        }
        let bytes = read(root.join("assets").join(sha))?;
        if bytes.len() != *expected_len || sha256_hex(&bytes) != *sha {
            return Err(ExchangeError::ChecksumMismatch(sha.clone()));
        }
        assets.insert(sha.clone(), bytes);
    }

    Ok((manifest, sheets, assets))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    format!("{:x}", h.finalize())
}
