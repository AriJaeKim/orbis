//! Refresh from the authoritative file while holding the cross-process lock.
//! No socket or provider call runs inside a transaction.
use super::*;

pub(super) type QueueResult<T> = Result<T, (u16, &'static str)>;
pub(super) const UNAVAILABLE: (u16, &str) = (503, "steer_store_unavailable");

fn unavailable(err: String) -> (u16, &'static str) {
    eprintln!("[web-host] steer transaction failed: {err}");
    UNAVAILABLE
}

impl SteerQueueInner {
    /// Keep local leases on the same IDs. A peer may have appended later input,
    /// carried older items over, or acknowledged a delivery since our last read.
    fn reload(&self, entries: Vec<SteerTargetSnapshot>) -> QueueResult<Self> {
        let mut current = Self {
            last_arrival: self.last_arrival,
            ..Self::default()
        };
        let now = Instant::now();
        for target in entries {
            let old = self.buckets.get(&target.target_id);
            let mut bucket = SteerBucket::default();
            for item in target.pending.iter().chain(&target.delivered) {
                current.last_arrival = current.last_arrival.max(item.arrival());
            }
            bucket.awaiting_ack = target.delivered.into();
            if !bucket.awaiting_ack.is_empty() {
                bucket.claimed_at = Some(
                    old.filter(|b| b.awaiting_ack == bucket.awaiting_ack)
                        .and_then(|b| b.claimed_at)
                        .unwrap_or(now),
                );
            }
            for item in target.pending {
                if old.is_some_and(|b| b.in_flight.iter().any(|held| held.id == item.id)) {
                    bucket.in_flight.push(item);
                } else {
                    bucket.items.push_back(item);
                }
            }
            bucket.last_activity = Some(
                old.filter(|b| b.items == bucket.items && b.awaiting_ack == bucket.awaiting_ack)
                    .and_then(|b| b.last_activity)
                    .unwrap_or(now),
            );
            bucket.lease = old.and_then(|b| b.lease.clone());
            current.buckets.insert(target.target_id, bucket);
        }
        // Never let a missing file or an older writer orphan a live handoff.
        for (key, bucket) in &self.buckets {
            let expected_in_flight = bucket
                .in_flight
                .iter()
                .filter(|item| !self.pending_removals.contains(&item.id))
                .count();
            if expected_in_flight > 0
                && current
                    .buckets
                    .get(key)
                    .is_none_or(|next| next.in_flight.len() != expected_in_flight)
            {
                return Err(UNAVAILABLE);
            }
        }
        Ok(current)
    }
}

impl PromptSteerQueue {
    /// CLI output may arrive many times per millisecond. A matching stamp is
    /// only a short-lived hint that an empty poll can be skipped. Always lock
    /// and re-read before consuming input, even on filesystems with coarse clocks.
    pub(super) fn live_idle(&self, prompt: &str, thread: Option<&str>) -> bool {
        const MAX_IDLE_HINT: Duration = Duration::from_millis(250);
        let local = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !local.pending_removals.is_empty() {
            return false;
        }
        if std::iter::once(prompt).chain(thread).any(|target| {
            local
                .buckets
                .get(target)
                .is_some_and(|b| !b.items.is_empty())
        }) {
            return false;
        }
        let Some(journal) = &self.journal else {
            return true;
        };
        local.last_read.as_ref().is_some_and(|(at, stamp)| {
            at.elapsed() < MAX_IDLE_HINT && journal.stamp().as_ref() == Some(stamp)
        })
    }

    /// Stage all file-backed changes. Only the durable commit publishes new
    /// state to local consumers. Read-only and reservation operations need no write.
    pub(super) fn transact<T>(
        &self,
        write: bool,
        change: impl FnOnce(&mut SteerQueueInner) -> QueueResult<T>,
    ) -> QueueResult<T> {
        let mut local = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(journal) = self.journal.as_ref() else {
            return change(&mut local);
        };
        if !write && local.buckets.is_empty() && !journal.has_snapshot() {
            return change(&mut local);
        }
        let guard = journal.begin().map_err(unavailable)?;
        let targets = journal.load().map_err(unavailable)?;
        let retry = !local.pending_removals.is_empty();
        let previous = (write || retry).then(|| targets.clone());
        let mut staged = local.reload(targets)?;
        if retry {
            for bucket in staged.buckets.values_mut() {
                bucket
                    .in_flight
                    .retain(|item| !local.pending_removals.contains(&item.id));
            }
        }
        // Admission uses a staged dedup cache too. A failed save must never
        // turn a retry into a duplicate. Read-only operations just move it.
        if write {
            staged.submissions = local.submissions.clone();
        }
        let value = change(&mut staged)?;
        if let Some(before) = previous {
            let after = staged.snapshot();
            if before != after || retry {
                journal.save(&guard, &after).map_err(unavailable)?;
            }
        }
        if retry {
            for bucket in staged
                .buckets
                .values_mut()
                .filter(|b| b.in_flight.is_empty())
            {
                bucket.lease = None;
            }
        }
        if !write {
            staged.submissions = std::mem::take(&mut local.submissions);
        }
        staged.last_read = journal.stamp().map(|stamp| (Instant::now(), stamp));
        *local = staged;
        Ok(value)
    }

    pub(super) fn blocked(&self, target: &str, bucket: &SteerBucket) -> bool {
        bucket.lease.is_none()
            && self.journal.as_ref().is_some_and(|store| {
                store.legacy_busy(target)
                    || crate::storage::is_locked(&store.reservation_path(target)).unwrap_or(true)
            })
    }

    pub(super) fn prune_committed(&self, bucket: &mut SteerBucket) -> QueueResult<()> {
        if let Some(journal) = self.journal.as_ref() {
            let committed = journal.load_committed(bucket.items.iter()).map_err(unavailable)?;
            if !committed.is_empty() {
                bucket.items.retain(|item| !committed.contains(&item.id));
            }
        }
        Ok(())
    }

    pub(super) fn pin(&self, target: &str, bucket: &mut SteerBucket) -> QueueResult<()> {
        if bucket.lease.is_none()
            && let Some(store) = self.journal.as_ref()
        {
            if store.legacy_busy(target) {
                return Err((409, "steer_delivery_in_progress"));
            }
            let lease = crate::storage::lock(&store.reservation_path(target))
                .map_err(|_| UNAVAILABLE)?
                .ok_or((409, "steer_delivery_in_progress"))?;
            bucket.lease = Some(Arc::new(lease));
            // Re-check lock-free committed markers after acquiring the target
            // reservation lock so a peer that committed and crashed before
            // releasing the lock cannot have its input replayed.
            self.prune_committed(bucket)?;
        }
        Ok(())
    }

    pub(super) fn take_pending(&self, target: &str) -> QueueResult<Vec<PromptSteerItem>> {
        self.transact(false, |inner| {
            let Some(bucket) = inner
                .buckets
                .get_mut(target)
                .filter(|b| !b.items.is_empty())
            else {
                return Ok(Vec::new());
            };
            self.pin(target, bucket)?;
            if bucket.items.is_empty() {
                if bucket.in_flight.is_empty() {
                    bucket.lease = None;
                }
                return Ok(Vec::new());
            }
            let taken: Vec<_> = bucket.items.drain(..).collect();
            bucket.in_flight.extend(taken.iter().cloned());
            Ok(taken)
        })
    }
}
