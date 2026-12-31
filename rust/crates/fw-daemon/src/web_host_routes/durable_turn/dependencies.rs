//! Durable parent -> dependency rows and parent settlement.
//!
//! Three separate facts are kept apart:
//! - delivery: the dependency's result reached the parent's wake inbox (`record_delivery`);
//! - consumption: the parent used that result, at most once (`mark_dependency_consumed`);
//! - settlement: nothing the parent waits on is still open (`settlement`).
//!
//! A wake inbox acknowledgement is none of these. It only records that a wake
//! reached the parent, so it never consumes or settles anything here.
use super::*;
use crate::approval_inbox::{ApprovalInboxStore, RuntimeFilter};
use crate::runner::{ChildEvent, DeliveryHook};
use fw_contract::turn_settlement::{
    DependencyKind, DependencyStatus, SettlementState, TurnDependency,
};
use crate::wake_inbox::{InboxEvent, KIND_DELEGATE_COMPLETION, KIND_DELEGATE_COMPLETION_BATCH};
use rusqlite::{OptionalExtension, Transaction};

/// Tables added by v4. A v3 binary neither reads nor writes them.
pub(super) const V4_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS turn_dependencies(
        parent_thread_id TEXT NOT NULL, parent_prompt_id TEXT NOT NULL,
        dep_kind TEXT NOT NULL CHECK(dep_kind IN ('child_delegate','runtime_request','pr_watch')),
        dep_id TEXT NOT NULL,
        status TEXT NOT NULL
            CHECK(status IN ('pending','delivered','consumed','cancelled','lost')),
        created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
        PRIMARY KEY(parent_prompt_id, dep_kind, dep_id)
    );
    CREATE INDEX IF NOT EXISTS turn_dependencies_parent
        ON turn_dependencies(parent_thread_id, status);
    CREATE INDEX IF NOT EXISTS turn_dependencies_dep ON turn_dependencies(dep_kind, dep_id);
    CREATE TABLE IF NOT EXISTS dependency_deliveries(
        dep_kind TEXT NOT NULL, dep_id TEXT NOT NULL, delivered_at TEXT NOT NULL,
        PRIMARY KEY(dep_kind, dep_id)
    );";

/// Longest a dependency may stay `pending` before reconciliation marks it `lost`: 24 hours.
pub(crate) const MAX_PENDING_DEPENDENCY_SECONDS: i64 = 24 * 60 * 60;
/// Most child threads one cycle check visits before refusing the registration.
const MAX_DEPENDENCY_WALK_NODES: usize = 4_096;
/// Most dependency rows one settlement response lists. Settlement counts every row.
const MAX_SETTLEMENT_ROWS: usize = 500;
/// Cancellation reason written to runtime requests of a cancelled parent turn.
pub(crate) const REASON_PARENT_CANCELLED: &str = "parent_cancelled";
const MAX_ID_BYTES: usize = 128;
/// How long a registered child may be absent from the delegate store before it is
/// `lost`: 5 minutes. A child registered before launch has no run file yet.
pub(crate) const MISSING_CHILD_GRACE_SECONDS: i64 = 5 * 60;

/// What the delegate store says about a child delegate run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChildRun {
    /// The store could not be read. Reconciliation changes nothing.
    Unknown,
    /// Starting or working.
    Open,
    /// Terminal, and its completion is still owed to the parent's wake inbox.
    Delivering,
    /// Terminal, and its completion was acknowledged. A row still `pending` lost it.
    Ended,
    /// No run with this id.
    Missing,
}

/// Reads one child run's state. Never called while the journal lock is held:
/// completion delivery takes the thread store lock, then the journal lock.
pub(crate) type ChildProbe = Arc<dyn Fn(&str) -> ChildRun + Send + Sync>;

