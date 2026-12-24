//! Bounded queue of mid-turn steer messages behind `/v1/prompt/steer`.
//! A daemon queue persists pending and delivered-but-unacked steers through
//! `steer_journal`; tests and helpers use the in-memory `new()`.

use super::steer_journal::{SteerJournal, SteerTargetSnapshot};
use super::*;

mod transaction;
use transaction::{QueueResult, UNAVAILABLE};

// A late retry can recover the original IDs until space is needed.
// Polling alone never renews a lease.
const STEER_CLAIM_LEASE: Duration = Duration::from_secs(300);
const STEER_IDLE_TTL: Duration = Duration::from_secs(3600);

/// One queued mid-turn steer message waiting to be read by the active or next turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptSteerItem {
    pub id: String,
    pub target_id: String,
    #[serde(default, rename = "requestId", skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    pub message: String,
    pub status: String,
    pub created_at: String,
}

impl PromptSteerItem {
    // New opaque IDs are steer_<random nonce>_<admission number>. The nonce
    // keeps exact acks safe across restarts. Old IDs have no number and sort
    // before new admissions, preserving their existing per-target order.
    fn arrival(&self) -> u64 {
        self.id
            .strip_prefix("steer_")
            .and_then(|id| id.split_once('_'))
            .and_then(|(_, number)| number.parse().ok())
            .unwrap_or(0)
    }
}

#[derive(Debug, Default)]
pub(super) struct SteerBucket {
    items: VecDeque<PromptSteerItem>,
    // Reserved items count against both bounds until the executor takes ownership.
    // They stay persisted as pending so a crash before the turn starts keeps them.
    in_flight: Vec<PromptSteerItem>,
    lease: Option<Arc<crate::storage::FileLock>>,
    awaiting_ack: VecDeque<PromptSteerItem>,
    claimed_at: Option<Instant>,
    last_activity: Option<Instant>,
}

impl SteerBucket {
    fn expired_claim(&self, now: Instant) -> bool {
        self.claimed_at.is_some_and(|start| now.duration_since(start) >= STEER_CLAIM_LEASE)
    }

    fn reclaimable(&self, now: Instant) -> bool {
        self.in_flight.is_empty()
            && (self.awaiting_ack.is_empty() || self.expired_claim(now))
            && (self.items.is_empty()
                || self.last_activity.is_some_and(|last| now.duration_since(last) >= STEER_IDLE_TTL))
    }

    fn len(&self) -> usize {
        self.items.len() + self.in_flight.len() + self.awaiting_ack.len()
    }
}

#[derive(Debug, Default)]
pub(super) struct SteerQueueInner {
    buckets: BTreeMap<String, SteerBucket>,
    submissions: SubmissionDeduplicator,
    last_arrival: u64,
    last_read: Option<(Instant, crate::storage::FileStamp)>,
    // Provider-confirmed IDs whose removal still needs a durable write.
    pending_removals: std::collections::HashSet<String>,
}

impl SteerQueueInner {
    /// The short-lived deduplication cache is empty after a restart. A retry of an
    /// outstanding item must still resolve to the original delivery.
    fn accepted(&mut self, target: &str, request_id: &str, now: Instant) -> bool {
        self.submissions.contains(target, request_id, now)
            || self.buckets.get(target).is_some_and(|bucket| {
                bucket.items.iter()
                    .chain(&bucket.in_flight)
                    .chain(&bucket.awaiting_ack)
                    .any(|item| item.request_id.as_deref() == Some(request_id))
            })
    }

    fn make_room(&mut self, target: &str, queue: &PromptSteerQueue) -> bool {
        if self.buckets.contains_key(target) || self.buckets.len() < MAX_STEER_QUEUES {
            return true;
        }
        let now = Instant::now();
        let Some(victim) = self
            .buckets
            .iter()
            .filter(|(id, bucket)| bucket.reclaimable(now) && !queue.blocked(id, bucket))
            .min_by_key(|(_, bucket)| (bucket.len() != 0, bucket.last_activity))
            .map(|(id, _)| id.clone())
        else {
            return false;
        };
        self.buckets.remove(&victim);
        true
    }

