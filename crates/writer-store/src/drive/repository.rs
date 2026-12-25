//! Portable v2 repositories. A commit describes a *complete* state. Only
//! missing immutable blocks cross the wire. Reconstruction always passes
//! through the regular v1 decoder and never trusts remote paths or SQL.
use super::*;
use std::collections::BTreeSet;

pub const INDEX_VERSION: u32 = 2;
pub const MAX_INDEX: u64 = 16 * 1024 * 1024;
const ASSET_BLOCK: usize = 4 * 1024 * 1024;
const ROW_MIN: usize = 64 * 1024;
const ROW_MAX: usize = 512 * 1024;
const MAX_PARTS: usize = 160_000;
const BAD: &str = "Invalid repository index or object · 仓库清单或数据块校验失败";
type Result<T> = std::result::Result<T, String>;
fn error(e: impl std::fmt::Display) -> String {
    e.to_string()
}
fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn hex(s: &str, n: usize) -> bool {
    s.len() == n
        && s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    format: u32,
    namespace: String,
    parents: Vec<String>,
    created: i64,
    digest: String,
    rows: Vec<RowBlock>,
    assets: Vec<Asset>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RowBlock {
    sha256: String,
    bytes: u32,
    expanded: u32,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Asset {
    sha256: String,
    bytes: u64,
    blocks: Vec<String>,
}

/// Asset offsets are a local reuse hint, never an instruction to read a
/// supplied path. The returned bytes are authenticated regardless of source.
pub struct Block<'a> {
    pub sha256: &'a str,
    pub bytes: usize,
    pub asset: Option<(&'a str, u64)>,
}

pub fn object_name(namespace: &str, sha: &str) -> String {
    format!("02-{namespace}-{sha}.object")
}

/// Opening a repository in the vault picker must not initialize an empty
/// library.sqlite beside its commits. SSH would then refuse that repository.
/// Only examine names on first creation. A standalone export is allowed.
pub(crate) fn contains_repository_files(root: &Path) -> io::Result<bool> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some((version, rest)) = name.split_once('-') else {
            continue;
        };
        let Some((namespace, payload)) = rest.split_once('-') else {
            continue;
        };
        if !hex(namespace, 16) {
            continue;
        }
        match version {
            "01" | "04" if payload.ends_with(".bundle") => return Ok(true),
            "02" if payload.strip_suffix(".object").is_some_and(|s| hex(s, 64)) => return Ok(true),
            _ => (),
        }
    }
    Ok(false)
}

// A rolling fingerprint forgets the preceding bytes after 64 shifts. Local
// edits near the start of a library won't move all subsequent boundaries.
fn row_block(src: &mut impl io::BufRead) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut rolling = 0u64;
    while bytes.len() < ROW_MAX {
        let part = src.fill_buf()?;
        if part.is_empty() {
            break;
        }
        let mut end = false;
        let mut n = 0;
        for &b in &part[..part.len().min(ROW_MAX - bytes.len())] {
            let v = (u64::from(b) + 1).wrapping_mul(0x9e3779b97f4a7c15);
            rolling = rolling.wrapping_mul(2).wrapping_add(v ^ (v >> 23));
            n += 1;
            if bytes.len() + n >= ROW_MIN && rolling & 0x1ffff == 0 {
                end = true;
                break;
            }
        }
        bytes.extend_from_slice(&part[..n]);
        src.consume(n);
        if end {
            break;
        }
    }
    Ok(bytes)
}

