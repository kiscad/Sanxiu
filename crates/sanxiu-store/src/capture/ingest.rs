//! Boundary for browser, paste, and later image delivery. No network access.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{ImageDecoder, ImageFormat, ImageReader, Limits};
use std::{collections::HashMap, io::Cursor};
use url::Url;

pub(super) const IMAGE_LIMIT: usize = 12 << 20;
const TOTAL: usize = 64 << 20;
const BODY_LIMIT: usize = 4 << 20;
const FORMAT_LIMIT: usize = 20_000;

pub(super) fn key(s: &str) -> bool {
    (1..=128).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-:".contains(&b))
}

fn unsafe_param(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [
        "token",
        "signature",
        "password",
        "secret",
        "credential",
        "session",
        "authorization",
        "unsubscribe",
        "api_key",
        "apikey",
        "x-amz-",
        "x-goog-",
        "email",
        "access_key",
        "ticket",
    ]
    .iter()
    .any(|k| name.contains(k))
        || name.starts_with("auth_")
        || name.starts_with("auth-")
        || matches!(
            name.as_str(),
            "auth" | "key" | "sig" | "sid" | "code" | "jwt"
        )
}
fn tracking(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.starts_with("utm_")
        || matches!(
            name.as_str(),
            "fbclid" | "gclid" | "msclkid" | "mc_cid" | "mc_eid"
        )
}
fn host_is_private(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(d)) => {
            let d = d.trim_end_matches('.');
            matches!(d, "localhost" | "localhost.localdomain")
                || d.ends_with(".localhost")
                || d.ends_with(".local")
        }
        Some(url::Host::Ipv4(ip)) => {
            ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_unspecified()
                || ip.is_multicast()
        }
        Some(url::Host::Ipv6(ip)) => {
            ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_unique_local()
                || ip.is_unicast_link_local()
                || ip.is_multicast()
                || ip.to_ipv4_mapped().is_some()
        }
        None => true,
    }
}
fn cleaned_url(s: &str) -> Option<String> {
    if s.is_empty() {
        return Some(String::new());
    }
    if s.len() > 8192 || s.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let mut u = Url::parse(s).ok()?;
    if !matches!(u.scheme(), "http" | "https")
        || !u.username().is_empty()
        || u.password().is_some()
        || host_is_private(&u)
    {
        return None;
    }
    let path = u.path().to_ascii_lowercase();
    if path.contains("unsubscribe")
        || path.contains("/magic-link/")
        || path.contains("/account/login")
        || u.fragment().is_some_and(|fragment| {
            url::form_urlencoded::parse(fragment.as_bytes()).any(|(key, value)| {
                unsafe_param(&key)
                    || value.contains('@')
                    || (value.contains('=') && unsafe_param(&value))
            })
        })
    {
        return None;
    }
    // Keep surviving query bytes byte-for-byte. Re-encoding '+' or changing
    // parameter order can change a legitimate signed or versioned address.
    if let Some(query) = u.query() {
        let filtered = query
            .split('&')
            .filter(|part| {
                let Some((key, value)) = url::form_urlencoded::parse(part.as_bytes()).next() else {
                    return false;
                };
                !tracking(&key)
                    && !unsafe_param(&key)
                    && !value.contains('@')
                    && !(value.contains('=') && unsafe_param(&value))
            })
            .collect::<Vec<_>>()
            .join("&");
        u.set_query((!filtered.is_empty()).then_some(&filtered));
    }
    let normalized = u.to_string();
    (normalized.len() <= 8192).then_some(normalized)
}

