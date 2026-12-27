use fw_core::boot_clock::{BootClock, ClockReading, SystemBootClock, boot_session};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};
use std::sync::LazyLock;

// updated_at also changes on lease renewal. Keep it out of replica versions.
pub(super) const REPLICA_METADATA: &str =
    "SELECT id, priority FROM backlog_items WHERE repo = ?1";

pub(super) const SCHEMA: &str = r"
CREATE TABLE IF NOT EXISTS backlog_items (
 seq INTEGER PRIMARY KEY AUTOINCREMENT,
 id TEXT GENERATED ALWAYS AS (printf('BL-%04d',seq)) STORED UNIQUE,
 repo TEXT NOT NULL, title TEXT NOT NULL,
 priority TEXT NOT NULL CHECK(priority IN ('P0','P1','P2','P3')),
 status TEXT NOT NULL CHECK(status IN ('orphan_no_pr','in_progress','in_review','todo','blocked',
 'pr_closed_unmerged','worktree_missing','done','dropped')),
 owner TEXT, source TEXT, branch TEXT, worktree TEXT, pr_number INTEGER CHECK(pr_number>0),
 head_sha TEXT, notes TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
 terminal_receipt_json TEXT,
 slice_id TEXT, parent_id TEXT REFERENCES backlog_items(id),
 file_scope TEXT CHECK(file_scope IS NULL OR json_valid(file_scope)),
 claim_owner_host TEXT, claim_worker_id TEXT, claim_lease_id TEXT UNIQUE,
 claim_expires_at INTEGER, claim_pr_url TEXT,
 claim_fence_epoch INTEGER NOT NULL DEFAULT 0,
 CHECK ((claim_lease_id IS NULL) = (claim_expires_at IS NULL)
   AND (claim_lease_id IS NULL) = (claim_owner_host IS NULL)
   AND (claim_lease_id IS NULL) = (claim_worker_id IS NULL)),
 CHECK (claim_lease_id IS NULL OR terminal_receipt_json IS NULL),
 CHECK ((status IN ('done','dropped')) = (terminal_receipt_json IS NOT NULL)),
 CHECK (terminal_receipt_json IS NULL OR coalesce((
   json_valid(terminal_receipt_json)
   AND json_type(terminal_receipt_json,'$.reference')='text'
   AND length(trim(json_extract(terminal_receipt_json,'$.reference')))>0
   AND json_type(terminal_receipt_json,'$.note')='text'
   AND length(trim(json_extract(terminal_receipt_json,'$.note')))>0
   AND datetime(json_extract(terminal_receipt_json,'$.at')) IS NOT NULL
   AND CASE status WHEN 'done' THEN json_extract(terminal_receipt_json,'$.kind') IN ('merged_pr','already_merged_history','completed_by_claim')
       WHEN 'dropped' THEN json_extract(terminal_receipt_json,'$.kind') IN ('dropped_by_owner','dropped_by_ariel','superseded_by') END
 ),0))
);
CREATE UNIQUE INDEX IF NOT EXISTS active_pr ON backlog_items(repo,pr_number)
 WHERE terminal_receipt_json IS NULL;
CREATE UNIQUE INDEX IF NOT EXISTS active_branch ON backlog_items(repo,branch)
 WHERE terminal_receipt_json IS NULL;
CREATE INDEX IF NOT EXISTS idx_backlog_active_repo_status_priority
 ON backlog_items(repo,status,priority,seq)
 WHERE terminal_receipt_json IS NULL;
CREATE INDEX IF NOT EXISTS idx_backlog_active_source
 ON backlog_items(repo,source)
 WHERE terminal_receipt_json IS NULL;
CREATE INDEX IF NOT EXISTS idx_backlog_list_order ON backlog_items(
 (CASE WHEN priority='P0' THEN 0 WHEN status='orphan_no_pr' THEN 1 ELSE 2 END),priority,seq);
CREATE INDEX IF NOT EXISTS idx_backlog_live ON backlog_items(priority,seq)
 WHERE terminal_receipt_json IS NULL;
CREATE INDEX IF NOT EXISTS idx_backlog_counts ON backlog_items(status,priority)
 WHERE terminal_receipt_json IS NULL;
CREATE INDEX IF NOT EXISTS idx_backlog_leases ON backlog_items(claim_expires_at)
 WHERE claim_lease_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_backlog_children ON backlog_items(parent_id)
 WHERE parent_id IS NOT NULL;
