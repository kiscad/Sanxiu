//! Explicit provenance for a URL-less paste. The old edition and all its
//! anchors remain immutable. The same event history used for image delivery
//! relates the original edition to its copy with an address.
use super::*;

fn fingerprint(source: &str, revision: &str, address: &str) -> Result<String> {
    Ok(digest(&serde_json::to_vec(&(
        "attach_url",
        source,
        revision,
        address,
    ))?))
}

pub(super) fn public_address(raw: &str) -> Result<(String, String)> {
    let unsafe_url = || invalid("请填写公开的 HTTP 或 HTTPS 原文地址");
    let address = cleaned_url(raw.trim())
        .filter(|s| !s.is_empty())
        .ok_or_else(unsafe_url)?;
    let url = Url::parse(&address).map_err(|_| unsafe_url())?;
    match url.host() {
        Some(url::Host::Domain(domain)) => {
            let host = domain.trim_end_matches('.');
            if !host.contains('.')
                || host.ends_with(".internal")
                || host.ends_with(".lan")
                || host.ends_with(".home.arpa")
                || host.ends_with(".localdomain")
            {
                return Err(unsafe_url());
            }
            if matches!(host, "t.co" | "t.cn" | "bit.ly") {
                return Err(invalid("短链无法确认出处，请填写展开后的原文地址"));
            }
        }
        Some(url::Host::Ipv4(ip))
            if ip.is_documentation()
                || ip.is_broadcast()
                || ip.octets()[0] == 0
                || ip.octets()[0] >= 240
                || (ip.octets()[0] == 100 && (64..=127).contains(&ip.octets()[1]))
                || (ip.octets()[0] == 198 && (18..=19).contains(&ip.octets()[1])) =>
        {
            return Err(unsafe_url());
        }
        Some(url::Host::Ipv6(ip))
            if ip.segments()[0] >> 13 != 1 || ip.segments()[..2] == [0x2001, 0xdb8] =>
        {
            return Err(unsafe_url());
        }
        _ => {}
    }
    Ok((address, infer(&url).to_owned()))
}