    fn snapshot(&self) -> Vec<SteerTargetSnapshot> {
        self.buckets
            .iter()
            .filter(|(_, bucket)| bucket.len() != 0)
            .map(|(target, bucket)| SteerTargetSnapshot {
                target_id: target.clone(),
                pending: {
                    // A carry-over may have brought in items older than a reservation.
                    let mut pending: Vec<_> = bucket.in_flight.iter().chain(&bucket.items).cloned().collect();
                    pending.sort_by_key(PromptSteerItem::arrival);
                    pending
                },
                delivered: bucket.awaiting_ack.iter().cloned().collect(),
            })
            .collect()
    }
}

/// Thread-safe, bounded mid-turn steer queue keyed by `prompt_id` or `thread_id`.
#[derive(Debug, Default)]
pub struct PromptSteerQueue {
    inner: Mutex<SteerQueueInner>,
    journal: Option<SteerJournal>,
}

impl PromptSteerQueue {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Queue backed by `<state_dir>/steer_queue.json`. Delivered steers that were
    /// never acknowledged replay with their original IDs until an exact ack.
    #[must_use]
    pub fn durable(state_dir: impl Into<std::path::PathBuf>) -> Self {
        Self {
            inner: Mutex::new(SteerQueueInner::default()),
            journal: Some(SteerJournal::new(state_dir.into())),
        }
    }

    /// Hand steers queued under a finished prompt to its thread at startup, so the
    /// thread's next turn applies them. Returns how many moved.
    pub(crate) fn reconcile_finished(&self, journal: &durable_turn::Journal) -> usize {
        let targets: Vec<String> = self
            .transact(false, |inner| Ok(inner.buckets.keys().cloned().collect()))
            .unwrap_or_default();
        targets
            .iter()
            .filter_map(|target| {
                let row = journal.lookup(target)?;
                if durable_turn::open_status(&row["status"]) {
                    return None;
                }
                Some(self.carry_over(target, row["thread_id"].as_str()?))
            })
            .sum()
    }

    /// Validate, secret-redact, and enqueue one steer message for `target_id`.
    pub fn enqueue(
        &self,
        target_id: &str,
        message: &str,
        now: DateTime<Utc>,
    ) -> Result<(PromptSteerItem, usize), (u16, &'static str)> {
        self.enqueue_submission(target_id, message, now, None, IdleDispatchMode::Queue, false)
    }

