#![forbid(unsafe_code)]

use super::model::{DelegateRun, DelegateState, ThreadMessage};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub(super) const COMPACTED_PREVIEW_ELLIPSIS: &str = "...";
const WAKE_LANE_PRIORITY_DELEGATED_COMPLETION: u8 = 0;
const WAKE_LANE_PRIORITY_WAKE_NOTIFICATION: u8 = 1;
const WAKE_LANE_PRIORITY_USER_MESSAGE: u8 = 2;
const MESSAGE_META_RUN_ID_KEY: &str = "run_id";
const MESSAGE_META_DELEGATE_ID_KEY: &str = "delegate_id";

/// Compact a settled delegate's summary to a bounded character preview for list/overview responses (`#48506`).
///
/// Only terminal non-failure runs (`Completed`, `Cancelled`) are compacted. In-flight runs
/// (`Starting`, `Working`) are left intact, and [`DelegateState::Failed`] error diagnostics
/// are **never** truncated regardless of `max_chars`.
pub fn compact_settled_delegate_preview(delegate: &DelegateRun, max_chars: usize) -> DelegateRun {
    let mut out = delegate.clone();
    if !delegate.state.is_terminal() || delegate.state == DelegateState::Failed {
        return out;
    }
    let Some(summary) = delegate.summary.as_deref() else {
        return out;
    };
    if summary.chars().count() <= max_chars {
        return out;
    }
    let compacted = if max_chars == 0 {
        String::new()
    } else {
        let ellipsis_chars = COMPACTED_PREVIEW_ELLIPSIS.chars().count();
        if max_chars <= ellipsis_chars {
            summary.chars().take(max_chars).collect()
        } else {
            let keep_chars = max_chars - ellipsis_chars;
            let prefix: String = summary.chars().take(keep_chars).collect();
            format!("{}{}", prefix.trim_end(), COMPACTED_PREVIEW_ELLIPSIS)
        }
    };
    out.summary = Some(compacted);
    out
}

/// Delivery priority lane for queued thread wake/steer items (`#52020`).
///
/// Priority order (`DelegatedCompletion` -> `WakeNotification` -> `UserMessage`) ensures
/// interactive user steers never overtake automatic wakes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WakeLane {
    /// Terminal completion or failure wake from a delegated child run (highest priority).
    DelegatedCompletion,
    /// Scheduled or system wake notification (middle priority).
    WakeNotification,
    /// Interactive user message or mid-turn steer (lowest priority).
    UserMessage,
}

impl WakeLane {
    /// Numeric priority rank (lower values drain first).
    pub const fn priority(self) -> u8 {
        match self {
            Self::DelegatedCompletion => WAKE_LANE_PRIORITY_DELEGATED_COMPLETION,
            Self::WakeNotification => WAKE_LANE_PRIORITY_WAKE_NOTIFICATION,
            Self::UserMessage => WAKE_LANE_PRIORITY_USER_MESSAGE,
        }
    }
}

/// Delivery lifecycle state for a queued wake item (`#51994`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WakeDeliveryState {
    Pending,
    SteeredQueued,
    Consumed,
    Interrupted,
}

/// One queued wake/steer entry scheduled for deterministic delivery into a parent thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WakeQueueItem {
    pub id: String,
    pub lane: WakeLane,
    /// Request timestamp in milliseconds since Unix epoch.
    pub requested_at_ms: i64,
    /// Monotonic enqueue sequence number for deterministic same-millisecond tie-breaking.
    pub sequence: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub state: WakeDeliveryState,
}

/// Sort queued wake items deterministically across the 3 delivery lanes (`#52020`).
///
/// Ordering:
/// 1. [`WakeLane::priority`] ascending (`DelegatedCompletion` < `WakeNotification` < `UserMessage`).
/// 2. `requested_at_ms` ascending (FIFO by request time within each lane).
/// 3. `sequence` ascending, then `id` ascending for total deterministic stability.
pub fn sort_wake_queue(items: &mut [WakeQueueItem]) {
    items.sort_by(|a, b| {
        a.lane
            .priority()
            .cmp(&b.lane.priority())
            .then_with(|| a.requested_at_ms.cmp(&b.requested_at_ms))
            .then_with(|| a.sequence.cmp(&b.sequence))
            .then_with(|| a.id.cmp(&b.id))
    });
}

/// Reopen any mid-turn `SteeredQueued` wake items that were never read before turn end (`#51994`).
/// Returns the number of items transitioned back to [`WakeDeliveryState::Pending`].
pub fn reopen_unread_steered_wakes(items: &mut [WakeQueueItem]) -> usize {
    let mut reopened = 0usize;
    for item in items {
        if item.state == WakeDeliveryState::SteeredQueued {
            item.state = WakeDeliveryState::Pending;
            reopened += 1;
        }
    }
    reopened
}

/// Extract the delegate run identifier from a [`ThreadMessage`]'s structured metadata,
/// checking `"run_id"` first and falling back to `"delegate_id"`.
pub fn message_run_id(message: &ThreadMessage) -> Option<&str> {
    let obj = message.metadata.as_ref()?.as_object()?;
    obj.get(MESSAGE_META_RUN_ID_KEY)
        .or_else(|| obj.get(MESSAGE_META_DELEGATE_ID_KEY))
        .and_then(|value| value.as_str())
        .filter(|id| !id.is_empty())
}

/// `HashMap`-backed `O(N)` run-grouped message lookup for delegate wait evaluation (`#50556`).
///
/// Constructed once per wait evaluation in a single linear pass over a thread's messages so
/// evaluating `M` delegated runs takes `O(N + M)` time instead of `O(N * M)` linear scans.
#[derive(Debug, Default)]
pub struct RunMessageIndex<'a> {
    by_run: HashMap<&'a str, Vec<&'a ThreadMessage>>,
}

impl<'a> RunMessageIndex<'a> {
    /// Group all messages with a non-empty `run_id` (or `delegate_id`) metadata key
    /// in a single `O(N)` pass while preserving chronological message order per run.
    pub fn from_messages(messages: &'a [ThreadMessage]) -> Self {
        let mut by_run: HashMap<&'a str, Vec<&'a ThreadMessage>> = HashMap::new();
        for message in messages {
            if let Some(run_id) = message_run_id(message) {
                by_run.entry(run_id).or_default().push(message);
            }
        }
        Self { by_run }
    }

    /// Return all messages associated with `run_id` in chronological order (`O(1)` lookup).
    pub fn messages_for_run(&self, run_id: &str) -> &[&'a ThreadMessage] {
        self.by_run.get(run_id).map_or(&[], Vec::as_slice)
    }

    /// Return the newest message associated with `run_id` (`O(1)` lookup).
    pub fn latest_for_run(&self, run_id: &str) -> Option<&'a ThreadMessage> {
        self.by_run
            .get(run_id)
            .and_then(|msgs| msgs.last().copied())
    }

    /// Return true when at least one message exists for `run_id` (`O(1)` lookup).
    pub fn has_messages_for_run(&self, run_id: &str) -> bool {
        self.by_run.contains_key(run_id)
    }

    /// Number of distinct run IDs present in the index.
    pub fn run_count(&self) -> usize {
        self.by_run.len()
    }
}

/// Group thread messages by delegate `run_id` into a `HashMap` in a single `O(N)` pass (`#50556`).
pub fn group_messages_by_run_id(
    messages: &[ThreadMessage],
) -> HashMap<&str, Vec<&ThreadMessage>> {
    RunMessageIndex::from_messages(messages).by_run
}