// Treat prose as inert text. Remove private URLs even when a share message
// includes a second copy of the link. Preserve spacing and code indentation.
pub(super) fn clean(s: &str, limit: usize) -> Result<String> {
    if s.len() > limit {
        return Err(invalid("capture field too large · 字段超限"));
    }
    let mut text = s.replace("\r\n", "\n").replace('\r', "\n");
    text.retain(|c| !c.is_control() || matches!(c, '\n' | '\t'));
    let lower = text.to_ascii_lowercase();
    if lower.contains("://") {
        let mut out = String::with_capacity(text.len());
        let mut pos = 0;
        for (at, _) in lower.match_indices("://") {
            if at < pos {
                continue;
            }
            let start = text[..at]
                .rfind(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '+' | '-' | '.'))
                .map_or(0, |i| i + text[i..].chars().next().unwrap().len_utf8());
            let scheme = &lower[start..at];
            if !matches!(scheme, "http" | "https" | "asset" | "writer-local" | "file") {
                continue;
            }
            let end = text[at + 3..]
                .find(|c: char| c.is_whitespace() || "<>\"'()[]，。；）".contains(c))
                .map_or(text.len(), |i| at + 3 + i);
            out.push_str(&text[pos..start]);
            let raw = &text[start..end];
            match cleaned_url(raw) {
                Some(value) if raw.contains('?') => out.push_str(&value),
                Some(_) => out.push_str(raw),
                None => out.push_str("[链接已移除]"),
            }
            pos = end;
        }
        out.push_str(&text[pos..]);
        text = out;
    }
    if text.len() > limit {
        return Err(invalid("capture field too large"));
    }
    Ok(text)
}
fn infer(url: &Url) -> &'static str {
    let h = url.domain().unwrap_or_default().trim_end_matches('.');
    let within = |name: &str| {
        h == name
            || h.strip_suffix(name)
                .is_some_and(|prefix| prefix.ends_with('.'))
    };
    if within("x.com") || within("twitter.com") {
        "x"
    } else if within("weibo.cn") || within("weibo.com") {
        "weibo"
    } else if within("substack.com") {
        "substack"
    } else {
        "web"
    }
}
pub(super) fn source_key(input: &CaptureInput) -> Option<String> {
    if let Ok(u) = Url::parse(&input.url) {
        let p: Vec<_> = u.path().trim_matches('/').split('/').collect();
        let numeric =
            |s: &str| !s.is_empty() && s.len() <= 32 && s.bytes().all(|b| b.is_ascii_digit());
        match (infer(&u), p.as_slice()) {
            ("x", [_, "status", id, ..] | ["i", "web", "status", id, ..]) if numeric(id) => {
                return Some(format!("x:{id}"));
            }
            ("weibo", ["status" | "detail", id]) if key(id) => return Some(format!("weibo:{id}")),
            ("weibo", [user, id]) if numeric(user) && key(id) => {
                return Some(format!("weibo:{id}"));
            }
            _ => {}
        }
        // Opaque redirections do not establish two saved originals as equal.
        if !matches!(u.domain(), Some("t.co" | "t.cn" | "bit.ly")) {
            return Some(format!("{}:{}", input.platform, input.url));
        }
    }
    None
}

