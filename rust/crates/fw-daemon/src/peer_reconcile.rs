//! Read-only metadata for an authenticated Tailscale peer. The transport binds
//! the peer and project locally. No method writes a queue or a bookmark store.
//! Each range uses three independent partitions of the SHA-256 hash space.
//! XOR cancels common records. Peel singletons, splitting dense ranges by ID.
#![forbid(unsafe_code)]

mod persistence;
use fw_core::replica_clock::ReplicaClock;
pub(crate) use persistence::{database, maintain_store};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) const PROJECT_TAG: usize = 32;
pub(crate) const MAX_RECORDS: usize = 32_768;
const MAX_DELTA: usize = 12;
const TOMBSTONE: u8 = 6;
const SKEW: u64 = 5_000;
const BUCKET_LIMIT: usize = 256;
const SHIFT: u32 = 120;

fn now() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}

const SIZE: usize = 29; // opaque ID, big-endian HLC, priority (0..3), verdict (4..5), tombstone (6)
type Record = [u8; SIZE];
const WIDTH: usize = 7;
const CELLS: usize = 3 * WIDTH;
const CELL: usize = SIZE + 8;
const HEADER: usize = 17;
const ROOT: usize = 32;
type Sketch = [[u8; CELL]; CELLS];

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Disabled,
    Storage,
    InvalidFrame,
    Capacity,
    Mismatch,
}

#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct Replica {
    records: BTreeMap<u128, Record>,
    pending: BTreeSet<u128>,
    // Indexed by the first byte of the opaque ID. Validate tentative changes
    // against only the affected buckets, even for a full-range request.
    buckets: BTreeMap<u8, Bucket>,
    clock: ReplicaClock,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Bucket {
    digest: [u8; ROOT],
    sketch: Sketch,
}

fn stamp(r: &Record) -> ReplicaClock {
    ReplicaClock {
        millis: u64::from_be_bytes(r[16..24].try_into().unwrap()),
        logical: u16::from_be_bytes(r[24..26].try_into().unwrap()),
        replica: u16::from_be_bytes(r[26..28].try_into().unwrap()),
    }
}

fn record(id: u128, c: ReplicaClock, value: u8) -> Record {
    let mut r = [0; SIZE];
    r[..16].copy_from_slice(&id.to_be_bytes());
    r[16..24].copy_from_slice(&c.millis.to_be_bytes());
    r[24..26].copy_from_slice(&c.logical.to_be_bytes());
    r[26..28].copy_from_slice(&c.replica.to_be_bytes());
    r[28] = value;
    r
}

#[derive(Default)]
pub(crate) struct Projection(BTreeMap<u128, u8>);

impl Projection {
    pub(crate) fn add(
        &mut self,
        project: &str,
        origin: &str,
        id: &str,
        value: u8,
    ) -> Result<(), Error> {
        if origin.is_empty()
            || value > 5
            || (value < 4 && project.trim().is_empty())
            || (value >= 4 && !project.is_empty())
        {
            return Err(Error::InvalidFrame);
        }
        let mut h = Sha256::new();
        for part in [project, origin, id] {
            h.update((part.len() as u64).to_be_bytes());
            h.update(part);
        }
        let key = u128::from_be_bytes(h.finalize()[..16].try_into().unwrap());
        if self.0.len() >= MAX_RECORDS && !self.0.contains_key(&key) {
            return Err(Error::Capacity);
        }
        self.0.insert(key, value);
        Ok(())
    }
}

/// Save both the last observed local values and the merged winners. A restart
/// or an unchanged local row is not a new write.
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct Saved {
    local: BTreeMap<u128, u8>,
    winners: Vec<Record>,
    clock: ReplicaClock,
}

#[derive(Default)]
pub(crate) struct View {
    pub(crate) replica: Replica,
    local: BTreeMap<u128, u8>,
}

