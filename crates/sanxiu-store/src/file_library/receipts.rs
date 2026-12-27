//! Local replay evidence. The publishing writer clones a ledger, mutates the
//! candidate, then publishes its journal in the same root as the new notes.
//! No ledger operation alone makes a request durable.
use super::{Result, format::digest, invalid};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

pub const RETAIN_DELIVERED: usize = 64;
const LEGACY_RETAIN_DELIVERED: usize = 4096;
const PAGE: usize = 64;
const MAX_JSON: usize = 64 << 20;
const KIND: &str = "sanxiu-receipts";

#[cfg(test)]
mod tests;

/// Independent edit streams use Some(sheet_id), structural requests use None.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Key {
    pub instance: String,
    pub session: u64,
    // A missing lane must not silently deserialize as a structural operation.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub lane: Option<String>,
    pub number: u64,
}

/// The digest is over the entire caller intent, including target and preimage.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub key: Key,
    pub digest: String,
    pub base: u64,
    pub sequence: u64,
    pub revisions: BTreeMap<String, u64>,
    pub created: Vec<String>,
}

fn is_digest(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn add(a: u64, b: u64) -> Result<u64> {
    a.checked_add(b)
        .ok_or_else(|| invalid("receipt counter overflow"))
}

impl Key {
    fn stream(&self) -> &str {
        self.lane.as_deref().unwrap_or_default()
    }

    fn check(&self, header: &Journal) -> Result<()> {
        if self.instance != header.instance
            || self.session == 0
            || self.session > header.issued
            || self.lane.as_deref() == Some("")
            || self.number == 0
        {
            return Err(invalid("invalid operation identity or instance"));
        }
        Ok(())
    }
}

impl Receipt {
    fn check(&self, header: &Journal) -> Result<()> {
        self.key.check(header)?;
        let valid_result = match &self.key.lane {
            Some(id) => {
                self.created.is_empty()
                    && self.revisions.len() == 1
                    && self.revisions.get(id) == Some(&add(self.base, 1)?)
            }
            None => add(self.base, 1)? == self.sequence,
        };
        if !is_digest(&self.digest)
            || self.sequence < 2
            || !valid_result
            || self.revisions.keys().any(String::is_empty)
            || self.created.iter().any(String::is_empty)
        {
            return Err(invalid("invalid receipt"));
        }
        Ok(())
    }
}

// Outstanding results are contiguous in storage, not necessarily in request
// number. Acknowledging 12 before 11 can never authorize skipping 11.
#[derive(Clone, Default, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    last: u64,
    through: u64,
    pending: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    format: u8,
    kind: String,
    instance: String,
    issued: u64,
    // Previously issued numbers absent from this map are permanently closed.
    active: BTreeMap<u64, BTreeMap<String, Cursor>>,
    retired: u64,
    acknowledged: u64,
    last_sequence: u64,
    pages: Vec<Value>,
}

/// Copy only a touched page. Immutable references are cached in the page
/// itself, so neither appending nor confirming rewrites the remaining window.
#[derive(Clone, Default, Debug)]
struct Page {
    entries: Vec<Receipt>,
    reference: Option<Value>,
}

#[derive(Clone, Default, Debug)]
struct Pages(Vec<Arc<Page>>);

impl Pages {
    fn len(&self) -> usize {
        self.0
            .last()
            .map_or(0, |p| (self.0.len() - 1) * PAGE + p.entries.len())
    }

    fn read(&self, pos: usize) -> &Receipt {
        &self.0[pos / PAGE].entries[pos % PAGE]
    }

    fn writable(&mut self, page: usize) -> &mut Vec<Receipt> {
        let page = Arc::make_mut(&mut self.0[page]);
        page.reference = None;
        &mut page.entries
    }

    fn put(&mut self, pos: usize, row: Receipt) {
        if pos == self.len() {
            if pos.is_multiple_of(PAGE) {
                self.0.push(Arc::default());
            }
            self.writable(pos / PAGE).push(row);
        } else {
            self.writable(pos / PAGE)[pos % PAGE] = row;
        }
    }

    fn swap_remove(&mut self, pos: usize) -> Receipt {
        let tail = self.0.len() - 1;
        let last = self.writable(tail).pop().unwrap();
        if self.0[tail].entries.is_empty() {
            self.0.pop();
        }
        if pos == self.len() {
            last
        } else {
            std::mem::replace(&mut self.writable(pos / PAGE)[pos % PAGE], last)
        }
    }

    fn entries(&self) -> impl Iterator<Item = &Receipt> {
        self.0.iter().flat_map(|p| &p.entries)
    }
}

#[derive(Clone, Debug)]
pub struct Ledger {
    header: Arc<Journal>,
    delivered: Pages,
    waiting: Pages,
    positions: Arc<BTreeMap<Key, usize>>,
}