/// A probe over the daemon's delegate store. `child_delegate` rows store the
/// delegate run id as `dep_id`.
pub(crate) fn delegate_store_probe(store: Arc<Mutex<crate::threads::ThreadStore>>) -> ChildProbe {
    Arc::new(move |id| {
        let Ok(store) = store.lock() else {
            return ChildRun::Unknown;
        };
        match store.get_delegate(id) {
            Ok(run) if !run.state.is_terminal() => ChildRun::Open,
            Ok(run) => match store.delivery_pending(&run.id) {
                Ok(true) => ChildRun::Delivering,
                Ok(false) => ChildRun::Ended,
                Err(_) => ChildRun::Unknown,
            },
            Err(crate::threads::StoreError::NotFound(_)) => ChildRun::Missing,
            Err(_) => ChildRun::Unknown,
        }
    })
}

/// Why a dependency write was refused.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DependencyError {
    InvalidId,
    /// The child is the parent thread or already one of its ancestors.
    Cycle,
    /// The ancestor walk exceeded `MAX_DEPENDENCY_WALK_NODES`.
    GraphTooLarge,
    NotFound,
    /// The dependency's result has not been delivered yet.
    NotDelivered,
    /// The dependency was cancelled or lost and can no longer be consumed.
    Closed(DependencyStatus),
    Unavailable,
}

impl DependencyError {
    pub(crate) fn response(&self) -> Response {
        match self {
            Self::InvalidId => error(400, "invalid_dependency_id"),
            Self::Cycle => error(409, "dependency_cycle"),
            Self::GraphTooLarge => error(409, "dependency_graph_too_large"),
            Self::NotFound => error(404, "dependency_not_found"),
            Self::NotDelivered => error(409, "dependency_not_delivered"),
            Self::Closed(_) => error(409, "dependency_closed"),
            Self::Unavailable => error(503, "journal_unavailable"),
        }
    }
}

impl From<rusqlite::Error> for DependencyError {
    fn from(_: rusqlite::Error) -> Self {
        Self::Unavailable
    }
}

/// Result of a consumption attempt. Exactly one caller sees `Consumed`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Consumption {
    Consumed,
    AlreadyConsumed,
}

pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID_BYTES
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b':' | b'.'))
}

fn parse_kind(raw: &str) -> rusqlite::Result<DependencyKind> {
    serde_json::from_value(json!(raw)).map_err(|_| rusqlite::Error::InvalidParameterName(raw.into()))
}

fn parse_status(raw: &str) -> rusqlite::Result<DependencyStatus> {
    serde_json::from_value(json!(raw)).map_err(|_| rusqlite::Error::InvalidParameterName(raw.into()))
}

/// The status after reconciliation. Only `pending` changes: a delivered result
/// is never discarded, and a closed row stays closed.
fn effective(
    stored: DependencyStatus,
    child: (Option<ChildRun>, Option<&str>),
    created_at: &str,
    updated_at: &str,
    now: DateTime<Utc>,
) -> DependencyStatus {
    if stored != DependencyStatus::Pending {
        return stored;
    }
    let older_than = |at: &str, seconds: i64| {
        DateTime::parse_from_rfc3339(at)
            .map_or(true, |at| (now - at.with_timezone(&Utc)).num_seconds() >= seconds)
    };
    let (run, child_newest_turn) = child;
    match run {
        // Its completion is on the way to the parent's inbox: keep waiting.
        Some(ChildRun::Delivering) => return stored,
        // The store could not be read: no evidence either way.
        Some(ChildRun::Unknown) => return stored,
        // Terminal and acknowledged, yet never recorded as delivered here.
        Some(ChildRun::Ended) => return DependencyStatus::Lost,
        Some(ChildRun::Missing) if older_than(created_at, MISSING_CHILD_GRACE_SECONDS) => {
            return DependencyStatus::Lost;
        }
        _ => {}
    }
    // Fallback for a child run as a prompt thread: its newest turn ended without
    // a result and no turn is open. Interrupted means its daemon owner stopped.
    let child_gone = matches!(child_newest_turn, Some("interrupted" | "failed" | "cancelled"));
    let overdue = older_than(updated_at, MAX_PENDING_DEPENDENCY_SECONDS);
    if child_gone || overdue {
        DependencyStatus::Lost
    } else {
        stored
    }
}

