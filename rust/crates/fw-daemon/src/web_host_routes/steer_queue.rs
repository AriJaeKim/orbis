//! Bounded queue of mid-turn steer messages behind `/v1/prompt/steer`.

use super::*;

/// One queued mid-turn steer message waiting to be read by the active or next turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptSteerItem {
    pub id: String,
    pub target_id: String,
    pub message: String,
    pub status: String,
    pub created_at: String,
}

#[derive(Debug, Default)]
pub(super) struct SteerBucket {
    items: VecDeque<PromptSteerItem>,
    updated_seq: u64,
}

#[derive(Debug, Default)]
pub(super) struct SteerQueueInner {
    buckets: BTreeMap<String, SteerBucket>,
    submissions: SubmissionDeduplicator,
    seq_counter: u64,
}

/// Thread-safe, bounded in-memory mid-turn steer queue keyed by `prompt_id` or `thread_id`.
#[derive(Debug, Default)]
pub struct PromptSteerQueue {
    inner: Mutex<SteerQueueInner>,
}

impl PromptSteerQueue {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Validate, secret-redact, and enqueue one steer message for `target_id`.
    pub fn enqueue(
        &self,
        target_id: &str,
        message: &str,
        now: DateTime<Utc>,
    ) -> Result<(PromptSteerItem, usize), (u16, &'static str)> {
        self.enqueue_submission(
            target_id,
            message,
            now,
            None,
            IdleDispatchMode::Queue,
            false,
        )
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

        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let admitted_at = Instant::now();
        if request_id.is_some_and(|id| inner.submissions.contains(target_id, id, admitted_at)) {
            return Err((409, "duplicate_request_id"));
        }
        if when_idle.rejects(target_active) {
            return Err((409, "thread_idle"));
        }
        if !inner.buckets.contains_key(target_id) && inner.buckets.len() >= MAX_STEER_QUEUES
            && let Some(evict_key) = inner
                .buckets
                .iter()
                .min_by_key(|(_, b)| (!b.items.is_empty(), b.updated_seq))
                .map(|(k, _)| k.clone())
        {
            inner.buckets.remove(&evict_key);
        }
        inner.seq_counter = inner.seq_counter.saturating_add(1);
        let seq = inner.seq_counter;
        let bucket = inner.buckets.entry(target_id.to_owned()).or_default();
        if bucket.items.len() >= MAX_QUEUED_STEERS {
            return Err((429, "steer_queue_full"));
        }
        let item = PromptSteerItem {
            id: format!("steer_{seq}"),
            target_id: target_id.to_owned(),
            message: bounded_msg,
            status: "waiting".to_owned(),
            created_at: now.to_rfc3339(),
        };
        bucket.items.push_back(item.clone());
        bucket.updated_seq = seq;
        let count = bucket.items.len();
        if let Some(id) = request_id {
            inner
                .submissions
                .record_accepted(target_id, id, admitted_at);
        }
        Ok((item, count))
    }