impl View {
    pub(crate) fn restore(saved: Saved, origin: &str) -> Result<Self, Error> {
        if saved.local.len() > MAX_RECORDS || saved.winners.len() > MAX_RECORDS {
            return Err(Error::Storage);
        }
        let mut replica = Replica {
            clock: saved.clock,
            ..Default::default()
        };
        replica.clock.replica = u16::from_be_bytes(Sha256::digest(origin)[..2].try_into().unwrap());
        for r in saved.winners {
            if r[28] > TOMBSTONE
                || stamp(&r) > replica.clock
                || replica.records.insert(key(&r), r).is_some()
            {
                return Err(Error::Storage);
            }
        }
        if saved
            .local
            .iter()
            .any(|(k, &v)| v >= TOMBSTONE || !replica.records.contains_key(k))
        {
            return Err(Error::Storage);
        }
        replica.rebuild(0..=255)?;
        Ok(Self {
            replica,
            local: saved.local,
        })
    }
    #[cfg(test)]
    pub(crate) fn save(&self) -> Saved {
        Saved {
            local: self.local.clone(),
            winners: self.replica.records.values().copied().collect(),
            clock: self.replica.clock,
        }
    }
    pub(crate) fn refresh(&mut self, projection: Projection, now: u64) -> Result<bool, Error> {
        if self.local == projection.0 {
            return Ok(false);
        }
        let c = self.replica.clock.tick(now, None).ok_or(Error::Storage)?;
        let mut changes = Vec::new();
        for (&id, &value) in &projection.0 {
            if self.local.get(&id) != Some(&value) {
                changes.push(record(id, c, value));
            }
        }
        for id in self
            .local
            .keys()
            .filter(|id| !projection.0.contains_key(id))
        {
            changes.push(record(*id, c, TOMBSTONE));
        }
        self.replica.apply(&changes)?;
        self.replica.pending.extend(changes.iter().map(key));
        self.replica.clock = c;
        self.local = projection.0;
        Ok(true)
    }
}

fn key(r: &Record) -> u128 {
    u128::from_be_bytes(r[..16].try_into().unwrap())
}

fn xor(a: &mut [u8], b: &[u8]) {
    for (x, y) in a.iter_mut().zip(b) {
        *x ^= y;
    }
}

fn toggle(table: &mut Sketch, r: &Record) {
    let hash = Sha256::digest(r);
    for i in 0..3 {
        let cell = &mut table[i * WIDTH + usize::from(hash[i]) * WIDTH / 256];
        xor(cell, r);
        xor(&mut cell[SIZE..], &hash[3..11]);
    }
}

fn peel(mut table: Sketch) -> Option<Vec<Record>> {
    let mut delta = Vec::new();
    // A malformed table must not cause an unbounded peel loop.
    for _ in 0..CELLS {
        let Some(cell) = table
            .iter()
            .find(|c| **c != [0; CELL] && Sha256::digest(&c[..SIZE])[3..11] == c[SIZE..])
        else {
            break;
        };
        let r: Record = cell[..SIZE].try_into().ok()?;
        if r[SIZE - 1] > TOMBSTONE {
            return None;
        }
        toggle(&mut table, &r);
        delta.push(r);
    }
    (table == [[0; CELL]; CELLS]).then_some(delta)
}

#[derive(Clone, Copy, Default)]
struct Range {
    start: u128,
    bits: u8,
}

impl Range {
    fn end(self) -> u128 {
        self.start | u128::MAX.checked_shr(self.bits.into()).unwrap_or(0)
    }
    fn records(self, set: &Replica) -> impl Iterator<Item = &Record> {
        set.records.range(self.start..=self.end()).map(|(_, r)| r)
    }
    fn root(self, set: &Replica) -> [u8; ROOT] {
        let mut h = Sha256::new();
        if self.bits > 8 {
            for r in self.records(set) {
                h.update(r);
            }
        } else {
            for (&prefix, b) in set
                .buckets
                .range((self.start >> SHIFT) as u8..=(self.end() >> SHIFT) as u8)
            {
                h.update([prefix]);
                h.update(b.digest);
            }
        }
        h.finalize().into()
    }
    fn sketch(self, set: &Replica) -> Sketch {
        let mut table = [[0; CELL]; CELLS];
        if self.bits > 8 {
            for r in self.records(set) {
                toggle(&mut table, r);
            }
        } else {
            for (_, b) in set
                .buckets
                .range((self.start >> SHIFT) as u8..=(self.end() >> SHIFT) as u8)
            {
                xor(table.as_flattened_mut(), b.sketch.as_flattened());
            }
        }
        table
    }
    fn request(self, set: &Replica) -> Vec<u8> {
        let mut out = vec![self.bits];
        out.extend(self.start.to_be_bytes());
        out.extend(self.root(set));
        out.extend(self.sketch(set).as_flattened());
        out
    }
}