impl CaptureStore {
    /// Attach an explicit public original to an existing URL-less edition.
    /// No fetch, merge, content replacement or implicit URL change.
    pub fn attach_url(
        &self,
        source: &str,
        revision: &str,
        url: &str,
        request_id: &str,
    ) -> Result<Receipt> {
        let request = if request_id.is_empty() {
            uuid()
        } else {
            request_id.to_owned()
        };
        if !key(&request) {
            return Err(invalid("invalid capture request ID"));
        }
        let (address, platform) = public_address(url)?;
        let hash = fingerprint(source, revision, &address)?;
        self.write(|db| {
            let identity: String = db
                .query_row(
                    "SELECT identity FROM sources WHERE id=? AND trashed=0",
                    [source],
                    |r| r.get(0),
                )
                .optional()?
                .ok_or_else(absent)?;
            if let Some(prior) = replay(db, &request, &hash)? {
                if prior.source_id != source {
                    return Err(absent());
                }
                return Ok(prior);
            }
            if !identity.starts_with("local:")
                || !db
                    .prepare("SELECT 1 FROM visible WHERE source=? AND id=? AND url=''")?
                    .exists(params![source, revision])?
            {
                return Err(invalid("当前资料已有出处或版本已变化，请重新打开核对"));
            }
            let mut input = payload(db, revision)?;
            if !input.url.is_empty() {
                return Err(invalid("不能更换已有出处"));
            }
            input.url = address;
            input.platform = platform;
            check_payload(input.clone())?;
            let new_key = source_key(&input).ok_or_else(|| invalid("请填写展开后的原文地址"))?;
            let conflict = || invalid("此出处已属于另一条资料，请打开原条目核对或手动关联");
            if db.prepare("SELECT 1 FROM sources WHERE identity=?")?.exists([&new_key])?
                || db.prepare("SELECT 1 FROM revisions r JOIN events e ON e.revision=r.id
                               JOIN sources s ON s.id=r.source
                               WHERE e.undone=0 AND r.source<>? AND r.url=?
                                 AND s.identity NOT GLOB 'separate:*' ")?
                    .exists(params![source, input.url])?
            {
                return Err(conflict());
            }
            // Earlier v1 builds keyed X /i/web/status URLs by their literal URL.
            if new_key.starts_with("x:") {
                let mut stmt = db.prepare(
                    "SELECT substr(identity,3) FROM sources WHERE identity GLOB 'x:http*/i/web/status/*'",
                )?;
                for row in stmt.query_map([], |r| r.get::<_, String>(0))? {
                    let legacy = CaptureInput {
                        url: row?,
                        platform: "x".into(),
                        ..Default::default()
                    };
                    if source_key(&legacy).as_ref() == Some(&new_key) {
                        return Err(conflict());
                    }
                }
            }
            let blobs = self.blobs()?;
            for b in input.blocks.iter().filter(|b| !b.image.is_empty()) {
                if !blobs.verify_blob(&b.image)? {
                    return Err(invalid("原图缺失或损坏，请先核对资料"));
                }
            }
            let linked = record(db, source, &input, &request, &hash, "")?;
            db.execute("INSERT INTO event_history VALUES(?,?)", params![request, revision])?;
            db.execute(
                "UPDATE sources SET identity=?1,
                 reading=CASE WHEN reading=?2 THEN ?3 ELSE reading END WHERE id=?4",
                params![new_key, revision, linked.revision_id, source],
            )?;
            Ok(linked)
        })
    }
}

pub(super) fn undo_binding(db: &Connection, r: &Receipt) -> Result<()> {
    // A later ordinary collection or supplement can still own the address.
    // Never free the address of a source originally collected with a URL.
    db.execute("UPDATE sources SET identity='local:'||id WHERE id=?1 AND identity NOT LIKE 'local:%'
        AND (SELECT url FROM revisions WHERE source=?1 ORDER BY seq LIMIT 1)=''
        AND NOT EXISTS (SELECT 1 FROM events e JOIN revisions v ON e.revision=v.id WHERE e.source=?1 AND e.undone=0 AND v.url<>'')", [&r.source_id])?;
    // Only the address changed, so an in-progress reader can keep the same
    // text coordinates on the original edition, even if a quote pins the copy.
    db.execute("UPDATE sources SET reading=base.id FROM event_history h JOIN revisions base ON base.id=h.revision
        WHERE sources.id=?1 AND sources.reading=?2 AND h.request=?3 AND base.url='' AND base.id<>?2 AND (SELECT url FROM revisions WHERE id=?2)<>''
        AND NOT EXISTS(SELECT 1 FROM events WHERE revision=?2 AND undone=0)",
        params![r.source_id,r.revision_id,r.request_id])?;
    Ok(())
}

// The v1 schema already records an event's editions. For mixed histories,
// require evidence that each attached URL came from the exact URL-less
// rendition, not merely another article with matching text or title.
pub(in crate::capture) fn verify_bindings(
    db: &Connection,
) -> Result<std::collections::HashSet<String>> {
    use std::collections::HashSet;
    let mut mixed = HashSet::new();
    let mut sources = db.prepare(
        "SELECT s.id,s.identity FROM sources s JOIN revisions r ON r.source=s.id
          GROUP BY s.id HAVING min(r.url)='' AND max(r.url)<>''",
    )?;
    for row in sources.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (source, identity) = row?;
        let broken = || invalid("invalid capture URL history");
        if !db.query_row(
            "SELECT url='' FROM revisions WHERE source=? ORDER BY seq LIMIT 1",
            [&source],
            |r| r.get::<_, bool>(0),
        )? {
            return Err(broken());
        }
        let mut proofs = HashSet::new();
        let mut stmt = db.prepare(
            "SELECT e.request,e.digest,b.id,v.url FROM events e
            JOIN revisions v ON v.id=e.revision JOIN event_history h ON h.request=e.request
            JOIN revisions b ON b.id=h.revision WHERE e.source=? AND b.url='' AND v.url<>''",
        )?;
        for row in stmt.query_map([&source], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })? {
            let (request, hash, base, url) = row?;
            let mut original = payload(db, &base)?;
            (original.url, original.platform) = public_address(&url)?;
            if original.url != url
                || fingerprint(&source, &base, &url)? != hash
                || !db
                    .prepare(
                        "SELECT 1 FROM event_history h JOIN revisions r ON r.id=h.revision
                     WHERE h.request=? AND r.digest=?",
                    )?
                    .exists(params![request, digest(&serde_json::to_vec(&original)?)])?
            {
                return Err(broken());
            }
            proofs.insert(source_key(&original).ok_or_else(broken)?);
        }
        let mut bound = false;
        let mut stmt = db.prepare(
            "SELECT r.url,r.platform,EXISTS(SELECT 1 FROM events e
                WHERE e.source=r.source AND e.revision=r.id AND e.undone=0)
             FROM revisions r WHERE r.source=? AND r.url<>''",
        )?;
        for row in stmt.query_map([&source], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, bool>(2)?,
            ))
        })? {
            let (url, platform, live) = row?;
            let key = source_key(&CaptureInput {
                url,
                platform,
                ..Default::default()
            })
            .ok_or_else(broken)?;
            if !proofs.contains(&key) || (live && key != identity) {
                return Err(broken());
            }
            bound |= live;
        }
        if !bound && identity != format!("local:{source}") {
            return Err(broken());
        }
        mixed.insert(source);
    }
    Ok(mixed)
}