/// Input is a freshly generated, fenced bundle. Keep small, attachment-free
/// snapshots self-contained. Larger snapshots publish a compact JSON index.
pub fn split(
    path: &Path,
    meta: &BundleManifest,
    namespace: &str,
    parents: &[String],
    mut put: impl FnMut(&str, &[u8], bool) -> Result<()>,
) -> Result<Option<Vec<u8>>> {
    let file = File::open(path).map_err(error)?;
    if file.metadata().map_err(error)?.len() != meta.bytes
        || meta.bytes > MAX_BUNDLE_BYTES
        || !hex(namespace, 16)
        || parents.len() > 2
        || parents.iter().any(|id| !hex(id, 32))
    {
        return Err(BAD.into());
    }
    let mut input = HashReader {
        input: BufReader::new(file).take(meta.bytes),
        hash: Sha256::new(),
    };
    let header: [u8; 37] = read(&mut input).map_err(error)?;
    let packed = u64::from_le_bytes(header[21..29].try_into().unwrap());
    let expanded = u64::from_le_bytes(header[29..37].try_into().unwrap());
    if &header[..13] != MAGIC
        || header[13..21] != meta.created_at_secs.to_le_bytes()
        || expanded > MAX_BUNDLE_BYTES
        || packed > MAX_BUNDLE_BYTES
        || meta.assets > MAX_PARTS as u64
    {
        return Err(BAD.into());
    }
    if meta.assets == 0 && expanded <= ROW_MIN as u64 {
        return Ok(None);
    }
    let mut index = Index {
        format: INDEX_VERSION,
        namespace: namespace.into(),
        parents: parents.to_vec(),
        created: meta.created_at_secs,
        digest: meta.digest.clone(),
        rows: vec![],
        assets: vec![],
    };
    let mut src = BufReader::new(
        ZlibDecoder::new(BufReader::new((&mut input).take(packed))).take(expanded + 1),
    );
    let mut digest = Sha256::new();
    let mut total = 0u64;
    loop {
        let raw = row_block(&mut src).map_err(error)?;
        if raw.is_empty() {
            break;
        }
        digest.update(&raw);
        total += raw.len() as u64;
        let mut z = ZlibEncoder::new(vec![], Compression::fast());
        z.write_all(&raw).map_err(error)?;
        let bytes = z.finish().map_err(error)?;
        let sha256 = hash(&bytes);
        put(&sha256, &bytes, true)?;
        index.rows.push(RowBlock {
            sha256,
            bytes: bytes.len() as u32,
            expanded: raw.len() as u32,
        });
        if index.rows.len() > MAX_PARTS {
            return Err(BAD.into());
        }
    }
    if total != expanded
        || src.into_inner().into_inner().total_in() != packed
        || format!("{:x}", digest.finalize()) != meta.digest
    {
        return Err(BAD.into());
    }
    let mut buf = vec![0; ASSET_BLOCK];
    for _ in 0..meta.assets {
        let bytes = u64::from_le_bytes(read(&mut input).map_err(error)?);
        if bytes > MAX_BUNDLE_BYTES {
            return Err(BAD.into());
        }
        let mut asset = Sha256::new();
        let mut blocks = vec![];
        let mut left = bytes;
        while left > 0 {
            let n = left.min(ASSET_BLOCK as u64) as usize;
            input.read_exact(&mut buf[..n]).map_err(error)?;
            asset.update(&buf[..n]);
            let sha = hash(&buf[..n]);
            put(&sha, &buf[..n], false)?;
            blocks.push(sha);
            left -= n as u64;
        }
        index.assets.push(Asset {
            sha256: format!("{:x}", asset.finalize()),
            bytes,
            blocks,
        });
    }
    let trailer = input.hash.clone().finalize();
    if input.input.limit() != 32
        || read::<32>(&mut input).map_err(error)?[..] != trailer[..]
        || format!("{:x}", input.hash.finalize()) != meta.sha256
    {
        return Err(BAD.into());
    }
    check(&index)?;
    let index = serde_json::to_vec(&index).map_err(error)?;
    if index.len() as u64 > MAX_INDEX {
        return Err(BAD.into());
    }
    Ok(Some(index))
}

fn check(index: &Index) -> Result<()> {
    if index.format != INDEX_VERSION
        || !hex(&index.namespace, 16)
        || !hex(&index.digest, 64)
        || index.parents.len() > 2
        || index.parents.iter().any(|s| !hex(s, 32))
        || index.rows.is_empty()
        || index.rows.len() > MAX_PARTS
        || index.assets.len() > MAX_PARTS
    {
        return Err(BAD.into());
    }
    let mut expanded = 0;
    for row in &index.rows {
        if !hex(&row.sha256, 64)
            || !(1..=ROW_MAX * 2).contains(&(row.bytes as usize))
            || !(1..=ROW_MAX).contains(&(row.expanded as usize))
        {
            return Err(BAD.into());
        }
        expanded += u64::from(row.expanded);
        if expanded > MAX_BUNDLE_BYTES {
            return Err(BAD.into());
        }
    }
    let mut total = 0;
    let mut seen = BTreeSet::new();
    for asset in &index.assets {
        if !hex(&asset.sha256, 64)
            || asset.bytes > MAX_BUNDLE_BYTES
            || !seen.insert(&asset.sha256)
            || asset.bytes.div_ceil(ASSET_BLOCK as u64) != asset.blocks.len() as u64
            || asset.blocks.iter().any(|s| !hex(s, 64))
        {
            return Err(BAD.into());
        }
        total += 8 + asset.bytes;
        if total > MAX_BUNDLE_BYTES {
            return Err(BAD.into());
        }
    }
    Ok(())
}

/// Return every repository object referenced by a validated v2 manifest.
/// Callers must also verify the manifest's outer hash and the payloads
/// before using this set to determine which blocks have lost their last owner.
pub fn referenced_objects(
    raw: &[u8],
    namespace: &str,
    parents: &[String],
) -> Result<BTreeSet<String>> {
    if raw.len() as u64 > MAX_INDEX {
        return Err(BAD.into());
    }
    let index: Index = serde_json::from_slice(raw).map_err(error)?;
    check(&index)?;
    if index.namespace != namespace || index.parents != parents {
        return Err(BAD.into());
    }
    Ok(index
        .rows
        .into_iter()
        .map(|r| r.sha256)
        .chain(index.assets.into_iter().flat_map(|a| a.blocks))
        .map(|sha| object_name(namespace, &sha))
        .collect())
}