impl Replica {
    pub(crate) fn clock(&self) -> ReplicaClock {
        self.clock
    }

    fn rebuild(&mut self, prefixes: impl IntoIterator<Item = u8>) -> Result<(), Error> {
        for p in prefixes {
            let start = u128::from(p) << SHIFT;
            let mut h = Sha256::new();
            let mut sketch = [[0; CELL]; CELLS];
            let mut count = 0;
            for (_, r) in self.records.range(start..=start | (u128::MAX >> 8)) {
                count += 1;
                if count > BUCKET_LIMIT {
                    return Err(Error::Capacity);
                }
                h.update(r);
                toggle(&mut sketch, r);
            }
            if count == 0 {
                self.buckets.remove(&p);
            } else {
                self.buckets.insert(
                    p,
                    Bucket {
                        digest: h.finalize().into(),
                        sketch,
                    },
                );
            }
        }
        Ok(())
    }

    fn capacity(&self, added: &[Record]) -> Result<(), Error> {
        let new = added
            .iter()
            .filter(|r| !self.records.contains_key(&key(r)))
            .count();
        if new > MAX_RECORDS.saturating_sub(self.records.len()) {
            return Err(Error::Capacity);
        }
        Ok(())
    }

    fn apply(&mut self, added: &[Record]) -> Result<(), Error> {
        self.capacity(added)?;
        let mut prefixes = BTreeSet::new();
        let mut undo = Vec::new();
        for &r in added {
            if self.records.get(&key(&r)).is_none_or(|old| *old < r) {
                prefixes.insert(r[0]);
                undo.push((key(&r), self.records.insert(key(&r), r)));
            }
        }
        if let Err(err) = self.rebuild(prefixes.iter().copied()) {
            for (id, old) in undo {
                self.records.remove(&id);
                if let Some(r) = old {
                    self.records.insert(id, r);
                }
            }
            self.rebuild(prefixes)?;
            return Err(err);
        }
        self.pending.extend(undo.into_iter().map(|(id, _)| id));
        Ok(())
    }

    // Reconstruct the sender's range temporarily. Undo before committing any
    // LWW winners, including on a bad digest or an overfull bucket.
    fn receive(
        &mut self,
        range: Range,
        removed: &[Record],
        added: &[Record],
        root: &[u8],
        reply: bool,
        now: u64,
    ) -> Result<(), Error> {
        if added.len() > MAX_DELTA
            || removed
                .iter()
                .any(|r| !(range.start..=range.end()).contains(&key(r)))
        {
            return Err(Error::InvalidFrame);
        }
        self.capacity(added)?;
        let mut seen = BTreeSet::new();
        let mut clock = self.clock;
        for r in added {
            let id = key(r);
            let remote = stamp(r);
            if !(range.start..=range.end()).contains(&id)
                || r[28] > TOMBSTONE
                || !seen.insert(id)
                || remote.millis > now.saturating_add(SKEW)
                || self.records.get(&id).is_some_and(|old| {
                    if reply {
                        old >= r
                    } else {
                        !removed.contains(old)
                    }
                })
            {
                return Err(Error::InvalidFrame);
            }
            clock = clock.tick(now, Some(remote)).ok_or(Error::InvalidFrame)?;
        }
        let prefixes: BTreeSet<_> = added.iter().chain(removed).map(|r| r[0]).collect();
        let mut undo = Vec::new();
        for r in removed {
            self.records.remove(&key(r));
        }
        for &r in added {
            undo.push((key(&r), self.records.insert(key(&r), r)));
        }
        let valid = self.rebuild(prefixes.iter().copied()).map(|()| range.root(self) == root);
        for (id, old) in undo {
            self.records.remove(&id);
            if let Some(r) = old {
                self.records.insert(id, r);
            }
        }
        for &r in removed {
            self.records.insert(key(&r), r);
        }
        self.rebuild(prefixes)?;
        if !valid? {
            return Err(Error::Mismatch);
        }
        self.apply(added)?;
        self.clock = clock;
        Ok(())
    }

