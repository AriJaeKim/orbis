//! Operations on a claim that already exists, and slice splits.
use super::*;

/// `Err` holds the refusal for a caller that does not have the live lease.
fn holding(tx: &Transaction, id: &str, lease: &str, caller: &Caller) -> Result<std::result::Result<Row, Reply>> {
    let row = load(tx, id, caller)?;
    // A leader that took this claim from the lease holds only its digest.
    let same = row.lease.as_deref()
        .is_some_and(|kept| if is_lease_digest(kept) { kept == lease_digest(lease) } else { kept == lease });
    if same && caller.holds(row.host.as_deref()) {
        return Ok(Ok(row));
    }
    let code = if row.terminal {
        "already_terminal"
    } else if row.lease.is_none() && last_lease_event(tx, id)?.as_deref() == Some("lease_expired") {
        "lease_expired"
    } else {
        "lease_mismatch"
    };
    refused(code, id, &row).map(Err)
}
pub(in crate::backlog) fn last_lease_event(tx: &Transaction, id: &str) -> Result<Option<String>> {
    let sql = "SELECT event_kind FROM backlog_events WHERE item_id=? AND event_kind IN
        ('lease_claimed','lease_expired','lease_released','lease_force_released')
        ORDER BY event_id DESC LIMIT 1";
    Ok(tx.query_row(sql, [id], |r| r.get(0)).optional()?)
}

pub(super) fn heartbeat(tx: &Transaction, id: &str, r: HeartbeatBacklogRequest, now: DateTime<Utc>, caller: &Caller) -> Result<Reply> {
    let ttl = ttl_ms(r.extend_ttl_s)?;
    let lease = match holding(tx, id, &r.lease_id, caller)? {
        Ok(row) => row.lease,
        Err(reply) => return Ok(reply),
    };
    let at = now.timestamp_millis();
    let expires: i64 = tx.query_row(
        "UPDATE backlog_items SET claim_expires_at=max(claim_expires_at,?1)
         WHERE id=?2 AND claim_lease_id=?3 AND claim_expires_at>?4 RETURNING claim_expires_at",
        params![at + ttl, id, lease, at],
        |r| r.get(0),
    )?;
    event(tx, id, &now.to_rfc3339(), "lease_renewed")?;
    Ok((200, json!({"ok": true, "id": id, "expires_at": timestamp(expires)?})))
}

pub(super) fn release(
    tx: &Transaction,
    id: &str,
    r: ReleaseBacklogRequest,
    now: DateTime<Utc>,
    caller: &Caller,
    deposits: &mut Vec<PheromoneDeposit>,
) -> Result<Reply> {
    if r.force {
        // The peer route refuses this first, with a clearer error.
        if !matches!(caller, Caller::Local) { return Err(Error::Invalid); }
        let row = load(tx, id, caller)?;
        if row.lease.is_none() { return refused("not_claimed", id, &row); }
        let _ = reopen(tx, id, now, "lease_force_released")?;
    } else {
        let lease = r.lease_id.ok_or(Error::Invalid)?;
        if let Err(reply) = holding(tx, id, &lease, caller)? {
            if matches!(reply.1["error"].as_str(), Some("lease_expired" | "lease_mismatch")) {
                let host = match caller {
                    Caller::Peer { host, .. } => Some((*host).to_owned()),
                    Caller::Local => load(tx, id, caller)?.host.or_else(sysinfo::System::host_name),
                };
                if let Some(host) = host {
                    deposits.push(PheromoneDeposit::release_rejected(
                        ledger_scope(tx),
                        host,
                        id.to_owned(),
                        now.timestamp_millis(),
                    ));
                }
            }
            return Ok(reply);
        }
        let _ = reopen(tx, id, now, "lease_released")?;
    }
    Ok((200, json!({"ok": true, "item": caller.view(tx, id)?})))
}

