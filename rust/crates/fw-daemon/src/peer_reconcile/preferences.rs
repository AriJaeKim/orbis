//! Read-only winners, never a patch to local policy. Only boolean fields
//! already exported by SyncableConfigSnapshot belong in this namespace.
use super::*;

// Stable, writer-independent wire IDs. Keep a reserved prefix so an unknown
// field or a non-boolean cannot masquerade as a toggle on receive or restore.
const PREFIX: u128 = u128::from_be_bytes(*b"orbis.toggle.v1\0");
const RECEIPTS: u128 = PREFIX | 1;
const CANARIES: u128 = PREFIX | 2;

pub(super) fn valid(id: u128, value: u8) -> bool {
    if id & !0xff == PREFIX {
        matches!(id, RECEIPTS | CANARIES) && matches!(value, 0 | 1 | TOMBSTONE)
    } else {
        value <= TOMBSTONE
    }
}

impl Projection {
    pub(crate) fn add_toggles(&mut self, receipts: bool, canaries: bool) -> Result<(), Error> {
        for (id, enabled) in [(RECEIPTS, receipts), (CANARIES, canaries)] {
            if self.0.len() >= MAX_RECORDS && !self.0.contains_key(&id) {
                return Err(Error::Capacity);
            }
            self.0.insert(id, u8::from(enabled));
        }
        Ok(())
    }
}

#[cfg(test)]
impl Replica {
    pub(crate) fn reconciled_toggles(&self) -> [Option<u8>; 2] {
        [RECEIPTS, CANARIES].map(|id| self.records.get(&id).map(|r| r[28]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn projection(receipts: bool, canaries: bool) -> Projection {
        let mut rows = Projection::default();
        rows.add_toggles(receipts, canaries).unwrap();
        rows
    }

    #[test]
    fn concurrent_per_key_updates_converge_and_survive_restart() {
        let mut a = View::restore(Saved::default(), "a").unwrap();
        let mut b = View::restore(Saved::default(), "b").unwrap();
        a.refresh(projection(true, true), 100).unwrap();
        b.refresh(projection(true, true), 100).unwrap();
        a.refresh(projection(false, true), 200).unwrap();
        b.refresh(projection(true, false), 200).unwrap();
        a.replica.reconcile(|q| b.replica.respond(q)).unwrap();
        assert_eq!(a.replica.records, b.replica.records);
        for id in [RECEIPTS, CANARIES] {
            assert_eq!(a.replica.records[&id][28], 0);
        }
        let mut a = View::restore(a.save(), "a").unwrap();
        assert!(!a.refresh(projection(false, true), 300).unwrap());
        assert_eq!(a.replica.records, b.replica.records);
    }

    #[test]
    fn simultaneous_writes_use_replica_id() {
        let mut a = View::restore(Saved::default(), "a").unwrap();
        let mut b = View::restore(Saved::default(), "b").unwrap();
        a.refresh(projection(true, false), 100).unwrap();
        b.refresh(projection(false, true), 100).unwrap();
        let expected = if a.replica.clock.replica > b.replica.clock.replica {
            &a
        } else {
            &b
        };
        let winners = expected.replica.records.clone();
        b.replica.reconcile(|q| a.replica.respond(q)).unwrap();
        assert_eq!(a.replica.records, winners);
        assert_eq!(b.replica.records, winners);
        for (id, value) in [(PREFIX | 3, 1), (RECEIPTS, 2)] {
            let mut bad = Replica::default();
            bad.apply(&[record(id, ReplicaClock::default(), value)])
                .unwrap();
            let mut target = Replica::default();
            assert_eq!(
                target.respond(&Range::default().request(&bad)),
                Err(Error::InvalidFrame)
            );
            assert_eq!(target, Replica::default());
        }
    }
}
