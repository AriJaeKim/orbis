//! Delivery state kept beside the checkpoint file, which older daemons reject
//! when it holds a field they do not know. Also the outbox for receipts the
//! user has forgotten: they neither occupy checkpoint capacity nor expire.
//! Callers that write hold the checkpoint lock.
use super::*;

pub(super) const DELIVERY: &str = "t3-handoff-delivery.json";

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Store {
    /// Mirrors the standby has not acknowledged.
    #[serde(default)]
    unacked: Vec<Key>,
    /// Completed receipts the source has.
    #[serde(default)]
    acked: Vec<Key>,
    /// Forgotten receipts the source does not have yet.
    #[serde(default)]
    receipts: Vec<Record>,
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Key {
    source: String,
    id: String,
    epoch: u64,
}

fn key(r: &Record) -> Key {
    Key {
        source: r.checkpoint.source_node.clone(),
        id: r.checkpoint.source_thread_id.clone(),
        epoch: r.checkpoint.epoch,
    }
}

fn read(root: &Path) -> Result<Option<Store>> {
    let path = root.join(DELIVERY);
    if !storage::regular_exists_no_follow(&path).map_err(|_| UNAVAILABLE)? {
        return Ok(None);
    }
    let bytes = storage::read(&path, MAX_BYTES).map_err(|_| UNAVAILABLE)?;
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| UNAVAILABLE)
}

/// Apply the stored delivery state to rows just read from the checkpoint file.
pub(super) fn overlay(root: &Path, rows: &mut Vec<Record>) -> Result<()> {
    let Some(store) = read(root)? else {
        return Ok(());
    };
    for r in rows.iter_mut() {
        let k = key(r);
        let resumed = r.checkpoint.resumed_thread_id.is_some();
        // Ignore marks a row has outgrown, for example under an older daemon.
        r.unacked |=
            r.originated_here && !r.released() && !r.stopping && store.unacked.contains(&k);
        r.receipt_acked |= !r.originated_here && resumed && store.acked.contains(&k);
    }
    for mut receipt in store.receipts {
        receipt.dismissed = true;
        // An interrupted forget can leave the row in both files. The intent wins.
        let k = key(&receipt);
        rows.retain(|r| r.originated_here || key(r) != k);
        rows.push(receipt);
    }
    Ok(())
}

/// Written before the checkpoint file, so a crash between the two loses nothing.
/// The checkpoint file still lists a mirror being removed, so its unacknowledged
/// mark is held too. Returns whether `prune` must drop one afterwards.
pub(super) fn save(root: &Path, rows: &[Record]) -> Result<bool> {
    let mut store = current(rows);
    let mut held = false;
    for k in read(root)?.map(|old| old.unacked).unwrap_or_default() {
        if !rows.iter().any(|r| !r.dismissed && key(r) == k) {
            store.unacked.push(k);
            held = true;
        }
    }
    write(root, &store)?;
    Ok(held)
}

/// Drop the held marks once the checkpoint file no longer lists their mirrors.
pub(super) fn prune(root: &Path, rows: &[Record]) -> Result<()> {
    write(root, &current(rows))
}

fn current(rows: &[Record]) -> Store {
    let marked = |flag: fn(&Record) -> bool| {
        rows.iter()
            .filter(|r| !r.dismissed && flag(r))
            .map(key)
            .collect()
    };
    Store {
        unacked: marked(|r| r.unacked),
        acked: marked(|r| r.receipt_acked),
        receipts: rows.iter().filter(|r| r.dismissed).cloned().collect(),
    }
}

fn write(root: &Path, store: &Store) -> Result<()> {
    let path = root.join(DELIVERY);
    if store.unacked.is_empty()
        && store.acked.is_empty()
        && store.receipts.is_empty()
        && !storage::regular_exists_no_follow(&path).map_err(|_| UNAVAILABLE)?
    {
        return Ok(());
    }
    let bytes = serde_json::to_vec(store).map_err(|_| UNAVAILABLE)?;
    if bytes.len() > MAX_BYTES {
        return Err("t3_checkpoint_capacity");
    }
    storage::atomic_private(&path, &bytes).map_err(|_| UNAVAILABLE)
}
