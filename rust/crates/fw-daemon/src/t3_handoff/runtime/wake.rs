//! Coalesce release notifications without waiting behind periodic checkpoint I/O.
use super::*;
use std::sync::{Condvar, Mutex};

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

fn process(live: &LiveServices, b: &WorkloadBalancer) -> Result<()> {
    let root = root(live)?;
    let rows = load(root)?;
    let node = local(live)?;
    for r in rows
        .iter()
        .filter(|r| !r.originated_here && r.standby == node && r.released())
    {
        if r.checkpoint.resumed_thread_id.is_none()
            && r.checkpoint.auto_failover
            && r.pending_project.is_none()
        {
            let _ = takeover(live, b, r, None, true);
        }
    }
    for r in rows.iter().filter(|r| {
        !r.originated_here
            && r.standby == node
            && r.checkpoint.resumed_thread_id.is_some()
            && !r.profile_pending
    }) {
        push(b, root, r);
    }
    Ok(())
}

pub(super) fn start(weak: Weak<WorkloadBalancer>, live: LiveServices) {
    let mut seen = generation();
    let _ = std::thread::Builder::new()
        .name("fw-t3-resume".into())
        .spawn(move || {
            while weak.strong_count() != 0 {
                let next = wait(seen);
                if next != seen {
                    seen = next;
                    let Some(b) = weak.upgrade() else { break };
                    let _ = process(&live, &b);
                }
            }
        });
}