    /// Snapshot queued steers for `target_id` without draining them.
    #[must_use]
    pub fn list(&self, target_id: &str) -> Vec<PromptSteerItem> {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner
            .buckets
            .get(target_id)
            .map(|b| b.items.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Drain all queued steers for `target_id` in FIFO order.
    #[must_use]
    pub fn drain(&self, target_id: &str) -> Vec<PromptSteerItem> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(bucket) = inner.buckets.get_mut(target_id) else {
            return Vec::new();
        };
        bucket.items.drain(..).collect()
    }

    /// Append queued input in delivery order and return the steers applied to this turn.
    /// The active-thread guard serializes turns for the same thread.
    pub(super) fn apply_to_prompt(
        &self,
        thread_id: &str,
        inbox: &WakeInbox,
        prompt: &mut String,
    ) -> (Vec<PromptSteerItem>, std::collections::HashSet<u64>) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut empty = VecDeque::new();
        let steers = inner
            .buckets
            .get_mut(thread_id)
            .map_or(&mut empty, |bucket| &mut bucket.items);
        let wakes = inbox.pending_for_prompt(thread_id);
        let requested_at_ms = |timestamp: &str| {
            DateTime::parse_from_rfc3339(timestamp).map_or(0, |time| time.timestamp_millis())
        };
        let runs: Vec<_> = steers
            .iter()
            .enumerate()
            .map(|(position, steer)| QueuedRun {
                id: steer.id.clone(),
                ordinal: position as u64,
                queue_position: None,
                requested_at_ms: requested_at_ms(&steer.created_at),
                lane: Lane::UserFollowUp,
            })
            .chain(wakes.iter().enumerate().map(|(position, wake)| QueuedRun {
                id: wake.sequence.to_string(),
                ordinal: position as u64,
                queue_position: None,
                requested_at_ms: requested_at_ms(&wake.emitted_at),
                lane: if matches!(
                    wake.kind.as_str(),
                    KIND_DELEGATE_COMPLETION | KIND_DELEGATE_COMPLETION_BATCH
                ) {
                    Lane::DelegatedCompletion
                } else {
                    Lane::Wake
                },
            }))
            .collect();
        if runs.is_empty() {
            return (Vec::new(), std::collections::HashSet::new());
        }

        prompt.push_str(if wakes.is_empty() {
            "\n\n[Steer instructions]:\n"
        } else {
            "\n\n[Queued thread updates]:\n"
        });
        let mut applied_steers = Vec::new();
        let mut applied_wakes = std::collections::HashSet::new();
        for run in queued_runs_in_delivery_order(&runs) {
            if run.lane == Lane::UserFollowUp {
                let steer = steers.pop_front().expect("ordered steer is still queued");
                prompt.push_str("- ");
                prompt.push_str(&steer.message);
                prompt.push('\n');
                applied_steers.push(steer);
            } else {
                if applied_wakes.len() == MAX_QUEUED_WAKE_NOTICES_PER_PROMPT {
                    continue;
                }
                let wake = &wakes[run.ordinal as usize];
                let (notice_body, notice_limit) =
                    if wake.kind == crate::wake_inbox::KIND_DELEGATE_COMPLETION_BATCH {
                        let summary = format_delegate_batch_wake_notice(&wake.payload)
                            .unwrap_or_else(|| wake.payload.to_string());
                        (secrets::redact_string(&summary), MAX_BATCH_WAKE_NOTICE_BYTES)
                    } else {
                        (
                            secrets::redact_string(&wake.payload.to_string()),
                            MAX_QUEUED_WAKE_NOTICE_BYTES,
                        )
                    };
                prompt.push_str("- Wake event (");
                prompt.push_str(&wake.kind);
                prompt.push_str("): ");
                prompt.push_str(truncate_utf8_bytes(&notice_body, notice_limit));
                prompt.push('\n');
                applied_wakes.insert(wake.sequence);
            }
        }
        (applied_steers, applied_wakes)
    }

    /// Move every steer queued under `from` to the front of `to`, keeping FIFO order.
    ///
    /// CLI executors cannot read stdin mid-turn, so steers that arrive while a turn runs are
    /// carried to the thread's queue and applied by its next turn instead of being dropped.
    /// Carried items were already admitted under the per-target cap, so none are rejected here.
    pub fn carry_over(&self, from: &str, to: &str) -> usize {
        if from == to {
            return 0;
        }
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(source) = inner.buckets.remove(from) else {
            return 0;
        };
        let mut moved = source.items;
        if moved.is_empty() {
            return 0;
        }
        let count = moved.len();
        inner.seq_counter = inner.seq_counter.saturating_add(1);
        let seq = inner.seq_counter;
        let bucket = inner.buckets.entry(to.to_owned()).or_default();
        for item in &mut moved {
            to.clone_into(&mut item.target_id);
        }
        moved.extend(bucket.items.drain(..));
        bucket.items = moved;
        bucket.updated_seq = seq;
        count
    }
}
