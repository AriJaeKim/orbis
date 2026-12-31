//! Room in a full journal. Only an unresolved schedule receipt can be dropped,
//! and only when the schedule store proves its occurrence cannot fire again.
use super::*;
use std::collections::HashSet;

/// Settled schedule receipts kept so a recent failure can still be diagnosed.
pub(super) const MAX_SETTLED_SCHEDULE_UNKNOWNS: usize = 64;
pub(super) const OVERFLOW_PREFIX: &str = "execution-unknown-";
pub(super) const OVERFLOW_SUFFIX: &str = ".json";

// Inline outcomes have no secondary index or reconciliation writer. Spill them
// by digest under the journal lock. Publish first so a crash can only leave
// two identical copies, never an unprotected retry.
pub(super) fn overflow_path(dir: &Path, key: &str) -> PathBuf {
    dir.join(format!("{OVERFLOW_PREFIX}{key}{OVERFLOW_SUFFIX}"))
}

// Admission and rollback import must agree on which confirmations can expire.
pub(super) fn retain_claim(dir: &Path, now: i64) -> impl FnMut(&Receipt) -> bool + '_ {
    let mut pending = None;
    move |r| {
        r.phase != Phase::Confirmed
            || r.pinned
            || r.worker.as_ref().is_some_and(|w| !w.projected || r.status == Some(502))
            || r.finished_ms.is_none_or(|time| now.saturating_sub(time) < TTL_MS)
            || (r.delegate && r.peer.is_none() && local_delegate_active(dir, &r.root))
            || (r.root == r.key && pending.get_or_insert_with(|| crate::t3_chat::pending_mailbox_keys(dir))
                .as_ref().map_or(true, |keys| keys.contains(&r.key)))
    }
}

/// A root from [`schedule_root`]. Other `sched-` names belong to other callers.
fn occurrence_root(root: &str) -> bool {
    const DIGITS: usize = 48;
    root.strip_prefix("sched-").is_some_and(|digits| {
        digits.len() == DIGITS
            && digits
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

fn schedule_unknown(r: &Receipt) -> bool {
    inline_unknown(r) && r.loop_key.is_none() && !r.pinned && occurrence_root(&r.root)
}

/// Make room for one row. `false` means every row still guards a live claim.
pub(super) fn make_room(dir: &Path, rows: &mut Vec<Receipt>) -> io::Result<bool> {
    let settled = rows.iter().filter(|row| schedule_unknown(row)).count();
    if settled > MAX_SETTLED_SCHEDULE_UNKNOWNS
        || oldest_unknown(rows).is_some_and(|index| schedule_unknown(&rows[index]))
    {
        prune(dir, rows)?;
    }
    if rows.len() < MAX_TRACKED_REQUEST_IDS {
        return Ok(true);
    }
    let Some(index) = oldest_unknown(rows) else {
        return Ok(false);
    };
    let row = rows.swap_remove(index);
    write_archived(dir, &row)?;
    Ok(true)
}

fn oldest_unknown(rows: &[Receipt]) -> Option<usize> {
    rows.iter()
        .enumerate()
        .filter(|(_, row)| inline_unknown(row))
        .min_by_key(|(_, row)| row.finished_ms)
        .map(|(index, _)| index)
}

/// Drop the oldest receipts beyond the diagnostic window, inline and archived.
fn prune(dir: &Path, rows: &mut Vec<Receipt>) -> io::Result<()> {
    let Some(live) = crate::schedules::refirable_occurrence_roots(dir) else {
        return Ok(());
    };
    let droppable = |row: &Receipt| schedule_unknown(row) && !live.contains(&row.root);
    let mut found: Vec<(Option<i64>, String)> = rows
        .iter()
        .filter(|row| droppable(row))
        .map(|row| (row.finished_ms, row.key.clone()))
        .collect();
    found.extend(archive::settled(dir, droppable)?);
    found.sort_unstable();
    found.dedup();
    found.truncate(found.len().saturating_sub(MAX_SETTLED_SCHEDULE_UNKNOWNS));
    let drop: HashSet<String> = found.into_iter().map(|(_, key)| key).collect();
    archive::remove(dir, &drop)?;
    rows.retain(|row| !drop.contains(&row.key));
    Ok(())
}
