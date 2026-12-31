//! Bounded, sequenced per-thread wake inbox.
//!
//! Delegate completions and PR/CI watch transitions push structured wake events here so a
//! parent orchestrator thread wakes up with the child's (or PR's) status without polling the
//! underlying resource. Consumers read with `GET /v1/wake/inbox?thread_id=..&since=..`.
//! Unacknowledged terminal PR wakes are exempt from the history limit.
//! History drops oldest first. `discarded_through` reports the highest dropped
//! sequence so a reader can detect a gap.
//! Grouped result delivery inspired by NousResearch/hermes-agent
//! (tools/delegate_task_tool.py, MIT). See NOTICE.
#![forbid(unsafe_code)]

use crate::logging::LogThrottle;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    sync::{Mutex, MutexGuard},
    time::{Duration, Instant},
};

/// Maximum history events retained across all threads.
pub const MAX_INBOX_EVENTS: usize = 512;
/// Default and maximum events returned by one [`WakeInbox::poll`].
pub const DEFAULT_POLL_LIMIT: usize = 50;
pub const MAX_POLL_LIMIT: usize = 200;

/// Minimum and maximum numbers of children in an explicit completion batch.
pub const MIN_DELEGATE_BATCH_SIZE: usize = 2;
pub const MAX_DELEGATE_BATCH_SIZE: usize = 16;
/// Maximum group ID length in ASCII bytes.
pub const MAX_BATCH_GROUP_ID_BYTES: usize = 128;
/// Maximum open groups across all inbox threads.
pub const MAX_TRACKED_BATCH_GROUPS: usize = 64;
/// Seconds to wait for siblings after the first terminal result.
pub const BATCH_WAIT_TIMEOUT_SECS: u64 = 30;

/// Wake kind emitted when a delegated child reaches a terminal state.
pub const KIND_DELEGATE_COMPLETION: &str = "delegate_completion";
/// Wake kind emitted once for a completed or timed-out group.
pub const KIND_DELEGATE_COMPLETION_BATCH: &str = "delegate_completion_batch";
/// Wake kind emitted when a watched PR's checks, reviews or lifecycle change.
pub const KIND_PR_UPDATE: &str = "pr_update";
/// Wake kind emitted for a new item from a watched account's sanctioned feed.
pub const KIND_ACCOUNT_WATCH_ITEM: &str = "account_watch_item";

/// One structured wake event addressed to a thread.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InboxEvent {
    pub sequence: u64,
    pub thread_id: String,
    pub kind: String,
    pub emitted_at: String,
    pub payload: Value,
}

/// One page of wake events plus cursor metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InboxPage {
    pub events: Vec<InboxEvent>,
    /// Highest sequence ever issued (use as the next `since` when `events` is empty).
    pub latest_sequence: u64,
    /// Highest sequence evicted from the bounded buffer (0 when nothing was dropped).
    pub discarded_through: u64,
    /// Sequence to pass as `since` for the next page.
    pub next_since: u64,
    /// `true` when more matching events exist after this page.
    pub has_more: bool,
}

#[derive(Debug)]
pub(crate) struct DelegateBatch {
    group_id: String,
    size: usize,
}

impl DelegateBatch {
    pub(crate) fn from_fields(
        group_id: Option<String>,
        size: Option<usize>,
    ) -> Result<Option<Self>, &'static str> {
        match (group_id, size) {
            (None, None) => Ok(None),
            (Some(group_id), Some(size))
                if !group_id.is_empty()
                    && group_id.len() <= MAX_BATCH_GROUP_ID_BYTES
                    && group_id != "."
                    && !group_id.contains("..")
                    && group_id
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
                    && (MIN_DELEGATE_BATCH_SIZE..=MAX_DELEGATE_BATCH_SIZE).contains(&size) =>
            {
                Ok(Some(Self { group_id, size }))
            }
            _ => Err("invalid_delegate_batch"),
        }
    }
}

