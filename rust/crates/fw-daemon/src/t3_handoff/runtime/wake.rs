//! Coalesce release notifications without waiting behind periodic checkpoint I/O.
use super::{outbox::Backoff, *};
use std::sync::{Condvar, Mutex, atomic::Ordering};

static CHANGED: Condvar = Condvar::new();
static GENERATION: Mutex<u64> = Mutex::new(0);

pub(in crate::t3_handoff) fn generation() -> u64 {
    *GENERATION
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(in crate::t3_handoff) fn signal() {
    let mut generation = GENERATION
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *generation = generation.wrapping_add(1);
    CHANGED.notify_all();
}

pub(in crate::t3_handoff) fn wait(last: u64) -> u64 {
    let guard = GENERATION
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (next, _) = CHANGED
        .wait_timeout_while(guard, Duration::from_secs(15), |n| *n == last)
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *next
}

fn resume_released(live: &LiveServices, b: &WorkloadBalancer) -> Result<()> {
    let node = local(live)?;
    for r in load(root(live)?)?.iter().filter(|r| {
        !r.originated_here
            && r.standby == node
            && r.released()
            && r.checkpoint.resumed_thread_id.is_none()
            && r.checkpoint.auto_failover
            && r.pending_project.is_none()
    }) {
        let _ = takeover(live, b, r, None, true);
    }
    Ok(())
}

/// Deliver unacknowledged receipts, newest first. An unreachable peer backs off
/// as a whole, a refusal backs off only that receipt.
pub(in crate::t3_handoff) fn deliver_receipts(
    root: &Path,
    node: &str,
    backoff: &mut Backoff,
    clock: impl Fn() -> Instant,
    healthy: impl Fn(&str) -> bool,
    mut notify: impl FnMut(&Record) -> Delivery,
) -> Result<()> {
    let mut rows = load(root)?;
    rows.retain(|r| {
        !r.originated_here
            && r.standby == node
            && r.checkpoint.resumed_thread_id.is_some()
            && !r.profile_pending
            && !r.receipt_acked
    });
    rows.sort_by_key(|r| std::cmp::Reverse(r.checkpoint.updated_at_secs));
    for r in &rows {
        let peer = &r.checkpoint.source_node;
        let item = format!("{peer}#{}", r.checkpoint.source_thread_id);
        backoff.link(peer, healthy(peer));
        if backoff.blocked(peer, clock()) || backoff.blocked(&item, clock()) {
            continue;
        }
        let delivery = notify(r);
        // The delay starts when the attempt fails, not when the pass began.
        match delivery {
            Delivery::Unreachable => backoff.fail(peer, clock()),
            Delivery::Refused => backoff.fail(&item, clock()),
            Delivery::Acked | Delivery::Stale => {
                backoff.clear(peer);
                backoff.clear(&item);
                let _ = receipt_delivered(root, r, delivery);
            }
        }
    }
    Ok(())
}

fn spawn(
    name: &str,
    alive: impl Fn() -> bool + Send + 'static,
    mut job: impl FnMut() + Send + 'static,
) {
    let mut seen = generation();
    let _ = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            while alive() {
                let next = wait(seen);
                // Shutdown can begin while this thread sleeps.
                if next != seen && alive() {
                    seen = next;
                    job();
                }
            }
        });
}

/// Receipt delivery waits on slow peers, so it never shares the resume thread.
pub(in crate::t3_handoff) fn spawn_workers(
    alive: impl Fn() -> bool + Clone + Send + 'static,
    resume: impl FnMut() + Send + 'static,
    receipts: impl FnMut() + Send + 'static,
) {
    spawn("fw-t3-resume", alive.clone(), resume);
    spawn("fw-t3-receipts", alive, receipts);
}

pub(super) fn start(weak: Weak<WorkloadBalancer>, live: LiveServices) {
    let alive = weak.clone();
    let view = live.t3_view.clone();
    let mut backoff = Backoff::default();
    let (resume_weak, resume_live) = (weak.clone(), live.clone());
    spawn_workers(
        move || alive.strong_count() != 0 && !view.stopping.load(Ordering::Acquire),
        move || {
            if let Some(b) = resume_weak.upgrade() {
                let _ = resume_released(&resume_live, &b);
            }
        },
        move || {
            if let Some(b) = weak.upgrade()
                && let (Ok(root), Ok(node)) = (root(&live), local(&live))
            {
                let _ = deliver_receipts(
                    root,
                    &node,
                    &mut backoff,
                    Instant::now,
                    |peer| linked(&b, root, peer, true),
                    |r| push(&b, root, r),
                );
            }
        },
    );
}
