//! Write intent before forgetting. A crash between the two writes leaves the
//! mirror authoritative, so never deliver while its source record still exists.
use super::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError, TryLockError},
};

const QUEUE: &str = "t3-handoff-cancels.json";
/// An undeliverable cancel is dropped after this long.
pub(in crate::t3_handoff) const CANCEL_TTL_SECS: i64 = 7 * 24 * 60 * 60;
pub(in crate::t3_handoff) const PASS_ATTEMPTS: usize = 64;
const PASS_BUDGET: Duration = Duration::from_secs(20);
const BACKOFF_BASE_SECS: u64 = 30;
const BACKOFF_MAX_SECS: u64 = 15 * 60;

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(in crate::t3_handoff) struct Pending {
    source: String,
    standby: String,
    id: String,
    epoch: u64,
    #[serde(default = "now_secs")]
    pub(in crate::t3_handoff) queued_at_secs: i64,
}

fn now_secs() -> i64 {
    chrono::Utc::now().timestamp()
}

impl Pending {
    fn expired(&self) -> bool {
        now_secs().saturating_sub(self.queued_at_secs) >= CANCEL_TTL_SECS
    }
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(in crate::t3_handoff) enum Delivery {
    Acked,
    /// The peer holds a different epoch and will never accept this message.
    Stale,
    Refused,
    Unreachable,
}

pub(in crate::t3_handoff) fn classify(reply: Option<(u16, Vec<u8>)>) -> Delivery {
    match reply {
        // Only an explicit acknowledgement settles a durable entry.
        Some((200, body))
            if serde_json::from_slice::<Value>(&body).is_ok_and(|v| {
                v["schema_version"] == crate::http::SCHEMA_VERSION && v["accepted"] == true
            }) =>
        {
            Delivery::Acked
        }
        Some((409, body))
            if serde_json::from_slice::<Value>(&body)
                .is_ok_and(|v| v["error"]["code"] == STALE) =>
        {
            Delivery::Stale
        }
        Some(_) => Delivery::Refused,
        None => Delivery::Unreachable,
    }
}

/// Delay after failures, by peer or by entry. In memory: a restart probes again.
#[derive(Default)]
pub(in crate::t3_handoff) struct Backoff {
    delays: BTreeMap<String, (u32, Instant)>,
    /// Peers whose link was unhealthy when last looked at.
    down: BTreeSet<String>,
}

impl Backoff {
    /// A recovered link ends the peer's delay early.
    pub(super) fn link(&mut self, peer: &str, healthy: bool) {
        if !healthy {
            self.down.insert(peer.into());
        } else if self.down.remove(peer) {
            self.delays.remove(peer);
        }
    }

    pub(super) fn clear(&mut self, key: &str) {
        self.delays.remove(key);
    }

    pub(super) fn blocked(&self, peer: &str, now: Instant) -> bool {
        self.delays.get(peer).is_some_and(|(_, until)| now < *until)
    }