    pub(super) fn enqueue_submission(
        &self,
        target_id: &str,
        message: &str,
        now: DateTime<Utc>,
        request_id: Option<&str>,
        when_idle: IdleDispatchMode,
        target_active: bool,
    ) -> Result<(PromptSteerItem, usize), (u16, &'static str)> {
        if request_id.is_some_and(|id| validate_id(id).is_err()) {
            return Err((400, "invalid_request_id"));
        }
        if !is_valid_thread_output_id(target_id) {
            return Err((400, "invalid_id"));
        }
        if message.trim().is_empty() {
            return Err((400, "empty_steer"));
        }
        if message.bytes().any(|b| b == 0) {
            return Err((400, "invalid_steer"));
        }
        if message.len() > MAX_STEER_MESSAGE_BYTES {
            return Err((413, "payload_too_large"));
        }
        let redacted = secrets::redact_string(message.trim());
        let bounded_msg: String = if redacted.len() > MAX_STEER_MESSAGE_BYTES {
            redacted
                .char_indices()
                .take_while(|(idx, ch)| idx + ch.len_utf8() <= MAX_STEER_MESSAGE_BYTES)
                .map(|(_, ch)| ch)
                .collect()
        } else {
            redacted
        };

        self.transact(true, |inner| {
            let admitted_at = Instant::now();
            if request_id.is_some_and(|id| inner.accepted(target_id, id, admitted_at)) {
                return Err((409, "duplicate_request_id"));
            }
            if when_idle.rejects(target_active) {
                return Err((409, "thread_idle"));
            }
            let Some(arrival) = inner.last_arrival.checked_add(1) else {
                return Err((500, "steer_id_failed"));
            };
            if !inner.make_room(target_id, self) {
                return Err((429, "steer_queue_full"));
            }
            let bucket = inner.buckets.entry(target_id.to_owned()).or_default();
            let cleared_claim =
                if bucket.len() >= MAX_QUEUED_STEERS && bucket.expired_claim(admitted_at) {
                    let prev_ack = std::mem::take(&mut bucket.awaiting_ack);
                    let prev_claimed_at = bucket.claimed_at.take();
                    Some((prev_ack, prev_claimed_at))
                } else {
                    None
                };
            if bucket.len() >= MAX_QUEUED_STEERS {
                if let Some((prev_ack, prev_claimed_at)) = cleared_claim {
                    bucket.awaiting_ack = prev_ack;
                    bucket.claimed_at = prev_claimed_at;
                }
                return Err((429, "steer_queue_full"));
            }
            let Ok(id) = crate::threads::generate_id("steer") else {
                if let Some((prev_ack, prev_claimed_at)) = cleared_claim {
                    bucket.awaiting_ack = prev_ack;
                    bucket.claimed_at = prev_claimed_at;
                }
                return Err((500, "steer_id_failed"));
            };
            let item = PromptSteerItem {
                id: format!("{id}_{arrival}"),
                target_id: target_id.to_owned(),
                request_id: request_id.map(str::to_owned),
                message: bounded_msg,
                status: "waiting".to_owned(),
                created_at: now.to_rfc3339(),
            };
            bucket.items.push_back(item.clone());
            bucket.last_activity = Some(Instant::now());
            let count = bucket.len();
            inner.last_arrival = arrival;
            if let Some(id) = request_id {
                inner
                    .submissions
                    .record_accepted(target_id, id, admitted_at);
            }
            Ok((item, count))
        })
    }

    /// Whether `request_id` was already accepted for `target`, delivered or not.
    pub(super) fn was_accepted(&self, target: &str, request_id: &str) -> QueueResult<bool> {
        let now = Instant::now();
        // A file-backed read stages the queue without this cache, so ask it first.
        let cached = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .submissions
            .contains(target, request_id, now);
        if cached {
            return Ok(true);
        }
        self.transact(false, |inner| Ok(inner.accepted(target, request_id, now)))
    }

    /// Return the latest pending list, including changes made by another host.
    pub(super) fn try_list(&self, target: &str) -> QueueResult<Vec<PromptSteerItem>> {
        self.transact(false, |inner| Ok(inner.buckets.get(target)
            .map(|b| b.items.iter().cloned().collect()).unwrap_or_default()))
    }

    #[must_use]
    pub fn list(&self, target: &str) -> Vec<PromptSteerItem> {
        self.try_list(target).unwrap_or_default()
    }

    /// Never expose a drained item until its removal is durable.
    #[must_use]
    pub fn drain(&self, target: &str) -> Vec<PromptSteerItem> {
        self.transact(true, |inner| {
            let Some(bucket) = inner.buckets.get_mut(target) else { return Ok(Vec::new()) };
            if self.blocked(target, bucket) {
                return Ok(Vec::new());
            }
            self.prune_committed(bucket)?;
            Ok(bucket.items.drain(..).collect())
        }).unwrap_or_default()
    }

    /// Repeat the same IDs until the client confirms persistent receipt.
    pub(super) fn try_claim(&self, target: &str) -> QueueResult<Vec<PromptSteerItem>> {
        self.transact(true, |inner| {
            let Some(bucket) = inner.buckets.get_mut(target) else { return Ok(Vec::new()) };
            if !bucket.items.is_empty() && !self.blocked(target, bucket) {
                self.prune_committed(bucket)?;
                if !bucket.items.is_empty() {
                    bucket.claimed_at = Some(Instant::now());
                    bucket.awaiting_ack.append(&mut bucket.items);
                }
            }
            Ok(bucket.awaiting_ack.iter().cloned().collect())
        })
    }