pub(super) fn complete(tx: &Transaction, id: &str, r: CompleteBacklogRequest, now: DateTime<Utc>, caller: &Caller) -> Result<Reply> {
    if r.pr_url.as_deref().is_some_and(|url| {
        url.len() > MAX_PR_URL_BYTES
            || url.strip_prefix("https://").is_none_or(str::is_empty)
            || url.chars().any(|c| c.is_control() || c.is_whitespace() || matches!(c, '"' | '\\'))
    }) || r.head_sha.as_deref().is_some_and(|sha| {
        !(7..=MAX_HEAD_SHA_BYTES).contains(&sha.len()) || !sha.bytes().all(|b| b.is_ascii_hexdigit())
    }) {
        return Err(Error::Invalid);
    }
    let row = match holding(tx, id, &r.lease_id, caller)? {
        Ok(row) => row,
        Err(reply) => return Ok(reply),
    };
    // Characters that JSON escapes would outgrow the claim log's settlement
    // reserve, because the receipt is encoded twice there.
    let holder = format!("{} on {}", row.worker.unwrap_or_default(), row.host.unwrap_or_default())
        .replace(|c: char| c.is_control() || matches!(c, '"' | '\\'), "'");
    // This is the worker's report, not merge evidence, so the receipt kind says so.
    let receipt = serde_json::to_string(&TerminalReceipt {
        kind: "completed_by_claim".into(),
        reference: r.pr_url.clone().or_else(|| r.head_sha.clone()).unwrap_or_else(|| holder.clone()),
        at: now,
        note: format!("Completed by {holder}"),
    })
    .map_err(|_| Error::Invalid)?;
    let stamp = now.to_rfc3339();
    let changed = tx.execute(
        "UPDATE backlog_items SET status='done',terminal_receipt_json=?1,claim_pr_url=?2,
         head_sha=coalesce(?3,head_sha),claim_owner_host=NULL,claim_worker_id=NULL,claim_lease_id=NULL,
         claim_expires_at=NULL,updated_at=?4
         WHERE id=?5 AND claim_lease_id=?6 AND claim_expires_at>?7 AND terminal_receipt_json IS NULL",
        params![receipt, r.pr_url, r.head_sha, stamp, id, row.lease, now.timestamp_millis()],
    )?;
    if changed != 1 { return Err(Error::Conflict); }
    event(tx, id, &stamp, "lease_completed")?;
    Ok((200, json!({"ok": true, "item": caller.view(tx, id)?})))
}

pub(super) fn split(tx: &Transaction, r: SplitSliceRequest, now: DateTime<Utc>, caller: &Caller) -> Result<Reply> {
    if !(1..=MAX_CHILDREN).contains(&r.children.len()) {
        return Err(Error::Invalid);
    }
    let asked = r.project_id.as_deref().map(normalize_repo).transpose()?;
    let parent = r.parent_id.as_deref().map(|id| load(tx, id, caller).map(|row| (id, row))).transpose()?;
    let (repo, slice, priority) = match parent {
        Some((id, row)) => {
            if asked.is_some_and(|repo| repo != row.repo) {
                return Err(Error::Invalid);
            }
            if row.lease.is_some() {
                return held_by("already_claimed", id, &row.host, &row.worker, row.expires);
            }
            let working = tx.prepare("SELECT 1 FROM refill_claims WHERE item_id=?")?.exists([id])?;
            if row.status != "todo" || working {
                return refused("not_claimable", id, &row);
            }
            // Children cannot be split, so a slice has one level.
            if row.child {
                return refused("split_too_deep", id, &row);
            }
            let (total, unfinished): (u32, u32) = tx.query_row(
                "SELECT count(*),count(*) FILTER (WHERE terminal_receipt_json IS NULL)
                 FROM backlog_items WHERE parent_id=?",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            // A retry after a lost reply stops here instead of adding the children again.
            if unfinished > 0 {
                return refused("already_split", id, &row);
            }
            if total as usize + r.children.len() > MAX_CHILDREN {
                return refused("too_many_children", id, &row);
            }
            (row.repo, r.slice_id.or(row.slice).unwrap_or_else(|| id.into()), Some(row.priority))
        }
        None => (asked.ok_or(Error::Invalid)?, r.slice_id.ok_or(Error::Invalid)?, None),
    };
    if !caller.sees(&repo) {
        return Err(Error::Missing);
    }
    let stamp = now.to_rfc3339();
    let mut items = Vec::with_capacity(r.children.len());
    for child in r.children {
        let id = merge(tx, &Entry {
            repo: repo.clone(), title: child.title, priority: child.priority.or_else(|| priority.clone()),
            notes: child.notes, source: Some("slice_split".into()), slice_id: Some(slice.clone()),
            parent_id: r.parent_id.clone(), file_scope: child.file_scope, ..Entry::default()
        }, &stamp, "slice_split")?;
        items.push(caller.view(tx, &id)?);
    }
    Ok((200, json!({"ok": true, "slice_id": slice, "parent_id": r.parent_id, "items": items})))
}