impl Ledger {
    pub fn new(instance: &str) -> Self {
        Self {
            header: Arc::new(Journal {
                format: 1,
                kind: KIND.into(),
                instance: instance.into(),
                issued: 0,
                active: BTreeMap::new(),
                retired: 0,
                acknowledged: 0,
                last_sequence: 0,
                pages: Vec::new(),
            }),
            delivered: Pages::default(),
            waiting: Pages::default(),
            positions: Arc::default(),
        }
    }

    /// Make this reservation durable before exposing the session to a client.
    pub fn begin(&mut self) -> Result<u64> {
        if self.header.instance.is_empty() {
            return Err(invalid("empty receipt instance"));
        }
        let header = Arc::make_mut(&mut self.header);
        header.issued = add(header.issued, 1)?;
        header.active.insert(header.issued, BTreeMap::new());
        Ok(header.issued)
    }

    pub fn active_sessions(&self) -> Vec<u64> {
        self.header.active.keys().copied().collect()
    }

    /// Only the owner of the current writer lease may authorize a fresh
    /// request. An active session loaded after a crash is for recovery.
    pub fn next(&self, session: u64, lane: Option<&str>) -> Result<Key> {
        if lane == Some("") {
            return Err(invalid("empty edit stream"));
        }
        let streams = self
            .header
            .active
            .get(&session)
            .ok_or_else(|| invalid("closed or unknown session"))?;
        let last = streams.get(lane.unwrap_or_default()).map_or(0, |c| c.last);
        Ok(Key {
            instance: self.header.instance.clone(),
            session,
            lane: lane.map(str::to_owned),
            number: add(last, 1)?,
        })
    }

    fn is_next(&self, key: &Key) -> bool {
        self.header.active.get(&key.session).is_some_and(|streams| {
            let last = streams.get(key.stream()).map_or(0, |c| c.last);
            last.checked_add(1) == Some(key.number)
        })
    }

    /// None is reserved for the next operation. Compacted, skipped, foreign
    /// and closed keys never become new work. Known outcomes can still be
    /// queried after the originating session has closed.
    pub fn lookup(&self, key: &Key, digest: &str) -> Result<Option<Receipt>> {
        key.check(&self.header)?;
        if !is_digest(digest) {
            return Err(invalid("invalid request digest"));
        }
        if self.is_next(key) {
            return Ok(None);
        }
        let outcome = self
            .positions
            .get(key)
            .map(|&pos| self.waiting.read(pos))
            .or_else(|| self.delivered.entries().find(|row| row.key == *key))
            .ok_or_else(|| {
                invalid("expired, closed or out-of-order request; reconcile the saved note")
            })?;
        if outcome.digest != digest {
            return Err(invalid("conflicting request payload or preimage"));
        }
        Ok(Some(outcome.clone()))
    }

    /// Apply only to the unpublished candidate. Failure consumes no number.
    pub fn record(&mut self, receipt: Receipt) -> Result<()> {
        receipt.check(&self.header)?;
        if !self.is_next(&receipt.key) || receipt.sequence < self.header.last_sequence {
            return Err(invalid("non-contiguous request or stale commit"));
        }
        let header = Arc::make_mut(&mut self.header);
        let key = &receipt.key;
        let cursor = header
            .active
            .get_mut(&key.session)
            .unwrap()
            .entry(key.stream().into())
            .or_default();
        cursor.last = key.number;
        cursor.pending += 1;
        header.last_sequence = receipt.sequence;
        let pos = self.waiting.len();
        Arc::make_mut(&mut self.positions).insert(key.clone(), pos);
        self.waiting.put(pos, receipt);
        Ok(())
    }

    /// The caller asserts that the result has been reliably delivered and no
    /// retry or recovery draft still needs this record. Late delivery cannot
    /// evict another request which has yet to be confirmed.
    pub fn ack(&mut self, key: &Key) -> Result<()> {
        key.check(&self.header)?;
        let Some(&pos) = self.positions.get(key) else {
            if self.delivered.entries().any(|r| r.key == *key) {
                return Ok(());
            }
            return Err(invalid("unknown or expired acknowledgement"));
        };
        let count = add(self.header.acknowledged, 1)?;
        let positions = Arc::make_mut(&mut self.positions);
        positions.remove(key);
        let row = self.waiting.swap_remove(pos);
        if pos < self.waiting.len() {
            let moved = &self.waiting.read(pos).key;
            *positions.get_mut(moved).unwrap() = pos;
        }
        let header = Arc::make_mut(&mut self.header);
        let cursor = header
            .active
            .get_mut(&key.session)
            .unwrap()
            .get_mut(key.stream())
            .unwrap();
        cursor.pending -= 1;
        if key.number == cursor.through + 1 {
            cursor.through = pending_numbers(positions, key)
                .next()
                .map_or(cursor.last, |n| n - 1);
        }
        self.delivered
            .put(header.acknowledged as usize % RETAIN_DELIVERED, row);
        header.acknowledged = count;
        Ok(())
    }