    pub fn fingerprint(&self) -> [u8; ROOT] {
        Range::default().root(self)
    }

    /// Respond to one bounded binary request. Reconstruct and check the
    /// sender's range before accepting any changes to the in-memory view.
    pub fn respond(&mut self, frame: &[u8]) -> Result<Vec<u8>, Error> {
        if frame.len() != HEADER + ROOT + CELLS * CELL || frame[0] > 128 {
            return Err(Error::InvalidFrame);
        }
        let range = Range {
            bits: frame[0],
            start: u128::from_be_bytes(frame[1..HEADER].try_into().unwrap()),
        };
        if range.start.trailing_zeros() < 128 - u32::from(range.bits) {
            return Err(Error::InvalidFrame);
        }
        let mut table = range.sketch(self);
        xor(table.as_flattened_mut(), &frame[HEADER + ROOT..]);
        let delta = match peel(table) {
            Some(records) => records,
            // Two versions of one ID may occupy identical cells. Splitting
            // by ID cannot separate them. Decode the sender alone instead.
            None if range.records(self).take(2).count() == 1 => {
                table
                    .as_flattened_mut()
                    .copy_from_slice(&frame[HEADER + ROOT..]);
                let Some(mut records) = peel(table) else {
                    return Ok(vec![0]);
                };
                if records.len() != 1 {
                    return Ok(vec![0]);
                }
                records.extend(range.records(self));
                records
            }
            None => return Ok(vec![0]),
        };
        let (removed, added): (Vec<_>, Vec<_>) = delta
            .into_iter()
            .partition(|r| self.records.get(&key(r)) == Some(r));
        if added.len() > MAX_DELTA || removed.len() > MAX_DELTA {
            return Ok(vec![0]);
        }
        self.receive(
            range,
            &removed,
            &added,
            &frame[HEADER..HEADER + ROOT],
            false,
            now(),
        )?;
        let mut out = vec![1];
        out.extend(range.root(self));
        for r in removed {
            if self.records[&key(&r)] == r {
                out.extend(r);
            }
        }
        Ok(out)
    }

    /// One callback per round trip. Retry dense ranges as disjoint halves.
    /// Absence is not deletion. Conflicts resolve by clock then value.
    pub fn reconcile(
        &mut self,
        mut exchange: impl FnMut(&[u8]) -> Result<Vec<u8>, Error>,
    ) -> Result<(), Error> {
        let mut pending = vec![Range::default()];
        let mut budget = 8192;
        while let Some(range) = pending.pop() {
            if budget == 0 {
                return Err(Error::Capacity);
            }
            budget -= 1;
            let reply = exchange(&range.request(self))?;
            if reply == [0] && range.bits < 128 {
                // Keep the single-trip fast path for matching roots. On dense
                // divergence near capacity, partition by the first nibble.
                // Never evict tombstones to make room for a stale peer.
                if range.bits == 0 && self.records.len() >= MAX_RECORDS * 7 / 8 {
                    pending.extend((0u128..16).rev().map(|p| Range { start: p << 124, bits: 4 }));
                    continue;
                }
                let bits = range.bits + 1;
                pending.push(Range {
                    start: range.start | (1 << (128 - bits)),
                    bits,
                });
                pending.push(Range {
                    start: range.start,
                    bits,
                });
                continue;
            }
            if reply.first() != Some(&1)
                || reply.len() < 1 + ROOT
                || reply.len() > 1 + ROOT + CELLS * SIZE
                || !(reply.len() - 1 - ROOT).is_multiple_of(SIZE)
            {
                return Err(Error::InvalidFrame);
            }
            let records = reply[1 + ROOT..].as_chunks::<SIZE>().0;
            self.receive(range, &[], records, &reply[1..1 + ROOT], true, now())?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "peer_reconcile_tests.rs"]
mod tests;