#[derive(Debug)]
pub(crate) enum BatchAdmissionError<E> {
    AtCapacity,
    Conflict,
    Persist(E),
}

#[derive(Debug,Clone,Serialize,Deserialize)]
struct BatchMember {
    id: String,
    completion: Option<Value>,
}

#[derive(Debug,Clone,Serialize,Deserialize)]
struct BatchGroup {
    size: usize,
    members: Vec<BatchMember>,
    #[serde(skip)]
    deadline: Option<Instant>,
}

#[derive(Debug,Clone,Serialize,Deserialize)]
struct RetainedEvent {
    event: InboxEvent,
    applied_to_prompt: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    account_dispatch: Option<AccountDispatch>,
    completed_batch_runs: Vec<String>,
}

#[derive(Debug, Default)]
struct InboxState {
    sequence: u64,
    discarded_through: u64,
    events: VecDeque<RetainedEvent>,
    mailbox_discarded_through: u64,
    mailbox_unavailable: bool,
    account_unavailable: bool,
    pr_unavailable: bool,
    messages: VecDeque<mailbox::MessageEnvelope>,
    bot_loops: crate::wake_router::BotLoopGuard,
    loop_chain: loop_chain::ChainGuard,
    batches: BTreeMap<(String, String), BatchGroup>,
    completed_batch_runs: HashSet<String>,
    last_account_batch: Option<String>,
    disk_stamps: Option<(Instant, [Option<crate::storage::FileStamp>; 5])>,
}

impl InboxState {
    fn push(
        &mut self,
        thread_id: &str,
        kind: &str,
        payload: Value,
        emitted_at: String,
        completed_batch_runs: Vec<String>,
    ) -> u64 {
        self.append(thread_id, kind, payload, emitted_at, completed_batch_runs);
        self.trim_history();
        self.sequence
    }

    fn append(
        &mut self,
        thread_id: &str,
        kind: &str,
        payload: Value,
        emitted_at: String,
        completed_batch_runs: Vec<String>,
    ) {
        self.sequence = self.sequence.saturating_add(1);
        self.events.push_back(RetainedEvent {
            event: InboxEvent {
                sequence: self.sequence,
                thread_id: thread_id.to_owned(),
                kind: kind.to_owned(),
                emitted_at,
                payload,
            },
            applied_to_prompt: false,
            account_dispatch: None,
            completed_batch_runs,
        });
    }

    fn trim_history(&mut self) {
        let overflow = durable::pending_overflow(&self.events);
        if self.events.len() <= MAX_INBOX_EVENTS && overflow.is_empty() {
            return;
        }
        let history = |row: &RetainedEvent| row.applied_to_prompt || !durable::is_durable(row);
        let count = self.events.iter().filter(|row| history(row)).count();
        let mut excess = count.saturating_sub(MAX_INBOX_EVENTS);
        self.events.retain(|row| {
            if !overflow.contains(&row.event.sequence) {
                if excess == 0 || !history(row) {
                    return true;
                }
                excess -= 1;
            }
            self.discarded_through = self.discarded_through.max(row.event.sequence);
            for id in &row.completed_batch_runs {
                self.completed_batch_runs.remove(id);
            }
            false
        });
    }

    fn publish_batch(&mut self, key: (String, String), group: BatchGroup, timed_out: bool) {
        let (thread_id, group_id) = key;
        let unregistered_count = group.size - group.members.len();
        let mut completed = Vec::new();
        let mut completed_ids = Vec::new();
        let mut pending = Vec::new();
        for member in group.members {
            if let Some(payload) = member.completion {
                completed.push(payload);
                self.completed_batch_runs.insert(member.id.clone());
                completed_ids.push(member.id);
            } else {
                pending.push(member.id);
            }
        }
        self.push(
            &thread_id,
            KIND_DELEGATE_COMPLETION_BATCH,
            json!({
                "batch_group_id": group_id,
                "batch_size": group.size,
                "timed_out": timed_out,
                "completed": completed,
                "pending_run_ids": pending,
                "unregistered_count": unregistered_count,
            }),
            chrono::Utc::now().to_rfc3339(),
            completed_ids,
        );
    }