fn check_relationships(blocks: &[Block]) -> Result<()> {
    let mut parents = HashMap::new();
    for block in blocks
        .iter()
        .filter(|b| b.kind == "post" && !b.post_id.is_empty())
    {
        if parents
            .insert(block.post_id.as_str(), block.parent_id.as_str())
            .is_some()
        {
            return Err(invalid("duplicate post identity · 帖子标识重复"));
        }
    }
    for mut next in parents.keys().copied() {
        for depth in 0..=128 {
            let Some(parent) = parents.get(next) else {
                break;
            };
            if depth == 128 {
                return Err(invalid("cyclic or deeply nested posts"));
            }
            next = parent;
        }
    }
    Ok(())
}
fn normalize(input: &mut CaptureInput, new_copy: bool) -> Result<()> {
    input.url =
        cleaned_url(input.url.trim()).ok_or_else(|| invalid("unsafe URL · 请检查来源地址"))?;
    let inferred = Url::parse(&input.url)
        .ok()
        .map(|u| infer(&u))
        .unwrap_or("web");
    if input.platform.is_empty() || inferred != "web" {
        input.platform = inferred.into();
    }
    if !matches!(input.platform.as_str(), "web" | "x" | "substack" | "weibo") {
        return Err(invalid("unknown capture platform"));
    }
    input.title = clean(input.title.trim(), 4096)?;
    input.author = clean(input.author.trim(), 1024)?;
    input.published = clean(input.published.trim(), 256)?;
    if input.blocks.is_empty() && !input.text.trim().is_empty() {
        let text = clean(&input.text, BODY_LIMIT)?;
        input.blocks = text
            .split("\n\n")
            .filter(|p| !p.trim().is_empty())
            .take(FORMAT_LIMIT + 1)
            .map(|p| Block {
                kind: "paragraph".into(),
                text: p.to_string(),
                ..Default::default()
            })
            .collect();
    }
    input.text.clear();
    if input.blocks.len() > FORMAT_LIMIT || input.gaps.len() > 100 {
        return Err(invalid("too many capture blocks"));
    }
    for gap in &mut input.gaps {
        *gap = clean(gap, 1024)?;
    }
    let mut body = false;
    let mut images = 0;
    for b in &mut input.blocks {
        b.text = clean(&b.text, BODY_LIMIT)?;
        b.url = cleaned_url(b.url.trim()).unwrap_or_default();
        b.author = clean(b.author.trim(), 1024)?;
        b.published = clean(b.published.trim(), 256)?;
        if !matches!(
            b.kind.as_str(),
            "paragraph"
                | "heading"
                | "quote"
                | "code"
                | "list"
                | "table"
                | "footnote"
                | "formula"
                | "post"
                | "image"
                | "gap"
                | "link"
        ) || !matches!(
            b.relation.as_str(),
            "" | "original" | "continuation" | "reply" | "quote" | "repost" | "comment"
        ) || [&b.post_id, &b.parent_id]
            .iter()
            .any(|s| !s.is_empty() && !key(s))
        {
            return Err(invalid("invalid capture block or relationship"));
        }
        if b.kind == "image" {
            images += 1;
            b.url.clear();
            if !b.image.is_empty() && !crate::assets::valid_hash(&b.image) {
                return Err(invalid("invalid image hash"));
            }
        } else if !b.image.is_empty() {
            return Err(invalid("unexpected image field"));
        }
        if !matches!(b.kind.as_str(), "image" | "gap") && !b.text.trim().is_empty() {
            body = true;
        }
    }
    if images > 100 {
        return Err(invalid("too many capture images"));
    }
    check_relationships(&input.blocks)?;
    threads::prepare(input, new_copy)?;
    if input.blocks.len() > FORMAT_LIMIT {
        return Err(invalid("too many capture blocks"));
    }
    let partial = !input.gaps.is_empty() || input.blocks.iter().any(|b| b.kind == "gap");
    if !body && images == 0 {
        if input.url.is_empty() {
            return Err(invalid("empty capture · 请输入正文或网址"));
        }
        input.scope = "link".into();
    } else if input.scope.is_empty() || (input.scope == "full" && (partial || !body)) {
        input.scope = "partial".into();
    }
    if !matches!(
        input.scope.as_str(),
        "link" | "selection" | "partial" | "preview" | "full"
    ) || (input.scope == "link" && (body || images > 0))
    {
        return Err(invalid("capture scope does not match input"));
    }
    if input.title.is_empty() {
        input.title = input
            .blocks
            .iter()
            .find(|b| !matches!(b.kind.as_str(), "gap" | "image") && !b.text.trim().is_empty())
            .map(|b| b.text.trim())
            .filter(|t| !t.is_empty())
            .unwrap_or(&input.url)
            .chars()
            .take(96)
            .collect();
        input.title = clean(input.title.trim(), 4096)?;
        if input.title.is_empty() {
            input.title = "图片".into();
        }
    }
    if serde_json::to_vec(input)?.len() > BODY_LIMIT {
        return Err(invalid("capture body exceeds 4 MiB"));
    }
    Ok(())
}

