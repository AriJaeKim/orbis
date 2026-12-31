//! The durable delivery boundary is the sequenced inbox, including prompt
//! acknowledgements. Partial batches are flushed exactly once on restart.
//!
//! PR wakes persist in two sidecars that share the completion lock and sequence:
//! terminal merged/closed wakes in `pr-wake-outbox.json` (the format older binaries read)
//! and non-terminal check, conflict and review wakes in `pr-wake-events.json`, which older
//! binaries ignore, so a rollback keeps reading the terminal file.
//! Account events and the most recent batch receipt share one atomic sidecar.
use super::*;
use crate::{storage, token_economics::state_store};
use std::{
    io,
    path::{Path, PathBuf},
};

// First five slots correspond to the legacy files. The two SQLite
// stamps also invalidate slot zero when a peer upgrades or writes the WAL.
pub(super) type DiskStamps = [Option<storage::FileStamp>; 7];

#[derive(Debug, Default)]
pub(super) struct Disk {
    path: PathBuf,
    pr_log: LogThrottle,
    account_log: LogThrottle,
    mailbox_log: LogThrottle,
}

impl Disk {
    fn new(dir: &Path) -> Self {
        Self {
            path: dir.join("completion-outbox.json"),
            ..Self::default()
        }
    }

    pub(super) fn dir(&self) -> Option<&Path> {
        self.path.parent()
    }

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

    fn mailbox_path(&self) -> PathBuf {
        self.path.with_file_name(mailbox::FILE)
    }

    fn save(&self, state: &mut InboxState, previous: Sidecars) -> io::Result<()> {
        if state.sequence == u64::MAX {
            return Err(storage::invalid("outbox sequence exhausted"));
        }
        let current = Sidecars::from_state(state, true, true, true);
        let changed = previous.pr != current.pr;
        if changed && !previous.pr_available {
            return Err(storage::invalid("PR outbox unavailable"));
        }
        let mailbox_changed =
            previous.mailbox != current.mailbox || previous.bot_loops != current.bot_loops
                || previous.loop_chain != current.loop_chain
                || previous.mailbox_discarded_through != current.mailbox_discarded_through;
        if mailbox_changed && !previous.mailbox_available {
            return Err(storage::invalid("mailbox outbox unavailable"));
        }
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
        let mailbox_bytes = if mailbox_changed {
            let previous_tail = previous.mailbox.last().map_or(0, |&(seq, ..)| seq);
            Some(mailbox::encode(state, previous_tail)?)
        } else {
            None
        };
        // Persist the cursor before any sidecar. A failed write leaves a gap,
        // but rollback binaries will never reuse the reserved sequence.
        state_store::publish(&self.path.with_extension("sqlite3"), &self.path, &encode(state)?)?;
        if let Some((terminal, events)) = wakes {
            storage::atomic(&self.pr_path(), &terminal, None)?;
            storage::atomic(&self.pr_events_path(), &events, None)?;
        }
        if let Some(bytes) = mailbox_bytes {
            storage::atomic_private(&self.mailbox_path(), &bytes)?;
        }
        let dispatch_changed = previous.account_dispatch != current.account_dispatch;
        if dispatch_changed || previous.account != current.account || previous.last_batch != current.last_batch {
            // Never gate a completion on compacting already-acknowledged account
            // history. New batches and acknowledgements still require a receipt.
            let pending = |rows: &[(u64, bool)]| rows.iter()
                .filter_map(|&(seq, applied)| (!applied).then_some(seq)).collect::<Vec<_>>();
            let required = dispatch_changed || previous.last_batch != current.last_batch
                || pending(&previous.account) != pending(&current.account);
            let save = || {
                if !previous.account_available {
                    return Err(storage::invalid("account outbox unavailable"));
                }
                let bytes = account::encode(state)?;
                if bytes.len() > MAX_BYTES {
                    return Err(storage::invalid("account outbox size exceeded"));
                }
                storage::atomic(&self.path.with_file_name(account::FILE), &bytes, None)
            };
            if let Err(err) = save() {
                if required {
                    return Err(err);
                }
                eprintln!("warning: account history compaction deferred: {err}");
            }
        }
        Ok(())
    }