    fn flush_expired(&mut self, now: Instant) {
        let mut expired: Vec<_> = self
            .batches
            .iter()
            .filter_map(|(key, group)| {
                group
                    .deadline
                    .filter(|&deadline| deadline <= now)
                    .map(|deadline| (deadline, key.clone()))
            })
            .collect();
        expired.sort_unstable();
        for (_, key) in expired {
            let group = self
                .batches
                .remove(&key)
                .expect("expired group is still present");
            self.publish_batch(key, group, true);
        }
    }
}

/// Thread-safe bounded wake inbox shared by the session service and the PR watcher.
#[derive(Debug, Default)]
pub struct WakeInbox {
    disk: Option<durable::Disk>,
    unavailable: bool,
    refresh_log: LogThrottle,
    batch_log: LogThrottle,
    state: Mutex<InboxState>,
    adapter: Mutex<Option<std::sync::mpsc::SyncSender<()>>>,
}

mod account;
pub(crate) use account::{AccountDispatch, PendingAccountThread, wake_queued_run};
mod durable;
pub mod loop_chain;
pub mod mailbox;
pub(crate) mod delivery_adapter;

pub use mailbox::{
    AckOutcome, KIND_MAILBOX_MESSAGE, MAX_MAILBOX_BODY_BYTES, MAX_MAILBOX_FILE_BYTES,
    MAX_MAILBOX_MESSAGES, MAX_MESSAGES_PER_RECIPIENT, MailboxError, MessageEnvelope, MessageKind,
    MessagePage, MessageState, MessageUrgency, NewMessage, SendOutcome,
};

#[cfg(test)]
mod mailbox_tests;

impl WakeInbox {
    pub fn new() -> Self {
        Self::default()
    }

    // Wake consumers pull from this inbox. Materialize expired batches before any
    // consumer observes a cursor and before admitting or recording a completion.
    fn lock_state(&self) -> MutexGuard<'_, InboxState> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn ready_state(&self) -> MutexGuard<'_, InboxState> {
        let mut state = self.lock_state();
        self.refresh_log
            .report("wake inbox refresh", self.refresh_if_changed(&mut state).err());
        let now = Instant::now();
        // Another producer can also flush the expired batch between polls.
        let expired = state.batches.values().any(|group| group.deadline.is_some_and(|at| at <= now));
        let error = if expired {
            self.update(&mut state, |_| ()).err()
        } else {
            None
        };
        self.batch_log.report("completion batch persistence", error);
        state
    }

    /// Account items require a durable batch ID. Other producers get zero if storage failed.
    pub fn push(
        &self,
        thread_id: &str,
        kind: &str,
        payload: Value,
        emitted_at: impl Into<String>,
    ) -> u64 {
        if kind == KIND_ACCOUNT_WATCH_ITEM {
            return 0;
        }
        self.update(&mut self.lock_state(), |state| {
            state.push(thread_id, kind, payload, emitted_at.into(), Vec::new())
        }).unwrap_or_else(|e| {
            eprintln!("wake persistence failed: {e}");
            0
        })
    }

