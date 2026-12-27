//! Read-only metadata for an authenticated Tailscale peer. The transport binds
//! the peer and project locally. No method writes a queue or a bookmark store.
//! Each range uses three independent partitions of the SHA-256 hash space.
//! XOR cancels common records. Peel singletons, splitting dense ranges by ID.
#![forbid(unsafe_code)]

use crate::{
    backlog::Ledger,
    backlog_bookmarks::{BookmarkStore, Verdict},
    toggles::FleetSharingConfig,
};
use fw_core::replica_clock::ReplicaClock;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

const SIZE: usize = 29; // opaque ID, big-endian HLC, priority (0..3) or verdict (4..5)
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
    Mismatch,
}

#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct Replica(BTreeMap<u128, Record>);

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
        if r[SIZE - 1] > 5 {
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
        set.0.range(self.start..=self.end()).map(|(_, r)| r)
    }
    fn root(self, set: &Replica) -> [u8; ROOT] {
        let mut h = Sha256::new();
        for r in self.records(set) {
            h.update(r);
        }
        h.finalize().into()
    }
    fn sketch(self, set: &Replica) -> Sketch {
        let mut table = [[0; CELL]; CELLS];
        for r in self.records(set) {
            toggle(&mut table, r);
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
    /// Snapshot a locally resolved shared project. Global bookmarks require
    /// separate explicit opt-in by the caller. Refresh from the previous local
    /// projection so unchanged records retain their individual timestamps.
    pub fn snapshot(
        &self,
        sharing: &FleetSharingConfig,
        peer: &str,
        (project, repo): (&str, &str),
        ledger: &Ledger,
        bookmarks: Option<&BookmarkStore>,
        stamp: ReplicaClock,
    ) -> Result<Self, Error> {
        if !sharing.shares_metadata(peer)
            || !sharing.shared_project_ids.iter().any(|id| id == project)
        {
            return Err(Error::Disabled);
        }
        let mut set = Self::default();
        ledger
            .project_metadata(repo, |id, p| set.insert(project, id, stamp, p))
            .map_err(|_| Error::Storage)?;
        if let Some(store) = bookmarks {
            store
                .visit_metadata(|id, v| {
                    set.insert(
                        "",
                        id,
                        stamp,
                        match v {
                            Verdict::Build => 4,
                            Verdict::Bookmark => 5,
                        },
                    )
                })
                .map_err(|_| Error::Storage)?;
        }
        for (id, record) in &mut set.0 {
            if let Some(old) = self.0.get(id).filter(|old| old[28] == record[28]) {
                *record = *old;
            }
        }
        Ok(set)
    }

    fn insert(&mut self, scope: &str, id: &str, c: ReplicaClock, value: u8) {
        let hash = Sha256::new()
            .chain_update(scope)
            .chain_update([0])
            .chain_update(id)
            .finalize();
        let mut r = [0; SIZE];
        r[..16].copy_from_slice(&hash[..16]);
        r[16..24].copy_from_slice(&c.millis.to_be_bytes());
        r[24..26].copy_from_slice(&c.logical.to_be_bytes());
        r[26..28].copy_from_slice(&c.replica.to_be_bytes());
        r[28] = value;
        self.merge(r);
    }

    fn merge(&mut self, r: Record) {
        self.0
            .entry(key(&r))
            .and_modify(|old| *old = (*old).max(r))
            .or_insert(r);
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
        let mut remote = Replica(range.records(self).map(|r| (key(r), *r)).collect());
        let (removed, added): (Vec<_>, Vec<_>) = delta
            .into_iter()
            .partition(|r| self.0.get(&key(r)) == Some(r));
        for r in &removed {
            remote.0.remove(&key(r));
        }
        for r in &added {
            if !(range.start..=range.end()).contains(&key(r))
                || remote.0.insert(key(r), *r).is_some()
            {
                return Err(Error::InvalidFrame);
            }
        }
        if range.root(&remote) != frame[HEADER..HEADER + ROOT] {
            return Err(Error::Mismatch);
        }
        for r in added {
            self.merge(r);
        }
        let mut out = vec![1];
        out.extend(range.root(self));
        for r in removed {
            if self.0[&key(&r)] == r {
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
                return Err(Error::InvalidFrame);
            }
            budget -= 1;
            let reply = exchange(&range.request(self))?;
            if reply == [0] && range.bits < 128 {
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
            let mut merged = Replica(range.records(self).map(|r| (key(r), *r)).collect());
            let records = reply[1 + ROOT..].as_chunks::<SIZE>().0;
            for &r in records {
                if r[28] > 5 || !(range.start..=range.end()).contains(&key(&r)) {
                    return Err(Error::InvalidFrame);
                }
                merged.merge(r);
            }
            if range.root(&merged) != reply[1..1 + ROOT] {
                return Err(Error::Mismatch);
            }
            for &r in records {
                self.merge(r);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn five_changes_in_ten_thousand() {
        let mut a = Replica::default();
        let stamp = ReplicaClock::default();
        for id in 0..10_000 {
            a.insert("shared", &format!("BL-{id:04}"), stamp, 1);
        }
        let mut b = a.clone();
        let mut expected = a.clone();
        for (i, id) in [0, 2500, 5000, 7500, 9999].iter().enumerate() {
            let target = if i % 2 == 0 { &mut b } else { &mut a };
            let id = format!("BL-{id:04}");
            let clock = stamp.tick(100, None).unwrap();
            target.insert("shared", &id, clock, 2);
            expected.insert("shared", &id, clock, 2);
        }
        let (mut rounds, mut bytes) = (0, 0);
        a.reconcile(|request| {
            let reply = b.respond(request)?;
            rounds += 1;
            bytes += request.len() + reply.len();
            Ok(reply)
        })
        .unwrap();
        eprintln!("5/10000: {rounds} rounds, {bytes} wire bytes");
        assert!(rounds <= 3);
        assert!(bytes <= 1024);
        assert!(a == expected && b == expected);
    }

    #[test]
    fn same_id_cell_collision_and_invalid_reply() {
        let version = |millis| {
            let mut set = Replica::default();
            set.insert(
                "shared",
                "same",
                ReplicaClock {
                    millis,
                    ..Default::default()
                },
                1,
            );
            set
        };
        // Both hashes land in buckets 0, 6, 3.
        let mut a = version(23);
        let mut b = version(29);
        let mut diff = Range::default().sketch(&a);
        xor(
            diff.as_flattened_mut(),
            Range::default().sketch(&b).as_flattened(),
        );
        assert!(peel(diff).is_none());
        a.reconcile(|request| b.respond(request)).unwrap();
        assert_eq!(a, version(29));
        assert_eq!(b, a);
        let mut empty = Replica::default();
        let result = empty.reconcile(|request| {
            let mut reply = b.respond(request)?;
            *reply.last_mut().unwrap() = 6;
            Ok(reply)
        });
        assert_eq!(result, Err(Error::InvalidFrame));
        assert_eq!(empty, Replica::default());
    }

    #[test]
    fn dense_ranges_split_and_corruption_is_atomic() {
        let mut a = Replica::default();
        for i in 0..64 {
            a.insert("shared", &i.to_string(), ReplicaClock::default(), 0);
        }
        let mut b = Replica::default();
        let mut rounds = 0;
        a.reconcile(|request| {
            rounds += 1;
            b.respond(request)
        })
        .unwrap();
        assert!(rounds > 1);
        assert_eq!(a, b);
        let mut bad = Range::default().request(&a);
        bad[HEADER] ^= 1;
        assert_eq!(b.respond(&bad), Err(Error::Mismatch));
        bad.extend(b"lease=secret");
        assert_eq!(b.respond(&bad), Err(Error::InvalidFrame));
        assert_eq!(a, b);
    }
}
