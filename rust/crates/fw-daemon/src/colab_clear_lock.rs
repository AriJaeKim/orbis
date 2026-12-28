//! `POST /v1/colab/clear-lock`: clears a stale Colab admission/teardown lock and `last_error`.
//!
//! A crashed runner can leave the shared admission lock (`admission.lock`, JSON with the
//! owner's `pid`) or the teardown marker (`<fw_dir>/.colab-run-unverified`) behind, blocking
//! every later start. Clearing is refused (409) unless an existing lock has a verifiably
//! dead owner and no start/stop runner is in flight.

#![forbid(unsafe_code)]

use crate::colab_keepwarm::COLAB_BALANCE_FILE_NAME;
use crate::colab_routes::{
    ColabController, ColabError, GpuTier, MAX_COLAB_BODY_BYTES, colab_no_controller,
    map_colab_error, reject_query, status_json_response,
};
use crate::colab_routes::{read_strict_json_object, warm_dirs};
use crate::storage::{self, is_reparse_or_symlink};
use fw_core::json::{Limits, parse_strict};
use fw_http_proto::{Head, Response, error, error_with_allow};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

/// Teardown marker left by a runner whose cleanup was never verified.
const TEARDOWN_MARKER: &str = ".colab-run-unverified";
/// Largest admission lock file we will read (it only holds a small JSON record).
const MAX_ADMISSION_LOCK_BYTES: usize = 64 * 1024;

/// Request payload for `POST /v1/colab/clear-lock` (the body must still be a JSON object, e.g. `{}`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ColabClearLockRequest {
    /// Validated GPU tier the caller is clearing for; the lock itself is machine-wide.
    #[serde(default)]
    pub tier: Option<GpuTier>,
}

/// Default shared admission lock: `%LOCALAPPDATA%\Colab-Qwen-Pilot\admission.lock` on Windows.
pub(crate) fn default_admission_lock_path() -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    let base = std::env::var_os("LOCALAPPDATA").filter(|p| Path::new(p).is_absolute())?;
    Some(
        PathBuf::from(base)
            .join("Colab-Qwen-Pilot")
            .join("admission.lock"),
    )
}