    // Admit and persist under the same inbox lock so a timeout cannot publish a
    // pending ID for a child whose creation ultimately fails.
    pub(crate) fn register_batch_member<T, E>(
        &self,
        thread_id: &str,
        batch: &DelegateBatch,
        run_id: &str,
        persist: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, BatchAdmissionError<E>> {
        let mut state = self.ready_state();
        let key = (thread_id.to_owned(), batch.group_id.clone());
        if state.completed_batch_runs.contains(run_id)
            || state
                .batches
                .values()
                .any(|group| group.members.iter().any(|member| member.id == run_id))
            || state.events.iter().any(|record| {
                let event = &record.event;
                event.thread_id == thread_id
                    && event.kind == KIND_DELEGATE_COMPLETION_BATCH
                    && event.payload["batch_group_id"].as_str() == Some(&batch.group_id)
            })
        {
            return Err(BatchAdmissionError::Conflict);
        }
        match state.batches.get(&key) {
            Some(group) if group.size != batch.size || group.members.len() == group.size => {
                return Err(BatchAdmissionError::Conflict);
            }
            None if state.batches.len() >= MAX_TRACKED_BATCH_GROUPS => {
                return Err(BatchAdmissionError::AtCapacity);
            }
            _ => {}
        }
        let child = persist().map_err(BatchAdmissionError::Persist)?;
        let group = state.batches.entry(key).or_insert_with(|| BatchGroup {
            size: batch.size,
            members: Vec::new(),
            deadline: None,
        });
        group.members.push(BatchMember {
            id: run_id.to_owned(),
            completion: None,
        });
        Ok(child)
    }

    // Release membership when command planning fails before the run starts.
    pub(crate) fn unregister_batch_member(
        &self,
        thread_id: &str,
        batch: &DelegateBatch,
        run_id: &str,
    ) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = (thread_id.to_owned(), batch.group_id.clone());
        if let Some(group) = state.batches.get_mut(&key) {
            group.members.retain(|member| member.id != run_id);
            if group.members.is_empty() {
                state.batches.remove(&key);
            }
        }
    }

    pub(crate) fn complete_delegate(
        &self,
        thread_id: &str,
        run_id: &str,
        payload: Value,
        emitted_at: String,
    ) -> std::io::Result<()> {
        self.update(&mut self.lock_state(), |state| {
            if state.completed_batch_runs.contains(run_id) {
                return;
            }
            let Some((key, group, index)) = state.batches.iter_mut().find_map(|(key, group)| {
                if key.0 != thread_id {
                    return None;
                }
                let index = group
                    .members
                    .iter()
                    .position(|member| member.id == run_id)?;
                Some((key, group, index))
            }) else {
                // Ungrouped children and children that finish after their group's
                // timeout both deliver immediately.
                state.completed_batch_runs.insert(run_id.to_owned());
                state.push(
                    thread_id,
                    KIND_DELEGATE_COMPLETION,
                    payload,
                    emitted_at,
                    vec![run_id.to_owned()],
                );
                return;
            };
            if group.members[index].completion.is_some() {
                return;
            }
            group.members[index].completion = Some(payload);
            if group.members.len() == group.size
                && group
                    .members
                    .iter()
                    .all(|member| member.completion.is_some())
            {
                let key = key.clone();
                let group = state
                    .batches
                    .remove(&key)
                    .expect("completed group is still present");
                state.publish_batch(key, group, false);
            } else {
                group.deadline.get_or_insert_with(|| {
                    Instant::now() + Duration::from_secs(BATCH_WAIT_TIMEOUT_SECS)
                });
            }
        })
    }

    /// Return up to `limit` events with `sequence > since`, optionally for one thread.
    pub fn poll(&self, thread_id: Option<&str>, since: u64, limit: usize) -> InboxPage {
        let limit = limit.clamp(1, MAX_POLL_LIMIT);
        let state = self.ready_state();
        let mut combined: Vec<InboxEvent> = state
            .events
            .iter()
            .map(|record| &record.event)
            .filter(|e| e.sequence > since && thread_id.is_none_or(|id| e.thread_id == id))
            .cloned()
            .chain(state.messages.iter().filter_map(|m| {
                if m.seq <= since {
                    return None;
                }
                let ev = mailbox::to_wake_event(m)?;
                thread_id.is_none_or(|id| ev.thread_id == id).then_some(ev)
            }))
            .collect();
        combined.sort_by_key(|e| e.sequence);
        let has_more = combined.len() > limit;
        combined.truncate(limit);
        let next_since = combined.last().map_or(since, |e| e.sequence);
        InboxPage {
            events: combined,
            latest_sequence: state.sequence,
            discarded_through: state.discarded_through.max(state.mailbox_discarded_through),
            next_since,
            has_more,
        }
    }

