//! Ledger persistence, locking and row mutations.

mod evidence;

use self::evidence::requires_evidence_gate;
use super::validation::{
    clean_and_redact_text, format_utc_iso, validate_pr, validate_row, validate_timestamp,
};
use super::{
    CloseDispatchRequest, DISPATCH_LEDGER_FILE_NAME, DISPATCH_LEDGER_LOCK_SUFFIX,
    DISPATCH_LEDGER_SCHEMA, DispatchLedgerDocument, DispatchLedgerError, DispatchRow,
    DispatchState, DodProfile, KEEP_CLOSED_DEFAULT, MAX_ACTIVE_ROWS, MAX_CLOSED_ROWS,
    MAX_DISPATCH_LEDGER_FILE_BYTES, MAX_JSON_DEPTH, MAX_NEXT_CHECK_CHARS, MAX_TASK_CHARS,
    UpsertDispatchRequest, default_dod_profiles, normalize_head_sha, resolve_dod_profiles,
    validate_dispatch_id, validate_dispatch_profile_ref, validate_owner, validate_repo,
    validate_thread_id,
};
use crate::storage::{
    atomic, ensure_dir_no_reparse, lock, read, regular_exists_no_follow, verify_dir_no_reparse,
};
use chrono::{DateTime, Utc};
use fw_core::json::{Limits, parse_strict};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

/// Number of non-blocking OS lock retries before reporting store busy.
const LOCK_RETRY_ATTEMPTS: usize = 20;
/// Sleep interval between OS lock retries, in milliseconds.
const LOCK_RETRY_DELAY_MS: u64 = 10;
/// Maximum `config.json` size read from `skill_dir` (1 MiB).
const MAX_CONFIG_FILE_BYTES: usize = 1024 * 1024;

/// Durable, thread-safe, no-reparse store for `dispatch-ledger.json`.
#[derive(Clone, Debug)]
pub struct DispatchLedgerStore {
    path: PathBuf,
    skill_dir: Option<PathBuf>,
    guard: Arc<Mutex<()>>,
}

impl DispatchLedgerStore {
    /// Create a store rooted at `<state_dir>/dispatch-ledger.json`.
    #[must_use]
    pub fn new(state_dir: &Path) -> Self {
        Self {
            path: state_dir.join(DISPATCH_LEDGER_FILE_NAME),
            skill_dir: None,
            guard: Arc::new(Mutex::new(())),
        }
    }

    /// Create a store backed by an explicit ledger file path.
    #[must_use]
    pub fn from_path(path: PathBuf) -> Self {
        Self {
            path,
            skill_dir: None,
            guard: Arc::new(Mutex::new(())),
        }
    }

    /// Attach the Fleet Watch skill directory containing `config.json`.
    #[must_use]
    pub fn with_skill_dir(mut self, skill_dir: PathBuf) -> Self {
        self.skill_dir = Some(skill_dir);
        self
    }

    /// Backing JSON file path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Configured Fleet Watch skill directory, if any.
    #[must_use]
    pub fn skill_dir(&self) -> Option<&Path> {
        self.skill_dir.as_deref()
    }

    fn read_skill_config(
        &self,
        override_skill_dir: Option<&Path>,
    ) -> Result<Option<Value>, DispatchLedgerError> {
        let Some(dir) = override_skill_dir.or(self.skill_dir.as_deref()) else {
            return Ok(None);
        };
        if dir.as_os_str().is_empty() {
            return Ok(None);
        }
        verify_dir_no_reparse(dir).map_err(|_| DispatchLedgerError::StoreUnavailable)?;
        let config_path = dir.join("config.json");
        let exists = regular_exists_no_follow(&config_path)
            .map_err(|_| DispatchLedgerError::StoreUnavailable)?;
        if !exists {
            return Ok(None);
        }
        let raw = read(&config_path, MAX_CONFIG_FILE_BYTES)
            .map_err(|_| DispatchLedgerError::StoreUnavailable)?;
        let value = parse_strict(
            strip_utf8_bom(&raw),
            Limits {
                max_bytes: MAX_CONFIG_FILE_BYTES,
                max_depth: MAX_JSON_DEPTH,
            },
        )
        .map_err(|_| DispatchLedgerError::InvalidInput("invalid_dod_config"))?;
        Ok(Some(value))
    }