    pub(super) fn stamps(&self) -> DiskStamps {
        [
            storage::file_stamp(&self.path),
            storage::file_stamp(&self.path.with_file_name(account::FILE)),
            storage::file_stamp(&self.pr_path()),
            storage::file_stamp(&self.pr_events_path()),
            storage::file_stamp(&self.mailbox_path()),
            storage::file_stamp(&self.path.with_extension("sqlite3")),
            storage::file_stamp(&self.path.with_extension("sqlite3-wal")),
        ]
    }
}

// Event payloads are immutable after insertion. Never replace an unreadable sidecar.
#[derive(PartialEq)]
struct Sidecars {
    pr: Vec<(u64, bool)>,
    account: Vec<(u64, bool)>,
    account_dispatch: Vec<(u64, super::AccountDispatch)>,
    last_batch: Option<String>,
    mailbox_discarded_through: u64,
    /// Sequence, state and whether delivery stopped: all that changes after insertion.
    mailbox: Vec<(u64, mailbox::MessageState, bool)>,
    bot_loops: Vec<u8>,
    loop_chain: loop_chain::ChainGuard,
    pr_available: bool,
    account_available: bool,
    mailbox_available: bool,
}

impl Sidecars {
    fn from_state(
        state: &InboxState,
        pr_available: bool,
        account_available: bool,
        mailbox_available: bool,
    ) -> Self {
        let keys = |keep: fn(&RetainedEvent) -> bool| {
            state.events.iter().filter(|r| keep(r))
                .map(|r| (r.event.sequence, r.applied_to_prompt)).collect()
        };
        Self {
            pr: keys(durable_pr),
            account: keys(account::is_account),
            account_dispatch: state.events.iter().filter_map(|row| {
                row.account_dispatch.clone().map(|dispatch| (row.event.sequence, dispatch))
            }).collect(),
            last_batch: state.last_account_batch.clone(),
            mailbox_discarded_through: state.mailbox_discarded_through,
            mailbox: state.messages.iter().map(|m| (m.seq, m.state, m.delivery_stopped)).collect(),
            bot_loops: serde_json::to_vec(&state.bot_loops).unwrap_or_default(),
            loop_chain: state.loop_chain.clone(),
            pr_available,
            account_available,
            mailbox_available,
        }
    }
}