    pub(super) fn claim(&self, target: &str) -> Vec<PromptSteerItem> {
        self.try_claim(target).unwrap_or_default()
    }

    pub(super) fn try_acknowledge(&self, target: &str, ids: &[String]) -> QueueResult<usize> {
        self.transact(true, |inner| {
            let Some(bucket) = inner.buckets.get_mut(target) else { return Ok(0) };
            let before = bucket.awaiting_ack.len();
            bucket.awaiting_ack.retain(|item| !ids.contains(&item.id));
            if bucket.awaiting_ack.is_empty() {
                bucket.claimed_at = None;
            }
            Ok(before - bucket.awaiting_ack.len())
        })
    }

    #[cfg(test)]
    fn acknowledge(&self, target: &str, ids: &[String]) -> usize {
        self.try_acknowledge(target, ids).unwrap()
    }

    pub(super) fn reserve_live(
        self: &Arc<Self>,
        prompt: &str,
        thread: Option<&str>,
    ) -> Option<SteerReservation> {
        if self.live_idle(prompt, thread) {
            return None;
        }
        let (target, item) = self.transact(false, |inner| {
            loop {
                let best = std::iter::once(prompt)
                    .chain(thread)
                    .filter_map(|id| Some((inner.buckets.get(id)?.items.front()?.arrival(), id)))
                    .min_by_key(|&(arrival, _)| arrival);
                let Some((expected_arrival, target)) = best else { return Ok(None) };
                let Some(bucket) = inner.buckets.get_mut(target) else {
                    return Ok(None);
                };
                self.pin(target, bucket)?;
                if bucket.items.front().map(PromptSteerItem::arrival) != Some(expected_arrival) {
                    if bucket.in_flight.is_empty() {
                        bucket.lease = None;
                    }
                    continue;
                }
                let Some(item) = bucket.items.pop_front() else {
                    if bucket.in_flight.is_empty() {
                        bucket.lease = None;
                    }
                    return Ok(None);
                };
                bucket.in_flight.push(item.clone());
                return Ok(Some((target, item)));
            }
        }).ok()??;
        Some(SteerReservation {
            queue: Arc::clone(self),
            target: target.to_owned(),
            items: vec![item],
        })
    }

    #[cfg(test)]
    pub(super) fn apply_to_prompt(
        self: &Arc<Self>,
        thread: &str,
        inbox: &WakeInbox,
        prompt: &mut String,
    ) -> (SteerReservation, std::collections::HashSet<u64>) {
        let (reservation, wakes, _) = self.try_apply_to_prompt(thread, inbox, prompt, "", None, true).unwrap();
        (reservation, wakes)
    }