    #[cfg(test)]
    pub(crate) fn pending_for_prompt(&self, thread_id: &str) -> Vec<InboxEvent> {
        self.pending_for_target(thread_id, "", None, true)
    }

    pub(crate) fn pending_for_target(
        &self, thread_id: &str, provider: &str, model: Option<&str>, ml_isolation: bool,
    ) -> Vec<InboxEvent> {
        let allow_ml = !ml_isolation || mailbox::verified_binding(provider, model.unwrap_or_default());
        let state = self.ready_state();
        let mut combined: Vec<InboxEvent> = state
            .events
            .iter()
            .filter(|record| !record.applied_to_prompt && record.event.thread_id == thread_id
                && !matches!(record.account_dispatch, Some(AccountDispatch::Worker { .. })))
            .map(|record| record.event.clone())
            .chain(state.messages.iter().filter_map(|m| {
                if m.to.starts_with("t3:") || m.state != MessageState::Queued || (m.ml_tainted && !allow_ml)
                    || mailbox::wake_thread_id(&m.to) != thread_id
                {
                    return None;
                }
                mailbox::to_prompt_event(m)
            }))
            .collect();
        combined.sort_by_key(|e| e.sequence);
        combined
    }

    pub(crate) fn mark_applied_to_prompt(&self, sequences: &HashSet<u64>) {
        if sequences.is_empty() {
            return;
        }
        if let Err(e) = self.update(&mut self.lock_state(), |state| {
            account::apply_prompt_ack(state, sequences);
        }) {
            eprintln!("completion acknowledgement persistence failed: {e}");
        }
    }

    /// Highest sequence ever issued.
    pub fn latest_sequence(&self) -> u64 {
        self.ready_state().sequence
    }