const VERSION: u8 = 1;
const MAX_BYTES: usize = 32 * 1024 * 1024;
const PR_EVENTS_FILE: &str = "pr-wake-events.json";
/// Unapplied non-terminal PR wakes kept across restarts. Older ones become trimmable history.
pub(super) const MAX_PENDING_PR_EVENTS: usize = MAX_INBOX_EVENTS / 2;
pub(super) const MAX_PENDING_ACCOUNT_EVENTS: usize = MAX_INBOX_EVENTS / 2;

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
        self.read_changed(None)
    }

    fn read_completion(&self) -> io::Result<InboxState> {
        Ok(state_store::snapshot(
            &self.path.with_extension("sqlite3"), &self.path, MAX_BYTES, Self::decode_completion,
            |old, new| Ok(if new.sequence >= old.sequence && new.discarded_through >= old.discarded_through {
                state_store::Successor::Accept
            } else {
                state_store::Successor::Reject
            }),
        )?.unwrap_or_default())
    }

    fn decode_completion(bytes: &[u8]) -> io::Result<InboxState> {
        let mut state = InboxState::default();
        let value = fw_core::json::parse_strict(
            bytes,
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
        Ok(state)
    }

    // Only readers use stamp hints. Every mutation reloads under the writer lock.
    fn read_changed(&self, cache: Option<(&InboxState, [bool; 5])>) -> io::Result<(InboxState, Sidecars)> {
        let mut state = if let Some((old, [true, ..])) = cache {
            InboxState {
                sequence: old.sequence,
                discarded_through: old.discarded_through,
                events: old.events.iter().filter(|r| !r.completed_batch_runs.is_empty()).cloned().collect(),
                completed_batch_runs: old.completed_batch_runs.clone(),
                batches: old.batches.iter().filter(|(_, g)| g.deadline.is_some())
                    .map(|(k, g)| (k.clone(), g.clone())).collect(),
                ..Default::default()
            }
        } else {
            self.read_completion()?
        };
        let reuse = |index: usize, keep: fn(&RetainedEvent) -> bool| {
            cache.filter(|(_, same)| same[index]).map(|(old, _)| {
                old.events.iter().filter(|r| keep(r)).cloned().collect::<Vec<_>>()
            })
        };
        let mut read_pr = |index, path: PathBuf, keep: fn(&RetainedEvent) -> bool| {
            if let Some(rows) = reuse(index, keep) {
                Self::join_rows(&mut state, rows, keep)
            } else {
                self.read_pr(&mut state, &path, keep)
            }
        };
        // A degraded snapshot remains usable. Each unavailable sidecar retries
        // independently, even while the overall refresh is successful.
        let pr = read_pr(2, self.pr_path(), terminal_pr)
            .and_then(|()| read_pr(3, self.pr_events_path(), nonterminal_pr));
        self.pr_log.report("warning: PR wake outbox", pr.as_ref().err());
        let pr_available = pr.is_ok();
        let account_result = if let Some(rows) = reuse(1, account::is_account) {
            state.last_account_batch = cache.and_then(|(old, _)| old.last_account_batch.clone());
            Self::join_rows(&mut state, rows, account::valid_row)
        } else {
            self.read_accounts(&mut state)
        };
        self.account_log.report("warning: account wake outbox", account_result.as_ref().err());
        let accounts = account_result.is_ok();
        let mailbox_available = if let Some((old, same)) = cache.filter(|(_, same)| same[4]) {
            let _ = same;
            state.mailbox_discarded_through = old.mailbox_discarded_through;
            state.messages = old.messages.clone();
            state.bot_loops = old.bot_loops.clone();
            state.loop_chain = old.loop_chain.clone();
            true
        } else {
            let mailbox = self.read_mailbox(&mut state);
            self.mailbox_log.report("warning: mailbox outbox", mailbox.as_ref().err());
            mailbox.is_ok()
        };
        state.mailbox_unavailable = !mailbox_available;
        state.account_unavailable = !accounts;
        state.pr_unavailable = !pr_available;
        let before = Sidecars::from_state(&state, pr_available, accounts, mailbox_available);
        Ok((state, before))
    }

    fn read_mailbox(&self, state: &mut InboxState) -> io::Result<()> {
        let path = self.mailbox_path();
        match storage::read(&path, mailbox::MAX_MAILBOX_FILE_BYTES) {
            Ok(bytes) => {
                let value = fw_core::json::parse_strict(
                    &bytes,
                    fw_core::json::Limits {
                        max_bytes: mailbox::MAX_MAILBOX_FILE_BYTES,
                        ..Default::default()
                    },
                )
                .map_err(|_| storage::invalid("invalid mailbox sidecar"))?;
                let saved: mailbox::SavedMailbox = serde_json::from_value(value)?;
                if saved.version != mailbox::MAILBOX_VERSION
                    || saved.discarded_through > state.sequence
                    || saved.messages.len() > mailbox::MAX_MAILBOX_MESSAGES
                {
                    return Err(storage::invalid("invalid mailbox sidecar header"));
                }
                let mut previous = 0;
                for msg in &saved.messages {
                    if msg.seq <= previous || !mailbox::valid_envelope(msg, state.sequence) {
                        return Err(storage::invalid("invalid mailbox sidecar entry"));
                    }
                    previous = msg.seq;
                }
                state.mailbox_discarded_through = saved.discarded_through;
                state.messages = saved.messages.into();
                state.bot_loops = saved.bot_loops;
                state.bot_loops.trim_to(mailbox::MAX_BOT_LOOP_PAIRS);
                state.loop_chain = saved.loop_chain;
                state.loop_chain.trim();
                Ok(())
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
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
    pub(crate) fn pending_ml_for_thread(dir: &Path, id: &str) -> io::Result<bool> {
        use crate::dispatch_eval::ml_isolation::marker;
        let disk = Disk::new(dir);
        let _lock = disk.lock()?;
        let (state, sources) = disk.read()?;
        Ok(!sources.account_available || !sources.mailbox_available || !sources.pr_available
            || state.messages.iter().any(|m| m.state == MessageState::Queued
                && super::mailbox::wake_thread_id(&m.to) == id
                && (m.ml_tainted || marker(&m.subject) || marker(&m.body)
                    || m.refs.iter().any(|v| marker(v))))
            || state.batches.iter().any(|((thread, _), group)| thread == id
                && group.members.iter().filter_map(|m| m.completion.as_ref())
                    .any(|v| v["ml_tainted"] == true || marker(&v.to_string())))
            || state.events.iter().any(|row| !row.applied_to_prompt && row.event.thread_id == id
                && (crate::web_host_routes::batch_wake_notice::wake_is_ml_tainted(&row.event)
                    || crate::dispatch_eval::ml_isolation::marker(&row.event.payload.to_string()))))
    }

    // Read an atomic snapshot without nesting the inbox and journal locks.
    // Delivery can only settle after confirmation. A stale queued snapshot
    // merely retains a receipt until the next prune.
    pub(crate) fn queued_t3_ids(dir: &Path) -> io::Result<Vec<String>> {
        let disk = Disk::new(dir);
        // Even a read-only SQLite open can create WAL sidecars. The cursor
        // export precedes mailbox publication, so it bounds every queued ID.
        let mut state = state_store::legacy(&disk.path, MAX_BYTES)?
            .as_deref().map(Disk::decode_completion).transpose()?.unwrap_or_default();
        disk.read_mailbox(&mut state)?;
        Ok(state.messages.into_iter()
            .filter(|m| m.state == MessageState::Queued && m.to.starts_with("t3:"))
            .map(|m| m.id).collect())
    }

    #[cfg(test)]
    pub(crate) fn open(dir: &Path) -> io::Result<Self> {
        Self::open_for_role(dir, false)
    }

    pub(crate) fn open_for_role(dir: &Path, shared_state: bool) -> io::Result<Self> {
        let disk = Disk::new(dir);
        let _lock = disk.lock()?;
        let (mut state, previous) = disk.read()?;
        let all_available =
            previous.account_available && previous.pr_available && previous.mailbox_available;
        if !shared_state && !state.batches.is_empty() {
            for (key, group) in std::mem::take(&mut state.batches) {
                state.publish_batch(key, group, true);
            }
            disk.save(&mut state, previous)?;
        }
        state.disk_stamps = all_available.then(|| (Instant::now(), disk.stamps()));
        Ok(Self {
            state: Mutex::new(state),
            disk: Some(disk),
            ..Self::default()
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
        let all_available =
            previous.account_available && previous.pr_available && previous.mailbox_available;
        let result = change(&mut staged);
        disk.save(&mut staged, previous)?;
        staged.disk_stamps = all_available.then(|| (Instant::now(), disk.stamps()));
        *state = staged;
        Ok(result)
    }

    pub(super) fn refresh_if_changed(&self, state: &mut InboxState) -> io::Result<()> {
        const MAX_STAMP_HINT: Duration = Duration::from_secs(2);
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
        let stamps = disk.stamps();
        let cache = state.disk_stamps.as_ref()
            .filter(|(at, _)| at.elapsed() < MAX_STAMP_HINT)
            .map(|(at, saved)| {
                let mut same = std::array::from_fn(|i| saved[i] == stamps[i]);
                same[0] &= saved[5..] == stamps[5..];
                (*at, same)
            });
        let (mut staged, previous) = disk.read_changed(cache.map(|(_, same)| (&*state, same)))?;
        staged.merge_local(state)?;
        staged.disk_stamps =
            (previous.account_available && previous.pr_available && previous.mailbox_available)
                .then(|| (cache.map_or_else(Instant::now, |(at, _)| at), stamps));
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

/// Reservations count against the cap regardless of their age.
pub(super) fn account_slots(events: &VecDeque<RetainedEvent>) -> usize {
    let reserved = events.iter().filter(|row| {
        !row.applied_to_prompt && account::is_account(row) && row.account_dispatch.is_some()
    }).count();
    MAX_PENDING_ACCOUNT_EVENTS.saturating_sub(reserved)
}

/// Keep the newest unreserved posts in the remaining slots.
pub(super) fn pending_overflow(events: &VecDeque<RetainedEvent>) -> HashSet<u64> {
    let mut pr = 0;
    let slots = account_slots(events);
    let mut accounts = 0;
    events.iter().rev().filter(|row| !row.applied_to_prompt).filter_map(|row| {
        let excess = if nonterminal_pr(row) {
            pr += 1;
            pr > MAX_PENDING_PR_EVENTS
        } else if account::is_account(row) && row.account_dispatch.is_none() {
            accounts += 1;
            accounts > slots
        } else {
            false
        };
        excess.then_some(row.event.sequence)
    }).collect()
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
#[path = "durable_tests.rs"]
mod tests;