    /// The active-thread guard serializes turns for the same thread locally.
    pub(super) fn try_apply_to_prompt(
        self: &Arc<Self>,
        thread_id: &str,
        inbox: &WakeInbox,
        prompt: &mut String,
        provider: &str,
        model: Option<&str>,
        ml_isolation: bool,
    ) -> QueueResult<(SteerReservation, std::collections::HashSet<u64>, bool)> {
        let reservation = SteerReservation {
            queue: Arc::clone(self),
            target: thread_id.to_owned(),
            items: self.take_pending(thread_id)?,
        };
        let wakes = inbox.pending_for_target(thread_id, provider, model, ml_isolation);
        let requested_at_ms = |timestamp: &str| {
            DateTime::parse_from_rfc3339(timestamp).map_or(0, |time| time.timestamp_millis())
        };
        let runs: Vec<_> = reservation
            .items
            .iter()
            .enumerate()
            .map(|(position, steer)| QueuedRun {
                id: steer.id.clone(),
                ordinal: position as u64,
                queue_position: None,
                requested_at_ms: requested_at_ms(&steer.created_at),
                lane: Lane::UserFollowUp,
            })
            .chain(
                wakes
                    .iter()
                    .enumerate()
                    .map(|(position, wake)| crate::wake_inbox::wake_queued_run(position, wake)),
            )
            .collect();
        if runs.is_empty() {
            return Ok((reservation, std::collections::HashSet::new(), false));
        }

        prompt.push_str(if wakes.is_empty() {
            "\n\n[Steer instructions]:\n"
        } else {
            "\n\n[Queued thread updates]:\n"
        });
        let mut applied_wakes = std::collections::HashSet::new();
        let mut applied_account_watch = false;
        let steer_bytes: usize = reservation.items.iter().map(|s| s.message.len()).sum();
        let mut account_notices =
            super::batch_wake_notice::AccountNotices::new(prompt.len() + steer_bytes, &wakes);
        for run in queued_runs_in_delivery_order(&runs) {
            if run.lane == Lane::UserFollowUp {
                let steer = &reservation.items[run.ordinal as usize];
                prompt.push_str("- ");
                prompt.push_str(&steer.message);
                prompt.push('\n');
            } else {
                if applied_wakes.len() == MAX_QUEUED_WAKE_NOTICES_PER_PROMPT {
                    continue;
                }
                let wake = &wakes[run.ordinal as usize];
                let (notice_body, notice_limit) = match wake.kind.as_str() {
                    crate::wake_inbox::KIND_DELEGATE_COMPLETION_BATCH => {
                        let summary = format_delegate_batch_wake_notice(&wake.payload)
                            .unwrap_or_else(|| wake.payload.to_string());
                        (secrets::redact_string(&summary), MAX_BATCH_WAKE_NOTICE_BYTES)
                    }
                    crate::wake_inbox::KIND_ACCOUNT_WATCH_ITEM => {
                        (account_notices.notice(&wake.payload), usize::MAX)
                    }
                    _ => (
                        secrets::redact_string(&wake.payload.to_string()),
                        MAX_QUEUED_WAKE_NOTICE_BYTES,
                    ),
                };
                // The outbound policy also inspects this prefix on every fallback.
                // Put the signal before the truncated payload for opaque ML messages
                // and ML-tainted account watch items classified prior to truncation.
                if super::batch_wake_notice::wake_is_ml_tainted(wake) {
                    prompt.push_str("- ML wake event (");
                } else {
                    prompt.push_str("- Wake event (");
                }
                prompt.push_str(&wake.kind);
                prompt.push_str("): ");
                if wake.kind == crate::wake_inbox::KIND_ACCOUNT_WATCH_ITEM {
                    applied_account_watch = true;
                    prompt.push_str(super::batch_wake_notice::ACCOUNT_WATCH_NOTICE_PREFIX);
                }
                prompt.push_str(truncate_utf8_bytes(&notice_body, notice_limit));
                prompt.push('\n');
                applied_wakes.insert(wake.sequence);
            }
        }
        Ok((reservation, applied_wakes, applied_account_watch))
    }

    /// Merge the oldest steers that fit into `to` in global admission order.
    ///
    /// CLI executors cannot read stdin mid-turn, so steers that arrive while a turn runs are
    /// carried to the thread's queue and applied by its next turn instead of being dropped.
    /// Overflow stays recoverable under the prompt ID, including while a turn holds reservations.
    pub fn carry_over(&self, from: &str, to: &str) -> usize {
        if from == to {
            return 0;
        }
        self.transact(true, |inner| {
            let Some(source) = inner.buckets.get_mut(from) else {
                return Ok(0);
            };
            if self.blocked(from, source) {
                return Ok(0);
            }
            self.prune_committed(source)?;
            let source_items_len = source.items.len();
            let source_total_len = source.len();
            let occupied = inner.buckets.get(to).map_or(0, SteerBucket::len);
            let count = source_items_len.min(MAX_QUEUED_STEERS.saturating_sub(occupied));
            if count == 0 {
                return Ok(0);
            }
            let mut moved = if count == source_total_len {
                inner.buckets.remove(from).unwrap().items
            } else {
                // Overflow, a client claim or an in-flight reservation pins the source bucket.
                // Leave the rest recoverable under the original ID if all slots are in use.
                inner.buckets.get_mut(from).unwrap().last_activity = Some(Instant::now());
                if !inner.make_room(to, self) {
                    return Ok(0);
                }
                inner.buckets.get_mut(from).unwrap().items.drain(..count).collect()
            };
            let bucket = inner.buckets.entry(to.to_owned()).or_default();
            for item in &mut moved {
                to.clone_into(&mut item.target_id);
            }
            moved.extend(bucket.items.drain(..));
            moved.make_contiguous().sort_by_key(PromptSteerItem::arrival);
            bucket.items = moved;
            bucket.last_activity = Some(Instant::now());
            Ok(count)
        }).unwrap_or(0)
    }
}