/// Newest turn status of a child thread, for child dependencies only.
pub(super) const SELECT_ROWS: &str = "SELECT d.parent_thread_id, d.parent_prompt_id, d.dep_kind, d.dep_id,
        d.status, d.created_at, d.updated_at,
        CASE WHEN d.dep_kind='child_delegate' THEN
            (SELECT t.status FROM turns AS t WHERE t.thread_id=d.dep_id
             ORDER BY t.rowid DESC LIMIT 1) END
    FROM turn_dependencies AS d";

/// Delegate store states of child runs, keyed by run id. Empty when no probe is set.
type ChildRuns = std::collections::HashMap<String, ChildRun>;

fn read_rows(
    db: &Connection,
    filter: &str,
    args: &[&dyn rusqlite::ToSql],
    now: DateTime<Utc>,
    runs: &ChildRuns,
) -> rusqlite::Result<Vec<TurnDependency>> {
    let mut statement = db.prepare(&format!("{SELECT_ROWS} WHERE {filter} ORDER BY d.rowid"))?;
    let rows = statement.query_map(args, |row| {
        let stored = parse_status(&row.get::<_, String>(4)?)?;
        let dep_kind = parse_kind(&row.get::<_, String>(2)?)?;
        let dep_id: String = row.get(3)?;
        let created_at: String = row.get(5)?;
        let updated_at: String = row.get(6)?;
        let turn: Option<String> = row.get(7)?;
        let run = (dep_kind == DependencyKind::ChildDelegate)
            .then(|| runs.get(&dep_id).copied())
            .flatten();
        Ok(TurnDependency {
            parent_thread_id: row.get(0)?,
            parent_prompt_id: row.get(1)?,
            status: effective(stored, (run, turn.as_deref()), &created_at, &updated_at, now),
            dep_kind,
            dep_id,
            created_at,
            updated_at,
        })
    })?;
    rows.collect()
}

/// Persist reconciled statuses for the rows `filter` selects.
fn reconcile(
    db: &Transaction<'_>,
    filter: &str,
    args: &[&dyn rusqlite::ToSql],
    now: DateTime<Utc>,
    runs: &ChildRuns,
) -> rusqlite::Result<usize> {
    let pending = format!("{filter} AND d.status='pending'");
    let stamp = now.to_rfc3339();
    let mut changed = 0;
    for row in read_rows(db, &pending, args, now, runs)? {
        if row.status == DependencyStatus::Lost {
            changed += db.execute(
                "UPDATE turn_dependencies SET status='lost', updated_at=?
                 WHERE parent_prompt_id=? AND dep_kind=? AND dep_id=? AND status='pending'",
                params![stamp, row.parent_prompt_id, row.dep_kind.as_str(), row.dep_id],
            )?;
        }
    }
    Ok(changed)
}

