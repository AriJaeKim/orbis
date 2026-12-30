use super::*;
pub(super) mod outbox;
pub(super) mod wake;
use outbox::Delivery;
use crate::{
    live_routes::LiveServices,
    t3_chat::transfer,
    toggles::{FleetCapability, FleetSharingConfig, ToggleStore},
    workload_balancer::WorkloadBalancer,
};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Weak, atomic::Ordering, mpsc},
    time::{Duration, Instant},
};

const SHUTDOWN_DRAIN_BUDGET_MS: u64 = 1500;

const NO_LINK: &str = "t3_link_unavailable";
const NO_T3: &str = "t3_unavailable";

pub(super) fn local(live: &LiveServices) -> Result<String> {
    let peers = live.fleet_peers.as_ref().ok_or(NO_LINK)?.list_peers();
    let mut nodes = peers.iter().filter(|p| p.is_self);
    let node = nodes.next().ok_or(NO_LINK)?;
    let name = node
        .dns_name
        .as_ref()
        .or(node.dns.as_ref())
        .ok_or(NO_LINK)?
        .trim_end_matches('.')
        .to_ascii_lowercase();
    (nodes.next().is_none() && host(&name))
        .then_some(name)
        .ok_or(NO_LINK)
}

pub(super) fn root(live: &LiveServices) -> Result<&Path> {
    live.daemon_dir.as_deref().ok_or(UNAVAILABLE)
}

fn linked(b: &WorkloadBalancer, root: &Path, name: &str, healthy: bool) -> bool {
    host(name)
        && b.transfer_link(name, healthy).is_some_and(|e| {
            FleetSharingConfig::from_store(Some(&ToggleStore::new(root)))
                .effective(&[name, &e.ip], FleetCapability::Services)
        })
}

