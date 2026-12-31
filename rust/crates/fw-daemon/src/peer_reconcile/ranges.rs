//! Negentropy-style fingerprint comparison. Legacy sketch and overflow
//! frames remain unchanged. Only a dense range needs a child-root probe.
use super::*;

pub(super) const PROBE: u8 = 0xff;
const MAX_ROUNDS: usize = 8192;

impl Range {
    fn halves(self) -> [Self; 2] {
        let bits = self.bits + 1;
        [self.start, self.start | (1 << (128 - bits))].map(|start| Self { start, bits })
    }

    fn probe(self) -> Vec<u8> {
        let mut frame = vec![PROBE, self.bits];
        frame.extend(self.start.to_be_bytes());
        frame
    }

    fn queue_differences(
        self,
        set: &Replica,
        data: &[u8],
        pending: &mut Vec<Self>,
    ) -> Result<(), Error> {
        if data.len() != 1 + 2 * ROOT || data[0] != PROBE {
            return Err(Error::InvalidFrame);
        }
        for (half, digest) in self
            .halves()
            .into_iter()
            .zip(data[1..].as_chunks::<ROOT>().0)
            .rev()
        {
            if half.root(set) != *digest {
                pending.push(half);
            }
        }
        Ok(())
    }
}

pub(super) fn fingerprints(set: &Replica, frame: &[u8]) -> Result<Vec<u8>, Error> {
    if frame.len() != 1 + HEADER || frame[1] >= 128 {
        return Err(Error::InvalidFrame);
    }
    let range = Range {
        bits: frame[1],
        start: u128::from_be_bytes(frame[2..].try_into().unwrap()),
    };
    if range.start.trailing_zeros() < 128 - u32::from(range.bits) {
        return Err(Error::InvalidFrame);
    }
    let mut reply = vec![PROBE];
    for half in range.halves() {
        reply.extend(half.root(set));
    }
    Ok(reply)
}

impl Replica {
    /// One callback per round trip. Retry dense ranges as disjoint halves.
    /// Absence is not deletion. Conflicts resolve by clock then value.
    pub fn reconcile(
        &mut self,
        mut exchange: impl FnMut(&[u8]) -> Result<Vec<u8>, Error>,
    ) -> Result<(), Error> {
        let mut pending = vec![Range::default()];
        let mut budget = MAX_ROUNDS;
        let mut probes = None;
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
                    pending.extend((0u128..16).rev().map(|p| Range {
                        start: p << 124,
                        bits: 4,
                    }));
                    continue;
                }
                let halves = range.halves();
                if probes != Some(false) {
                    budget = budget.checked_sub(1).ok_or(Error::Capacity)?;
                    match exchange(&range.probe()) {
                        Ok(data) => {
                            range.queue_differences(self, &data, &mut pending)?;
                            probes = Some(true);
                            continue;
                        }
                        // An older HTTP endpoint rejects the optional probe.
                        // Retry only with authenticated v1 sketches from here.
                        Err(Error::Storage | Error::InvalidFrame) if probes.is_none() => {
                            probes = Some(false);
                        }
                        Err(e) => return Err(e),
                    }
                }
                pending.extend(halves.into_iter().rev());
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
mod tests {
    use super::*;

    #[test]
    fn dense_prefix_skips_equal_halves_and_supports_legacy_peers() {
        for legacy in [false, true] {
            let mut a = Replica::default();
            let mut b = Replica::default();
            let rows: Vec<_> = (0..96u128)
                .map(|i| record(i << 112, ReplicaClock::default(), 1))
                .collect();
            a.apply(&rows).unwrap();
            let mut rounds = 0;
            let mut probes = 0;
            a.reconcile(|frame| {
                rounds += 1;
                if frame[0] == PROBE {
                    probes += 1;
                    if legacy {
                        return Err(Error::InvalidFrame);
                    }
                } else if !legacy && frame[0] <= 8 {
                    assert_eq!(frame[1], 0);
                }
                b.respond(frame)
            })
            .unwrap();
            assert_eq!(a.records, b.records);
            assert!(rounds < 128);
            if legacy {
                assert_eq!(probes, 1);
            } else {
                assert!(probes >= 8);
            }
        }
    }

    #[test]
    fn malformed_probes_and_replies_are_rejected() {
        let mut a = Replica::default();
        let mut bad = Range::default().probe();
        bad[HEADER] = 1;
        for frame in [&bad[..], &[PROBE], &[PROBE, 128]] {
            assert_eq!(a.respond(frame), Err(Error::InvalidFrame));
        }
        assert_eq!(
            a.reconcile(|frame| Ok(if frame[0] == PROBE {
                vec![PROBE]
            } else {
                vec![0]
            })),
            Err(Error::InvalidFrame)
        );
    }
}
