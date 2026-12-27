//! Write intent before forgetting. A crash between the two writes leaves the
//! mirror authoritative, so never deliver while its source record still exists.
use super::*;

const QUEUE: &str = "t3-handoff-cancels.json";

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(in crate::t3_handoff) struct Pending {
    source: String,
    standby: String,
    id: String,
    epoch: u64,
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

fn save(root: &Path, items: &[Pending]) -> Result<()> {
    let bytes = serde_json::to_vec(items).map_err(|_| UNAVAILABLE)?;
    if bytes.len() > MAX_BYTES {
        return Err("t3_cancel_capacity");
    }
    storage::atomic_private(&root.join(QUEUE), &bytes).map_err(|_| UNAVAILABLE)
}

pub(super) fn check_new(root: &Path, id: &str) -> Result<()> {
    if read(root)?.iter().any(|p| p.id == id) {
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
        let pending = Pending {
            source: node.into(),
            standby: r.standby.clone(),
            id: r.checkpoint.source_thread_id.clone(),
            epoch: r.checkpoint.epoch,
        };
        let mut items = read(root)?;
        items.retain(|p| p.id != pending.id);
        items.push(pending.clone());
        save(root, &items)?;
        rows.remove(i);
        Ok(pending)
    })
}

// A single sender across processes prevents a delayed duplicate from
// cancelling a newly created mirror after its predecessor was acknowledged.
pub(in crate::t3_handoff) fn deliver(
    root: &Path,
    node: &str,
    only: Option<&Pending>,
    mut notify: impl FnMut(&str, Cancel) -> bool,
) -> Result<bool> {
    storage::verify_dir_no_reparse(root).map_err(|_| UNAVAILABLE)?;
    let _sender = storage::lock(&root.join("t3-cancel-delivery.lock"))
        .map_err(|_| UNAVAILABLE)?
        .ok_or("t3_busy")?;
    let (items, rows) = {
        let _guard = storage::lock(&root.join(LOCK))
            .map_err(|_| UNAVAILABLE)?
            .ok_or("t3_busy")?;
        (read(root)?, load(root)?)
    };
    let mut ack = Vec::new();
    for p in &items {
        if p.source != node
            || only.is_some_and(|one| one != p)
            || rows
                .iter()
                .any(|r| r.originated_here && r.checkpoint.same(node, &p.id))
        {
            continue;
        }
        if notify(
            &p.standby,
            Cancel {
                source_thread_id: p.id.clone(),
                epoch: p.epoch,
            },
        ) {
            ack.push(p);
        }
    }
    if ack.is_empty() {
        return Ok(false);
    }
    let _guard = storage::lock(&root.join(LOCK))
        .map_err(|_| UNAVAILABLE)?
        .ok_or("t3_busy")?;
    let mut current = read(root)?;
    current.retain(|p| !ack.contains(&p));
    save(root, &current)?;
    Ok(true)
}

pub(super) fn retry(b: &WorkloadBalancer, root: &Path, node: &str, only: Option<&Pending>) -> bool {
    deliver(root, node, only, |peer, cancel| {
        send(b, root, peer, &json!({"cancel":cancel}), false, || true)
    })
    .unwrap_or(false)
}

// Slow or unreachable peers must not delay checkpoint publication or takeover.
pub(super) fn start(weak: Weak<WorkloadBalancer>, live: LiveServices) {
    let _ = std::thread::Builder::new()
        .name("fw-t3-cancels".into())
        .spawn(move || {
            let Ok(root) = root(&live) else { return };
            while let Some(b) = weak.upgrade() {
                if read(root).is_ok_and(|items| !items.is_empty())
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