/// Owned by preparation until the first actual executor call.
pub(super) struct SteerReservation {
    queue: Arc<PromptSteerQueue>,
    target: String,
    pub(super) items: Vec<PromptSteerItem>,
}

impl SteerReservation {
    pub(super) fn commit(mut self) -> Vec<PromptSteerItem> {
        if self.items.is_empty() {
            return Vec::new();
        }
        let committed = self.queue.transact(true, |inner| {
            let bucket = inner.buckets.get_mut(&self.target).ok_or(UNAVAILABLE)?;
            self.unpin(bucket);
            Ok(())
        });
        if committed.is_err() {
            // The provider already owns these messages. Keep the lease, record
            // a durable committed tombstone so a crash never replays them, and
            // retry the queue removal on the next queue access.
            let ids: Vec<String> = self.items.iter().map(|item| item.id.clone()).collect();
            if let Some(journal) = self.queue.journal.as_ref() {
                journal.record_committed(&ids);
            }
            let mut local = self.queue.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            local.pending_removals.extend(ids);
        }
        std::mem::take(&mut self.items)
    }

    fn unpin(&self, bucket: &mut SteerBucket) {
        bucket.in_flight.retain(|held| !self.items.iter().any(|item| item.id == held.id));
        if bucket.in_flight.is_empty() {
            bucket.lease = None;
        }
    }
}

impl Drop for SteerReservation {
    fn drop(&mut self) {
        // Reservations stay pending on disk. Returning them is local-only,
        // including when the disk or journal lock has become unavailable.
        if self.items.is_empty() {
            return;
        }
        let mut inner = self.queue.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let bucket = inner.buckets.get_mut(&self.target).expect("reserved bucket is pinned");
        self.unpin(bucket);
        bucket.last_activity = Some(Instant::now());
        for item in self.items.drain(..).rev() {
            bucket.items.push_front(item);
        }
        bucket.items.make_contiguous().sort_by_key(PromptSteerItem::arrival);
    }
}

#[cfg(test)]
#[path = "steer_queue_shared_tests.rs"]
mod shared_tests;