    /// All retained events for one thread, oldest first.
    pub fn events_for(&self, thread_id: &str) -> Vec<InboxEvent> {
        let state = self.ready_state();
        let mut combined: Vec<InboxEvent> = state
            .events
            .iter()
            .map(|record| &record.event)
            .filter(|e| e.thread_id == thread_id)
            .cloned()
            .chain(state.messages.iter().filter_map(|m| {
                let ev = mailbox::to_wake_event(m)?;
                (ev.thread_id == thread_id).then_some(ev)
            }))
            .collect();
        combined.sort_by_key(|e| e.sequence);
        combined
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn push_assigns_monotonic_sequences_and_filters_by_thread() {
        let inbox = WakeInbox::new();
        assert_eq!(inbox.push("t1", KIND_DELEGATE_COMPLETION, json!({"n":1}), "a"), 1);
        assert_eq!(inbox.push("t2", KIND_PR_UPDATE, json!({"n":2}), "b"), 2);
        assert_eq!(inbox.push("t1", KIND_PR_UPDATE, json!({"n":3}), "c"), 3);
        let page = inbox.poll(Some("t1"), 0, 10);
        assert_eq!(
            page.events.iter().map(|e| e.sequence).collect::<Vec<_>>(),
            vec![1, 3]
        );
        assert_eq!(page.latest_sequence, 3);
        assert_eq!(page.next_since, 3);
        assert!(!page.has_more);
        let after = inbox.poll(Some("t1"), 1, 10);
        assert_eq!(after.events.len(), 1);
        assert_eq!(after.events[0].payload["n"], 3);
        assert_eq!(inbox.poll(None, 0, 10).events.len(), 3);
        assert_eq!(inbox.events_for("t2").len(), 1);
    }

    #[test]
    fn poll_pages_with_limit_and_reports_has_more() {
        let inbox = WakeInbox::new();
        for i in 0..5 {
            inbox.push("t", KIND_PR_UPDATE, json!({ "i": i }), "now");
        }
        let first = inbox.poll(Some("t"), 0, 2);
        assert_eq!(first.events.len(), 2);
        assert!(first.has_more);
        let second = inbox.poll(Some("t"), first.next_since, 2);
        assert_eq!(second.events[0].sequence, 3);
        let empty = inbox.poll(Some("t"), 5, 2);
        assert!(empty.events.is_empty());
        assert_eq!(empty.next_since, 5);
        assert!(!empty.has_more);
        // Limit is clamped to at least one event.
        assert_eq!(inbox.poll(Some("t"), 0, 0).events.len(), 1);
    }

    fn batch(id: &str, size: usize) -> DelegateBatch {
        DelegateBatch::from_fields(Some(id.into()), Some(size))
            .unwrap()
            .unwrap()
    }

    fn register(
        inbox: &WakeInbox,
        thread: &str,
        batch: &DelegateBatch,
        run: &str,
    ) -> Result<(), BatchAdmissionError<std::convert::Infallible>> {
        inbox.register_batch_member(thread, batch, run, || Ok(()))
    }

    fn complete(inbox: &WakeInbox, thread: &str, run: &str) {
        inbox.complete_delegate(thread, run, json!({"run_id": run}), "now".into()).unwrap();
    }

    #[test]
    fn pending_batch_survives_history_pressure_until_applied() {
        let inbox = WakeInbox::new();
        let group = batch("pressure", 2);
        for id in ["one", "two"] {
            register(&inbox, "parent", &group, id).unwrap();
        }
        for id in ["one", "two"] {
            complete(&inbox, "parent", id);
        }
        for _ in 0..=MAX_INBOX_EVENTS {
            inbox.push("other", KIND_PR_UPDATE, json!({}), "now");
        }
        let pending = inbox.pending_for_prompt("parent");
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].kind, KIND_DELEGATE_COMPLETION_BATCH);
        inbox.mark_applied_to_prompt(&HashSet::from([pending[0].sequence]));
        assert!(inbox.events_for("parent").is_empty());
    }

    #[test]
    fn all_members_deliver_one_batch_and_duplicates_do_not_advance_it() {
        let inbox = WakeInbox::new();
        let group = batch("parallel", MIN_DELEGATE_BATCH_SIZE);
        register(&inbox, "parent", &group, "one").unwrap();
        register(&inbox, "parent", &group, "two").unwrap();
        complete(&inbox, "parent", "one");
        complete(&inbox, "parent", "one");
        assert!(inbox.pending_for_prompt("parent").is_empty());

        complete(&inbox, "parent", "two");
        complete(&inbox, "parent", "two");
        let events = inbox.events_for("parent");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].sequence, 1);
        assert_eq!(events[0].kind, KIND_DELEGATE_COMPLETION_BATCH);
        assert_eq!(
            events[0].payload,
            json!({
                "batch_group_id": "parallel",
                "batch_size": MIN_DELEGATE_BATCH_SIZE,
                "timed_out": false,
                "completed": [{"run_id": "one"}, {"run_id": "two"}],
                "pending_run_ids": [],
                "unregistered_count": 0,
            })
        );
        assert_eq!(inbox.pending_for_prompt("parent"), events);
    }

    #[test]
    fn timeout_flushes_partial_results_and_reports_unknown_members() {
        const EXPECTED_CHILDREN: usize = 3;
        let inbox = WakeInbox::new();
        let group = batch("parallel", EXPECTED_CHILDREN);
        register(&inbox, "parent", &group, "one").unwrap();
        register(&inbox, "parent", &group, "two").unwrap();
        complete(&inbox, "parent", "one");
        assert!(
            inbox
                .poll(Some("parent"), 0, MAX_POLL_LIMIT)
                .events
                .is_empty()
        );

        {
            let mut state = inbox.state.lock().unwrap();
            state.batches.values_mut().next().unwrap().deadline = Some(Instant::now());
        }
        let events = inbox.poll(Some("parent"), 0, MAX_POLL_LIMIT).events;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, KIND_DELEGATE_COMPLETION_BATCH);
        assert_eq!(
            events[0].payload,
            json!({
                "batch_group_id": "parallel",
                "batch_size": EXPECTED_CHILDREN,
                "timed_out": true,
                "completed": [{"run_id": "one"}],
                "pending_run_ids": ["two"],
                "unregistered_count": 1,
            })
        );

        assert!(matches!(
            register(&inbox, "parent", &group, "too-late"),
            Err(BatchAdmissionError::Conflict)
        ));
        complete(&inbox, "parent", "one");
        complete(&inbox, "parent", "two");
        let late = inbox
            .poll(Some("parent"), events[0].sequence, MAX_POLL_LIMIT)
            .events;
        assert_eq!(late.len(), 1);
        assert_eq!(late[0].kind, KIND_DELEGATE_COMPLETION);
        assert_eq!(late[0].payload["run_id"], "two");
    }

    #[test]
    fn ungrouped_completion_wakes_immediately_while_a_batch_is_waiting() {
        let inbox = WakeInbox::new();
        register(
            &inbox,
            "parent",
            &batch("parallel", MIN_DELEGATE_BATCH_SIZE),
            "one",
        )
        .unwrap();
        complete(&inbox, "parent", "one");
        complete(&inbox, "parent", "ungrouped");
        let events = inbox.events_for("parent");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, KIND_DELEGATE_COMPLETION);
        assert_eq!(events[0].payload["run_id"], "ungrouped");
    }

    #[test]
    fn group_cap_allows_existing_groups_to_finish_and_releases_their_slots() {
        let inbox = WakeInbox::new();
        for n in 0..MAX_TRACKED_BATCH_GROUPS {
            register(
                &inbox,
                "parent",
                &batch(&format!("group-{n}"), MIN_DELEGATE_BATCH_SIZE),
                &format!("run-{n}"),
            )
            .unwrap();
        }
        let new_group = batch("another-group", MIN_DELEGATE_BATCH_SIZE);
        assert!(matches!(
            register(&inbox, "parent", &new_group, "new"),
            Err(BatchAdmissionError::AtCapacity)
        ));
        assert!(matches!(
            register(
                &inbox,
                "parent",
                &batch("group-0", MAX_DELEGATE_BATCH_SIZE),
                "sibling"
            ),
            Err(BatchAdmissionError::Conflict)
        ));
        register(
            &inbox,
            "parent",
            &batch("group-0", MIN_DELEGATE_BATCH_SIZE),
            "sibling",
        )
        .unwrap();
        complete(&inbox, "parent", "run-0");
        complete(&inbox, "parent", "sibling");
        register(&inbox, "parent", &new_group, "new").unwrap();
        assert_eq!(inbox.events_for("parent").len(), 1);
    }

    #[test]
    fn same_group_id_is_scoped_to_each_parent() {
        let inbox = WakeInbox::new();
        let group = batch("same", MIN_DELEGATE_BATCH_SIZE);
        register(&inbox, "parent-a", &group, "a").unwrap();
        register(&inbox, "parent-b", &group, "b").unwrap();
        complete(&inbox, "parent-a", "a");
        complete(&inbox, "parent-b", "b");
        assert_eq!(inbox.latest_sequence(), 0);
    }

    #[test]
    fn bounded_buffer_evicts_oldest_and_reports_discarded_sequence() {
        let inbox = WakeInbox::new();
        for _ in 0..(MAX_INBOX_EVENTS + 3) {
            inbox.push("t", KIND_PR_UPDATE, Value::Null, "now");
        }
        let page = inbox.poll(None, 0, MAX_POLL_LIMIT);
        assert_eq!(page.discarded_through, 3);
        assert_eq!(page.events[0].sequence, 4);
        assert_eq!(inbox.latest_sequence(), (MAX_INBOX_EVENTS + 3) as u64);
        assert_eq!(inbox.events_for("t").len(), MAX_INBOX_EVENTS);
    }
}
