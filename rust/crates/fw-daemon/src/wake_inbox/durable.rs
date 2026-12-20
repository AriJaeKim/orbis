//! The durable delivery boundary is the sequenced inbox, including prompt
//! acknowledgements. Partial batches are flushed exactly once on restart.
//!
//! PR wakes persist in two sidecars that share the completion lock and sequence:
//! terminal merged/closed wakes in `pr-wake-outbox.json` (the format older binaries read)
//! and non-terminal check, conflict and review wakes in `pr-wake-events.json`, which older
//! binaries ignore, so a rollback keeps reading the terminal file.
//! Account events and the most recent batch receipt share one atomic sidecar.
use super::*;
use crate::storage;
use std::{
    io,
    path::{Path, PathBuf},
};

#[derive(Debug)]
pub(super) struct Disk {
    path: PathBuf,
}

impl Disk {
    fn lock(&self) -> io::Result<fw_core::storage::SidecarLock> {
        fw_core::storage::lock_sidecar(
            &self.path.with_extension("lock"),
            fw_core::storage::LOCK_WAIT,
            crate::execution_journal::POLL,
        )
    }

    fn pr_path(&self) -> PathBuf {
        self.path.with_file_name("pr-wake-outbox.json")
    }

    fn pr_events_path(&self) -> PathBuf {
        self.path.with_file_name(PR_EVENTS_FILE)
    }

    fn save(&self, state: &InboxState, previous: Sidecars) -> io::Result<()> {
        if state.sequence == u64::MAX {
            return Err(storage::invalid("outbox sequence exhausted"));
        }
        let current = Sidecars::from_state(state, true, true);
        let changed = previous.pr != current.pr;
        if changed && !previous.pr_available {
            return Err(storage::invalid("PR outbox unavailable"));
        }
        let accounts = if previous.account != current.account || previous.last_batch != current.last_batch {
            if !previous.account_available {
                return Err(storage::invalid("account outbox unavailable"));
            }
            let bytes = account::encode(state)?;
            if bytes.len() > MAX_BYTES {
                return Err(storage::invalid("account outbox size exceeded"));
            }
            Some(bytes)
        } else {
            None
        };
        let encode_rows = |keep: fn(&RetainedEvent) -> bool| -> io::Result<Vec<u8>> {
            let rows: Vec<_> = state.events.iter().filter(|r| keep(r)).collect();
            let bytes = serde_json::to_vec(&rows)?;
            if bytes.len() > MAX_BYTES {
                return Err(storage::invalid("PR outbox size exceeded"));
            }
            Ok(bytes)
        };
        let wakes = if changed {
            Some((encode_rows(terminal_pr)?, encode_rows(nonterminal_pr)?))
        } else {
            None
        };
        // Persist the cursor before any sidecar. A failed write leaves a gap,
        // but rollback binaries will never reuse the reserved sequence.
        storage::atomic(&self.path, &encode(state)?, None)?;
        if let Some((terminal, events)) = wakes {
            storage::atomic(&self.pr_path(), &terminal, None)?;
            storage::atomic(&self.pr_events_path(), &events, None)?;
        }
        if let Some(bytes) = accounts {
            storage::atomic(&self.path.with_file_name(account::FILE), &bytes, None)?;
        }
        Ok(())
    }

    pub(super) fn stamps(&self) -> [Option<storage::FileStamp>; 4] {
        [
            storage::file_stamp(&self.path),
            storage::file_stamp(&self.path.with_file_name(account::FILE)),
            storage::file_stamp(&self.pr_path()),
            storage::file_stamp(&self.pr_events_path()),
        ]
    }
}

// Event payloads are immutable after insertion. Never replace an unreadable sidecar.
#[derive(PartialEq)]
struct Sidecars {
    pr: Vec<(u64, bool)>,
    account: Vec<(u64, bool)>,
    last_batch: Option<String>,
    pr_available: bool,
    account_available: bool,
}

impl Sidecars {
    fn from_state(state: &InboxState, pr_available: bool, account_available: bool) -> Self {
        let keys = |keep: fn(&RetainedEvent) -> bool| {
            state.events.iter().filter(|r| keep(r))
                .map(|r| (r.event.sequence, r.applied_to_prompt)).collect()
        };
        Self {
            pr: keys(durable_pr),
            account: keys(account::is_account),
            last_batch: state.last_account_batch.clone(),
            pr_available,
            account_available,
        }
    }
}