pub(super) fn validate_image(bytes: &[u8]) -> bool {
    if bytes.is_empty() || bytes.len() > IMAGE_LIMIT {
        return false;
    }
    let Ok(mut reader) = ImageReader::new(Cursor::new(bytes)).with_guessed_format() else {
        return false;
    };
    let Some(ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP) = reader.format() else {
        return false;
    };
    // Animated content needs separate validation of every frame and timeline.
    if (reader.format() == Some(ImageFormat::Png) && bytes.windows(4).any(|v| v == b"acTL"))
        || (reader.format() == Some(ImageFormat::WebP) && bytes.windows(4).any(|v| v == b"ANIM"))
    {
        return false;
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(128 << 20);
    reader.limits(limits);
    let Ok(decoder) = reader.into_decoder() else {
        return false;
    };
    let (w, h) = decoder.dimensions();
    if w == 0
        || h == 0
        || u64::from(w) * u64::from(h) > 24_000_000
        || decoder.total_bytes() > 96 << 20
    {
        return false;
    }
    image::DynamicImage::from_decoder(decoder).is_ok()
}

pub(super) fn payload(db: &Connection, id: &str) -> Result<CaptureInput> {
    let (json, hash): (String, String) = db
        .query_row(
            "SELECT payload,digest FROM revisions WHERE id=?",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or_else(absent)?;
    if json.len() > BODY_LIMIT || digest(json.as_bytes()) != hash {
        return Err(invalid("damaged reading copy"));
    }
    Ok(serde_json::from_str(&json)?)
}
pub(super) fn stats(input: &CaptureInput) -> (usize, usize, i64, String, String) {
    let total = input.blocks.iter().filter(|b| b.kind == "image").count();
    let saved = input.blocks.iter().filter(|b| !b.image.is_empty()).count();
    let rank = match input.scope.as_str() {
        "full" => 5,
        "partial" => 4,
        "selection" => 3,
        "preview" => 2,
        _ => 1,
    };
    let score = rank * 1000 - (total - saved) as i64;
    let preview = input
        .blocks
        .iter()
        .find(|b| !b.text.trim().is_empty() && !matches!(b.kind.as_str(), "image" | "gap"))
        .map(|b| b.text.chars().take(160).collect())
        .unwrap_or_default();
    let mut folded = format!("{}\n{}\n{}", input.title, input.author, input.url).to_lowercase();
    for b in &input.blocks {
        folded.push('\n');
        folded.push_str(&b.author.to_lowercase());
        folded.push('\n');
        folded.push_str(&b.text.to_lowercase());
    }
    (total - saved, saved, score, preview, folded)
}
pub(super) fn check_payload(mut input: CaptureInput) -> Result<()> {
    let old = input.clone();
    normalize(&mut input, false)?;
    if input != old || !input.request_id.is_empty() || !input.note.is_empty() {
        return Err(invalid("untrusted reading copy"));
    }
    Ok(())
}
fn version(db: &Connection, source: &str, input: &CaptureInput) -> Result<(String, bool)> {
    let json = serde_json::to_string(input)?;
    if json.len() > BODY_LIMIT {
        return Err(invalid("capture body exceeds 4 MiB"));
    }
    let hash = digest(json.as_bytes());
    if let Some(id) = db
        .query_row(
            "SELECT id FROM revisions WHERE source=? AND digest=?",
            params![source, hash],
            |r| r.get(0),
        )
        .optional()?
    {
        return Ok((id, true));
    }
    let id = uuid();
    let (missing, saved, score, preview, folded) = stats(input);
    db.execute(
        "INSERT INTO revisions(id,source,digest,payload,title,author,published,platform,url,scope,preview,folded,created,score,missing,saved)
        VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        params![
            id,
            source,
            hash,
            json,
            input.title,
            input.author,
            input.published,
            input.platform,
            input.url,
            input.scope,
            preview,
            folded,
            now(),
            score,
            missing,
            saved
        ],
    )?;
    for (slot, b) in input
        .blocks
        .iter()
        .enumerate()
        .filter(|(_, b)| !b.image.is_empty())
    {
        db.execute(
            "INSERT INTO images VALUES(?,?,?)",
            params![id, slot, b.image],
        )?;
    }
    Ok((id, false))
}
pub(super) fn receipt(db: &Connection, request: &str) -> Result<Option<Receipt>> {
    Ok(db
        .query_row(
            "SELECT e.request,e.source,e.revision,r.scope,r.missing,r.saved,e.duplicate,e.undone
        FROM events e JOIN revisions r ON r.id=e.revision WHERE e.request=?",
            [request],
            |r| {
                Ok(Receipt {
                    request_id: r.get(0)?,
                    source_id: r.get(1)?,
                    revision_id: r.get(2)?,
                    scope: r.get(3)?,
                    missing_images: r.get(4)?,
                    saved_images: r.get(5)?,
                    duplicate: r.get(6)?,
                    undone: r.get(7)?,
                })
            },
        )
        .optional()?)
}
fn publish(dir: &Path, images: &[(String, Vec<u8>)]) -> Result<()> {
    if images.is_empty() {
        return Ok(());
    }
    space::require_output(
        dir,
        images.iter().map(|(_, bytes)| bytes.len() as u64).sum(),
    )?;
    let blobs = AssetStore::new(dir.join("blobs"))?;
    for (hash, bytes) in images {
        if blobs.write_blob(bytes)?.0 != *hash {
            return Err(invalid("capture image changed"));
        }
    }
    Ok(())
}

mod provenance;
pub(super) use provenance::verify_bindings;

fn replay(db: &Connection, request: &str, request_hash: &str) -> Result<Option<Receipt>> {
    if let Some(prev) = db
        .query_row(
            "SELECT digest FROM events WHERE request=?",
            [request],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    {
        if prev != request_hash {
            return Err(invalid("conflicting capture request ID"));
        }
        return receipt(db, request);
    }
    if db
        .prepare("SELECT 1 FROM retired WHERE request=?")?
        .exists([request])?
    {
        return Err(invalid("capture was cleared · 已清除的请求不可重放"));
    }
    Ok(None)
}

fn record(
    db: &Connection,
    source: &str,
    input: &CaptureInput,
    request: &str,
    request_hash: &str,
    note: &str,
) -> Result<Receipt> {
    let (revision, duplicate) = version(db, source, input)?;
    db.execute(
        "INSERT INTO events(request,digest,source,revision,created,note,duplicate) VALUES(?,?,?,?,?,?,?)",
        params![request, request_hash, source, revision, now(), note, duplicate],
    )?;
    db.execute(
        "INSERT INTO event_history VALUES(?,?)",
        params![request, revision],
    )?;
    db.execute(
        "UPDATE sources SET last_event=(SELECT seq FROM events WHERE request=?) WHERE id=?",
        params![request, source],
    )?;
    receipt(db, request)?.ok_or_else(absent)
}

// Old unbound copies and undone URLs are not destinations for a later
// supplement. Retain the original URL only where there is no live event.
fn supplement_target(db: &Connection, source: &str, requested: &str) -> Result<(String, String)> {
    db.query_row(
        "SELECT r.url,r.platform FROM sources s JOIN revisions r ON r.source=s.id
         WHERE s.id=?1 AND s.trashed=0 AND (
           EXISTS(SELECT 1 FROM events e WHERE e.source=s.id AND e.revision=r.id AND e.undone=0)
           OR (r.seq=(SELECT min(seq) FROM revisions WHERE source=s.id)
               AND NOT EXISTS(SELECT 1 FROM events WHERE source=s.id AND undone=0)))
         AND (?2='' OR r.url=?2)
         ORDER BY r.url='' ASC,r.seq LIMIT 1",
        params![source, requested],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()?
    .ok_or_else(|| invalid("capture target changed · 资料已移除或来源地址不符"))
}

// A shared list page identifies neither an individual post nor its author.
// Keep its exact public URL as provenance without assigning ownership of
// the canonical single-article key. Every revision must match this binding.
pub(super) fn separate_identity(source: &str, input: &CaptureInput) -> Result<String> {
    let rejected = || invalid("independent collection requires a public web article");
    let (address, platform) = provenance::public_address(&input.url)?;
    if input.platform != "web" || platform != "web" || address != input.url || input.scope == "link"
    {
        return Err(rejected());
    }
    let u = Url::parse(&address).map_err(|_| rejected())?;
    let host = u.domain().unwrap_or_default().trim_end_matches('.');
    if ["t.co", "t.cn", "substackcdn.com", "substack.net"]
        .iter()
        .any(|name| host == *name || host.strip_suffix(name).is_some_and(|s| s.ends_with('.')))
    {
        return Err(rejected());
    }
    Ok(format!("separate:{source}:{}", digest(address.as_bytes())))
}

#[derive(Clone, Copy)]
enum Destination<'a> {
    Canonical,
    Separate,
    Supplement(&'a str),
}

impl CaptureStore {
    pub fn save(&self, input: CaptureInput) -> Result<Receipt> {
        self.save_for(Destination::Canonical, input)
    }

    /// A confirmed choice from a page containing multiple articles. This
    /// flag belongs to the browser envelope, never to the reading copy.
    pub fn save_separate(&self, input: CaptureInput) -> Result<Receipt> {
        if input.platform != "web"
            || !matches!(
                input.scope.as_str(),
                "selection" | "partial" | "full" | "preview"
            )
        {
            return Err(invalid("invalid separate capture mode"));
        }
        self.save_for(Destination::Separate, input)
    }

    /// Explicitly add a complete reading copy to an existing source. This
    /// never concatenates editions, moves marks, or changes a URL. The caller
    /// supplies all retained blocks and image bytes, just as for `save`.
    pub fn supplement(&self, source: &str, input: CaptureInput) -> Result<Receipt> {
        self.save_for(Destination::Supplement(source), input)
    }

    fn save_for(&self, destination: Destination<'_>, mut input: CaptureInput) -> Result<Receipt> {
        let target = match destination {
            Destination::Supplement(source) => Some(source),
            _ => None,
        };
        if input.request_id.is_empty() {
            input.request_id = uuid();
        }
        if !key(&input.request_id) {
            return Err(invalid("invalid capture request ID"));
        }
        if input.blocks.len() > FORMAT_LIMIT
            || input.blocks.iter().filter(|b| b.kind == "image").count() > 100
        {
            return Err(invalid("too many capture blocks or images"));
        }
        let mut hasher = Sha256::new();
        if let Some(source) = target {
            // Domain-separate explicit supplements from ordinary browser
            // requests, including when two unlinked sources share a payload.
            serde_json::to_writer(&mut hasher, &("supplement", source, &input))?;
            let requested = cleaned_url(input.url.trim())
                .ok_or_else(|| invalid("unsafe URL · 请检查来源地址"))?;
            let (url, platform) = self.read(|db| supplement_target(db, source, &requested))?;
            if !input.platform.is_empty() && input.platform != platform {
                return Err(invalid("capture platform changed · 补录不能更换平台"));
            }
            input.url = url;
            input.platform = platform;
        } else if matches!(destination, Destination::Separate) {
            serde_json::to_writer(&mut hasher, &("separate", &input))?;
        } else {
            serde_json::to_writer(&mut hasher, &input)?;
        }
        let request_hash = format!("{:x}", hasher.finalize());
        let request = std::mem::take(&mut input.request_id);
        let note = clean(input.note.trim(), 4096)?;
        input.note.clear();
        let mut bytes_left = TOTAL;
        let mut images = Vec::new();
        for b in &mut input.blocks {
            if !b.image.is_empty() {
                if b.kind != "image" {
                    return Err(invalid("unexpected image payload"));
                }
                let raw = std::mem::take(&mut b.image);
                if raw.len() <= IMAGE_LIMIT * 4 / 3 + 4
                    && let Ok(data) = STANDARD.decode(raw)
                    && data.len() <= bytes_left
                    && validate_image(&data)
                {
                    bytes_left -= data.len();
                    b.image = digest(&data);
                    images.push((b.image.clone(), data));
                }
            }
        }
        normalize(&mut input, true)?;
        if !matches!(destination, Destination::Canonical)
            && !input.blocks.iter().any(|b| {
                !b.image.is_empty()
                    || (!matches!(b.kind.as_str(), "gap" | "image") && !b.text.trim().is_empty())
            })
        {
            return Err(invalid("empty supplement · 请补录正文、选段或图片"));
        }
        self.write(|db| {
            // Recheck the binding inside the same transaction that publishes
            // the revision. A concurrent purge/undo must not recreate a source.
            if let Some(source) = target
                && supplement_target(db, source, &input.url)?
                    != (input.url.clone(), input.platform.clone())
            {
                return Err(absent());
            }
            if let Some(prior) = replay(db, &request, &request_hash)? {
                if target.is_some_and(|source| source != prior.source_id) {
                    return Err(invalid("capture request source changed"));
                }
                return Ok(prior);
            }
            let source = if let Some(source) = target {
                source.to_owned()
            } else if matches!(destination, Destination::Separate) {
                let source = uuid();
                let identity = separate_identity(&source, &input)?;
                db.execute(
                    "INSERT INTO sources(id,identity) VALUES(?,?)",
                    params![source, identity],
                )?;
                source
            } else {
                let identity = source_key(&input).unwrap_or_else(|| format!("local:{}", uuid()));
                db.execute(
                    "INSERT OR IGNORE INTO sources(id,identity) VALUES(?,?)",
                    params![uuid(), identity],
                )?;
                let (source, trashed): (String, bool) = db.query_row(
                    "SELECT id,trashed FROM sources WHERE identity=?",
                    [identity],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                if trashed {
                    return Err(invalid(
                        "restore this source before adding content · 请先恢复已回收的资料",
                    ));
                }
                source
            };
            publish(&self.dir, &images)?;
            record(db, &source, &input, &request, &request_hash, &note)
        })
    }
    pub fn receipt(&self, request: &str) -> Result<Option<Receipt>> {
        self.read(|db| receipt(db, request))
    }
    /// Slots are absolute block indexes returned by `get`, including any
    /// inline gap markers. A filled slot cannot change its content hash.
    pub fn complete_images(&self, request: &str, images: &[(usize, Vec<u8>)]) -> Result<Receipt> {
        if images.len() > 100 {
            return Err(invalid("too many capture images"));
        }
        let mut remaining = TOTAL;
        let mut validated = Vec::new();
        for (slot, bytes) in images {
            if bytes.len() <= remaining && validate_image(bytes) {
                remaining -= bytes.len();
                validated.push((*slot, digest(bytes), bytes));
            }
        }
        if validated.is_empty() {
            return Err(invalid(
                "no valid image · 没有可用图片，请选择有效的 JPEG、PNG 或静态 WebP",
            ));
        }
        self.write(|db| {
            let r = receipt(db, request)?.ok_or_else(absent)?;
            if r.undone
                || db
                    .prepare("SELECT 1 FROM sources WHERE id=? AND trashed=1")?
                    .exists([&r.source_id])?
            {
                return Err(invalid("capture cancelled or trashed"));
            }
            let mut input = payload(db, &r.revision_id)?;
            let mut blobs = Vec::new();
            for (slot, hash, bytes) in validated {
                let b = input
                    .blocks
                    .get_mut(slot)
                    .filter(|b| b.kind == "image")
                    .ok_or_else(|| invalid("incorrect image slot"))?;
                if !b.image.is_empty() && b.image != hash {
                    return Err(invalid("image slot already filled"));
                }
                b.image = hash.clone();
                blobs.push((hash, bytes.clone()));
            }
            publish(&self.dir, &blobs)?;
            let store = self.blobs()?;
            let mut total = 0;
            for b in input.blocks.iter().filter(|b| !b.image.is_empty()) {
                total += store.path_for(&b.image).metadata()?.len();
                if total > TOTAL as u64 {
                    return Err(invalid("capture image size limit"));
                }
            }
            let (id, _) = version(db, &r.source_id, &input)?;
            if id == r.revision_id {
                return Ok(r);
            }
            db.execute(
                "UPDATE events SET revision=? WHERE request=?",
                params![id, request],
            )?;
            db.execute(
                "INSERT OR IGNORE INTO event_history VALUES(?,?)",
                params![request, id],
            )?;
            receipt(db, request)?.ok_or_else(absent)
        })
    }
    pub fn add_note(&self, request: &str, note: &str) -> Result<()> {
        let note = clean(note.trim(), 4096)?;
        self.write(|db| {
            let old: String = db
                .query_row(
                    "SELECT note FROM events WHERE request=? AND undone=0",
                    [request],
                    |r| r.get(0),
                )
                .optional()?
                .ok_or_else(absent)?;
            // A transport retry may span several lines, and a later addition
            // may already follow it. Require a boundary at both ends.
            if !note.is_empty() && !format!("\n{old}\n").contains(&format!("\n{note}\n")) {
                let next = if old.is_empty() {
                    note
                } else {
                    format!("{old}\n{note}")
                };
                if next.len() > 16384 {
                    return Err(invalid("capture note too long"));
                }
                db.execute(
                    "UPDATE events SET note=? WHERE request=?",
                    params![next, request],
                )?;
            }
            Ok(())
        })
    }
    pub fn undo(&self, request: &str) -> Result<()> {
        self.write(|db| {
            let r = receipt(db, request)?.ok_or_else(absent)?;
            if r.undone {
                return Ok(());
            }
            db.execute("UPDATE events SET undone=1,note='' WHERE request=?", [request])?;
            provenance::undo_binding(db, &r)?;
            db.execute("UPDATE sources SET last_event=coalesce((SELECT max(seq) FROM events WHERE source=?1 AND undone=0),0) WHERE id=?1", [&r.source_id])?;
            db.execute(
                "UPDATE sources SET trashed=1 WHERE id=?1 AND NOT EXISTS(SELECT 1 FROM events WHERE source=?1 AND undone=0)
                AND NOT EXISTS(SELECT 1 FROM anchors a JOIN revisions r ON r.id=a.revision WHERE r.source=?1)",
                [r.source_id],
            )?;
            Ok(())
        })
    }
}