    /// Load resolved DoD profiles from `<skill_dir>/config.json`, falling back to defaults when absent.
    pub fn load_dod_profiles(
        &self,
        override_skill_dir: Option<&Path>,
    ) -> Result<BTreeMap<String, DodProfile>, DispatchLedgerError> {
        match self.read_skill_config(override_skill_dir)? {
            Some(config) => resolve_dod_profiles(&config),
            None => Ok(default_dod_profiles()),
        }
    }

    fn evidence_gated_close_active(
        &self,
        doc: &mut DispatchLedgerDocument,
        mark_if_configured: bool,
    ) -> Result<bool, DispatchLedgerError> {
        if let Some(config) = self.read_skill_config(None)? {
            let Some(obj) = config.as_object() else {
                return Err(DispatchLedgerError::InvalidInput("invalid_dod_config"));
            };
            if let Some(raw_flag) = obj.get("evidence_gated_close") {
                let Some(enabled) = raw_flag.as_bool() else {
                    return Err(DispatchLedgerError::InvalidInput(
                        "invalid_evidence_gated_close",
                    ));
                };
                if enabled {
                    if mark_if_configured {
                        doc.evidence_gated_close = true;
                    }
                    return Ok(true);
                }
            }
        }
        Ok(doc.evidence_gated_close)
    }

    fn lock_path(&self) -> PathBuf {
        let mut os = self.path.as_os_str().to_os_string();
        os.push(DISPATCH_LEDGER_LOCK_SUFFIX);
        PathBuf::from(os)
    }

    fn acquire_os_lock(&self) -> Result<crate::storage::FileLock, DispatchLedgerError> {
        let lock_path = self.lock_path();
        if let Some(parent) = lock_path.parent()
            && !parent.as_os_str().is_empty()
        {
            ensure_dir_no_reparse(parent).map_err(|_| DispatchLedgerError::StoreUnavailable)?;
        }
        for attempt in 0..LOCK_RETRY_ATTEMPTS {
            match lock(&lock_path) {
                Ok(Some(file)) => return Ok(file),
                Ok(None) => {
                    if attempt + 1 == LOCK_RETRY_ATTEMPTS {
                        return Err(DispatchLedgerError::StoreUnavailable);
                    }
                    thread::sleep(Duration::from_millis(LOCK_RETRY_DELAY_MS));
                }
                Err(_) => return Err(DispatchLedgerError::StoreUnavailable),
            }
        }
        Err(DispatchLedgerError::StoreUnavailable)
    }