pub(crate) fn receive(
    live: &LiveServices,
    b: &WorkloadBalancer,
    sender: &str,
    message: Message,
) -> Result<()> {
    let node = local(live)?;
    let root = root(live)?;
    let endpoint = b.transfer_link(sender, false).ok_or(NO_LINK)?;
    let peers = live.fleet_peers.as_ref().ok_or(NO_LINK)?.list_peers();
    let mut matches = peers
        .iter()
        .filter(|p| p.tailscale_ips.contains(&endpoint.ip));
    let peer = matches.next().ok_or(NO_LINK)?;
    if peer.is_self
        || matches.next().is_some()
        || peer
            .dns_name
            .as_deref()
            .is_none_or(|dns| !dns.trim_end_matches('.').eq_ignore_ascii_case(sender))
        || !linked(b, root, sender, false)
    {
        return Err(NO_LINK);
    }
    let released = matches!(&message, Message::Checkpoint(r) if r.released() && r.checkpoint.resumed_thread_id.is_none());
    update(root, |rows| apply(root, rows, &node, sender, message))?;
    if released {
        wake::signal();
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Action {
    source_thread_id: String,
    source_node: String,
    epoch: u64,
    standby: Option<String>,
    auto_failover: Option<bool>,
    project_id: Option<String>,
}

pub(crate) fn action(
    live: &LiveServices,
    b: &WorkloadBalancer,
    scope: &str,
    a: Action,
) -> Result<Value> {
    let node = local(live)?;
    let root = root(live)?;
    let id = &a.source_thread_id;
    if scope == "scope=t3_mirror" {
        let dir = live.bridge_userdata.as_deref().ok_or(NO_T3)?;
        let standby = a.standby.ok_or(INVALID)?;
        if node != a.source_node
            || a.epoch != 0
            || standby == node
            || !linked(b, root, &standby, true)
        {
            return Err(NO_LINK);
        }
        let checkpoint = transfer::checkpoint(root, dir, &node, id).ok_or(INVALID)?;
        let record = Record {
            checkpoint,
            standby,
            originated_here: true,
            stopping: false,
            snapshot_pending: false,
            pending_project: None,
            profile_pending: false,
            unacked: false,
            receipt_acked: false,
            dismissed: false,
        };
        let record = update(root, |rows| insert_mirror(root, rows, record))?;
        let delivery = push(b, root, &record);
        return settle_mirror(root, &record, delivery, |cancel| {
            outbox::retry(b, root, &node, Some(cancel));
        });
    }
    let mut rows = load(root)?;
    let r = find(&mut rows, &a.source_node, id, a.epoch)?;
    if scope == "scope=t3_forget" {
        let notified = if !r.released() {
            let pending = outbox::enqueue(root, &node, r)?;
            outbox::retry(b, root, &node, Some(&pending))
        } else {
            forget(root, &node, r)?;
            // An outstanding receipt stays with the delivery worker and its backoff.
            let delivered = r.originated_here || r.receipt_acked;
            if !delivered {
                wake::signal();
            }
            delivered
        };
        return Ok(json!({"forgotten":true, "peer_notified":notified}));
    }
    let source = &a.source_node;
    let peer = if node == *source { &r.standby } else { source };
    if r.originated_here != (node == *source)
        || (node != *source && node != r.standby)
        || !linked(b, root, peer, false)
    {
        return Err(NO_LINK);
    }
    match scope {
        "scope=t3_auto" => {
            let enabled = a.auto_failover.ok_or(INVALID)?;
            update(root, |rows| {
                let r = find(rows, source, id, a.epoch)?;
                if r.released() && node == *source
                    || r.stopping
                    || r.checkpoint.resumed_thread_id.is_some()
                {
                    return Err(STALE);
                }
                r.checkpoint.auto_failover = enabled;
                Ok(())
            })?;
            if enabled && r.released() {
                wake::signal();
            }
            Ok(json!({"auto_failover":enabled}))
        }
        "scope=t3_drain" if node == *source && !r.released() => {
            drain(live, b, r, None)?;
            Ok(json!({"draining":true}))
        }
        "scope=t3_resume" if node == r.standby => {
            let resumed = takeover(live, b, r, a.project_id.as_deref(), false)?;
            Ok(json!({"resumed_thread_id":resumed}))
        }
        _ => Err(INVALID),
    }
}

/// Add a new mirror above every epoch this source has already retired, even if
/// its clock has since moved backwards. Callers hold the checkpoint lock.
pub(super) fn insert_mirror(
    root: &Path,
    rows: &mut Vec<Record>,
    mut record: Record,
) -> Result<Record> {
    let c = &mut record.checkpoint;
    if rows
        .iter()
        .any(|r| !r.dismissed && r.checkpoint.source_thread_id == c.source_thread_id)
    {
        return Err(STALE);
    }
    outbox::check_new(root, &c.source_thread_id, &record.standby)?;
    let floor = watermark::floor(root)?;
    c.epoch = c.epoch.max(floor.checked_add(1).ok_or(STALE)?);
    record.unacked = true;
    rows.push(record.clone());
    Ok(record)
}

/// Settle a reply to a publication that was never acknowledged. A standby that
/// answers it as stale will reject the release too, so drop the mirror. An older
/// standby also answers a replay that way after a lost reply, while still holding
/// the mirror, so queue an epoch-bound cancel first. The pending flag is on disk:
/// if the store is busy, the next tick settles it.
pub(super) fn confirm_mirror(root: &Path, record: &Record, delivery: Delivery) -> Result<Value> {
    let stale = delivery == Delivery::Stale;
    if !stale && delivery != Delivery::Acked {
        return Ok(json!({"mirroring":true}));
    }
    let c = &record.checkpoint;
    // Match the mirror, not the whole record: the user can toggle it meanwhile.
    // Returns whether the reply was stale for it, and whether it still exists.
    let settled = update(root, |rows| {
        let Some(i) = rows.iter().position(|r| {
            r.originated_here
                && r.standby == record.standby
                && r.checkpoint.same(&c.source_node, &c.source_thread_id)
        }) else {
            // A concurrent reply already dropped it.
            return Ok((stale, false));
        };
        if !rows[i].unacked || rows[i].checkpoint.epoch != c.epoch {
            return Ok((false, true));
        }
        if stale {
            outbox::file(root, &rows[i])?;
            watermark::retire(root, c.epoch)?;
            rows.remove(i);
        } else {
            rows[i].unacked = false;
        }
        Ok((stale, !stale))
    });
    let (rejected, mirroring) = settled.unwrap_or((stale, true));
    if rejected {
        Err(STALE)
    } else {
        Ok(json!({"mirroring":mirroring}))
    }
}

/// Settle the first publication of a new mirror. A failed one tries its own
/// queued cancel at once, so the user can mirror again. Cancels for other peers
/// stay with the worker: a slow one must not hold up this request.
pub(super) fn settle_mirror(
    root: &Path,
    record: &Record,
    delivery: Delivery,
    cancel_now: impl FnOnce(&outbox::Pending),
) -> Result<Value> {
    let result = confirm_mirror(root, record, delivery);
    if result.is_err()
        && let Some(cancel) = outbox::queued(root, record)
    {
        cancel_now(&cancel);
    }
    result
}

/// Record that the source has the receipt, or will never accept it.
pub(super) fn receipt_delivered(root: &Path, record: &Record, delivery: Delivery) -> Result<()> {
    if !matches!(delivery, Delivery::Acked | Delivery::Stale) {
        return Ok(());
    }
    let c = &record.checkpoint;
    update(root, |rows| {
        if let Some(i) = rows.iter().position(|r| {
            !r.originated_here
                && r.checkpoint.same(&c.source_node, &c.source_thread_id)
                && r.checkpoint.epoch == c.epoch
        }) {
            if rows[i].dismissed {
                rows.remove(i);
            } else {
                rows[i].receipt_acked = true;
            }
        }
        Ok(())
    })
}

pub(super) fn takeover(
    live: &LiveServices,
    b: &WorkloadBalancer,
    r: &Record,
    explicit: Option<&str>,
    auto: bool,
) -> Result<String> {
    let stopping = || live.t3_view.stopping();
    if stopping() {
        return Err("t3_shutting_down");
    }
    let root = root(live)?;
    if crate::estop::active(root) {
        return Err(crate::estop::BLOCKED);
    }
    let c = &r.checkpoint;
    if !r.released()
        || c.resumed_thread_id.is_some()
        || !linked(b, root, &c.source_node, false)
        || local(live)? != r.standby
    {
        return Err("t3_resume_fenced");
    }
    let dir = live.bridge_userdata.as_deref().ok_or(NO_T3)?;
    let project = transfer::project(
        dir,
        &c.repo_remote_url,
        explicit.or(r.pending_project.as_deref()),
    )
    .ok_or("t3_project_required")?;
    resume(root, r, &project, auto, |checkpoint, key| {
        // The MCP recheck asks again just before submission.
        if stopping() {
            return Err("t3_unavailable");
        }
        transfer::launch(live, &project, checkpoint, key)
    }).inspect(|_| {
        // Invalidate both the checkpoint and discovered-thread views immediately.
        super::view::reload(live, b.linked());
        wake::signal();
    })
}

pub(super) fn drain(
    live: &LiveServices,
    b: &WorkloadBalancer,
    r: &Record,
    deadline: Option<Instant>,
) -> Result<()> {
    let root = root(live)?;
    // The standby may not hold this mirror yet, or may have rejected it.
    if r.unacked {
        return Err("t3_publication_pending");
    }
    if !linked(b, root, &r.standby, true) || r.released() || (deadline.is_some() && !r.stopping) {
        return Err(NO_LINK);
    }
    let release = drain_local(live, root, r, deadline)?;
    push(b, root, &release);
    Ok(())
}

pub(super) fn drain_local(
    live: &LiveServices,
    root: &Path,
    r: &Record,
    deadline: Option<Instant>,
) -> Result<Record> {
    let check_budget = || {
        if deadline.is_some_and(|end| Instant::now() >= end) {
            Err("t3_drain_deferred")
        } else {
            Ok(())
        }
    };
    let c = &r.checkpoint;
    let dir = live.bridge_userdata.as_deref().ok_or(NO_T3)?;
    let staged = if !r.stopping || r.snapshot_pending {
        let mut last = transfer::checkpoint(root, dir, &c.source_node, &c.source_thread_id)
            .or_else(|| transfer::stopped(dir, &c.source_thread_id).then(|| c.clone()))
            .ok_or(INVALID)?;
        last.auto_failover = c.auto_failover;
        last.ml_tainted |= transfer::excluded(c);
        last.epoch = c.epoch;
        update(root, |rows| {
            let current = find(rows, &c.source_node, &c.source_thread_id, c.epoch)?;
            if current != r {
                return Err(STALE);
            }
            current.checkpoint = last;
            current.stopping = true;
            current.snapshot_pending = false;
            Ok(current.clone())
        })?
    } else {
        r.clone()
    };
    check_budget()?;
    transfer::stop(live, &c.source_thread_id)?;
    check_budget()?;
    // An archived projection only has the cached snapshot. Refresh after stop
    // on every release attempt, including retries of an already staged drain.
    let mut last = staged.checkpoint.clone();
    transfer::prefer_bookmark(root, dir, &mut last).ok_or(UNAVAILABLE)?;
    last.sanitize()?;
    check_budget()?;
    update(root, |rows| {
        let current = find(rows, &c.source_node, &c.source_thread_id, c.epoch)?;
        if current != &staged {
            return Err(STALE);
        }
        current.checkpoint = last;
        current.stopping = false;
        current.checkpoint.tombstone_target_node = Some(current.standby.clone());
        current.checkpoint.epoch = c.next()?;
        current.checkpoint.updated_at_secs = chrono::Utc::now().timestamp();
        Ok(current.clone())
    })
}

fn push(b: &WorkloadBalancer, root: &Path, r: &Record) -> Delivery {
    let name = if r.checkpoint.resumed_thread_id.is_some() {
        &r.checkpoint.source_node
    } else {
        &r.standby
    };
    send(b, root, name, r, true, || {
        load(root).is_ok_and(|rows| rows.contains(r))
    })
}

fn send(
    b: &WorkloadBalancer,
    root: &Path,
    name: &str,
    message: &impl Serialize,
    healthy: bool,
    current: impl Fn() -> bool,
) -> Delivery {
    if !linked(b, root, name, healthy) {
        return Delivery::Unreachable;
    }
    let Some(endpoint) = b.transfer_link(name, healthy) else {
        return Delivery::Unreachable;
    };
    let store = ToggleStore::new(root);
    outbox::classify(crate::tailnet_dispatch::request(
        &store,
        &endpoint,
        "/v1/peers?scope=t3_checkpoints",
        Some(message),
        || (b.transfer_link(name, healthy).as_ref() == Some(&endpoint) && current()).then_some(()),
    ))
}

pub(super) fn refresh(live: &LiveServices, r: &Record) -> Result<Record> {
    let c = &r.checkpoint;
    let dir = live.bridge_userdata.as_deref().ok_or(NO_T3)?;
    let mut next = transfer::checkpoint(root(live)?, dir, &c.source_node, &c.source_thread_id).ok_or(INVALID)?;
    next.auto_failover = c.auto_failover;
    next.ml_tainted |= transfer::excluded(c);
    next.epoch = c.epoch;
    next.updated_at_secs = c.updated_at_secs;
    if next == *c {
        return Ok(r.clone());
    }
    next.epoch = c.next()?;
    next.updated_at_secs = chrono::Utc::now().timestamp();
    update(root(live)?, |rows| {
        let current = find(rows, &c.source_node, &c.source_thread_id, c.epoch)?;
        if current != r {
            return Err(STALE);
        }
        current.checkpoint = next;
        Ok(current.clone())
    })
}

fn tick(live: &LiveServices, b: &WorkloadBalancer) -> Result<()> {
    let root = root(live)?;
    let rows = load(root)?;
    if rows.is_empty() {
        return Ok(());
    }
    if rows.iter().any(|r| r.profile_pending) {
        let _ = crate::threads::ThreadStore::open(root);
    }
    let node = local(live)?;
    b.refresh_links();
    let mut receipts = false;
    for r in rows {
        let c = &r.checkpoint;
        if r.originated_here && node == c.source_node {
            if r.released() {
                // Recheck the actual projection on wake, including after unlink.
                if transfer::stop(live, &c.source_thread_id).is_ok()
                    && c.resumed_thread_id.is_none()
                {
                    push(b, root, &r);
                }
            } else if r.unacked {
                // Replay the same epoch until the standby accepts or rejects it.
                if linked(b, root, &r.standby, true) {
                    let _ = confirm_mirror(root, &r, push(b, root, &r));
                }
            } else if r.stopping {
                let _ = drain(live, b, &r, None);
            } else if linked(b, root, &r.standby, true)
                && let Ok(updated) = refresh(live, &r)
            {
                push(b, root, &updated);
            }
        } else if !r.originated_here && node == r.standby && r.released() {
            if c.resumed_thread_id.is_some() {
                receipts |= !r.profile_pending && !r.receipt_acked;
            } else if r.pending_project.is_some() {
                // Manual and automatic launches both pinned a project and request ID
                // before transport. Recover that exact launch, even after a crash.
                let _ = takeover(live, b, &r, None, false);
            } else if c.auto_failover {
                let _ = takeover(live, b, &r, None, true);
            }
        }
    }
    // Only the receipt worker delivers, so its per-peer backoff applies.
    if receipts {
        wake::signal();
    }
    Ok(())
}

// Fence the whole batch before the first slow Git, MCP or peer request.
pub(super) fn queue_shutdown(root: &Path) -> Result<Vec<Record>> {
    let eligible = |r: &Record| {
        r.originated_here
            && !r.released()
            && !r.unacked
            && (r.stopping || r.checkpoint.auto_failover)
    };
    if !load(root)?.iter().any(eligible) {
        return Ok(Vec::new());
    }
    update(root, |rows| {
        let mut queued = Vec::new();
        for r in rows.iter_mut().filter(|r| eligible(r)) {
            if !r.stopping {
                r.stopping = true;
                r.snapshot_pending = true;
            }
            queued.push(r.clone());
        }
        Ok(queued)
    })
}

fn drain_queued(live: &LiveServices, b: &WorkloadBalancer, deadline: Instant) -> Result<()> {
    let root = root(live)?;
    let rows = loop {
        match queue_shutdown(root) {
            Err("t3_busy") if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10))
            }
            result => break result?,
        }
    };
    if rows.is_empty() || Instant::now() >= deadline {
        return Ok(());
    }
    let node = local(live)?;
    b.refresh_links();
    for r in rows {
        if Instant::now() >= deadline {
            break;
        }
        if node == r.checkpoint.source_node {
            let _ = drain(live, b, &r, Some(deadline));
        }
    }
    Ok(())
}

