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
 CHECK ((status IN ('done','dropped')) = (terminal_receipt_json IS NOT NULL)),
 CHECK (terminal_receipt_json IS NULL OR coalesce((
   json_valid(terminal_receipt_json)
   AND json_type(terminal_receipt_json,'$.reference')='text'
   AND length(trim(json_extract(terminal_receipt_json,'$.reference')))>0
   AND json_type(terminal_receipt_json,'$.note')='text'
   AND length(trim(json_extract(terminal_receipt_json,'$.note')))>0
   AND datetime(json_extract(terminal_receipt_json,'$.at')) IS NOT NULL
   AND CASE status WHEN 'done' THEN json_extract(terminal_receipt_json,'$.kind') IN ('merged_pr','already_merged_history')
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

pub(super) fn initialize(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    let legacy = || {
        conn.prepare(
            "SELECT 1 FROM sqlite_schema WHERE name='backlog_items'
             AND instr(sql, ?1)>0 AND instr(sql,'dropped_by_owner')=0",
        )?.exists([LEGACY_DROP])
    };
    if !legacy()? {
        return conn.execute_batch(SCHEMA);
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
            "INSERT INTO backlog_items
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