/// Reject a child edge that would close a cycle: the child is the parent thread
/// or reaches it through open child edges.
fn check_acyclic(db: &Transaction<'_>, parent_thread: &str, child_thread: &str) -> Result<(), DependencyError> {
    let mut stack = vec![child_thread.to_owned()];
    let mut seen = std::collections::HashSet::new();
    let mut statement = db.prepare(
        "SELECT dep_id FROM turn_dependencies WHERE parent_thread_id=? AND
         dep_kind='child_delegate' AND status IN ('pending','delivered')",
    )?;
    while let Some(node) = stack.pop() {
        if node == parent_thread {
            return Err(DependencyError::Cycle);
        }
        if !seen.insert(node.clone()) {
            continue;
        }
        if seen.len() > MAX_DEPENDENCY_WALK_NODES {
            return Err(DependencyError::GraphTooLarge);
        }
        let children = statement
            .query_map([&node], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        stack.extend(children);
    }
    Ok(())
}

/// Close the open dependencies of a cancelled parent turn inside the caller's transaction.
pub(super) fn cancel_for_parent(db: &Transaction<'_>, parent_prompt_id: &str) -> rusqlite::Result<usize> {
    db.execute(
        "UPDATE turn_dependencies SET status='cancelled', updated_at=?
         WHERE parent_prompt_id=? AND status IN ('pending','delivered')",
        params![Utc::now().to_rfc3339(), parent_prompt_id],
    )
}

/// Reconcile every pending row except child delegates. Run once when the journal
/// opens, before startup completion recovery: a child whose completion is still
/// owed must not be marked lost before recovery delivers it. Child rows are left
/// to `Journal::reconcile_dependencies`, which runs after recovery with the probe.
pub(super) fn reconcile_all(db: &Transaction<'_>, now: DateTime<Utc>) -> rusqlite::Result<usize> {
    reconcile(db, "d.dep_kind<>'child_delegate'", &[], now, &ChildRuns::new())
}

/// Close the open runtime requests bound to a cancelled parent turn.
/// Returns how many were closed. A request already closed is left as is.
pub(crate) fn cancel_runtime_requests(dir: &std::path::Path, parent_prompt_id: &str) -> usize {
    let store = ApprovalInboxStore::new(dir);
    let now_ms = Utc::now().timestamp_millis();
    let filter = RuntimeFilter {
        prompt_id: Some(parent_prompt_id.to_owned()),
        all_states: true,
        ..RuntimeFilter::default()
    };
    let Ok(requests) = store.list_runtime_requests(&filter, now_ms) else {
        return 0;
    };
    requests
        .iter()
        .filter(|r| r.is_open())
        .filter(|r| store.cancel_request(&r.id, REASON_PARENT_CANCELLED, now_ms).is_ok())
        .count()
}

/// Settlement of one thread or prompt turn.
#[derive(Debug)]
pub(crate) struct Settlement {
    pub(crate) state: SettlementState,
    pub(crate) dependencies: Vec<TurnDependency>,
    pub(crate) waiting_runtime_requests: Vec<String>,
    pub(crate) truncated: bool,
}

impl Settlement {
    pub(crate) fn can_settle(&self) -> bool {
        self.state == SettlementState::Settled
    }
}

impl Journal {
    fn dependency_db(&self) -> Result<std::sync::MutexGuard<'_, Connection>, DependencyError> {
        self.0.lock().map_err(|_| DependencyError::Unavailable)
    }

    /// Install the delegate store probe. The first call wins.
    pub(crate) fn set_child_probe(&self, probe: ChildProbe) {
        let _ = self.2.set(probe);
    }

    /// Probe the pending child rows `filter` selects. The journal lock is released
    /// before the probe runs, so it may take the thread store lock.
    fn child_runs(&self, filter: &str, args: &[&dyn rusqlite::ToSql]) -> Result<ChildRuns, DependencyError> {
        let Some(probe) = self.2.get() else {
            return Ok(ChildRuns::new());
        };
        let ids: Vec<String> = {
            let db = self.dependency_db()?;
            let mut statement = db.prepare(&format!(
                "SELECT DISTINCT d.dep_id FROM turn_dependencies AS d WHERE ({filter})
                 AND d.status='pending' AND d.dep_kind='child_delegate'"
            ))?;
            statement.query_map(args, |row| row.get(0))?.collect::<rusqlite::Result<_>>()?
        };
        Ok(ids.into_iter().map(|id| {
            let run = probe(&id);
            (id, run)
        }).collect())
    }

    /// Record that `parent_prompt_id` waits on `dep_id`. Call before launching the
    /// child, so its completion always finds the row. A completion recorded first
    /// is applied here, so neither order loses it. Repeating a registration returns
    /// the stored status.
    pub(crate) fn register_dependency(
        &self,
        parent_thread_id: &str,
        parent_prompt_id: &str,
        kind: DependencyKind,
        dep_id: &str,
    ) -> Result<DependencyStatus, DependencyError> {
        if ![parent_thread_id, parent_prompt_id, dep_id].into_iter().all(valid_id) {
            return Err(DependencyError::InvalidId);
        }
        let mut db = self.dependency_db()?;
        let db = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if kind == DependencyKind::ChildDelegate {
            check_acyclic(&db, parent_thread_id, dep_id)?;
        }
        let now = Utc::now().to_rfc3339();
        db.execute(
            "INSERT INTO turn_dependencies(parent_thread_id, parent_prompt_id, dep_kind, dep_id,
                status, created_at, updated_at)
             VALUES(?1,?2,?3,?4, CASE WHEN EXISTS(SELECT 1 FROM dependency_deliveries
                 WHERE dep_kind=?3 AND dep_id=?4) THEN 'delivered' ELSE 'pending' END, ?5, ?5)
             ON CONFLICT(parent_prompt_id, dep_kind, dep_id) DO NOTHING",
            params![parent_thread_id, parent_prompt_id, kind.as_str(), dep_id, now],
        )?;
        let status: String = db.query_row(
            "SELECT status FROM turn_dependencies WHERE parent_prompt_id=? AND dep_kind=? AND dep_id=?",
            params![parent_prompt_id, kind.as_str(), dep_id],
            |row| row.get(0),
        )?;
        db.commit()?;
        Ok(parse_status(&status)?)
    }

    /// Record that a dependency's result reached its parents. Idempotent. Moves
    /// pending rows to `delivered`; never touches consumed, cancelled or lost rows.
    /// Returns how many rows moved.
    pub(crate) fn record_delivery(&self, kind: DependencyKind, dep_id: &str) -> Result<usize, DependencyError> {
        if !valid_id(dep_id) {
            return Err(DependencyError::InvalidId);
        }
        let mut db = self.dependency_db()?;
        let db = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let now = Utc::now().to_rfc3339();
        db.execute(
            "INSERT INTO dependency_deliveries(dep_kind, dep_id, delivered_at) VALUES(?,?,?)
             ON CONFLICT(dep_kind, dep_id) DO NOTHING",
            params![kind.as_str(), dep_id, now],
        )?;
        let moved = db.execute(
            "UPDATE turn_dependencies SET status='delivered', updated_at=?
             WHERE dep_kind=? AND dep_id=? AND status='pending'",
            params![now, kind.as_str(), dep_id],
        )?;
        db.commit()?;
        Ok(moved)
    }

    /// `next` carries on the task of `pred`, so every parent turn still waiting on `pred`
    /// waits on `next` too. Idempotent. Returns how many rows were added.
    pub(crate) fn transfer_child(&self, pred: &str, next: &str) -> Result<usize, DependencyError> {
        if ![pred, next].into_iter().all(valid_id) {
            return Err(DependencyError::InvalidId);
        }
        let db = self.dependency_db()?;
        Ok(db.execute(
            "INSERT INTO turn_dependencies(parent_thread_id, parent_prompt_id, dep_kind, dep_id,
                status, created_at, updated_at)
             SELECT parent_thread_id, parent_prompt_id, dep_kind, ?2,
                CASE WHEN EXISTS(SELECT 1 FROM dependency_deliveries
                    WHERE dep_kind='child_delegate' AND dep_id=?2)
                    THEN 'delivered' ELSE 'pending' END, ?3, ?3
             FROM turn_dependencies
             WHERE dep_kind='child_delegate' AND dep_id=?1 AND status IN ('pending','delivered')
             ON CONFLICT(parent_prompt_id, dep_kind, dep_id) DO NOTHING",
            params![pred, next, Utc::now().to_rfc3339()],
        )?)
    }

    /// The parent used a delivered result. Concurrent callers race on one
    /// conditional update, so exactly one sees `Consumed`.
    pub(crate) fn mark_dependency_consumed(
        &self,
        parent_prompt_id: &str,
        kind: DependencyKind,
        dep_id: &str,
    ) -> Result<Consumption, DependencyError> {
        if ![parent_prompt_id, dep_id].into_iter().all(valid_id) {
            return Err(DependencyError::InvalidId);
        }
        let mut db = self.dependency_db()?;
        let db = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let changed = db.execute(
            "UPDATE turn_dependencies SET status='consumed', updated_at=?
             WHERE parent_prompt_id=? AND dep_kind=? AND dep_id=? AND status='delivered'",
            params![Utc::now().to_rfc3339(), parent_prompt_id, kind.as_str(), dep_id],
        )?;
        if changed == 1 {
            db.commit()?;
            return Ok(Consumption::Consumed);
        }
        let stored: Option<String> = db
            .query_row(
                "SELECT status FROM turn_dependencies WHERE parent_prompt_id=? AND dep_kind=? AND dep_id=?",
                params![parent_prompt_id, kind.as_str(), dep_id],
                |row| row.get(0),
            )
            .optional()?;
        match stored.map(|s| parse_status(&s)).transpose()? {
            None => Err(DependencyError::NotFound),
            Some(DependencyStatus::Consumed) => Ok(Consumption::AlreadyConsumed),
            Some(DependencyStatus::Pending) => Err(DependencyError::NotDelivered),
            Some(closed) => Err(DependencyError::Closed(closed)),
        }
    }

    /// Cancel a parent turn's open dependencies and runtime requests.
    /// Returns (dependencies closed, runtime requests closed). Live callers go
    /// through `Running::update`, which runs the same two steps.
    #[cfg(test)]
    pub(crate) fn cancel_parent(&self, parent_prompt_id: &str) -> Result<(usize, usize), DependencyError> {
        if !valid_id(parent_prompt_id) {
            return Err(DependencyError::InvalidId);
        }
        let closed = {
            let mut db = self.dependency_db()?;
            let db = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let closed = cancel_for_parent(&db, parent_prompt_id)?;
            db.commit()?;
            closed
        };
        Ok((closed, cancel_runtime_requests(&self.1, parent_prompt_id)))
    }

    /// Persist reconciliation for every pending row, with the delegate store's view
    /// when a probe is set. Returns rows marked `lost`. A row delivered between the
    /// probe and the write stays delivered: the write only moves `pending` rows.
    pub(crate) fn reconcile_dependencies(&self) -> Result<usize, DependencyError> {
        let runs = self.child_runs("1=1", &[])?;
        let mut db = self.dependency_db()?;
        let db = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let changed = reconcile(&db, "1=1", &[], Utc::now(), &runs)?;
        db.commit()?;
        Ok(changed)
    }

    /// A parent thread's later prompt used these child results. Consumes every
    /// delivered row of that thread for each child, once. Returns rows consumed.
    pub(crate) fn consume_children(&self, parent_thread_id: &str, children: &[String]) -> Result<usize, DependencyError> {
        if !valid_id(parent_thread_id) {
            return Err(DependencyError::InvalidId);
        }
        let mut consumed = 0;
        for child in children.iter().filter(|id| valid_id(id)) {
            let prompts: Vec<String> = {
                let db = self.dependency_db()?;
                let mut stmt = db.prepare(
                    "SELECT parent_prompt_id FROM turn_dependencies
                     WHERE parent_thread_id=? AND dep_kind='child_delegate' AND dep_id=? AND status='delivered'",
                )?;
                stmt.query_map(params![parent_thread_id, child], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?
            };
            for prompt in prompts {
                match self.mark_dependency_consumed(&prompt, DependencyKind::ChildDelegate, child) {
                    Ok(Consumption::Consumed) => consumed += 1,
                    Ok(Consumption::AlreadyConsumed) | Err(DependencyError::Closed(_)) => {}
                    Err(err) => return Err(err),
                }
            }
        }
        Ok(consumed)
    }

    /// Read-only settlement of a thread, or of one of its turns. Fails closed:
    /// an unreadable runtime request store is an error, not "settled".
    pub(crate) fn settlement(
        &self,
        thread_id: &str,
        prompt_id: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<Settlement, DependencyError> {
        const FILTER: &str = "d.parent_thread_id=?1 AND (?2 IS NULL OR d.parent_prompt_id=?2)";
        // Probe first, then read: a child delivered meanwhile reads `delivered`, never `lost`.
        let runs = self.child_runs(FILTER, &[&thread_id, &prompt_id])?;
        let mut rows = {
            let db = self.dependency_db()?;
            read_rows(&db, FILTER, &[&thread_id, &prompt_id], now, &runs)?
        };
        let filter = RuntimeFilter {
            thread_id: Some(thread_id.to_owned()),
            prompt_id: prompt_id.map(str::to_owned),
            ..RuntimeFilter::default()
        };
        let now_ms = now.timestamp_millis();
        let waiting: Vec<String> = ApprovalInboxStore::new(&self.1)
            .list_runtime_requests(&filter, now_ms)
            .map_err(|_| DependencyError::Unavailable)?
            .into_iter()
            .map(|r| r.id)
            .collect();
        let open = |kind: Option<DependencyKind>| {
            rows.iter()
                .any(|d| d.status.blocks() && kind.is_none_or(|k| d.dep_kind == k))
        };
        let state = if !waiting.is_empty() || open(Some(DependencyKind::RuntimeRequest)) {
            SettlementState::WaitingForInput
        } else if open(None) {
            SettlementState::WaitingForDependencies
        } else {
            SettlementState::Settled
        };
        let truncated = rows.len() > MAX_SETTLEMENT_ROWS;
        rows.truncate(MAX_SETTLEMENT_ROWS);
        Ok(Settlement {
            state,
            dependencies: rows,
            waiting_runtime_requests: waiting,
            truncated,
        })
    }
}

impl Running {
    /// Register a child delegate of this turn. Call before launching the child.
    pub(in crate::web_host_routes) fn register_child(
        &self,
        parent_thread_id: &str,
        child_id: &str,
    ) -> Result<DependencyStatus, DependencyError> {
        self.journal
            .register_dependency(parent_thread_id, &self.id, DependencyKind::ChildDelegate, child_id)
    }
}

/// Child delegate run ids in delegate completion wakes, single or batch.
pub(crate) fn completed_children<'a>(events: impl IntoIterator<Item = &'a InboxEvent>) -> Vec<String> {
    let run_id = |v: &Value| v.get("run_id").or_else(|| v.get("delegate_id"))
        .and_then(Value::as_str).map(str::to_owned);
    let mut ids = Vec::new();
    for event in events {
        match event.kind.as_str() {
            KIND_DELEGATE_COMPLETION => ids.extend(run_id(&event.payload)),
            KIND_DELEGATE_COMPLETION_BATCH => ids.extend(
                event.payload.get("completed").and_then(Value::as_array).into_iter().flatten()
                    .filter_map(run_id),
            ),
            _ => {}
        }
    }
    ids
}