CREATE TABLE IF NOT EXISTS refill_claims (
 item_id TEXT PRIMARY KEY REFERENCES backlog_items(id), run_id TEXT UNIQUE NOT NULL,
 claimed_at TEXT NOT NULL, owner_pid INTEGER NOT NULL CHECK(owner_pid>0),
 owner_start INTEGER, epoch TEXT NOT NULL UNIQUE, heartbeat_ms INTEGER NOT NULL,
 worker_pid INTEGER CHECK(worker_pid>0), worker_start INTEGER, dead_since_ms INTEGER
);
CREATE TABLE IF NOT EXISTS refill_launching (
 run_id TEXT PRIMARY KEY REFERENCES refill_claims(run_id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS backlog_events (
 event_id INTEGER PRIMARY KEY AUTOINCREMENT, item_id TEXT NOT NULL REFERENCES backlog_items(id),
 at TEXT NOT NULL, event_kind TEXT NOT NULL, detail_json TEXT NOT NULL CHECK(json_valid(detail_json))
);
CREATE INDEX IF NOT EXISTS idx_backlog_events_item_at ON backlog_events(item_id,at);
CREATE TRIGGER IF NOT EXISTS keep_items BEFORE DELETE ON backlog_items
 BEGIN SELECT RAISE(ABORT,'cannot delete backlog items'); END;
CREATE TRIGGER IF NOT EXISTS keep_terminal BEFORE UPDATE ON backlog_items
 WHEN OLD.terminal_receipt_json IS NOT NULL BEGIN SELECT RAISE(ABORT,'terminal item'); END;
CREATE TRIGGER IF NOT EXISTS keep_events BEFORE DELETE ON backlog_events
 BEGIN SELECT RAISE(ABORT,'immutable event'); END;
CREATE TRIGGER IF NOT EXISTS immutable_events BEFORE UPDATE ON backlog_events
 BEGIN SELECT RAISE(ABORT,'immutable event'); END;
CREATE TABLE IF NOT EXISTS queue_links (
 queue_id TEXT PRIMARY KEY, item_id TEXT UNIQUE NOT NULL REFERENCES backlog_items(id),
 fingerprint TEXT NOT NULL, paused_at TEXT
);
CREATE TABLE IF NOT EXISTS backlog_sync (
 singleton INTEGER PRIMARY KEY CHECK(singleton=1), last_reconciled_at TEXT NOT NULL, degraded TEXT
);
CREATE TABLE IF NOT EXISTS backlog_lease_clock (
 singleton INTEGER PRIMARY KEY CHECK(singleton=1), boot_session TEXT NOT NULL,
 boot_ms INTEGER NOT NULL, wall_ms INTEGER NOT NULL
);
";

const LEGACY_DROP: &str = "dropped_by_ariel";

pub(super) fn receipt_kind<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let kind: String = serde::Deserialize::deserialize(d)?;
    Ok(if kind == LEGACY_DROP {
        "dropped_by_owner".into()
    } else {
        kind
    })
}

/// Tables from before fencing get the column without a rebuild.
fn add_fence_column(conn: &Connection) -> rusqlite::Result<()> {
    let missing = || {
        conn.prepare("SELECT 1 FROM pragma_table_info('backlog_items') WHERE name='claim_fence_epoch'")?
            .exists([])
            .map(|found| !found)
    };
    if !missing()? {
        return Ok(());
    }
    // Another process may have added it while this one waited for the lock.
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    if missing()? {
        tx.execute_batch("ALTER TABLE backlog_items ADD COLUMN claim_fence_epoch INTEGER NOT NULL DEFAULT 0")?;
    }
    tx.commit()
}

/// Goes up by one with every claim of an item, and never down.
pub(super) fn fence_epoch(conn: &Connection, id: &str) -> rusqlite::Result<i64> {
    conn.query_row("SELECT claim_fence_epoch FROM backlog_items WHERE id=?", [id], |r| r.get(0))
}

/// Takes the optional fencing token out of a request. Clients from before fencing send none.
pub(super) fn take_fence(request: &mut Value) -> super::Result<Option<i64>> {
    match request.as_object_mut().and_then(|r| r.remove("claim_fence_epoch")) {
        None | Some(Value::Null) => Ok(None),
        Some(token) => token.as_i64().filter(|n| *n > 0).map(Some).ok_or(super::Error::Invalid),
    }
}

/// Refuses a write from an earlier claim. Runs in the transaction that does the write.
pub(super) fn stale_fence(tx: &Transaction, id: &str, token: i64) -> super::Result<Option<(u16, Value)>> {
    let current = fence_epoch(tx, id)?;
    if token == current {
        return Ok(None);
    }
    let status: String = tx.query_row("SELECT status FROM backlog_items WHERE id=?", [id], |r| r.get(0))?;
    let body = json!({"error": "stale_fencing_token", "id": id, "status": status, "claim_fence_epoch": current});
    Ok(Some((409, body)))
}

/// Often enough that normal clock correction never adds up to a step.
const CLOCK_ANCHOR_MAX_AGE_MS: u64 = 60_000;

/// Boot time only compares until the computer restarts. Daemons that share this database
/// must also share the reading, or each would replace it and hide a jump from the other.
/// Without an ID from the OS, only this process can use its readings.
static BOOT_SESSION: LazyLock<String> = LazyLock::new(|| {
    boot_session().unwrap_or_else(|| format!("{}-{}", std::process::id(), SystemBootClock.boot_ms()))
});

#[cfg(test)]
thread_local! {
    pub(super) static TEST_CLOCK: std::cell::RefCell<Option<std::sync::Arc<fw_core::boot_clock::FakeBootClock>>> =
        const { std::cell::RefCell::new(None) };
}

fn clock_reading() -> ClockReading {
    #[cfg(test)]
    if let Some(clock) = TEST_CLOCK.with_borrow(Clone::clone) {
        return clock.reading();
    }
    SystemBootClock.reading()
}

#[derive(PartialEq)]
enum ClockChange {
    None,
    /// The stored reading is old but still agrees.
    Aged,
    /// No reading since the computer started.
    Unknown,
    Stepped(i64),
}

fn clock_change(conn: &Connection, now: ClockReading) -> rusqlite::Result<ClockChange> {
    // Keep the anchor on failure. A zero tick in lease_now returns Unavailable.
    if now.boot_ms == 0 {
        return Ok(ClockChange::None);
    }
    let anchor = conn
        .query_row("SELECT boot_ms,wall_ms FROM backlog_lease_clock WHERE boot_session=?", [&*BOOT_SESSION], |r| {
            Ok(ClockReading { boot_ms: r.get::<_, i64>(0)?.unsigned_abs(), wall_ms: r.get(1)? })
        })
        .optional()?;
    Ok(match anchor {
        None => ClockChange::Unknown,
        Some(anchor) => match now.step_since(&anchor) {
            Some(step) => ClockChange::Stepped(step),
            None if now.boot_ms.abs_diff(anchor.boot_ms) > CLOCK_ANCHOR_MAX_AGE_MS => ClockChange::Aged,
            None => ClockChange::None,
        },
    })
}

/// Whether live leases need `follow_clock` before anyone reads their expiry.
pub(super) fn clock_due(conn: &Connection) -> rusqlite::Result<bool> {
    let leased = conn.prepare("SELECT 1 FROM backlog_items WHERE claim_lease_id IS NOT NULL")?.exists([])?;
    Ok(leased && matches!(clock_change(conn, clock_reading())?, ClockChange::Unknown | ClockChange::Stepped(_)))
}

/// Moves lease expiries along with a wall-clock jump, so each lease keeps the time it had left.
/// Sleep is not a jump: both clocks count it. A jump while the computer restarts goes unseen.
pub(super) fn follow_clock(tx: &Transaction) -> rusqlite::Result<()> {
    let now = clock_reading();
    let change = clock_change(tx, now)?;
    if let ClockChange::Stepped(step) = change {
        let moved = tx.execute(
            "UPDATE backlog_items SET claim_expires_at=claim_expires_at+? WHERE claim_lease_id IS NOT NULL",
            [step],
        )?;
        eprintln!("fw-daemon: clock_step_detected delta_ms={step}; moved {moved} backlog lease expiries");
    }
    if change != ClockChange::None {
        tx.execute(
            "INSERT OR REPLACE INTO backlog_lease_clock(singleton,boot_session,boot_ms,wall_ms) VALUES(1,?,?,?)",
            params![&*BOOT_SESSION, i64::try_from(now.boot_ms).unwrap_or(i64::MAX), now.wall_ms],
        )?;
    }
    Ok(())
}

pub(super) fn initialize(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    conn.execute_batch("PRAGMA secure_delete=ON; PRAGMA temp_store=MEMORY;")?;
    // The newest receipt kind marks a current table. Older ones lack lease columns too.
    let legacy = || {
        conn.prepare(
            "SELECT 1 FROM sqlite_schema WHERE name='backlog_items' AND instr(sql,'completed_by_claim')=0",
        )?.exists([])
    };
    if !legacy()? {
        conn.execute_batch(SCHEMA)?;
        return add_fence_column(conn);
    }
    // SQLite cannot alter CHECK constraints. Keep dependent rows and immutable
    // receipt bytes intact, and serialize competing upgrades across processes.
    conn.pragma_update(None, "foreign_keys", false)?;
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    if legacy()? {
        tx.execute_batch(
            "CREATE TEMP TABLE saved_items AS SELECT * FROM backlog_items;
             DROP TABLE backlog_items;",
        )?;
        tx.execute_batch(SCHEMA)?;
        tx.execute_batch(
            "INSERT INTO backlog_items(seq,repo,title,priority,status,owner,source,branch,worktree,pr_number,
                   head_sha,notes,created_at,updated_at,terminal_receipt_json)
            SELECT seq,repo,title,priority,status,owner,source,branch,worktree,pr_number,
                   head_sha,notes,created_at,updated_at,terminal_receipt_json FROM saved_items;
            DROP TABLE saved_items;",
        )?;
        if tx.prepare("PRAGMA foreign_key_check")?.exists([])? {
            return Err(rusqlite::Error::InvalidQuery);
        }
    }
    tx.commit()?;
    conn.pragma_update(None, "foreign_keys", true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        backlog::{Entry, Ledger, distributed_claims},
        storage::tests::TempDir,
    };
    use chrono::DateTime;
    use fw_core::boot_clock::FakeBootClock;
    use std::{path::Path, process::Command, sync::Arc};

    const OTHER_DAEMON: &str = "FW_TEST_LEASE_CLOCK_DAEMON";
    const TEST: &str = "backlog::schema::tests::two_daemons_on_one_database_follow_a_jump_once";

    /// One sweep at the given time, as each daemon does before it reads leases.
    fn sweep(dir: &Path, boot_ms: u64, wall_ms: i64) {
        TEST_CLOCK.set(Some(Arc::new(FakeBootClock::new(boot_ms, wall_ms))));
        let shared = Ledger::shared(dir).unwrap();
        distributed_claims::sweep_expired(&mut shared.lock().unwrap(), DateTime::from_timestamp_millis(wall_ms).unwrap())
            .unwrap();
        TEST_CLOCK.set(None);
    }

    /// The same sweep in another process.
    fn sweep_elsewhere(dir: &Path, boot_ms: u64, wall_ms: i64) {
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST])
            .env("FW_TEST_LEASE_CLOCK_DAEMON", format!("{boot_ms} {wall_ms} {}", dir.display()))
            .status();
        assert!(status.unwrap().success());
    }

    #[test]
    fn two_daemons_on_one_database_follow_a_jump_once() {
        const BOOT_MS: u64 = 9_000_000;
        const WALL_MS: i64 = 1_780_000_000_000;
        const TTL_MS: i64 = 600_000;
        const PASSED_MS: u32 = 1_000;
        if let Ok(args) = std::env::var(OTHER_DAEMON) {
            let mut args = args.splitn(3, ' ');
            let mut next = || args.next().unwrap();
            let (boot_ms, wall_ms) = (next().parse().unwrap(), next().parse().unwrap());
            return sweep(Path::new(next()), boot_ms, wall_ms);
        }
        for step in [3_600_000, -3_600_000] {
            for other_sees_it_first in [true, false] {
                let dir = TempDir::new("lease-clock-shared");
                let shared = Ledger::shared(dir.path()).unwrap();
                let entry = Entry { repo: "orbis".into(), title: "a".into(), ..Default::default() };
                let id = shared.lock().unwrap().upsert(&entry).unwrap();
                shared
                    .lock()
                    .unwrap()
                    .0
                    .execute(
                        "UPDATE backlog_items SET claim_lease_id='l',claim_owner_host='h',claim_worker_id='w',
                         claim_expires_at=? WHERE id=?",
                        params![WALL_MS + TTL_MS, id],
                    )
                    .unwrap();
                sweep(dir.path(), BOOT_MS, WALL_MS);
                sweep_elsewhere(dir.path(), BOOT_MS, WALL_MS);

                let (boot_ms, wall_ms) = (BOOT_MS + u64::from(PASSED_MS), WALL_MS + i64::from(PASSED_MS) + step);
                if other_sees_it_first {
                    sweep_elsewhere(dir.path(), boot_ms, wall_ms);
                    sweep(dir.path(), boot_ms, wall_ms);
                } else {
                    sweep(dir.path(), boot_ms, wall_ms);
                    sweep_elsewhere(dir.path(), boot_ms, wall_ms);
                }
                let expires: Option<i64> = shared
                    .lock()
                    .unwrap()
                    .0
                    .query_row("SELECT claim_expires_at FROM backlog_items WHERE id=?", [&id], |r| r.get(0))
                    .unwrap();
                assert_eq!(expires, Some(WALL_MS + TTL_MS + step), "{step} {other_sees_it_first}");
            }
        }
    }
}