    pub fn close(&mut self, session: u64) -> Result<()> {
        let streams = self
            .header
            .active
            .get(&session)
            .ok_or_else(|| invalid("closed or unknown session"))?;
        let mut retired = self.header.retired;
        for cursor in streams.values() {
            if cursor.pending != 0 {
                return Err(invalid("session has undelivered receipts"));
            }
            retired = add(retired, cursor.last)?;
        }
        let header = Arc::make_mut(&mut self.header);
        header.active.remove(&session);
        header.retired = retired;
        Ok(())
    }

    pub fn pending(&self) -> Vec<Receipt> {
        let mut rows: Vec<_> = self.waiting.entries().cloned().collect();
        rows.sort_unstable_by(|a, b| (a.sequence, &a.key).cmp(&(b.sequence, &b.key)));
        rows
    }

    /// A maintenance caller can warn about a backlog without copying it.
    pub fn pending_count(&self) -> usize {
        self.waiting.len()
    }

    /// Immutable pages contain full metadata, never the request's text or
    /// attachment bytes. Return only direct references to keep GC bounded.
    pub fn save(&mut self, mut put: impl FnMut(&[u8]) -> Result<Value>) -> Result<Value> {
        let mut pages = Vec::with_capacity(self.delivered.0.len() + self.waiting.0.len());
        for page in self.delivered.0.iter().chain(&self.waiting.0) {
            if let Some(reference) = &page.reference {
                pages.push(reference.clone());
            } else {
                let data = serde_json::to_vec(&page.entries)?;
                if data.len() > MAX_JSON {
                    return Err(invalid("oversized receipt page"));
                }
                let reference = put(&data)?;
                check_page_ref(&reference, &data)?;
                pages.push(reference);
            }
        }
        let mut journal = serde_json::to_value(self.header.as_ref())?;
        for (page, reference) in self
            .delivered
            .0
            .iter_mut()
            .chain(&mut self.waiting.0)
            .zip(&pages)
        {
            if page.reference.is_none() {
                Arc::make_mut(page).reference = Some(reference.clone());
            }
        }
        journal["pages"] = Value::Array(pages);
        Ok(journal)
    }

