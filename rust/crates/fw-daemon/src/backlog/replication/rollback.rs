//! Undoing a change that the group never confirmed, and holding what undoing it
//! needs until then.
use super::*;

/// The completed item whose branch or pull request number is still reserved: its
/// completion is unconfirmed, so it may yet become active again.
pub(in crate::backlog) fn reserved_key(
    tx: &Transaction, repo: &str, branch: Option<&str>, pr: Option<i64>,
) -> Result<Option<String>> {
    let found: Option<String> = tx
        .query_row(
            "SELECT q.id FROM replicated_claims AS r JOIN backlog_items AS q ON q.id=r.item_id
             WHERE r.acked=0 AND r.prior IS NOT NULL AND q.terminal_receipt_json IS NOT NULL
             AND q.repo=?1 AND (q.branch=?2 OR q.pr_number=?3) LIMIT 1",
            params![repo, branch, pr],
            |r| r.get(0),
        )
        .optional()?;
    let Some(id) = found else { return Ok(None) };
    // After opting out nothing confirms or undoes it any more, so it stands.
    let dir = tx.path().and_then(|path| Path::new(path).parent()).ok_or(Error::Unavailable)?;
    let toggles = crate::toggles::ToggleStore::new(dir).load().map_err(|_| Error::Unavailable)?;
    if toggles.fleet_sharing.backlog_main.as_deref() == Some(crate::toggles::LEASE_LEADER) {
        return Ok(Some(id));
    }
    tx.execute(
        "UPDATE replicated_claims SET acked=1,prior=NULL WHERE acked=0 AND item_id IN
         (SELECT id FROM backlog_items WHERE terminal_receipt_json IS NOT NULL)",
        [],
    )?;
    Ok(None)
}

/// Undoes a change. The claim token stays: it only ever goes up. An item that
/// something else closed since, such as `/close`, stays closed.
pub(super) fn revert(tx: &Transaction, id: &str, stamp: &str) -> Result<()> {
    let (prior, staged): (Option<String>, Option<String>) = tx.query_row(
        "SELECT prior,staged FROM replicated_claims WHERE item_id=?", [id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let Some(prior) = prior else {
        tx.execute("DELETE FROM replicated_claims WHERE item_id=?", [id])?;
        return Ok(());
    };
    // Still as the change left it, or not closed at all.
    let (ours, closed): (bool, bool) = tx.query_row(
        "SELECT terminal_receipt_json IS NULL OR terminal_receipt_json IS json_extract(?2,'$[0]'),
         terminal_receipt_json IS NOT NULL FROM backlog_items WHERE id=?1",
        params![id, staged],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    // Reopening would collide with an item that took its branch or PR number.
    let taken = closed
        && tx.prepare(
            "SELECT 1 FROM backlog_items AS q JOIN backlog_items AS o ON o.repo=q.repo AND o.id<>q.id
             AND (o.branch=q.branch OR o.pr_number=q.pr_number)
             WHERE q.id=? AND o.terminal_receipt_json IS NULL",
        )?.exists([id])?;
    if ours && !taken {
        restore(tx, id, &prior, staged.as_deref(), stamp, closed)?;
        event(tx, id, stamp, "lease_reverted")?;
    }
    // Back to the version held before, so a newer record in the log still applies.
    tx.execute(
        "DELETE FROM replicated_claims WHERE item_id=?1 AND json_extract(?2,'$[9]') IS NULL",
        params![id, prior],
    )?;
    tx.execute(
        "UPDATE replicated_claims SET term=json_extract(?2,'$[9]'),rev=json_extract(?2,'$[10]'),
         node=json_extract(?2,'$[11]'),acked=1,prior=NULL,unreported=0 WHERE item_id=?1",
        params![id, prior],
    )?;
    Ok(())
}

/// Puts the claim back. `status` and `head_sha` go back only while they are still
/// what the change left, so a newer collector observation stays. A completed item
/// refuses every update, so `closed` lifts that for this one.
fn restore(
    tx: &Transaction, id: &str, prior: &str, staged: Option<&str>, stamp: &str, closed: bool,
) -> Result<()> {
    let guard = tx
        .query_row("SELECT sql FROM sqlite_master WHERE type='trigger' AND name='keep_terminal'", [],
            |r| r.get::<_, String>(0))
        .optional()?
        .filter(|_| closed);
    if guard.is_some() {
        tx.execute_batch("DROP TRIGGER keep_terminal")?;
    }
    tx.execute(
        "UPDATE backlog_items SET
         (claim_owner_host,claim_worker_id,claim_lease_id,claim_expires_at,claim_pr_url,terminal_receipt_json)=
         (json_extract(?1,'$[1]'),json_extract(?1,'$[2]'),json_extract(?1,'$[3]'),
          json_extract(?1,'$[4]'),json_extract(?1,'$[5]'),json_extract(?1,'$[6]')),
         -- A held claim returns with the paths it was granted on.
         file_scope=CASE WHEN json_extract(?1,'$[3]') IS NULL THEN file_scope ELSE json_extract(?1,'$[12]') END,
         status=CASE WHEN status IS json_extract(?3,'$[1]') THEN json_extract(?1,'$[0]') ELSE status END,
         head_sha=CASE WHEN head_sha IS json_extract(?3,'$[2]') THEN json_extract(?1,'$[7]') ELSE head_sha END,
         updated_at=CASE WHEN status IS json_extract(?3,'$[1]') AND head_sha IS json_extract(?3,'$[2]')
          THEN json_extract(?1,'$[8]') ELSE ?4 END
         WHERE id=?2",
        params![prior, id, staged, stamp],
    )?;
    if let Some(guard) = guard {
        tx.execute_batch(&guard)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {

    /// An unconfirmed change keeps the claim it may put back across a clock step.
    #[test]
    fn a_clock_step_moves_the_expiry_that_rollback_restores() {
        let dir = crate::storage::tests::temp_root("rollback-clock");
        let shared = crate::backlog::Ledger::shared(&dir).unwrap();
        let entry = crate::backlog::Entry { repo: "orbis".into(), title: "task".into(), ..Default::default() };
        let id = shared.lock().unwrap().upsert(&entry).unwrap();
        let conn = rusqlite::Connection::open(dir.join("backlog.sqlite3")).unwrap();
        let tx = conn.unchecked_transaction().unwrap();
        crate::backlog::schema::follow_clock(&tx).unwrap();
        // A wall clock that has since jumped forward by about 100 seconds.
        tx.execute("UPDATE backlog_lease_clock SET wall_ms=wall_ms-100000", []).unwrap();
        tx.execute(
            "INSERT INTO replicated_claims(item_id,term,rev,acked,prior)
             VALUES(?1,1,1,0,json_array('todo',NULL,NULL,NULL,5000,NULL,NULL,NULL,NULL,NULL,NULL,NULL))",
            [&id],
        )
        .unwrap();
        crate::backlog::schema::follow_clock(&tx).unwrap();
        let expiry: i64 = tx
            .query_row("SELECT json_extract(prior,'$[4]') FROM replicated_claims", [], |r| r.get(0))
            .unwrap();
        assert!((104_000..=106_000).contains(&expiry), "{expiry}");
    }
}