/// `Ok(true)` for a regular file, `Ok(false)` when absent; links and other kinds are refused.
fn regular_file_present(path: &Path) -> Result<bool, ColabError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && !is_reparse_or_symlink(&meta) => Ok(true),
        Ok(_) => Err(ColabError::Unavailable(
            "colab lock path is not a regular file".into(),
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(ColabError::Unavailable("colab lock path unreadable".into())),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum AdmissionHolder {
    Absent,
    VerifiedDead(u32),
    LiveOrUnverifiable,
}

fn admission_holder_pid(path: &Path, is_alive: &dyn Fn(u32) -> bool) -> AdmissionHolder {
    match regular_file_present(path) {
        Ok(false) => return AdmissionHolder::Absent,
        Err(_) => return AdmissionHolder::LiveOrUnverifiable,
        Ok(true) => {}
    }
    let limits = Limits {
        max_bytes: MAX_ADMISSION_LOCK_BYTES,
        ..Limits::default()
    };
    let pid = storage::read(path, MAX_ADMISSION_LOCK_BYTES)
        .ok()
        .and_then(|bytes| parse_strict(&bytes, limits).ok())
        .and_then(|value| value.get("pid")?.as_u64())
        .and_then(|pid| u32::try_from(pid).ok());
    // A negative liveness probe can mean access denied. Require positive exit evidence.
    if let Some(pid) = pid
        && pid > 1
        && !is_alive(pid)
        // Unix cannot have a live process outside positive pid_t range.
        && ((cfg!(unix) && pid > i32::MAX as u32) || fw_core::storage::process_dead(pid))
    {
        return AdmissionHolder::VerifiedDead(pid);
    }
    AdmissionHolder::LiveOrUnverifiable
}

/// Fail closed unless every ancestor of `path` is a real directory (no symlink, junction or other
/// reparse point) and the canonicalized parent still contains the canonicalized file.
fn verify_lock_parent_untouched(path: &Path) -> Result<(), ColabError> {
    let unsafe_path = || ColabError::Unavailable("colab lock directory is redirected".into());
    let parent = path.parent().ok_or_else(unsafe_path)?;
    crate::storage::verify_dir_no_reparse(parent).map_err(|_| unsafe_path())?;
    let canon_parent = fs::canonicalize(parent).map_err(|_| unsafe_path())?;
    let canon_file = fs::canonicalize(path).map_err(|_| unsafe_path())?;
    if canon_file.parent() == Some(canon_parent.as_path()) && canon_file != canon_parent {
        Ok(())
    } else {
        Err(unsafe_path())
    }
}

fn remove_lock_file(path: &Path) -> Result<(), ColabError> {
    verify_lock_parent_untouched(path)?;
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(ColabError::Conflict(
            "colab lock is still held; stop the Colab runner before clearing it".into(),
        )),
    }
}

fn warm_state_error(_: io::Error) -> ColabError {
    ColabError::Unavailable("unsafe or unreadable Colab warm state".into())
}

fn lock_service(dir: &Path) -> Result<storage::FileLock, ColabError> {
    // The Python server holds byte zero on Windows and flock on Unix throughout serve().
    storage::lock(&dir.join("service.lock"))
        .map_err(warm_state_error)?
        .ok_or_else(|| ColabError::Conflict("a Colab warm server is still running".into()))
}

fn write_state(path: &Path, doc: &serde_json::Map<String, Value>) -> Result<(), ColabError> {
    if path
        .file_name()
        .is_some_and(|n| n == COLAB_BALANCE_FILE_NAME)
        && !regular_file_present(path)?
    {
        storage::verify_parent_no_reparse(path).map_err(warm_state_error)?;
    } else {
        verify_lock_parent_untouched(path)?;
        storage::verify_file_no_reparse(path).map_err(warm_state_error)?;
    }
    let bytes = serde_json::to_vec(doc)
        .map_err(|_| ColabError::Unavailable("cannot serialize Colab warm state".into()))?;
    storage::atomic(path, &bytes, None).map_err(warm_state_error)
}

/// The warm runner's daily CU scan accepts only stopped/stopping receipts across all tiers.
/// Keep the operator-visible cleared receipt until a new start, then consume it under lock.
pub(crate) fn prepare_cleared_receipts(fw_dir: &Path) -> Result<(), ColabError> {
    for dir in warm_dirs(fw_dir) {
        let path = dir.join("last-result.json");
        let cleared = || -> Result<_, ColabError> {
            Ok(read_strict_json_object(&path)
                .map_err(warm_state_error)?
                .filter(|(doc, _)| doc.get("status").and_then(Value::as_str) == Some("cleared")))
        };
        if cleared()?.is_some() {
            let _guard = lock_service(&dir)?;
            if let Some((mut doc, _)) = cleared()? {
                doc.insert("status".into(), Value::from("stopped"));
                write_state(&path, &doc)?;
            }
        }
    }
    Ok(())
}

type StateUpdate = (PathBuf, serde_json::Map<String, Value>);

fn pool_charge(
    fw_dir: &Path,
    lock: &Path,
    balance: f64,
    updates: &mut Vec<StateUpdate>,
) -> Option<(String, f64)> {
    let (record, _) = read_strict_json_object(lock).ok()??;
    let token = record
        .get("token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    let path = fw_dir.join("colab-pool/meter.json");
    let (mut baseline, _) = read_strict_json_object(&path).ok()??;
    let mut start = baseline.get("balance").and_then(Value::as_f64)?;
    if baseline.get("lock").and_then(Value::as_str) != Some(token)
        || !start.is_finite()
        || !(0.0..=start).contains(&balance)
    {
        return None;
    }
    if let Some(pending) = baseline.remove("pending") {
        let name = pending["directory"].as_str()?;
        let lease = pending["lease_id"].as_str().filter(|id| !id.is_empty())?;
        let dir = warm_dirs(fw_dir).find(|d| d.file_name().is_some_and(|n| n == name))?;
        let (ledger, _) = read_strict_json_object(&dir.join("budget.json")).ok()??;
        let charge = pending["charge"].as_f64()?;
        let spent = ledger.get("spent")?.as_f64()?;
        let settled = pending["spent"].as_f64()?;
        // Subtracting provider balances can differ slightly from a rounded CU debit.
        const CU_EPSILON: f64 = 1e-6;
        if settled < 0.0
            || !(0.0..=settled + CU_EPSILON).contains(&charge)
            || spent < 0.0
            || charge > start - balance + CU_EPSILON
        {
            return None;
        }
        let active = ledger.get("active")?;
        if active.is_null() && spent == settled {
            start = (start - charge).max(balance);
        } else if active["lock"] != token
            || active["lease_id"] != lease
            || (spent + charge - settled).abs() > CU_EPSILON
        {
            return None;
        }
        // Resolve the journal before any active lease is cleared, including on retry.
        baseline.insert("balance".into(), Value::from(start));
        updates.push((path, baseline));
    }
    Some((token.to_owned(), start - balance))
}

fn balance_updates(
    fw_dir: &Path,
    state_dir: Option<&Path>,
    balance: f64,
) -> Result<Vec<StateUpdate>, ColabError> {
    // Match the pacing reader's configured state directory and skill fallback.
    // Avoid shadowing an existing fallback with a new, independently stale copy.
    let mut updates = Vec::new();
    let fallback = fw_dir.join(COLAB_BALANCE_FILE_NAME);
    let existing = read_strict_json_object(&fallback).map_err(warm_state_error)?;
    if let Some(dir) = state_dir.filter(|d| *d != fw_dir && !d.as_os_str().is_empty()) {
        let path = dir.join(COLAB_BALANCE_FILE_NAME);
        if let Some((doc, _)) = read_strict_json_object(&path).map_err(warm_state_error)? {
            updates.push((path, doc));
        } else if (existing.is_none() || dir.parent() != Some(fw_dir))
            && dir.try_exists().map_err(warm_state_error)?
        {
            updates.push((path, serde_json::Map::new()));
        }
    }
    if let Some((doc, _)) = existing {
        updates.push((fallback, doc));
    } else if updates.is_empty() {
        updates.push((fallback, serde_json::Map::new()));
    }
    for (_, doc) in &mut updates {
        doc.insert("balance_cu".into(), Value::from(balance));
        if doc.contains_key("verified_provider_balance_cu") {
            doc.insert("verified_provider_balance_cu".into(), Value::from(balance));
        }
    }
    Ok(updates)
}

fn reconcile_ledger(
    doc: &mut serde_json::Map<String, Value>,
    token: &str,
    today: chrono::NaiveDate,
    delta: f64,
) -> Option<()> {
    let active = &doc["active"];
    if active["lock"] != token
        || !active["committed_cu"]
            .as_f64()
            .is_some_and(|n| n.is_finite() && n > 0.0)
    {
        return None;
    }
    let amount = |k: &str| {
        doc.get(k)
            .and_then(Value::as_f64)
            .filter(|n| n.is_finite() && *n >= 0.0)
    };
    let spent = amount("spent")?;
    let daily = amount("daily_spent")?;
    let date = doc
        .get("daily_date")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<chrono::NaiveDate>().ok())?;
    if date > today || daily > spent || !(spent + delta).is_finite() {
        return None;
    }
    let daily = if date == today { daily } else { 0.0 };
    doc.insert("spent".into(), Value::from(spent + delta));
    doc.insert("daily_spent".into(), Value::from(daily + delta));
    doc.insert("daily_date".into(), Value::from(today.to_string()));
    doc.insert("active".into(), Value::Null);
    Some(())
}

/// Only clear state when admission is absent or its owner is verifiably dead.
pub(crate) fn clear_stale_locks(
    admission: Option<&Path>,
    fw_dir: &Path,
    state_dir: Option<&Path>,
    is_alive: &dyn Fn(u32) -> bool,
    idle_balance: &dyn Fn(&[String]) -> Option<f64>,
) -> Result<(), ColabError> {
    if let Some(path) = admission
        && regular_file_present(path)?
    {
        verify_lock_parent_untouched(path)?;
    }
    let holder = || match admission {
        Some(path) => admission_holder_pid(path, is_alive),
        // An explicit opt-out is distinct from a missing Windows profile.
        None if cfg!(windows) && default_admission_lock_path().is_none() => {
            AdmissionHolder::LiveOrUnverifiable
        }
        None => AdmissionHolder::Absent,
    };
    let initial = holder();
    let conflict =
        || ColabError::Conflict("Colab runner is live or its exit cannot be verified".into());
    if initial == AdmissionHolder::LiveOrUnverifiable {
        return Err(conflict());
    }
    let admission = admission.filter(|_| matches!(initial, AdmissionHolder::VerifiedDead(_)));
    let marker = fw_dir.join(TEARDOWN_MARKER);
    let marker = regular_file_present(&marker)?.then_some(marker);
    if let Some(path) = marker.as_deref() {
        verify_lock_parent_untouched(path)?;
    }

    // Preflight every controller profile before changing any ledger. Keep service locks
    // through the final admission release, including when another daemon owns the runner.
    let mut guards = Vec::new();
    let mut updates = Vec::new();
    let mut errors = Vec::new();
    let mut sessions = Vec::new();
    let mut managed = Vec::new();
    let mut receipts = Vec::new();
    for dir in warm_dirs(fw_dir) {
        storage::verify_dir_no_reparse(&dir).map_err(warm_state_error)?;
        if !dir.try_exists().map_err(warm_state_error)? {
            continue;
        }
        guards.push(lock_service(&dir)?);
        let budget = dir.join("budget.json");
        let result = dir.join("last-result.json");
        let error = dir.join("last-error.txt");
        let mut managed_lease = false;
        if let Some((mut doc, _)) = read_strict_json_object(&budget).map_err(warm_state_error)?
            && let Some(active @ Value::Object(_)) = doc.get("active")
        {
            if active.get("lease_id").is_some()
                || active["pinned"] == true
                || active.get("committed_cu").is_some()
            {
                if admission.is_none() {
                    return Err(conflict());
                }
                let session = active["session"]
                    .as_str()
                    .filter(|s| {
                        !s.is_empty()
                            && s.len() <= 256
                            && s.bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                    })
                    .ok_or_else(conflict)?;
                sessions.push(session.to_owned());
                managed_lease = true;
                managed.push(updates.len());
            } else {
                doc.insert("active".into(), Value::Null);
            }
            updates.push((budget, doc));
        }
        let status = dir.join("status.json");
        if let Some((mut receipt, _)) =
            read_strict_json_object(&status).map_err(warm_state_error)?
            && (managed_lease
                || receipt.get("status").and_then(Value::as_str) == Some("unverified"))
        {
            receipt.insert("status".into(), Value::from("stopped"));
            receipt.remove("lease_id");
            receipt.insert("teardown_verified".into(), Value::Bool(true));
            receipt.insert("target_assignments".into(), Value::from(0));
            receipt.insert("target_cu_per_hour".into(), Value::from(0.0));
            receipts.push((status, receipt));
        }
        if let Some((mut doc, _)) = read_strict_json_object(&result).map_err(warm_state_error)?
            && doc.get("status").and_then(Value::as_str) == Some("unverified")
        {
            doc.insert("status".into(), Value::from("cleared"));
            updates.push((result, doc));
        }
        if regular_file_present(&error)? {
            verify_lock_parent_untouched(&error)?;
            errors.push(error);
        }
    }
    let mut checkpoints = Vec::new();
    if admission.is_some() || !receipts.is_empty() {
        let lock = admission.ok_or_else(conflict)?;
        let balance = idle_balance(&sessions)
            .filter(|b| b.is_finite() && *b >= 0.0)
            .ok_or_else(conflict)?;
        checkpoints = balance_updates(fw_dir, state_dir, balance)?;
        if !managed.is_empty() {
            let (token, mut delta) =
                pool_charge(fw_dir, lock, balance, &mut checkpoints).ok_or_else(conflict)?;
            // One shared account interval, as in pool.settle(). Attribute its full cost to
            // the last ledger so a partial write cannot cause a retry to double charge.
            let today = chrono::Utc::now().date_naive();
            for &index in managed.iter().rev() {
                let doc = &mut updates[index].1;
                reconcile_ledger(doc, &token, today, delta).ok_or_else(conflict)?;
                delta = 0.0;
            }
        }
    }
    // Admission may have changed while acquiring the service locks or reading the meter.
    if holder() != initial {
        return Err(conflict());
    }
    for (path, doc) in checkpoints.into_iter().chain(receipts).chain(updates) {
        write_state(&path, &doc)?;
    }
    for path in errors.iter().chain(marker.iter()) {
        remove_lock_file(path)?;
    }
    if let Some(path) = admission {
        remove_lock_file(path)?;
    }
    Ok(())
}

/// Handle `POST /v1/colab/clear-lock`: strict, non-empty JSON object body, optional `tier`.
pub(crate) fn respond_colab_clear_lock(
    head: &Head<'_>,
    controller: Option<&Arc<dyn ColabController>>,
) -> Response {
    if head.method != "POST" {
        return error_with_allow(405, "method_not_allowed", Some("POST"));
    }
    if let Err(resp) = reject_query(head) {
        return resp;
    }
    if head.body.len() > MAX_COLAB_BODY_BYTES {
        return error(413, "payload_too_large");
    }
    // An explicit JSON object (`{}` or `{"tier": ...}`) is required: empty bodies are rejected.
    let req = if head.body.iter().all(u8::is_ascii_whitespace) {
        return error(400, "invalid_request");
    } else {
        let limits = Limits {
            max_bytes: MAX_COLAB_BODY_BYTES,
            ..Limits::default()
        };
        let Ok(value) = parse_strict(head.body, limits) else {
            return error(400, "invalid_json");
        };
        if !value.is_object() {
            return error(400, "invalid_request");
        }
        match serde_json::from_value(value) {
            Ok(parsed) => parsed,
            Err(_) => return error(400, "invalid_request"),
        }
    };
    let Some(controller) = controller else {
        return colab_no_controller();
    };
    match controller.clear_lock(&req) {
        Ok(status) => status_json_response(status),
        Err(err) => map_colab_error(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(label: &str) -> PathBuf {
        crate::storage::tests::temp_root(label)
    }

    #[test]
    fn dead_holder_clears_admission_lock_and_teardown_marker() {
        let root = temp("fw-colab-clear-dead");
        let lock = root.join("admission.lock");
        fs::write(
            &lock,
            r#"{"token":"t","owner":"o","pid":2147483647,"session":"s"}"#,
        )
        .unwrap();
        fs::write(root.join(TEARDOWN_MARKER), "x").unwrap();
        clear_stale_locks(Some(&lock), &root, None, &|_| false, &|_| Some(197.)).unwrap();
        assert!(!lock.exists());
        assert!(!root.join(TEARDOWN_MARKER).exists());
        clear_stale_locks(Some(&lock), &root, None, &|_| true, &|_| None)
            .expect("absent locks are a no-op");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn crashed_pool_charges_shared_delta_once_after_day_rollover() {
        let dir = crate::storage::tests::TempDir::new("colab-pool-reconcile");
        let root = dir.path();
        let lock = root.join("admission.lock");
        fs::write(&lock, r#"{"pid":2147483647,"token":"pool"}"#).unwrap();
        fs::create_dir(root.join("colab-pool")).unwrap();
        let meter = root.join("colab-pool/meter.json");
        let budgets: Vec<_> = warm_dirs(root).take(2).enumerate().map(|(id, path)| {
            fs::create_dir_all(&path).unwrap();
            let budget = path.join("budget.json");
            let ledger = serde_json::json!({"spent":10,"daily_spent":8,"daily_date":"2020-01-01",
                "active":{"session":format!("lease-{id}"),"lease_id":id,"lock":"pool","committed_cu":5}});
            fs::write(&budget, ledger.to_string()).unwrap();
            budget
        }).collect();
        let clear = || clear_stale_locks(Some(&lock), root, None, &|_| false, &|_| Some(90.0));
        assert!(matches!(clear(), Err(ColabError::Conflict(_))));
        fs::write(&meter, r#"{"lock":"old","balance":97}"#).unwrap();
        assert!(matches!(clear(), Err(ColabError::Conflict(_))));
        fs::write(&meter, r#"{"lock":"pool","balance":97}"#).unwrap();
        clear().unwrap();
        clear().unwrap();
        let mut total = 0.0;
        for path in budgets {
            let doc = read_strict_json_object(&path).unwrap().unwrap().0;
            assert!(doc["active"].is_null());
            assert_eq!(
                doc["daily_date"],
                chrono::Utc::now().date_naive().to_string()
            );
            total += doc["daily_spent"].as_f64().unwrap();
        }
        assert_eq!(total, 7.0);
    }

    #[test]
    fn interrupted_settlement_charges_only_unposted_cu() {
        for (posted, charge, provider, extra) in [
            (true, 3., 197., 0.),
            (true, 3., 195., 2.),
            (false, 3., 197., 3.),
            (true, 0.02, 199.98, 0.),
            (true, 0.02, 199.9800001, 0.),
            (false, 0.02, 199.98, 0.02),
        ] {
            let dir = crate::storage::tests::TempDir::new("colab-interrupted");
            let root = dir.path();
            let lock = root.join("admission.lock");
            fs::write(&lock, r#"{"pid":2147483647,"token":"pool"}"#).unwrap();
            let mut dirs = warm_dirs(root);
            let worker = dirs.next().unwrap();
            let pin = dirs.next().unwrap();
            let pool = root.join("colab-pool");
            fs::create_dir(&pool).unwrap();
            let meter = pool.join("meter.json");
            let journal = serde_json::json!({"lock":"pool","balance":200,
                "pending":{"directory":worker.file_name().unwrap().to_str().unwrap(),
                    "lease_id":"worker","spent":10. + charge,"charge":charge}});
            fs::write(&meter, journal.to_string()).unwrap();
            for (path, lease) in [(&worker, "worker"), (&pin, "pin")] {
                fs::create_dir_all(path).unwrap();
                let mut budget = serde_json::json!({"spent":10,"daily_spent":0,"daily_date":"2020-01-01",
                    "active":{"lease_id":lease,"session":lease,"lock":"pool","committed_cu":5}});
                if lease == "worker" && posted {
                    budget["spent"] = Value::from(10. + charge);
                    budget["active"] = Value::Null;
                }
                fs::write(path.join("budget.json"), budget.to_string()).unwrap();
            }
            let clear = |b| clear_stale_locks(Some(&lock), root, None, &|_| false, &|_| Some(b));
            assert!(matches!(clear(200.), Err(ColabError::Conflict(_))));
            clear(provider).unwrap();
            let read = |p: &Path| read_strict_json_object(p).unwrap().unwrap().0;
            assert!(!read(&meter).contains_key("pending"));
            let spent = read(&pin.join("budget.json"))["spent"].as_f64().unwrap();
            assert!((spent - (10. + extra)).abs() < 1e-10);
            assert_eq!(
                read(&worker.join("budget.json"))["spent"].as_f64().unwrap(),
                if posted { 10. + charge } else { 10. }
            );
        }
    }

    #[test]
    fn stopped_receipt_still_requires_idle_provider_and_balance_refresh() {
        let dir = crate::storage::tests::TempDir::new("colab-stopped");
        let root = dir.path();
        let lock = root.join("admission.lock");
        let profile = warm_dirs(root).next().unwrap();
        fs::create_dir_all(&profile).unwrap();
        fs::write(&lock, r#"{"pid":2147483647}"#).unwrap();
        fs::write(profile.join("status.json"), r#"{"status":"stopped"}"#).unwrap();
        let balance = root.join(COLAB_BALANCE_FILE_NAME);
        fs::write(&balance, r#"{"balance_cu":200}"#).unwrap();
        let clear = |value| {
            clear_stale_locks(Some(&lock), root, None, &|_| false, &|names| {
                assert!(names.is_empty() && lock.exists());
                value
            })
        };
        assert!(clear(None).is_err());
        assert!(lock.exists());
        clear(Some(199.98)).unwrap();
        assert_eq!(
            read_strict_json_object(&balance).unwrap().unwrap().0["balance_cu"],
            199.98
        );
        assert!(!lock.exists());
    }

    #[test]
    fn unverified_receipt_after_ledger_clear_requires_dead_owner_and_idle_provider() {
        let dir = crate::storage::tests::TempDir::new("colab-orphan");
        let root = dir.path();
        let lock = root.join("admission.lock");
        let profile = warm_dirs(root).next().unwrap();
        fs::create_dir_all(&profile).unwrap();
        let status = profile.join("status.json");
        fs::write(profile.join("budget.json"), r#"{"active":null,"spent":3}"#).unwrap();
        let original = r#"{"status":"unverified","lease_id":"worker","teardown_verified":false}"#;
        fs::write(&status, original).unwrap();
        let clear = |balance| {
            clear_stale_locks(Some(&lock), root, None, &|_| false, &|names| {
                assert!(names.is_empty());
                balance
            })
        };
        assert!(clear(Some(197.)).is_err());
        fs::write(&lock, r#"{"pid":2147483647}"#).unwrap();
        assert!(clear(None).is_err());
        assert_eq!(fs::read_to_string(&status).unwrap(), original);
        clear(Some(197.)).unwrap();
        let doc = read_strict_json_object(&status).unwrap().unwrap().0;
        assert_eq!(doc["status"], "stopped");
        assert_eq!(doc["teardown_verified"], true);
        assert!(!doc.contains_key("lease_id"));
        assert!(!lock.exists());
    }

    #[test]
    fn recovery_refreshes_daemon_and_fallback_pacing_balances() {
        use crate::colab_keepwarm::{COLAB_BALANCE_FILE_NAME, read_colab_balance_for_dir};
        let dir = crate::storage::tests::TempDir::new("colab-balance");
        let root = dir.path();
        let daemon = root.join("configured-state");
        let profile = warm_dirs(root).next().unwrap();
        let lock = root.join("admission.lock");
        fs::write(&lock, r#"{"pid":2147483647}"#).unwrap();
        fs::create_dir_all(&profile).unwrap();
        fs::create_dir_all(&daemon).unwrap();
        fs::write(profile.join("status.json"), r#"{"status":"unverified"}"#).unwrap();
        for path in [daemon.as_path(), root] {
            fs::write(
                path.join(COLAB_BALANCE_FILE_NAME),
                r#"{"balance_cu":200,"verified_provider_balance_cu":200,"source":"provider"}"#,
            )
            .unwrap();
        }
        assert!(
            clear_stale_locks(Some(&lock), root, Some(&daemon), &|_| false, &|_| None).is_err()
        );
        assert_eq!(read_colab_balance_for_dir(&daemon), Some(200.));
        clear_stale_locks(Some(&lock), root, Some(&daemon), &|_| false, &|_| {
            Some(197.)
        })
        .unwrap();
        for path in [daemon.as_path(), root] {
            assert_eq!(read_colab_balance_for_dir(path), Some(197.));
            let doc = read_strict_json_object(&path.join(COLAB_BALANCE_FILE_NAME))
                .unwrap()
                .unwrap()
                .0;
            assert_eq!(doc["verified_provider_balance_cu"], 197.);
            assert_eq!(doc["source"], "provider");
        }
    }

    #[test]
    fn live_holder_is_refused_and_nothing_is_removed() {
        let root = temp("fw-colab-clear-live");
        let lock = root.join("admission.lock");
        fs::write(&lock, r#"{"pid":4242}"#).unwrap();
        fs::write(root.join(TEARDOWN_MARKER), "x").unwrap();
        let err =
            clear_stale_locks(Some(&lock), &root, None, &|pid| pid == 4242, &|_| None).unwrap_err();
        assert!(matches!(err, ColabError::Conflict(_)), "{err:?}");
        assert!(lock.exists() && root.join(TEARDOWN_MARKER).exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn redirected_lock_parent_fails_closed_and_keeps_target_files() {
        let f = crate::storage::tests::RedirectFixture::new("fw-colab-clear-redirect");
        let lock = f.target.join("admission.lock");
        fs::write(&lock, r#"{"pid":4242}"#).unwrap();
        fs::write(f.target.join(TEARDOWN_MARKER), "x").unwrap();
        let via_link = f.link.join("admission.lock");
        let err =
            clear_stale_locks(Some(&via_link), &f.root, None, &|_| false, &|_| None).unwrap_err();
        assert!(matches!(err, ColabError::Unavailable(_)), "{err:?}");
        let err = clear_stale_locks(None, &f.link, None, &|_| false, &|_| None).unwrap_err();
        assert!(matches!(err, ColabError::Unavailable(_)), "{err:?}");
        assert!(lock.exists() && f.target.join(TEARDOWN_MARKER).exists());
    }

    #[cfg(windows)]
    #[test]
    fn missing_localappdata_cannot_clear_admission() {
        // Remove the variable only for this test in a child, never in the parallel test process.
        if std::env::var_os("LOCALAPPDATA").is_some() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .env_remove("LOCALAPPDATA")
                .arg("colab_clear_lock::tests::missing_localappdata_cannot_clear_admission")
                .arg("--exact")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let dir = crate::storage::tests::TempDir::new("fw-colab-missing-profile");
        let marker = dir.path().join(TEARDOWN_MARKER);
        fs::write(&marker, "unverified").unwrap();
        let path = default_admission_lock_path();
        assert!(path.is_none());
        let result = clear_stale_locks(path.as_deref(), dir.path(), None, &|_| false, &|_| None);
        assert!(matches!(result, Err(ColabError::Conflict(_))));
        assert!(marker.exists());
    }

    #[cfg(windows)]
    #[test]
    fn sharing_violation_preserves_admission_and_marker() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = crate::storage::tests::TempDir::new("fw-colab-clear-exclusive");
        let lock = dir.path().join("admission.lock");
        let marker = dir.path().join(TEARDOWN_MARKER);
        fs::write(&lock, r#"{"pid":2147483647}"#).unwrap();
        fs::write(&marker, "unverified").unwrap();
        let _guard = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&lock)
            .unwrap();
        assert!(clear_stale_locks(Some(&lock), dir.path(), None, &|_| false, &|_| None).is_err());
        assert!(lock.exists() && marker.exists());
    }

    #[test]
    fn unverifiable_admission_keeps_all_warm_state() {
        let root = temp("fw-colab-clear-garbage");
        let lock = root.join("admission.lock");
        let dir = warm_dirs(&root).next().unwrap();
        fs::create_dir_all(&dir).unwrap();
        let files = [
            (dir.join("budget.json"), r#"{"active":{"tier":"test"}}"#),
            (dir.join("last-result.json"), r#"{"status":"unverified"}"#),
            (dir.join("last-error.txt"), "error"),
            (root.join(TEARDOWN_MARKER), "marker"),
        ];
        for (path, data) in &files {
            fs::write(path, data).unwrap();
        }
        let oversized = format!(
            r#"{{"pid":2147483647,"padding":"{}"}}"#,
            "x".repeat(MAX_ADMISSION_LOCK_BYTES)
        );
        let live = format!(r#"{{"pid":{}}}"#, std::process::id());
        for record in [
            "not json",
            "{}",
            r#"{"pid":0}"#,
            r#"{"pid":1}"#,
            r#"{"pid":"42"}"#,
            r#"{"pid":4294967296}"#,
            r#"{"pid":22,"pid":2147483647}"#,
            &oversized,
            &live,
        ] {
            fs::write(&lock, record).unwrap();
            let result = clear_stale_locks(Some(&lock), &root, None, &|_| false, &|_| None);
            assert!(matches!(result, Err(ColabError::Conflict(_))));
            assert_eq!(fs::read_to_string(&lock).unwrap(), record);
            for (path, data) in &files {
                assert_eq!(fs::read_to_string(path).unwrap(), *data);
            }
        }
        let _ = fs::remove_dir_all(&root);
    }
}