    fn load_unlocked(&self) -> Result<DispatchLedgerDocument, DispatchLedgerError> {
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            verify_dir_no_reparse(parent).map_err(|_| DispatchLedgerError::StoreUnavailable)?;
        }
        let exists = regular_exists_no_follow(&self.path)
            .map_err(|_| DispatchLedgerError::StoreUnavailable)?;
        if !exists {
            return Ok(DispatchLedgerDocument::default());
        }
        let raw = read(&self.path, MAX_DISPATCH_LEDGER_FILE_BYTES)
            .map_err(|_| DispatchLedgerError::StoreUnavailable)?;
        let value = parse_strict(
            &raw,
            Limits {
                max_bytes: MAX_DISPATCH_LEDGER_FILE_BYTES,
                max_depth: MAX_JSON_DEPTH,
            },
        )
        .map_err(|_| DispatchLedgerError::StoreUnavailable)?;
        let doc: DispatchLedgerDocument =
            serde_json::from_value(value).map_err(|_| DispatchLedgerError::StoreUnavailable)?;
        if doc.schema != DISPATCH_LEDGER_SCHEMA {
            return Err(DispatchLedgerError::StoreUnavailable);
        }
        if let Some(ref ts) = doc.updated_at
            && !validate_timestamp(ts)
        {
            return Err(DispatchLedgerError::StoreUnavailable);
        }
        let mut clean_rows = BTreeMap::new();
        for (k, row) in &doc.rows {
            let checked =
                validate_row(k, row).map_err(|_| DispatchLedgerError::StoreUnavailable)?;
            clean_rows.insert(k.clone(), checked);
        }
        Ok(DispatchLedgerDocument {
            schema: DISPATCH_LEDGER_SCHEMA,
            updated_at: doc.updated_at,
            rows: clean_rows,
            evidence_gated_close: doc.evidence_gated_close,
        })
    }

    fn save_unlocked(
        &self,
        doc: &mut DispatchLedgerDocument,
        stamp: &str,
    ) -> Result<(), DispatchLedgerError> {
        bound_closed_rows(doc);
        doc.schema = DISPATCH_LEDGER_SCHEMA;
        doc.updated_at = Some(stamp.to_owned());
        let mut bytes =
            serde_json::to_vec_pretty(doc).map_err(|_| DispatchLedgerError::StoreUnavailable)?;
        bytes.push(b'\n');
        if bytes.len() > MAX_DISPATCH_LEDGER_FILE_BYTES {
            return Err(DispatchLedgerError::InvalidInput("ledger_too_large"));
        }
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            ensure_dir_no_reparse(parent).map_err(|_| DispatchLedgerError::StoreUnavailable)?;
        }
        let _ = regular_exists_no_follow(&self.path)
            .map_err(|_| DispatchLedgerError::StoreUnavailable)?;
        atomic(&self.path, &bytes, None).map_err(|_| DispatchLedgerError::StoreUnavailable)
    }

    /// Read and validate the current ledger document.
    pub fn load(&self) -> Result<DispatchLedgerDocument, DispatchLedgerError> {
        let _guard = self
            .guard
            .lock()
            .map_err(|_| DispatchLedgerError::StoreUnavailable)?;
        self.load_unlocked()
    }

    /// Create or update a single dispatch row atomically.
    pub fn upsert(
        &self,
        req: UpsertDispatchRequest,
        now: DateTime<Utc>,
    ) -> Result<DispatchRow, DispatchLedgerError> {
        if !validate_dispatch_id(&req.id) {
            return Err(DispatchLedgerError::InvalidInput("invalid_id"));
        }
        if let Some(ref owner) = req.owner
            && !validate_owner(owner)
        {
            return Err(DispatchLedgerError::InvalidInput("invalid_owner"));
        }
        let cleaned_task = match req.task.as_deref() {
            Some(t) => Some(
                clean_and_redact_text(t, MAX_TASK_CHARS, false, "invalid_task")?
                    .ok_or(DispatchLedgerError::InvalidInput("invalid_task"))?,
            ),
            None => None,
        };
        let cleaned_next_check = match req.next_check {
            None => None,
            Some(None) => Some(None),
            Some(Some(ref s)) => Some(clean_and_redact_text(
                s,
                MAX_NEXT_CHECK_CHARS,
                true,
                "invalid_next_check",
            )?),
        };
        let cleaned_repo = match req.repo {
            None => None,
            Some(None) => Some(None),
            Some(Some(ref s)) if s.is_empty() => Some(None),
            Some(Some(ref s)) if validate_repo(s) => Some(Some(s.clone())),
            Some(Some(_)) => return Err(DispatchLedgerError::InvalidInput("invalid_repo")),
        };
        let cleaned_pr = match req.pr {
            None => None,
            Some(None) => Some(None),
            Some(Some(n)) if validate_pr(n) => Some(Some(n)),
            Some(Some(_)) => return Err(DispatchLedgerError::InvalidInput("invalid_pr")),
        };
        let cleaned_sha = match req.head_sha {
            None => None,
            Some(None) => Some(None),
            Some(Some(ref s)) if s.is_empty() => Some(None),
            Some(Some(ref s)) => Some(Some(
                normalize_head_sha(s)
                    .ok_or(DispatchLedgerError::InvalidInput("invalid_head_sha"))?,
            )),
        };
        let cleaned_thread = match req.thread_id {
            None => None,
            Some(None) => Some(None),
            Some(Some(ref s)) if s.is_empty() => Some(None),
            Some(Some(ref s)) if validate_thread_id(s) => Some(Some(s.trim().to_owned())),
            Some(Some(_)) => return Err(DispatchLedgerError::InvalidInput("invalid_thread_id")),
        };
        let cleaned_profile = match req.dod_profile {
            None => None,
            Some(None) => Some(None),
            Some(Some(ref s)) if s.is_empty() => Some(None),
            Some(Some(ref s)) if validate_dispatch_profile_ref(s) => Some(Some(s.clone())),
            Some(Some(_)) => return Err(DispatchLedgerError::InvalidInput("invalid_dod_profile")),
        };

        let _guard = self
            .guard
            .lock()
            .map_err(|_| DispatchLedgerError::StoreUnavailable)?;
        let _os_lock = self.acquire_os_lock()?;
        let mut doc = self.load_unlocked()?;
        let stamp = format_utc_iso(now);

        let old = doc.rows.get(&req.id).cloned();
        let mut row = match old.as_ref() {
            Some(existing) => existing.clone(),
            None => {
                let owner = req
                    .owner
                    .clone()
                    .ok_or(DispatchLedgerError::InvalidInput("missing_owner"))?;
                let task = cleaned_task
                    .clone()
                    .ok_or(DispatchLedgerError::InvalidInput("missing_task"))?;
                DispatchRow {
                    id: req.id.clone(),
                    owner,
                    task,
                    repo: None,
                    pr: None,
                    head_sha: None,
                    state: DispatchState::InFlight,
                    next_check: None,
                    thread_id: None,
                    dod_profile: None,
                    created_at: stamp.clone(),
                    updated_at: stamp.clone(),
                }
            }
        };

        if let Some(owner) = req.owner {
            row.owner = owner;
        }
        if let Some(task) = cleaned_task {
            row.task = task;
        }
        if let Some(state) = req.state {
            row.state = state;
        }
        if let Some(next_check) = cleaned_next_check {
            row.next_check = next_check;
        }
        if let Some(repo) = cleaned_repo {
            row.repo = repo;
        }
        if let Some(pr) = cleaned_pr {
            row.pr = pr;
        }
        if let Some(head_sha) = cleaned_sha {
            row.head_sha = head_sha;
        }
        if let Some(thread_id) = cleaned_thread {
            row.thread_id = thread_id;
        }
        if let Some(dod_profile) = cleaned_profile {
            row.dod_profile = dod_profile;
        }

        let was_gated = old
            .as_ref()
            .is_some_and(|o| requires_evidence_gate(o.dod_profile.as_deref(), o.pr));
        let needs_gate = requires_evidence_gate(row.dod_profile.as_deref(), row.pr);
        if was_gated || needs_gate {
            let gated = self.evidence_gated_close_active(&mut doc, true)?;
            if gated {
                if was_gated && !needs_gate {
                    return Err(DispatchLedgerError::InvalidInput(
                        "cannot_drop_pr_evidence_requirement",
                    ));
                }
                let was_done = old.as_ref().is_some_and(|o| o.state == DispatchState::Done);
                let identity_changed = old.as_ref().is_none_or(|o| {
                    o.repo != row.repo
                        || o.pr != row.pr
                        || o.head_sha != row.head_sha
                        || o.dod_profile != row.dod_profile
                });
                let closing = row.state == DispatchState::Done
                    && needs_gate
                    && !(was_done && !identity_changed);
                if closing {
                    if was_done {
                        return Err(DispatchLedgerError::InvalidInput(
                            "cannot_change_done_evidence_identity",
                        ));
                    }
                    return Err(DispatchLedgerError::InvalidInput(
                        "evidence_gated_close_requires_gate_entry",
                    ));
                }
            }
        }
        row.updated_at = stamp.clone();

        let was_active = doc
            .rows
            .get(&req.id)
            .is_some_and(|existing| existing.state.is_active());
        if row.state.is_active() && !was_active {
            let active_count = doc.rows.values().filter(|r| r.state.is_active()).count();
            if active_count >= MAX_ACTIVE_ROWS {
                return Err(DispatchLedgerError::ActiveLimitReached);
            }
        }

        doc.rows.insert(req.id, row.clone());
        self.save_unlocked(&mut doc, &stamp)?;
        Ok(row)
    }

    /// Close an existing dispatch row as `done` or `cancelled`.
    pub fn close(
        &self,
        req: CloseDispatchRequest,
        now: DateTime<Utc>,
    ) -> Result<DispatchRow, DispatchLedgerError> {
        if !validate_dispatch_id(&req.id) {
            return Err(DispatchLedgerError::InvalidInput("invalid_id"));
        }
        let cleaned_next_check = match req.next_check {
            None => None,
            Some(None) => Some(None),
            Some(Some(ref s)) => Some(clean_and_redact_text(
                s,
                MAX_NEXT_CHECK_CHARS,
                true,
                "invalid_next_check",
            )?),
        };

        let _guard = self
            .guard
            .lock()
            .map_err(|_| DispatchLedgerError::StoreUnavailable)?;
        let _os_lock = self.acquire_os_lock()?;
        let mut doc = self.load_unlocked()?;
        let stamp = format_utc_iso(now);

        let Some(existing_row) = doc.rows.get(&req.id).cloned() else {
            return Err(DispatchLedgerError::NotFound);
        };
        if !req.cancelled
            && requires_evidence_gate(existing_row.dod_profile.as_deref(), existing_row.pr)
            && self.evidence_gated_close_active(&mut doc, true)?
        {
            self.verify_gate_close_evidence(&existing_row, req.gate_entry)?;
        }
        let Some(row) = doc.rows.get_mut(&req.id) else {
            return Err(DispatchLedgerError::NotFound);
        };
        row.state = if req.cancelled {
            DispatchState::Cancelled
        } else {
            DispatchState::Done
        };
        if let Some(next_check) = cleaned_next_check {
            row.next_check = next_check;
        }
        row.updated_at = stamp.clone();
        let updated = row.clone();
        self.save_unlocked(&mut doc, &stamp)?;
        Ok(updated)
    }

    /// Prune closed rows, keeping at most `keep_closed` newest closed rows.
    pub fn prune(
        &self,
        keep_closed: Option<usize>,
        now: DateTime<Utc>,
    ) -> Result<usize, DispatchLedgerError> {
        let keep = keep_closed.unwrap_or(KEEP_CLOSED_DEFAULT);
        if keep > MAX_CLOSED_ROWS {
            return Err(DispatchLedgerError::InvalidInput("invalid_keep_closed"));
        }

        let _guard = self
            .guard
            .lock()
            .map_err(|_| DispatchLedgerError::StoreUnavailable)?;
        let _os_lock = self.acquire_os_lock()?;
        let mut doc = self.load_unlocked()?;
        let stamp = format_utc_iso(now);

        let removed = prune_closed_in_place(&mut doc, keep);
        self.save_unlocked(&mut doc, &stamp)?;
        Ok(removed)
    }
}

fn strip_utf8_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes)
}

fn bound_closed_rows(doc: &mut DispatchLedgerDocument) {
    let _ = prune_closed_in_place(doc, MAX_CLOSED_ROWS);
}

fn prune_closed_in_place(doc: &mut DispatchLedgerDocument, keep: usize) -> usize {
    let mut closed: Vec<(String, String)> = doc
        .rows
        .values()
        .filter(|r| r.state.is_closed())
        .map(|r| (r.updated_at.clone(), r.id.clone()))
        .collect();
    if closed.len() <= keep {
        return 0;
    }
    closed.sort_by(|a, b| b.cmp(a));
    let mut removed = 0;
    for (_, id) in closed.into_iter().skip(keep) {
        if doc.rows.remove(&id).is_some() {
            removed += 1;
        }
    }
    removed
}