fn load(
    block: Block<'_>,
    fetch: &mut impl FnMut(&Block<'_>) -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    let bytes = fetch(&block)?;
    if bytes.len() != block.bytes || hash(&bytes) != block.sha256 {
        return Err(BAD.into());
    }
    Ok(bytes)
}

/// Rebuild a standalone v1 file without depending on identical zlib output
/// across platforms. Validate the full logical digest and every asset again.
pub fn assemble(
    raw: &[u8],
    namespace: &str,
    parents: &[String],
    output: &Path,
    mut fetch: impl FnMut(&Block<'_>) -> Result<Vec<u8>>,
) -> Result<BundleManifest> {
    if raw.len() as u64 > MAX_INDEX {
        return Err(BAD.into());
    }
    let index: Index = serde_json::from_slice(raw).map_err(|_| BAD)?;
    check(&index)?;
    if index.namespace != namespace || index.parents != parents {
        return Err(BAD.into());
    }
    let directory = parent(output);
    let assets: u64 = index.assets.iter().map(|asset| asset.bytes + 8).sum();
    let rows: u64 = index.rows.iter().map(|row| u64::from(row.expanded)).sum();
    // The assembled file coexists with the vault used to verify it.
    space::require(&[
        (Area::Output, directory, assets + rows),
        (Area::Temp, &std::env::temp_dir(), assets + 2 * rows),
    ])
    .map_err(error)?;
    let mut file = NamedTempFile::new_in(directory).map_err(error)?;
    file.write_all(MAGIC).map_err(error)?;
    file.write_all(&index.created.to_le_bytes())
        .map_err(error)?;
    file.write_all(&[0; 16]).map_err(error)?;
    let mut z = ZlibEncoder::new(BufWriter::new(&mut file), Compression::fast());
    let mut digest = Sha256::new();
    let mut expanded = 0u64;
    for row in &index.rows {
        let bytes = load(
            Block {
                sha256: &row.sha256,
                bytes: row.bytes as usize,
                asset: None,
            },
            &mut fetch,
        )?;
        let mut decoder = ZlibDecoder::new(bytes.as_slice()).take(u64::from(row.expanded) + 1);
        let mut buf = vec![];
        decoder.read_to_end(&mut buf).map_err(error)?;
        if buf.len() != row.expanded as usize
            || decoder.into_inner().total_in() != bytes.len() as u64
        {
            return Err(BAD.into());
        }
        digest.update(&buf);
        expanded += buf.len() as u64;
        z.write_all(&buf).map_err(error)?;
    }
    z.finish().map_err(error)?.flush().map_err(error)?;
    if format!("{:x}", digest.finalize()) != index.digest {
        return Err(BAD.into());
    }
    let end = file.stream_position().map_err(error)?;
    file.seek(SeekFrom::Start(21)).map_err(error)?;
    file.write_all(&(end - 37).to_le_bytes()).map_err(error)?;
    file.write_all(&expanded.to_le_bytes()).map_err(error)?;
    file.seek(SeekFrom::Start(end)).map_err(error)?;
    let mut size = end + 32;
    for asset in &index.assets {
        size += asset.bytes + 8;
        if size > MAX_BUNDLE_BYTES {
            return Err(BAD.into());
        }
        file.write_all(&asset.bytes.to_le_bytes()).map_err(error)?;
        let mut sha = Sha256::new();
        for (i, id) in asset.blocks.iter().enumerate() {
            let offset = i as u64 * ASSET_BLOCK as u64;
            let bytes = load(
                Block {
                    sha256: id,
                    bytes: (asset.bytes - offset).min(ASSET_BLOCK as u64) as usize,
                    asset: Some((&asset.sha256, offset)),
                },
                &mut fetch,
            )?;
            sha.update(&bytes);
            file.write_all(&bytes).map_err(error)?;
        }
        if format!("{:x}", sha.finalize()) != asset.sha256 {
            return Err(BAD.into());
        }
    }
    let mut sha = Sha256::new();
    io::copy(&mut File::open(file.path()).map_err(error)?, &mut sha).map_err(error)?;
    file.write_all(&sha.finalize()).map_err(error)?;
    file.as_file().sync_all().map_err(error)?;
    let meta = VaultBundle::verify(file.path(), MAX_BUNDLE_BYTES).map_err(error)?;
    if meta.digest != index.digest || meta.created_at_secs != index.created {
        return Err(BAD.into());
    }
    file.persist_noclobber(output).map_err(error)?;
    File::open(directory)
        .and_then(|d| d.sync_all())
        .map_err(error)?;
    Ok(meta)
}