const VERSION: u8 = 1;
const MAX_BYTES: usize = 32 * 1024 * 1024;
const PR_EVENTS_FILE: &str = "pr-wake-events.json";
/// Unapplied non-terminal PR wakes kept across restarts. Older ones become trimmable history.
pub(super) const MAX_PENDING_PR_EVENTS: usize = MAX_INBOX_EVENTS / 2;

#[derive(Serialize, Deserialize)]
struct Snapshot {
    version: u8,
    sequence: u64,
    discarded_through: u64,
    events: VecDeque<RetainedEvent>,
    batches: Vec<((String, String), BatchGroup)>,
}

impl Disk {
    fn read(&self) -> io::Result<(InboxState, Sidecars)> {
        let mut state = InboxState::default();
        match storage::read(&self.path, MAX_BYTES) {
            Ok(bytes) => {
                let value = fw_core::json::parse_strict(
                    &bytes,
                    fw_core::json::Limits {
                        max_bytes: MAX_BYTES,
                        ..Default::default()
                    },
                )
                .map_err(|_| storage::invalid("invalid completion outbox"))?;
                let snapshot: Snapshot = serde_json::from_value(value)?;
                let mut previous = 0;
                if snapshot.version != VERSION
                    || snapshot.sequence == u64::MAX
                    || snapshot
                        .events
                        .iter()
                        .filter(|r| r.applied_to_prompt)
                        .count()
                        > MAX_INBOX_EVENTS
                    || snapshot.batches.len() > MAX_TRACKED_BATCH_GROUPS
                    || snapshot.discarded_through > snapshot.sequence
                {
                    return Err(storage::invalid("invalid outbox header"));
                }
                for row in &snapshot.events {
                    let event = &row.event;
                    if event.sequence <= previous
                        || event.sequence > snapshot.sequence
                        || crate::threads::validate_id(&event.thread_id).is_err()
                        || row.completed_batch_runs.len() > MAX_DELEGATE_BATCH_SIZE
                        || !matches_payload(row)
                        || row.completed_batch_runs.iter().any(|id| {
                            crate::threads::validate_id(id).is_err()
                                || !state.completed_batch_runs.insert(id.clone())
                        })
                    {
                        return Err(storage::invalid("invalid completion outbox entry"));
                    }
                    previous = event.sequence;
                }
                state.sequence = snapshot.sequence;
                state.discarded_through = snapshot.discarded_through;
                state.events = snapshot.events;
                for (key, group) in snapshot.batches {
                    if DelegateBatch::from_fields(Some(key.1.clone()), Some(group.size)).is_err()
                        || !group.members.iter().any(|m| m.completion.is_some())
                        || group.members.len() > group.size
                        || crate::threads::validate_id(&key.0).is_err()
                        || group
                            .members
                            .iter()
                            .any(|m| crate::threads::validate_id(&m.id).is_err())
                    {
                        return Err(storage::invalid("invalid pending batch"));
                    }
                    if state.batches.insert(key, group).is_some() {
                        return Err(storage::invalid("duplicate pending batch"));
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let pr_available = match self
            .read_pr(&mut state, &self.pr_path(), terminal_pr)
            .and_then(|()| self.read_pr(&mut state, &self.pr_events_path(), nonterminal_pr))
        {
            Ok(()) => true,
            Err(err) => {
                eprintln!("warning: PR wake outbox unavailable: {err}");
                false
            }
        };
        let accounts = match self.read_accounts(&mut state) {
            Ok(()) => true,
            Err(err) => {
                eprintln!("warning: account wake outbox unavailable: {err}");
                false
            }
        };
        let before = Sidecars::from_state(&state, pr_available, accounts);
        Ok((state, before))
    }

    fn read_sidecar<T: serde::de::DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
        match storage::read(path, MAX_BYTES) {
            Ok(bytes) => {
                let value = fw_core::json::parse_strict(
                    &bytes,
                    fw_core::json::Limits {
                        max_bytes: MAX_BYTES,
                        ..Default::default()
                    },
                )
                .map_err(|_| storage::invalid("invalid wake sidecar"))?;
                Ok(Some(serde_json::from_value(value)?))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn read_pr(
        &self,
        state: &mut InboxState,
        path: &Path,
        expected: fn(&RetainedEvent) -> bool,
    ) -> io::Result<()> {
        if let Some(rows) = Self::read_sidecar(path)? {
            Self::join_rows(state, rows, expected)?;
        }
        Ok(())
    }

    fn read_accounts(&self, state: &mut InboxState) -> io::Result<()> {
        let path = self.path.with_file_name(account::FILE);
        if let Some(saved) = Self::read_sidecar::<account::Saved>(&path)? {
            if !account::valid_id(&saved.last_batch) {
                return Err(storage::invalid("invalid account batch"));
            }
            Self::join_rows(state, saved.events, account::valid_row)?;
            state.last_account_batch = Some(saved.last_batch);
        }
        Ok(())
    }

    fn join_rows(
        state: &mut InboxState,
        rows: Vec<RetainedEvent>,
        expected: fn(&RetainedEvent) -> bool,
    ) -> io::Result<()> {
        // Pinned wakes can predate discarded_through, including after rollback.
        let mut previous = 0;
        let reserved: HashSet<_> = state.events.iter().map(|r| r.event.sequence).collect();
        for row in &rows {
            let seq = row.event.sequence;
            if seq <= previous
                || seq > state.sequence
                || reserved.contains(&seq)
                || crate::threads::validate_id(&row.event.thread_id).is_err()
                || !expected(row)
                || !row.completed_batch_runs.is_empty()
            {
                return Err(storage::invalid("invalid wake sidecar entry"));
            }
            previous = seq;
        }
        state.events.extend(rows);
        state.events.make_contiguous().sort_by_key(|r| r.event.sequence);
        state.trim_history();
        Ok(())
    }
}

impl InboxState {
    // Disk owns all issued cursors, acknowledgements, and completed runs.
    // Transient messages and not-yet-completed batch registrations are process local.
    fn merge_local(&mut self, local: &Self) -> io::Result<()> {
        if self.sequence < local.sequence || self.discarded_through < local.discarded_through {
            return Err(storage::invalid("outbox cursor regressed"));
        }
        self.events.extend(
            local
                .events
                .iter()
                .filter(|row| !is_durable(row) && row.event.sequence > self.discarded_through)
                .cloned(),
        );
        self.events
            .make_contiguous()
            .sort_by_key(|row| row.event.sequence);
        self.trim_history();
        for (key, group) in &local.batches {
            if self.events.iter().any(|row| {
                row.event.thread_id == key.0
                    && row.event.kind == KIND_DELEGATE_COMPLETION_BATCH
                    && row.event.payload["batch_group_id"] == key.1
            }) {
                continue;
            }
            if let Some(saved) = self.batches.get_mut(key) {
                saved.deadline = group.deadline;
                for member in &group.members {
                    if !saved.members.iter().any(|m| m.id == member.id) {
                        saved.members.push(member.clone());
                    }
                }
                if saved.size != group.size || saved.members.len() > saved.size {
                    return Err(storage::invalid("conflicting pending batch"));
                }
            } else if group.deadline.is_none() {
                self.batches.insert(key.clone(), group.clone());
            }
        }
        if self.batches.len() > MAX_TRACKED_BATCH_GROUPS {
            return Err(storage::invalid("outbox batch limit exceeded"));
        }
        for group in self.batches.values_mut() {
            if group.members.iter().any(|m| m.completion.is_some()) {
                group.deadline.get_or_insert_with(|| {
                    Instant::now() + Duration::from_secs(BATCH_WAIT_TIMEOUT_SECS)
                });
            }
        }
        Ok(())
    }
}

impl WakeInbox {
    #[cfg(test)]
    pub(crate) fn open(dir: &Path) -> io::Result<Self> {
        Self::open_for_role(dir, false)
    }

    pub(crate) fn open_for_role(dir: &Path, shared_state: bool) -> io::Result<Self> {
        let disk = Disk {
            path: dir.join("completion-outbox.json"),
        };
        let _lock = disk.lock()?;
        let (mut state, previous) = disk.read()?;
        let all_available = previous.account_available && previous.pr_available;
        if !shared_state && !state.batches.is_empty() {
            for (key, group) in std::mem::take(&mut state.batches) {
                state.publish_batch(key, group, true);
            }
            disk.save(&state, previous)?;
        }
        state.disk_stamps = all_available.then(|| (Instant::now(), disk.stamps()));
        Ok(Self {
            state: Mutex::new(state),
            disk: Some(disk),
            unavailable: false,
        })
    }

    // The sidecar covers reload, mutation AND replacement. Only publish a
    // successful write to in-process consumers, even for timeout/ack paths.
    pub(super) fn update<T>(
        &self,
        state: &mut InboxState,
        change: impl FnOnce(&mut InboxState) -> T,
    ) -> io::Result<T> {
        if self.unavailable {
            return Err(storage::invalid("outbox unavailable"));
        }
        let Some(disk) = &self.disk else {
            state.flush_expired(Instant::now());
            return Ok(change(state));
        };
        let _lock = disk.lock()?;
        let (mut staged, previous) = disk.read()?;
        staged.merge_local(state)?;
        staged.flush_expired(Instant::now());
        let all_available = previous.account_available && previous.pr_available;
        let result = change(&mut staged);
        disk.save(&staged, previous)?;
        staged.disk_stamps = all_available.then(|| (Instant::now(), disk.stamps()));
        *state = staged;
        Ok(result)
    }

    pub(super) fn refresh_if_changed(&self, state: &mut InboxState) -> io::Result<()> {
        const MAX_STAMP_HINT: Duration = Duration::from_millis(250);
        if self.unavailable {
            return Ok(());
        }
        let Some(disk) = &self.disk else {
            return Ok(());
        };
        let stamps = disk.stamps();
        if state
            .disk_stamps
            .as_ref()
            .is_some_and(|(at, saved)| at.elapsed() < MAX_STAMP_HINT && saved == &stamps)
        {
            return Ok(());
        }
        let _lock = disk.lock()?;
        let (mut staged, previous) = disk.read()?;
        staged.merge_local(state)?;
        staged.disk_stamps =
            (previous.account_available && previous.pr_available).then(|| (Instant::now(), disk.stamps()));
        *state = staged;
        Ok(())
    }

    pub(crate) fn available(&self) -> bool {
        !self.unavailable
    }

    pub(crate) fn unavailable() -> Self {
        Self {
            unavailable: true,
            ..Default::default()
        }
    }
}

pub(super) fn terminal_pr(row: &RetainedEvent) -> bool {
    row.event.kind == KIND_PR_UPDATE
        && row.event.payload["unwatched"] == true
        && matches!(
            row.event.payload["event"].as_str(),
            Some("merged" | "closed")
        )
}

/// Check, conflict and review wakes for a watch that is still active.
pub(super) fn nonterminal_pr(row: &RetainedEvent) -> bool {
    let payload = &row.event.payload;
    row.event.kind == KIND_PR_UPDATE
        && payload["unwatched"] == false
        && payload["watch_id"].is_string()
        && matches!(
            payload["event"].as_str(),
            Some("checks_passed" | "checks_failed" | "conflict" | "review_changed")
        )
}

pub(super) fn durable_pr(row: &RetainedEvent) -> bool {
    terminal_pr(row) || nonterminal_pr(row)
}

pub(super) fn is_durable(row: &RetainedEvent) -> bool {
    !row.completed_batch_runs.is_empty() || durable_pr(row) || account::is_account(row)
}

/// Sequences of the oldest unapplied non-terminal PR wakes beyond
/// [`MAX_PENDING_PR_EVENTS`]. They are trimmed like history so the sidecar stays bounded.
pub(super) fn pr_event_overflow(events: &VecDeque<RetainedEvent>) -> HashSet<u64> {
    let pending: Vec<u64> = events
        .iter()
        .filter(|r| !r.applied_to_prompt && nonterminal_pr(r))
        .map(|r| r.event.sequence)
        .collect();
    let excess = pending.len().saturating_sub(MAX_PENDING_PR_EVENTS);
    pending.into_iter().take(excess).collect()
}

fn matches_payload(row: &RetainedEvent) -> bool {
    let payload = &row.event.payload;
    match row.event.kind.as_str() {
        KIND_DELEGATE_COMPLETION => {
            row.completed_batch_runs.len() == 1
                && payload["run_id"] == row.completed_batch_runs[0]
                && payload["parent_thread_id"] == row.event.thread_id
        }
        KIND_DELEGATE_COMPLETION_BATCH => payload["completed"].as_array().is_some_and(|runs| {
            !runs.is_empty()
                && runs.len() == row.completed_batch_runs.len()
                && runs.iter().zip(&row.completed_batch_runs).all(|(run, id)| {
                    run["run_id"] == *id && run["parent_thread_id"] == row.event.thread_id
                })
        }),
        _ => false,
    }
}

fn encode(state: &InboxState) -> io::Result<Vec<u8>> {
    let snapshot = Snapshot {
        version: VERSION,
        sequence: state.sequence,
        discarded_through: state.discarded_through,
        events: state
            .events
            .iter()
            .filter(|r| !r.completed_batch_runs.is_empty())
            .cloned()
            .collect(),
        batches: state
            .batches
            .iter()
            .filter(|(_, g)| g.deadline.is_some())
            .map(|(key, g)| (key.clone(), g.clone()))
            .collect(),
    };
    let bytes = serde_json::to_vec(&snapshot)?;
    if bytes.len() > MAX_BYTES {
        return Err(storage::invalid("outbox size exceeded"));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::temp_root;

    fn complete(inbox: &WakeInbox, id: &str) -> io::Result<()> {
        inbox.complete_delegate(
            "parent",
            id,
            json!({"run_id":id,"parent_thread_id":"parent"}),
            "now".into(),
        )
    }

    #[test]
    fn corrupt_pr_sidecar_preserves_delegate_delivery_and_recovery_data() {
        let dir = temp_root("bad-pr-sidecar");
        let inbox = WakeInbox::open(&dir).unwrap();
        complete(&inbox, "first").unwrap();
        let path = dir.join("pr-wake-outbox.json");
        std::fs::write(&path, b"{").unwrap();
        let reopened = WakeInbox::open(&dir).unwrap();
        complete(&reopened, "second").unwrap();
        let payload = json!({"event":"merged", "unwatched":true});
        assert_eq!(reopened.push("owner", KIND_PR_UPDATE, payload, "now"), 0);
        assert_eq!(std::fs::read(&path).unwrap(), b"{");
        let pending = WakeInbox::open(&dir).unwrap().pending_for_prompt("parent");
        assert_eq!(pending.len(), 2);
        assert_eq!(pending[0].payload["run_id"], "first");
        assert_eq!(pending[1].payload["run_id"], "second");
    }

    #[test]
    fn unapplied_completions_survive_pressure_and_restart() {
        let dir = temp_root("delegate-pressure");
        let inbox = WakeInbox::open(&dir).unwrap();
        inbox
            .update(&mut inbox.lock_state(), |state| {
                for n in 0..=MAX_INBOX_EVENTS {
                    let id = format!("run-{n}");
                    state.push(
                        "parent",
                        KIND_DELEGATE_COMPLETION,
                        json!({"run_id":id,"parent_thread_id":"parent"}),
                        "now".into(),
                        vec![id],
                    );
                    state.push("other", KIND_PR_UPDATE, json!({}), "now".into(), vec![]);
                }
            })
            .unwrap();
        let reopened = WakeInbox::open(&dir).unwrap();
        let pending = reopened.pending_for_prompt("parent");
        assert_eq!(pending.len(), MAX_INBOX_EVENTS + 1);
        reopened.mark_applied_to_prompt(&pending.iter().map(|e| e.sequence).collect());
        assert_eq!(
            WakeInbox::open(&dir).unwrap().events_for("parent").len(),
            MAX_INBOX_EVENTS
        );
    }

    #[test]
    fn terminal_pr_survives_history_pressure_and_rollback_format() {
        let dir = temp_root("terminal-pressure");
        let inbox = WakeInbox::open(&dir).unwrap();
        let payload = json!({"event":"merged", "unwatched":true});
        let seq = inbox.push("owner", KIND_PR_UPDATE, payload, "now");
        assert_eq!(seq, 1);
        inbox
            .update(&mut inbox.lock_state(), |state| {
                for _ in 0..=MAX_INBOX_EVENTS {
                    state.push("other", KIND_PR_UPDATE, json!({}), "now".into(), vec![]);
                }
            })
            .unwrap();
        complete(&inbox, "run").unwrap();
        let snapshot: Snapshot =
            serde_json::from_slice(&std::fs::read(dir.join("completion-outbox.json")).unwrap())
                .unwrap();
        assert!(snapshot.discarded_through > seq);
        assert_eq!(snapshot.events.len(), 1);
        assert_eq!(snapshot.events[0].event.kind, KIND_DELEGATE_COMPLETION);
        let restarted = WakeInbox::open(&dir).unwrap();
        assert_eq!(restarted.pending_for_prompt("owner")[0].sequence, seq);
        restarted.mark_applied_to_prompt(&HashSet::from([seq]));
        assert!(
            WakeInbox::open(&dir)
                .unwrap()
                .pending_for_prompt("owner")
                .is_empty()
        );
    }

    #[test]
    fn pending_terminal_backlog_can_exceed_history_limit() {
        let dir = temp_root("terminal-backlog");
        let inbox = WakeInbox::open(&dir).unwrap();
        let payload = json!({"event":"closed", "unwatched":true});
        inbox
            .update(&mut inbox.lock_state(), |state| {
                for _ in 0..=MAX_INBOX_EVENTS {
                    state.push(
                        "owner",
                        KIND_PR_UPDATE,
                        payload.clone(),
                        "now".into(),
                        vec![],
                    );
                }
            })
            .unwrap();
        let other = WakeInbox::open(&dir).unwrap();
        complete(&other, "run").unwrap();
        assert_eq!(
            other.pending_for_prompt("owner").len(),
            MAX_INBOX_EVENTS + 1
        );
        inbox.mark_applied_to_prompt(&(1..=MAX_INBOX_EVENTS as u64).collect());
        let restarted = WakeInbox::open(&dir).unwrap();
        assert_eq!(restarted.pending_for_prompt("owner").len(), 1);
        assert_eq!(restarted.pending_for_prompt("parent").len(), 1);
        // Neither pending wake counts toward the applied history limit.
        assert_eq!(restarted.poll(None, 0, 1).discarded_through, 0);
        restarted.push("other", KIND_PR_UPDATE, json!({}), "now");
        assert_eq!(restarted.poll(None, 0, 1).discarded_through, 1);
    }

    #[test]
    fn terminal_pr_survives_restart_and_shared_ack() {
        let dir = temp_root("terminal-pr");
        let first = WakeInbox::open(&dir).unwrap();
        for event in ["merged", "closed"] {
            let payload = json!({"event":event, "unwatched":true});
            assert_ne!(first.push("owner", KIND_PR_UPDATE, payload, "now"), 0);
        }
        let second = WakeInbox::open(&dir).unwrap();
        assert_eq!(second.pending_for_prompt("owner").len(), 2);
        assert!(second.pending_for_prompt("other").is_empty());
        second.mark_applied_to_prompt(&HashSet::from([1]));
        complete(&first, "other-run").unwrap();
        let restarted = WakeInbox::open(&dir).unwrap();
        let pending = restarted.pending_for_prompt("owner");
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].payload["event"], "closed");
        assert_eq!(restarted.events_for("owner").len(), 2);
    }

    #[test]
    fn durable_pr_cursor_survives_restart_and_shared_writers_merge_acks() {
        let dir = temp_root("shared-outbox");
        let a = WakeInbox::open(&dir).unwrap();
        let b = WakeInbox::open(&dir).unwrap();
        let cursor = a.push("parent", KIND_PR_UPDATE, json!({"private":"pr"}), "now");
        assert_eq!(cursor, 1);
        assert_eq!(WakeInbox::open(&dir).unwrap().latest_sequence(), cursor);
        complete(&b, "b").unwrap();
        let page = b.poll(None, cursor, 2);
        assert_eq!(page.events.len(), 1);
        assert_eq!(page.events[0].sequence, 2);
        complete(&a, "a").unwrap();
        assert_eq!(a.events_for("parent").len(), 3);
        b.mark_applied_to_prompt(&HashSet::from([2]));
        complete(&a, "a").unwrap();
        complete(&b, "c").unwrap();
        let restarted = WakeInbox::open(&dir).unwrap();
        assert_eq!(restarted.latest_sequence(), 4);
        assert_eq!(restarted.poll(None, cursor, 4).events.len(), 3);
        assert_eq!(
            restarted
                .pending_for_prompt("parent")
                .iter()
                .map(|e| e.sequence)
                .collect::<Vec<_>>(),
            [3, 4]
        );
    }

    #[test]
    fn durable_shared_writer_preserves_pending_batch_and_flushes_once() {
        let dir = temp_root("shared-batch");
        let a = WakeInbox::open(&dir).unwrap();
        let batch = DelegateBatch::from_fields(Some("group".into()), Some(2))
            .unwrap()
            .unwrap();
        for id in ["first", "second"] {
            a.register_batch_member("parent", &batch, id, || Ok::<_, ()>(()))
                .unwrap();
        }
        complete(&a, "first").unwrap();
        let b = WakeInbox::open_for_role(&dir, true).unwrap();
        assert!(b.poll(None, 0, 4).events.is_empty());
        assert_eq!(b.push("parent", KIND_PR_UPDATE, json!({}), "now"), 1);
        complete(&a, "second").unwrap();
        complete(&b, "first").unwrap();
        let page = WakeInbox::open(&dir).unwrap().poll(None, 0, 4);
        assert_eq!(page.events.len(), 1);
        assert_eq!(page.events[0].kind, KIND_DELEGATE_COMPLETION_BATCH);
        assert_eq!(page.events[0].payload["timed_out"], false);
        assert_eq!(page.events[0].sequence, 2);
    }

    #[test]
    fn durable_outbox_failed_mutations_publish_nothing() {
        let dir = temp_root("failed-outbox");
        let inbox = WakeInbox::open(&dir).unwrap();
        complete(&inbox, "first").unwrap();
        let path = dir.join("completion-outbox.json");
        let good = std::fs::read(&path).unwrap();
        std::fs::write(&path, "invalid").unwrap();
        assert!(complete(&inbox, "second").is_err());
        inbox.mark_applied_to_prompt(&HashSet::from([1]));
        assert_eq!(inbox.push("parent", KIND_PR_UPDATE, json!({}), "now"), 0);
        assert_eq!(inbox.latest_sequence(), 1);
        assert_eq!(inbox.pending_for_prompt("parent").len(), 1);
        std::fs::write(&path, good).unwrap();
        complete(&inbox, "second").unwrap();
        assert_eq!(inbox.latest_sequence(), 2);
        let unavailable = WakeInbox::unavailable();
        assert!(complete(&unavailable, "first").is_err());
        assert_eq!(unavailable.latest_sequence(), 0);
    }

    fn pr_event(event: &str) -> Value {
        json!({"watch_id":"pr_1", "event":event, "unwatched":false})
    }

    #[test]
    fn nonterminal_pr_wakes_survive_restart_once_in_their_own_sidecar() {
        let dir = temp_root("nonterminal-pr");
        let first = WakeInbox::open(&dir).unwrap();
        for event in ["checks_failed", "conflict", "review_changed"] {
            assert_ne!(first.push("owner", KIND_PR_UPDATE, pr_event(event), "now"), 0);
        }
        // Rollback binaries read only the terminal file, which stays free of these rows.
        let terminal: Vec<Value> =
            serde_json::from_slice(&std::fs::read(dir.join("pr-wake-outbox.json")).unwrap()).unwrap();
        assert!(terminal.is_empty());
        let second = WakeInbox::open(&dir).unwrap();
        let pending = second.pending_for_prompt("owner");
        assert_eq!(pending.len(), 3);
        assert_eq!(pending[0].payload["event"], "checks_failed");
        second.mark_applied_to_prompt(&HashSet::from([1, 2]));
        // A peer write merges the acknowledgement; the next restart delivers only the rest.
        complete(&first, "other-run").unwrap();
        let restarted = WakeInbox::open(&dir).unwrap();
        let pending = restarted.pending_for_prompt("owner");
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].payload["event"], "review_changed");
    }

    #[test]
    fn pending_nonterminal_pr_wakes_are_bounded_and_corrupt_sidecar_fails_closed() {
        let dir = temp_root("nonterminal-cap");
        let inbox = WakeInbox::open(&dir).unwrap();
        inbox
            .update(&mut inbox.lock_state(), |state| {
                for _ in 0..MAX_INBOX_EVENTS + 8 {
                    state.push("owner", KIND_PR_UPDATE, pr_event("checks_failed"), "now".into(), vec![]);
                }
            })
            .unwrap();
        let restarted = WakeInbox::open(&dir).unwrap();
        let pending = restarted.pending_for_prompt("owner").len();
        assert_eq!(pending, MAX_PENDING_PR_EVENTS);
        std::fs::write(dir.join(PR_EVENTS_FILE), "bad").unwrap();
        let degraded = WakeInbox::open(&dir).unwrap();
        assert_eq!(degraded.push("owner", KIND_PR_UPDATE, pr_event("conflict"), "now"), 0);
    }
}