    pub(super) fn fail(&mut self, peer: &str, now: Instant) {
        let entry = self.delays.entry(peer.into()).or_insert((0, now));
        entry.0 = entry.0.saturating_add(1);
        let secs = BACKOFF_BASE_SECS << (entry.0 - 1).min(8);
        entry.1 = now + Duration::from_secs(secs.min(BACKOFF_MAX_SECS));
    }
}

pub(in crate::t3_handoff) fn read(root: &Path) -> Result<Vec<Pending>> {
    storage::verify_dir_no_reparse(root).map_err(|_| UNAVAILABLE)?;
    let path = root.join(QUEUE);
    if !storage::regular_exists_no_follow(&path).map_err(|_| UNAVAILABLE)? {
        return Ok(Vec::new());
    }
    let bytes = storage::read(&path, MAX_BYTES).map_err(|_| UNAVAILABLE)?;
    let items: Vec<Pending> = serde_json::from_slice(&bytes).map_err(|_| UNAVAILABLE)?;
    if items.iter().any(|p| {
        !host(&p.source)
            || !host(&p.standby)
            || p.source == p.standby
            || !identifier(&p.id)
            || p.epoch == 0
    }) {
        return Err(UNAVAILABLE);
    }
    Ok(items)
}

pub(in crate::t3_handoff) fn save(root: &Path, items: &[Pending]) -> Result<()> {
    let bytes = serde_json::to_vec(items).map_err(|_| UNAVAILABLE)?;
    if bytes.len() > MAX_BYTES {
        return Err("t3_cancel_capacity");
    }
    storage::atomic_private(&root.join(QUEUE), &bytes).map_err(|_| UNAVAILABLE)
}

/// Only the standby with an outstanding cancel is blocked. Its receiver rejects
/// anything at or below the cancelled epoch, so other standbys are unaffected.
pub(in crate::t3_handoff) fn check_new(root: &Path, id: &str, standby: &str) -> Result<()> {
    if read(root)?
        .iter()
        .any(|p| p.id == id && p.standby == standby && !p.expired())
    {
        return Err("t3_cancel_pending");
    }
    Ok(())
}

pub(in crate::t3_handoff) fn enqueue(root: &Path, node: &str, r: &Record) -> Result<Pending> {
    update(root, |rows| {
        let i = rows.iter().position(|item| item == r).ok_or(STALE)?;
        if !r.originated_here || r.checkpoint.source_node != node || r.stopping || r.released() {
            return Err("t3_forget_fenced");
        }
        let pending = file(root, r)?;
        watermark::retire(root, pending.epoch)?;
        rows.remove(i);
        Ok(pending)
    })
}

/// The cancel queued for exactly this mirror, if any.
pub(in crate::t3_handoff) fn queued(root: &Path, r: &Record) -> Option<Pending> {
    let c = &r.checkpoint;
    read(root).ok()?.into_iter().find(|p| {
        p.id == c.source_thread_id && p.standby == r.standby && p.epoch == c.epoch
    })
}

/// Queue an epoch-bound cancel of this mirror. Callers hold the checkpoint lock.
pub(in crate::t3_handoff) fn file(root: &Path, r: &Record) -> Result<Pending> {
    let pending = Pending {
        source: r.checkpoint.source_node.clone(),
        standby: r.standby.clone(),
        id: r.checkpoint.source_thread_id.clone(),
        epoch: r.checkpoint.epoch,
        queued_at_secs: now_secs(),
    };
    let mut items = read(root)?;
    items.retain(|p| p.id != pending.id || p.standby != pending.standby);
    items.push(pending.clone());
    save(root, &items)?;
    Ok(pending)
}

// Persist each outcome at once so a later failure or crash cannot lose it.
// `requeue` moves a refused entry to the back so it cannot starve the others.
fn settle(root: &Path, item: &Pending, requeue: bool) -> Result<()> {
    for _ in 0..100 {
        if let Some(_guard) = storage::lock(&root.join(LOCK)).map_err(|_| UNAVAILABLE)? {
            let mut items = read(root)?;
            if let Some(i) = items.iter().position(|p| p == item) {
                let found = items.remove(i);
                if requeue {
                    items.push(found);
                }
                save(root, &items)?;
            }
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Err("t3_busy")
}

// A single sender across processes prevents a delayed duplicate from
// cancelling a newly created mirror after its predecessor was acknowledged.
pub(in crate::t3_handoff) fn deliver(
    root: &Path,
    node: &str,
    only: Option<&Pending>,
    backoff: &mut Backoff,
    clock: impl Fn() -> Instant,
    healthy: impl Fn(&str) -> bool,
    mut notify: impl FnMut(&str, Cancel) -> Delivery,
) -> Result<bool> {
    storage::verify_dir_no_reparse(root).map_err(|_| UNAVAILABLE)?;
    let _sender = storage::lock(&root.join("t3-cancel-delivery.lock"))
        .map_err(|_| UNAVAILABLE)?
        .ok_or("t3_busy")?;
    let (items, rows) = {
        let _guard = storage::lock(&root.join(LOCK))
            .map_err(|_| UNAVAILABLE)?
            .ok_or("t3_busy")?;
        let mut items = read(root)?;
        let total = items.len();
        items.retain(|p| !p.expired());
        if items.len() != total {
            save(root, &items)?;
        }
        (items, load(root)?)
    };
    let deadline = Instant::now() + PASS_BUDGET;
    let mut attempts = 0;
    let mut down = BTreeSet::new();
    let mut acked = false;
    for p in &items {
        // A targeted delivery leaves every other peer alone.
        if only.is_some_and(|one| one != p) {
            continue;
        }
        let item = format!("{}#{}", p.standby, p.id);
        backoff.link(&p.standby, healthy(&p.standby));
        if p.source != node
            || down.contains(&p.standby)
            || backoff.blocked(&p.standby, clock())
            || backoff.blocked(&item, clock())
            || rows.iter().any(|r| {
                r.originated_here
                    && r.checkpoint.same(node, &p.id)
                    && r.standby == p.standby
                    && r.checkpoint.epoch >= p.epoch
            })
        {
            continue;
        }
        if attempts == PASS_ATTEMPTS || Instant::now() >= deadline {
            break;
        }
        attempts += 1;
        let outcome = notify(
            &p.standby,
            Cancel {
                source_thread_id: p.id.clone(),
                epoch: p.epoch,
            },
        );
        if outcome == Delivery::Unreachable {
            down.insert(p.standby.clone());
            // The delay starts when the attempt fails, not when the pass began.
            backoff.fail(&p.standby, clock());
            continue;
        }
        backoff.clear(&p.standby);
        if outcome == Delivery::Refused {
            backoff.fail(&item, clock());
        } else {
            backoff.clear(&item);
        }
        settle(root, p, outcome == Delivery::Refused)?;
        acked |= outcome == Delivery::Acked;
    }
    Ok(acked)
}

// One backoff per state directory, so immediate cancels and the worker agree.
pub(in crate::t3_handoff) fn deliver_shared(
    root: &Path,
    node: &str,
    only: Option<&Pending>,
    clock: impl Fn() -> Instant,
    healthy: impl Fn(&str) -> bool,
    notify: impl FnMut(&str, Cancel) -> Delivery,
) -> Result<bool> {
    static SHARED: Mutex<BTreeMap<PathBuf, Arc<Mutex<Backoff>>>> = Mutex::new(BTreeMap::new());
    let shared = SHARED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entry(root.to_path_buf())
        .or_default()
        .clone();
    // Never queue a request behind a pass that is waiting on the network.
    let mut backoff = match shared.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => return Err("t3_busy"),
    };
    deliver(root, node, only, &mut backoff, clock, healthy, notify)
}

pub(super) fn retry(
    b: &WorkloadBalancer,
    root: &Path,
    node: &str,
    only: Option<&Pending>,
) -> bool {
    deliver_shared(
        root,
        node,
        only,
        Instant::now,
        |peer| linked(b, root, peer, true),
        |peer, cancel| send(b, root, peer, &json!({"cancel":cancel}), false, || true),
    )
    .unwrap_or(false)
}

// Slow or unreachable peers must not delay checkpoint publication or takeover.
pub(super) fn start(weak: Weak<WorkloadBalancer>, live: LiveServices) {
    let _ = std::thread::Builder::new()
        .name("fw-t3-cancels".into())
        .spawn(move || {
            let Ok(root) = root(&live) else { return };
            let queue = root.join(QUEUE);
            while let Some(b) = weak.upgrade() {
                if matches!(storage::regular_exists_no_follow(&queue), Ok(true))
                    && read(root).is_ok_and(|items| !items.is_empty())
                    && let Ok(node) = local(&live)
                {
                    b.refresh_links();
                    retry(&b, root, &node, None);
                }
                drop(b);
                std::thread::sleep(Duration::from_secs(15));
            }
        });
}