// Even a single MCP call can exceed the entire shutdown allowance.
pub(super) fn bounded_drain(budget: Duration, work: impl FnOnce(Instant) + Send + 'static) {
    let deadline = Instant::now() + budget;
    let (tx, rx) = mpsc::channel();
    if std::thread::Builder::new()
        .name("fw-t3-drain".into())
        .spawn(move || {
            work(deadline);
            let _ = tx.send(());
        })
        .is_ok()
    {
        let _ = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    }
}

pub(crate) fn shutdown(live: &LiveServices, b: &Arc<WorkloadBalancer>) {
    // Stop takeovers first: a launch holds the checkpoint lock the drain needs.
    live.t3_view.stopping.store(true, Ordering::Release);
    wake::signal();
    let live = live.clone();
    let b = Arc::clone(b);
    bounded_drain(
        Duration::from_millis(SHUTDOWN_DRAIN_BUDGET_MS),
        move |deadline| {
            let _ = drain_queued(&live, &b, deadline);
        },
    );
}

pub(crate) fn start(weak: Weak<WorkloadBalancer>, live: LiveServices) {
    if live.daemon_dir.is_none() {
        return;
    }
    outbox::start(weak.clone(), live.clone());
    if live.bridge_userdata.is_none() {
        return;
    }
    wake::start(weak.clone(), live.clone());
    let _ = std::thread::Builder::new()
        .name("fw-t3-checkpoints".into())
        .spawn(move || {
            while let Some(b) = weak.upgrade() {
                let _ = tick(&live, &b);
                super::view::keep_warm(&live, b.linked());
                drop(b);
                std::thread::sleep(Duration::from_secs(15));
            }
        });
}