#[cfg(test)]
#[path = "steer_queue_durable_tests.rs"]
mod durable_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_preparation_restores_fifo_ahead_of_concurrent_arrivals() {
        let queue = Arc::new(PromptSteerQueue::new());
        let now = Utc::now();
        let first = queue.enqueue("thread", "one", now).unwrap().0;
        let second = queue.enqueue("thread", "two", now).unwrap().0;
        let inbox = WakeInbox::new();
        let (batch, _) = queue.apply_to_prompt("thread", &inbox, &mut String::new());
        assert!(queue.claim("thread").is_empty());
        let third = thread::scope(|scope| {
            scope
                .spawn(|| queue.enqueue("thread", "three", now).unwrap().0)
                .join()
                .unwrap()
        });
        drop(batch);
        let expected = vec![first, second, third];
        assert_eq!(queue.list("thread"), expected);
        let (retry, _) = queue.apply_to_prompt("thread", &inbox, &mut String::new());
        assert_eq!(retry.commit(), expected);
        assert!(queue.list("thread").is_empty());
    }

    #[test]
    fn expired_claims_and_abandoned_targets_yield_capacity_only_under_pressure() {
        for claimed in [true, false] {
            let queue = PromptSteerQueue::new();
            let now = Utc::now();
            for i in 0..MAX_STEER_QUEUES {
                let target = format!("p{i}");
                queue.enqueue(&target, "lost", now).unwrap();
                if claimed {
                    assert_eq!(queue.claim(&target).len(), 1);
                }
            }
            assert_eq!(queue.enqueue("next", "new", now), Err((429, "steer_queue_full")));
            for bucket in queue.inner.lock().unwrap().buckets.values_mut() {
                if claimed {
                    bucket.claimed_at = Some(Instant::now() - STEER_CLAIM_LEASE);
                } else {
                    bucket.last_activity = Some(Instant::now() - STEER_IDLE_TTL);
                }
            }
            queue.enqueue("next", "new", now).unwrap();
            assert_eq!(queue.inner.lock().unwrap().buckets.len(), MAX_STEER_QUEUES);
            assert_eq!((0..MAX_STEER_QUEUES)
                .map(|i| queue.claim(&format!("p{i}")).len()).sum::<usize>(), MAX_STEER_QUEUES - 1);
        }
    }

    #[test]
    fn saturated_target_can_reuse_expired_claim_capacity() {
        let queue = PromptSteerQueue::new();
        for _ in 0..MAX_QUEUED_STEERS {
            queue.enqueue("t", "old", Utc::now()).unwrap();
        }
        assert_eq!(queue.claim("t").len(), MAX_QUEUED_STEERS);
        assert_eq!(queue.enqueue("t", "late", Utc::now()), Err((429, "steer_queue_full")));
        queue.inner.lock().unwrap().buckets.get_mut("t").unwrap().claimed_at =
            Some(Instant::now() - STEER_CLAIM_LEASE);
        let latest = queue.enqueue("t", "late", Utc::now()).unwrap().0;
        assert_eq!(queue.claim("t"), vec![latest]);
    }

    #[test]
    fn full_queue_preserves_all_targets_and_rejected_request_is_retryable() {
        let queue = Arc::new(PromptSteerQueue::new());
        let now = Utc::now();
        let originals: Vec<_> = (0..MAX_STEER_QUEUES)
            .map(|i| queue.enqueue(&format!("t{i}"), "keep", now).unwrap().0)
            .collect();
        let submit = || {
            queue.enqueue_submission(
                "overflow",
                "new",
                now,
                Some("retry"),
                IdleDispatchMode::Queue,
                false,
            )
        };
        assert_eq!(submit(), Err((429, "steer_queue_full")));
        let (batch, _) = queue.apply_to_prompt("t0", &WakeInbox::new(), &mut String::new());
        assert_eq!(submit(), Err((429, "steer_queue_full")));
        drop(batch);
        for item in originals {
            assert_eq!(queue.list(&item.target_id), vec![item]);
        }
        let pending = queue.claim("t0");
        assert_eq!(submit(), Err((429, "steer_queue_full")));
        assert_eq!(queue.acknowledge("t0", &[pending[0].id.clone()]), 1);
        assert!(submit().is_ok());
        assert_eq!(submit(), Err((409, "duplicate_request_id")));
    }

    #[test]
    fn carry_over_counts_reservations_and_claims_and_keeps_overflow_in_order() {
        let queue = Arc::new(PromptSteerQueue::new());
        let now = Utc::now();
        queue.enqueue("thread", "reserved", now).unwrap();
        let (reservation, _) = queue.apply_to_prompt("thread", &WakeInbox::new(), &mut String::new());
        queue.enqueue("thread", "claimed", now).unwrap();
        let claim = queue.claim("thread");
        for _ in 0..MAX_QUEUED_STEERS - 3 {
            queue.enqueue("thread", "existing", now).unwrap();
        }
        let first = queue.enqueue("source", "first", now).unwrap().0;
        let second = queue.enqueue("source", "second", now).unwrap().0;
        let third = queue.enqueue("source", "third", now).unwrap().0;
        assert_eq!(queue.carry_over("source", "thread"), 1);
        assert_eq!(queue.list("thread").last().unwrap().id, first.id);
        assert_eq!(queue.carry_over("source", "thread"), 0);
        assert_eq!(queue.list("source"), vec![second, third]);
        drop(reservation);
        assert_eq!(queue.list("thread")[0].message, "reserved");
        assert_eq!(queue.acknowledge("thread", &[claim[0].id.clone()]), 1);
        assert_eq!(queue.carry_over("source", "thread"), 1);
        assert_eq!(queue.list("source")[0].message, "third");
        assert_eq!(queue.list("thread").len(), MAX_QUEUED_STEERS);
    }

    #[test]
    fn carry_over_preserves_outstanding_claim_and_never_exceeds_target_bound() {
        let queue = PromptSteerQueue::new();
        let now = Utc::now();
        let first = queue.enqueue("source", "claimed", now).unwrap().0;
        assert_eq!(queue.claim("source"), vec![first.clone()]);
        let next = queue.enqueue("source", "later", now).unwrap().0;
        for i in 1..MAX_STEER_QUEUES {
            queue.enqueue(&format!("t{i}"), "keep", now).unwrap();
        }
        assert_eq!(queue.carry_over("source", "new"), 0);
        assert_eq!(queue.list("source"), vec![next.clone()]);
        assert_eq!(queue.drain("t1").len(), 1);
        assert_eq!(queue.carry_over("source", "new"), 1);
        assert_eq!(queue.list("new")[0].id, next.id);
        assert_eq!(queue.claim("source"), vec![first]);
    }

    #[test]
    fn head_cannot_claim_and_lost_drain_replays_until_exact_ack() {
        let cfg = WebHostConfig::new();
        let now = Utc::now();
        let queue = &cfg.prompt_steer_queue;
        let first = queue.enqueue("thread", "one", now).unwrap().0;
        let get = |method| {
            let response =
                respond_prompt_steer(method, Some("id=thread&drain=1"), &[], Some(&cfg), now);
            assert_eq!(response.status, 200);
            serde_json::from_slice::<Value>(&response.body).unwrap()
        };
        let snap = Snapshot {
            status: &json!({}),
            providers: &json!({}),
        };
        let response = crate::http::route_with_web_host(
            b"HEAD /v1/prompt/steer?id=thread&drain=1 HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            &snap,
            &cfg,
            None,
            now,
        );
        assert_eq!(response.status, 200);
        assert!(response.body.is_empty());
        assert_eq!(get("HEAD")["drained"], false);
        assert_eq!(queue.list("thread"), vec![first.clone()]);
        let lost = get("GET");
        assert_eq!(lost["steers"][0]["id"], first.id);
        assert_eq!(get("GET"), lost);
        let next = queue.enqueue("thread", "two", now).unwrap().0;
        let ack = |body: Value| {
            respond_prompt_steer("POST", None, body.to_string().as_bytes(), Some(&cfg), now)
        };
        assert_eq!(
            ack(json!({"id":"thread","ack_ids":[first.id],"text":"bad"})).status,
            400
        );
        assert_eq!(
            ack(json!({"id":"thread","ack_ids":vec![first.id.clone(); MAX_QUEUED_STEERS + 1]})).status,
            400
        );
        assert_eq!(get("GET")["steers"].as_array().unwrap().len(), 2);
        for (target, count) in [("wrong", 0), ("thread", 1), ("thread", 0)] {
            let response = ack(json!({"id":target, "ack_ids":[first.id]}));
            assert_eq!(response.status, 200);
            assert_eq!(
                serde_json::from_slice::<Value>(&response.body).unwrap()["acknowledged"],
                count
            );
        }
        assert_eq!(get("GET")["steers"], json!([next]));
    }
}