/// Records a child's delivery when its completion reaches the parent's wake inbox.
/// Completion delivery calls it after the inbox write returns, so the inbox lock is
/// released, and before the run is acknowledged. A failed write leaves the row
/// pending; the parent's next prompt records it again. A replacement is registered
/// first, so a parent never settles between a `continued` child and its successor.
pub(crate) fn child_delivery_recorder(journal: Arc<Journal>) -> DeliveryHook {
    let unlinked = Mutex::new(std::collections::HashSet::new());
    Arc::new(move |event| match event {
        ChildEvent::HandedOver { pred, next } => {
            let linked = journal.transfer_child(pred, next);
            if let Err(err) = &linked {
                eprintln!("[web-host] child handover not journaled for {pred}: {err:?}");
            }
            if let Ok(mut unlinked) = unlinked.lock() {
                match linked {
                    Ok(_) => unlinked.remove(pred),
                    Err(_) => unlinked.insert(pred.to_owned()),
                };
            }
        }
        ChildEvent::Delivered(run_id) => {
            // Without its successor's row, the pending row is what keeps the parent waiting.
            if unlinked.lock().is_ok_and(|unlinked| unlinked.contains(run_id)) {
                return;
            }
            if let Err(err) = journal.record_delivery(DependencyKind::ChildDelegate, run_id) {
                eprintln!("[web-host] child delivery not journaled for {run_id}: {err:?}");
            }
        }
    })
}

