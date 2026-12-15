//! The durable delivery boundary is the sequenced inbox, including prompt
//! acknowledgements. Partial batches are flushed exactly once on restart.
use super::*;
use crate::storage;
use std::{
    io,
    path::{Path, PathBuf},
};

#[derive(Debug)]
pub(super) struct Disk {
    path: PathBuf,
    revision: Mutex<Option<blake3::Hash>>,
}

impl Disk {
    // Shared-state daemons must never silently replace a newer cursor or
    // acknowledgement. On contention leave the delegate pending for recovery.
    fn save(&self, state: &InboxState) -> io::Result<()> {
        let bytes = encode(state)?;
        let mut revision = self
            .revision
            .lock()
            .map_err(|_| storage::invalid("outbox poisoned"))?;
        let _lock = fw_core::storage::lock_sidecar(
            &self.path.with_extension("lock"),
            fw_core::storage::LOCK_WAIT,
            crate::execution_journal::POLL,
        )?;
        let current = match storage::read(&self.path, MAX_BYTES) {
            Ok(data) => Some(blake3::hash(&data)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        if current != *revision {
            return Err(storage::invalid("outbox changed in another daemon"));
        }
        storage::atomic(&self.path, &bytes, None)?;
        *revision = Some(blake3::hash(&bytes));
        Ok(())
    }
}

const VERSION: u8 = 1;
const MAX_BYTES: usize = 32 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct Snapshot {
    version: u8,
    sequence: u64,
    discarded_through: u64,
    events: VecDeque<RetainedEvent>,
    batches: Vec<((String, String), BatchGroup)>,
}

impl WakeInbox {
    pub(crate) fn open(dir: &Path) -> io::Result<Self> {
        let path = dir.join("completion-outbox.json");
        let mut state = InboxState::default();
        let mut revision = None;
        let mut flushed = false;
        match storage::read(&path, MAX_BYTES) {
            Ok(bytes) => {
                revision = Some(blake3::hash(&bytes));
                let value = fw_core::json::parse_strict(
                    &bytes,
                    fw_core::json::Limits {
                        max_bytes: MAX_BYTES,
                        ..Default::default()
                    },
                )
                .map_err(|_| storage::invalid("invalid completion outbox"))?;
                let snapshot: Snapshot = serde_json::from_value(value)?;
                let mut previous = snapshot.discarded_through;
                if snapshot.version != VERSION
                    || snapshot.sequence == u64::MAX
                    || snapshot.events.len() > MAX_INBOX_EVENTS
                    || snapshot.batches.len() > MAX_TRACKED_BATCH_GROUPS
                    || previous > snapshot.sequence
                {
                    return Err(storage::invalid("invalid outbox header"));
                }
                for row in &snapshot.events {
                    let event = &row.event;
                    if event.sequence <= previous
                        || event.sequence > snapshot.sequence
                        || !matches!(
                            event.kind.as_str(),
                            KIND_DELEGATE_COMPLETION | KIND_DELEGATE_COMPLETION_BATCH
                        )
                        || crate::threads::validate_id(&event.thread_id).is_err()
                        || row.completed_batch_runs.is_empty()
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
                    state.publish_batch(key, group, true);
                }
                flushed = state.sequence != snapshot.sequence;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let disk = Disk {
            path,
            revision: Mutex::new(revision),
        };
        if flushed {
            disk.save(&state)?;
        }
        Ok(Self {
            state: Mutex::new(state),
            disk: Some(disk),
            unavailable: false,
        })
    }

    pub(super) fn persist(&self, state: &InboxState) -> io::Result<()> {
        if self.unavailable {
            return Err(storage::invalid("outbox unavailable"));
        }
        if let Some(disk) = &self.disk {
            disk.save(state)?;
        }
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

fn matches_payload(row: &RetainedEvent) -> bool {
    let payload = &row.event.payload;
    match row.event.kind.as_str() {
        KIND_DELEGATE_COMPLETION => {
            row.completed_batch_runs.len() == 1
                && payload["run_id"] == row.completed_batch_runs[0]
                && payload["parent_thread_id"] == row.event.thread_id
        }
        KIND_DELEGATE_COMPLETION_BATCH => payload["completed"].as_array().is_some_and(|runs| {
            runs.len() == row.completed_batch_runs.len()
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
            .filter(|r| {
                matches!(
                    r.event.kind.as_str(),
                    KIND_DELEGATE_COMPLETION | KIND_DELEGATE_COMPLETION_BATCH
                )
            })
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