    pub fn load(
        instance: &str,
        journal: &Value,
        mut get: impl FnMut(&Value) -> Result<Vec<u8>>,
    ) -> Result<Self> {
        let mut header: Journal = serde_json::from_value(journal.clone())?;
        if header.format != 1
            || header.kind != KIND
            || header.instance != instance
            || instance.is_empty()
            || serde_json::to_value(&header)? != *journal
        {
            return Err(invalid("unsupported or foreign receipt journal"));
        }
        let mut total = header.retired;
        let mut pending = 0;
        for (&session, streams) in &header.active {
            if session == 0 || session > header.issued {
                return Err(invalid("invalid receipt session"));
            }
            for cursor in streams.values() {
                if cursor.last == 0
                    || cursor.through > cursor.last
                    || cursor.pending > cursor.last - cursor.through
                {
                    return Err(invalid("invalid receipt cursor"));
                }
                total = add(total, cursor.last)?;
                pending = add(pending, cursor.pending)?;
            }
        }
        if total != add(header.acknowledged, pending)?
            || (total == 0 && header.last_sequence != 0)
            || (total > 0 && header.last_sequence < 2)
            || (header.retired > 0 && header.issued == header.active.len() as u64)
        {
            return Err(invalid("inconsistent receipt totals"));
        }
        let pending = usize::try_from(pending).map_err(|_| invalid("too many pending receipts"))?;
        let pending_pages = pending.div_ceil(PAGE);
        let current_delivered = header.acknowledged.min(RETAIN_DELIVERED as u64) as usize;
        let legacy_delivered = header.acknowledged.min(LEGACY_RETAIN_DELIVERED as u64) as usize;
        let delivered_count =
            if header.pages.len() == current_delivered.div_ceil(PAGE) + pending_pages {
                current_delivered
            } else if header.pages.len() == legacy_delivered.div_ceil(PAGE) + pending_pages {
                legacy_delivered
            } else {
                return Err(invalid("receipt page count mismatch"));
            };
        let mut refs = std::mem::take(&mut header.pages).into_iter();
        let mut known = BTreeSet::new();
        let mut positions = BTreeMap::new();
        let mut closed = 0;
        let mut read_pages = |count: usize, waiting: bool| -> Result<Pages> {
            let mut pages = Pages::default();
            for start in (0..count).step_by(PAGE) {
                let reference = refs.next().unwrap();
                check_page_location(&reference)?;
                let bytes = get(&reference)?;
                check_page_ref(&reference, &bytes)?;
                let entries: Vec<Receipt> = serde_json::from_slice(&bytes)?;
                if entries.len() != PAGE.min(count - start) {
                    return Err(invalid("receipt page length mismatch"));
                }
                for (offset, row) in entries.iter().enumerate() {
                    row.check(&header)?;
                    let key = &row.key;
                    if row.sequence > header.last_sequence || !known.insert(key.clone()) {
                        return Err(invalid("duplicate or future receipt"));
                    }
                    if let Some(streams) = header.active.get(&key.session) {
                        if !streams.get(key.stream()).is_some_and(|c| {
                            key.number <= c.last && (!waiting || key.number > c.through)
                        }) {
                            return Err(invalid("receipt outside stream boundaries"));
                        }
                    } else {
                        closed += 1;
                        if waiting || key.number > header.retired || closed > header.retired {
                            return Err(invalid("invalid closed session receipt"));
                        }
                    }
                    if waiting {
                        positions.insert(key.clone(), start + offset);
                    }
                }
                pages.0.push(Arc::new(Page {
                    entries,
                    reference: Some(reference),
                }));
            }
            Ok(pages)
        };
        let mut delivered = read_pages(delivered_count, false)?;
        let waiting = read_pages(pending, true)?;
        if delivered_count > RETAIN_DELIVERED {
            // Legacy v0.1.0/v0.1.1 vault with a 4096-entry delivered window:
            // keep the most recent RETAIN_DELIVERED entries in ring-buffer FIFO order
            // so the next atomic publish compacts delivered receipts down to 1 page.
            let mut rows: Vec<Receipt> = delivered.entries().cloned().collect();
            rows.sort_unstable_by(|a, b| (a.sequence, &a.key).cmp(&(b.sequence, &b.key)));
            let keep = rows.split_off(rows.len() - RETAIN_DELIVERED);
            let mut ring: Vec<Option<Receipt>> = vec![None; RETAIN_DELIVERED];
            let base = (header.acknowledged as usize) % RETAIN_DELIVERED;
            for (i, row) in keep.into_iter().enumerate() {
                ring[(base + i) % RETAIN_DELIVERED] = Some(row);
            }
            let mut compacted = Pages::default();
            for chunk in ring.chunks_mut(PAGE) {
                let entries: Vec<Receipt> = chunk.iter_mut().map(|r| r.take().unwrap()).collect();
                compacted.0.push(Arc::new(Page {
                    entries,
                    reference: None,
                }));
            }
            delivered = compacted;
        }
        // Count pending rows per stream as well as checking each gap. A
        // missing result must never be mistaken for a valid acknowledgement.
        for (&session, streams) in &header.active {
            for (lane, cursor) in streams {
                let key = Key {
                    instance: instance.into(),
                    session,
                    lane: (!lane.is_empty()).then(|| lane.clone()),
                    number: 0,
                };
                let mut numbers = pending_numbers(&positions, &key).peekable();
                if numbers.peek().map_or(cursor.last, |n| n - 1) != cursor.through
                    || numbers.count() as u64 != cursor.pending
                {
                    return Err(invalid("receipt delivery frontier mismatch"));
                }
            }
        }
        Ok(Self {
            header: Arc::new(header),
            delivered,
            waiting,
            positions: Arc::new(positions),
        })
    }
}

fn pending_numbers<'a>(
    positions: &'a BTreeMap<Key, usize>,
    key: &'a Key,
) -> impl Iterator<Item = u64> + 'a {
    positions
        .range(key..)
        .take_while(|(k, _)| k.session == key.session && k.lane == key.lane)
        .map(|(k, _)| k.number)
}

fn check_page_location(reference: &Value) -> Result<()> {
    let hash = reference["sha256"].as_str().unwrap_or_default();
    if !is_digest(hash)
        || reference["path"] != format!("receipts/{hash}.json")
        || !reference.as_object().is_some_and(|r| r.len() == 3)
        || !reference["byte_len"]
            .as_u64()
            .is_some_and(|n| (1..=MAX_JSON as u64).contains(&n))
    {
        return Err(invalid("invalid receipt page reference"));
    }
    Ok(())
}

fn check_page_ref(reference: &Value, bytes: &[u8]) -> Result<()> {
    check_page_location(reference)?;
    if reference["byte_len"] != bytes.len() || reference["sha256"] != digest(bytes) {
        return Err(invalid("receipt page checksum mismatch"));
    }
    Ok(())
}