/// The parent prompt picked up these wakes: record each child's delivery again.
/// Idempotent backup for `child_delivery_recorder`. Best effort: a failed write
/// leaves the row pending, never consumed.
pub(crate) fn record_child_deliveries(journal: &Journal, children: &[String]) {
    for child in children {
        let _ = journal.record_delivery(DependencyKind::ChildDelegate, child);
    }
}

fn parse_query(query: Option<&str>) -> Result<(&str, Option<&str>), &'static str> {
    let (mut thread, mut prompt) = (None, None);
    for pair in query.unwrap_or_default().split('&').filter(|p| !p.is_empty()) {
        let (key, value) = pair.split_once('=').ok_or("invalid_query")?;
        let slot = match key {
            "thread_id" => &mut thread,
            "prompt_id" => &mut prompt,
            _ => return Err("unknown_query_parameter"),
        };
        if !valid_id(value) {
            return Err(if key == "thread_id" { "invalid_thread_id" } else { "invalid_prompt_id" });
        }
        if slot.replace(value).is_some() {
            return Err("duplicate_query_parameter");
        }
    }
    Ok((thread.ok_or("missing_thread_id")?, prompt))
}

/// Handle `GET` or `HEAD` `/v1/turns/settlement?thread_id=<id>[&prompt_id=<id>]`.
pub(crate) fn respond_turn_settlement(query: Option<&str>, config: Option<&WebHostConfig>) -> Response {
    let (thread, prompt) = match parse_query(query) {
        Ok(parsed) => parsed,
        Err(code) => return error(400, code),
    };
    let Some(journal) = config.and_then(|config| config.journal.as_ref()) else {
        return error(503, "journal_unavailable");
    };
    match journal.settlement(thread, prompt, Utc::now()) {
        Ok(settlement) => json_response(
            200,
            &json!({
                "ok": true, "schema_version": SCHEMA_VERSION,
                "thread_id": thread, "prompt_id": prompt,
                "state": settlement.state, "can_settle": settlement.can_settle(),
                "dependencies": settlement.dependencies,
                "waiting_runtime_requests": settlement.waiting_runtime_requests,
                "truncated": settlement.truncated,
            }),
        ),
        Err(err) => err.response(),
    }
}

#[cfg(test)]
pub(super) fn status_of(journal: &Journal, parent_prompt_id: &str, kind: DependencyKind, dep_id: &str) -> Option<String> {
    journal.0.lock().unwrap().query_row(
        "SELECT status FROM turn_dependencies WHERE parent_prompt_id=? AND dep_kind=? AND dep_id=?",
        params![parent_prompt_id, kind.as_str(), dep_id],
        |row| row.get(0),
    ).optional().unwrap()
}

#[cfg(test)]
pub(super) fn backdate(journal: &Journal, dep_id: &str, seconds: i64) {
    let at = (Utc::now() - chrono::Duration::seconds(seconds)).to_rfc3339();
    journal.0.lock().unwrap().execute(
        "UPDATE turn_dependencies SET created_at=?1, updated_at=?1 WHERE dep_id=?2",
        params![at, dep_id],
    ).unwrap();
}
