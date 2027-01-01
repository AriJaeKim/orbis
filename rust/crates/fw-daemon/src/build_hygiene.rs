//! One serialized sweep path for scheduled runs, post-build events and operator previews.
use crate::{host, storage, worktree_activity::Activity};
use chrono::Utc;
use fw_core::{
    build_hygiene::{self, Config, GIB, Scope, SweepLimits},
    json::{Limits, parse_strict},
};
use fw_http_proto::{Head, Response, error, json_response};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::{
    io,
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::Duration,
};

#[cfg(test)]
#[path = "build_hygiene_tests.rs"]
mod tests;

pub(crate) const LIMIT: usize = 64 * 1024;
const CONFIG: &str = "build_hygiene.json";
const REPORT: &str = "build_hygiene_report.json";
const POLL: Duration = Duration::from_secs(15);

pub(crate) struct StopSignals {
    pub(crate) estop: fn(&Path) -> bool,
    pub(crate) shutdown: fn() -> bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    dry_run: bool,
    scope: Scope,
    reason: String,
}

fn load(dir: &Path) -> io::Result<Config> {
    match storage::read(&dir.join(CONFIG), LIMIT) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(e),
    }
}

fn last(dir: &Path) -> Value {
    storage::read(&dir.join(REPORT), 8 * 1024 * 1024)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(Value::Null)
}

fn available(path: &Path) -> Option<u64> {
    host::sample_disk(path).map(|sample| sample.free_bytes)
}

fn minimum(dir: &Path, cfg: &Config) -> Option<u64> {
    if cfg.roots.is_empty() {
        available(dir)
    } else {
        cfg.roots.iter().filter_map(|p| available(p)).min()
    }
}

fn due(cfg: &Config, last: &Value, now: i64) -> Option<i64> {
    if !cfg.enabled || cfg.roots.is_empty() {
        return None;
    }
    let interval = i64::try_from(cfg.interval_minutes.saturating_mul(60)).unwrap_or(i64::MAX);
    let anchor = [
        last["last_full_sweep"].as_i64(),
        last["last_attempt"].as_i64(),
    ]
    .into_iter()
    .flatten()
    .max();
    Some(anchor.map(|t| t.saturating_add(interval)).unwrap_or(now))
}

fn rotated_config(cfg: &Config, previous: &Value) -> (Config, usize) {
    let mut rotated = cfg.clone();
    let start = previous["next_root"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .filter(|&n| n < cfg.roots.len())
        .unwrap_or(0);
    rotated.roots.rotate_left(start);
    (rotated, start)
}

fn filter_cursors(raw: &Value, cfg: &Config) -> BTreeMap<String, String> {
    let allowed: std::collections::BTreeSet<String> = cfg
        .roots
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    raw.as_object()
        .map(|map| {
            map.iter()
                .filter_map(|(k, v)| {
                    allowed
                        .contains(k)
                        .then(|| Some((k.clone(), v.as_str()?.to_owned())))
                        .flatten()
                })
                .collect()
        })
        .unwrap_or_default()
}

fn saved_cursors(previous: &Value, cfg: &Config) -> BTreeMap<String, String> {
    filter_cursors(&previous["child_cursors"], cfg)
}

fn record_progress(
    value: &mut Value,
    previous: &Value,
    cfg: &Config,
    start: usize,
    scope: Scope,
    applied: bool,
    now: i64,
) {
    let reported_cursors = filter_cursors(&value["child_cursors"], cfg);
    value["last_full_sweep"] = previous["last_full_sweep"].clone();
    value["last_attempt"] = previous["last_attempt"].clone();
    value["next_root"] = previous["next_root"].clone();
    value["child_cursors"] = json!(saved_cursors(previous, cfg));
    if applied && scope == Scope::All {
        value["last_attempt"] = json!(now);
        if value["budget_exhausted"] == true {
            value["next_root"] = json!((start + 1) % cfg.roots.len().max(1));
            value["child_cursors"] = json!(reported_cursors);
        } else {
            value["next_root"] = json!(0);
            value["child_cursors"] = json!({});
            value["last_full_sweep"] = json!(now);
        }
    }
}

#[derive(Default)]
struct LowDiskState {
    handled: bool,
    roots: Vec<PathBuf>,
    next_root: usize,
    child_cursors: BTreeMap<String, String>,
    finished_roots: BTreeSet<String>,
}

impl LowDiskState {
    fn reset(&mut self) {
        self.handled = false;
        self.roots.clear();
        self.next_root = 0;
        self.child_cursors.clear();
        self.finished_roots.clear();
    }

    fn mark_handled(&mut self) {
        self.reset();
        self.handled = true;
    }

    fn sync_roots(&mut self, roots: &[PathBuf]) {
        if self.roots != roots {
            self.roots = roots.to_vec();
            self.next_root = 0;
            self.child_cursors.clear();
            self.finished_roots.clear();
        }
    }

    fn pending_config(&mut self, cfg: &Config) -> Option<(Config, Vec<usize>)> {
        self.sync_roots(&cfg.roots);
        if cfg.roots.is_empty() {
            return None;
        }
        let start = self.next_root % cfg.roots.len();
        let mut order: Vec<usize> = (0..cfg.roots.len()).collect();
        order.rotate_left(start);
        let pending: Vec<usize> = order
            .into_iter()
            .filter(|&idx| {
                let key = cfg.roots[idx].to_string_lossy();
                !self.finished_roots.contains(key.as_ref())
            })
            .collect();
        if pending.is_empty() {
            self.mark_handled();
            return None;
        }
        let mut sweep_cfg = cfg.clone();
        sweep_cfg.roots = pending.iter().map(|&idx| cfg.roots[idx].clone()).collect();
        Some((sweep_cfg, pending))
    }

    fn apply_outcome(
        &mut self,
        cfg: &Config,
        pending: &[usize],
        prev_cursors: &BTreeMap<String, String>,
        report: &build_hygiene::BuildHygieneReport,
    ) {
        for path in &report.completed_roots {
            let key = path.to_string_lossy().into_owned();
            self.finished_roots.insert(key.clone());
            self.child_cursors.remove(&key);
        }
        let allowed: BTreeSet<String> = cfg
            .roots
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        self.child_cursors = report
            .child_cursors
            .iter()
            .filter(|(k, _)| allowed.contains(*k) && !self.finished_roots.contains(*k))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if !report.budget_exhausted {
            self.mark_handled();
            return;
        }
        let stopped_idx = pending.iter().copied().find(|&idx| {
            let key = cfg.roots[idx].to_string_lossy();
            !self.finished_roots.contains(key.as_ref())
        });
        if let Some(first_idx) = stopped_idx {
            let first_key = cfg.roots[first_idx].to_string_lossy().into_owned();
            if report.completed_roots.is_empty()
                && self.child_cursors.get(&first_key) == prev_cursors.get(&first_key)
            {
                self.finished_roots.insert(first_key.clone());
                self.child_cursors.remove(&first_key);
            }
            if cfg
                .roots
                .iter()
                .all(|p| self.finished_roots.contains(p.to_string_lossy().as_ref()))
            {
                self.mark_handled();
            } else {
                self.next_root = (first_idx + 1) % cfg.roots.len().max(1);
            }
        } else {
            self.mark_handled();
        }
    }
}

fn execute(
    dir: &Path,
    cfg: &Config,
    req: Request,
    run_id: Option<&str>,
    activity: &Arc<Activity>,
    stopped: impl Fn() -> bool,
) -> Result<Value, Response> {
    execute_with(
        dir,
        cfg,
        req,
        run_id,
        activity,
        || Utc::now().timestamp(),
        SweepLimits::default(),
        None,
        stopped,
    )
    .map(|(value, _)| value)
}

#[allow(
    clippy::too_many_arguments,
    reason = "tests inject the clock and stop check next to the real sweep inputs"
)]
fn execute_with(
    dir: &Path,
    cfg: &Config,
    req: Request,
    run_id: Option<&str>,
    activity: &Arc<Activity>,
    finished_clock: impl FnOnce() -> i64,
    limits: SweepLimits,
    continuation: Option<(Config, BTreeMap<String, String>)>,
    stopped: impl Fn() -> bool,
) -> Result<(Value, build_hygiene::BuildHygieneReport), Response> {
    if stopped() {
        return Err(error(409, "estop_active"));
    }
    if !cfg.enabled && !req.dry_run {
        return Err(error(409, "hygiene_disabled"));
    }
    let previous = last(dir);
    let (sweep_cfg, start, cursors) = if let Some((override_cfg, override_cursors)) = continuation {
        (override_cfg, 0, override_cursors)
    } else if req.scope == Scope::All {
        let (rotated, start) = rotated_config(cfg, &previous);
        let cursors = if req.dry_run {
            BTreeMap::new()
        } else {
            saved_cursors(&previous, cfg)
        };
        (rotated, start, cursors)
    } else {
        (cfg.clone(), 0, BTreeMap::new())
    };
    let report = build_hygiene::sweep_with_options(
        &sweep_cfg,
        req.scope,
        req.dry_run,
        &cursors,
        limits,
        available,
        &stopped,
        |path| activity.remove(path.file_name()?.to_str()?).ok(),
    )
    .map_err(|_| error(503, "hygiene_unavailable"))?;
    let finished_at = finished_clock();
    let mut value = json!(report);
    value["reason"] = json!(req.reason);
    if let Some(id) = run_id {
        value["run_id"] = json!(id);
    }
    value["finished_at"] = json!(finished_at);
    record_progress(
        &mut value,
        &previous,
        cfg,
        start,
        req.scope,
        !req.dry_run && !stopped(),
        finished_at,
    );
    save(dir, REPORT, &value)?;
    Ok((value, report))
}

fn save(dir: &Path, name: &str, value: &Value) -> Result<(), Response> {
    let data = serde_json::to_vec(value).map_err(|_| error(500, "serialization_failed"))?;
    if name == CONFIG && data.len() > LIMIT {
        return Err(error(413, "payload_too_large"));
    }
    storage::atomic(&dir.join(name), &data, None)
        .map_err(|_| error(503, "hygiene_store_unavailable"))
}

fn handle(
    dir: &Path,
    head: &Head,
    activity: Option<&Arc<Activity>>,
    signals: StopSignals,
) -> Result<Value, Response> {
    let unavailable = || error(503, "hygiene_unavailable");
    if matches!(head.method, "GET" | "HEAD") {
        let cfg = load(dir).map_err(|_| unavailable())?;
        let errors = cfg.root_errors();
        let mut readable = cfg.clone();
        readable
            .roots
            .retain(|p| !errors.iter().any(|issue| issue.path == *p));
        let free = if !cfg.roots.is_empty() && readable.roots.is_empty() {
            None
        } else {
            minimum(dir, &readable)
        };
        let last = last(dir);
        return Ok(json!({"config":cfg,"last_report":last,
            "root_errors":errors,"disk_free_gb":free.map(|n| n as f64/GIB as f64),
            "next_scheduled_sweep":due(&cfg,&last,Utc::now().timestamp()),
            "estop":(signals.estop)(dir)}));
    }
    let bad = || error(400, "invalid_hygiene_request");
    let body = parse_strict(
        head.body,
        Limits {
            max_bytes: LIMIT,
            ..Default::default()
        },
    )
    .map_err(|_| bad())?;
    let _lock = storage::lock(&dir.join("build_hygiene.lock"))
        .map_err(|_| unavailable())?
        .ok_or_else(|| error(409, "hygiene_busy"))?;
    let cfg = load(dir).map_err(|_| unavailable())?;
    if head.method == "PATCH" {
        let mut value = json!(cfg);
        for (key, v) in body.as_object().ok_or_else(bad)? {
            value[key] = v.clone();
        }
        let updated: Config = serde_json::from_value(value).map_err(|_| bad())?;
        updated.validate().map_err(|_| bad())?;
        save(dir, CONFIG, &json!(updated))?;
        Ok(json!(updated))
    } else {
        let req: Request = serde_json::from_value(body).map_err(|_| bad())?;
        if req.reason.trim().is_empty() || req.reason.len() > 128 {
            return Err(bad());
        }
        if (signals.shutdown)() || (signals.estop)(dir) {
            return Err(error(409, "estop_active"));
        }
        if !cfg.enabled && !req.dry_run {
            return Err(error(409, "hygiene_disabled"));
        }
        let activity = Arc::clone(activity.ok_or_else(unavailable)?);
        let dir = dir.to_owned();
        let id = storage::nonce().map_err(|_| unavailable())?;
        let receipt = json!({"accepted":true, "run_id":id, "reason":req.reason,
                             "dry_run":req.dry_run, "status_url":"/v1/hygiene/status"});
        // Transfer the same lock used by PATCH and the scheduler. There is no
        // unbounded queue and no window for a second request to start a sweep.
        thread::Builder::new()
            .name("hygiene-request".into())
            .spawn(move || {
                let _guard = _lock;
                let result = execute(&dir, &cfg, req, Some(&id), &activity, || {
                    (signals.shutdown)() || (signals.estop)(&dir)
                });
                if let Err(response) = result {
                    let failure =
                        serde_json::from_slice::<Value>(&response.body).unwrap_or(Value::Null);
                    let previous = last(&dir);
                    let _ = save(
                        &dir,
                        REPORT,
                        &json!({
                            "run_id": id,
                            "error": failure,
                            "finished_at": Utc::now().timestamp(),
                            "last_full_sweep": previous["last_full_sweep"],
                            "last_attempt": previous["last_attempt"],
                            "next_root": previous["next_root"],
                            "child_cursors": saved_cursors(&previous, &cfg),
                        }),
                    );
                }
            })
            .map_err(|_| unavailable())?;
        Ok(receipt)
    }
}

pub(crate) fn respond(
    dir: Option<&Path>,
    head: &Head,
    activity: Option<&Arc<Activity>>,
    signals: StopSignals,
) -> Response {
    let Some(dir) = dir else {
        return error(503, "hygiene_unavailable");
    };
    match handle(dir, head, activity, signals) {
        Ok(value) => json_response(200, &value),
        Err(response) => response,
    }
}

fn tick(
    dir: &Path,
    activity: &Arc<Activity>,
    low_state: &mut LowDiskState,
    stopping: impl Fn() -> bool,
) {
    tick_with(
        dir,
        activity,
        low_state,
        Utc::now().timestamp(),
        || Utc::now().timestamp(),
        SweepLimits::default(),
        stopping,
    );
}

#[cfg(test)]
fn tick_at(
    dir: &Path,
    activity: &Arc<Activity>,
    low_state: &mut LowDiskState,
    now: i64,
    limits: SweepLimits,
    stopping: impl Fn() -> bool,
) {
    tick_with(dir, activity, low_state, now, || now, limits, stopping);
}

fn tick_with(
    dir: &Path,
    activity: &Arc<Activity>,
    low_state: &mut LowDiskState,
    now: i64,
    finished_clock: impl FnOnce() -> i64,
    limits: SweepLimits,
    stopping: impl Fn() -> bool,
) {
    let Ok(cfg) = load(dir) else { return };
    if !cfg.enabled || cfg.roots.is_empty() {
        low_state.reset();
        return;
    }
    if stopping() || cfg.validate().is_err() {
        return;
    }
    let low = cfg.under_pressure(minimum(dir, &cfg));
    let scheduled = due(&cfg, &last(dir), now).is_some_and(|t| t <= now);
    if !low {
        low_state.reset();
    }
    if !scheduled && (!low || low_state.handled) {
        return;
    }
    let Ok(Some(_lock)) = storage::lock(&dir.join("build_hygiene.lock")) else {
        return;
    };
    // Re-read under the same lock PATCH uses before starting destructive work.
    let Ok(current) = load(dir) else { return };
    if json!(cfg) != json!(current) {
        return;
    }
    let low_plan = if !scheduled {
        let Some((sweep_cfg, pending)) = low_state.pending_config(&current) else {
            return;
        };
        let prev_cursors = low_state.child_cursors.clone();
        Some((sweep_cfg, pending, prev_cursors))
    } else {
        None
    };
    let req = Request {
        dry_run: false,
        scope: if scheduled {
            Scope::All
        } else {
            Scope::Targets
        },
        reason: if scheduled { "scheduled" } else { "low_disk" }.into(),
    };
    let continuation = low_plan
        .as_ref()
        .map(|(sweep_cfg, _, prev_cursors)| (sweep_cfg.clone(), prev_cursors.clone()));
    if let Ok((value, report)) = execute_with(
        dir,
        &current,
        req,
        None,
        activity,
        finished_clock,
        limits,
        continuation,
        &stopping,
    ) {
        if let Some((_, pending, prev_cursors)) = low_plan {
            if !stopping() {
                low_state.apply_outcome(&current, &pending, &prev_cursors, &report);
            }
        } else if value["budget_exhausted"] != true && !stopping() {
            if low {
                low_state.mark_handled();
            } else {
                low_state.reset();
            }
        }
    }
}

pub(crate) struct Worker(mpsc::Sender<()>, Option<thread::JoinHandle<()>>);

impl Worker {
    pub(crate) fn start(
        dir: &Path,
        activity: Arc<Activity>,
        signals: StopSignals,
    ) -> io::Result<Self> {
        let dir = dir.to_owned();
        let (tx, rx) = mpsc::channel();
        let stop = std::cell::Cell::new(false);
        let handle = thread::Builder::new()
            .name("build-hygiene".into())
            .spawn(move || {
                let mut low = LowDiskState::default();
                loop {
                    let stopping = || {
                        if rx.try_recv().is_ok() {
                            stop.set(true);
                        }
                        stop.get() || (signals.shutdown)()
                    };
                    tick(&dir, &activity, &mut low, || {
                        stopping() || (signals.estop)(&dir)
                    });
                    if stopping()
                        || !matches!(rx.recv_timeout(POLL), Err(mpsc::RecvTimeoutError::Timeout))
                    {
                        break;
                    }
                }
            })?;
        Ok(Self(tx, Some(handle)))
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.0.send(());
        if let Some(handle) = self.1.take() {
            let _ = handle.join();
        }
    }
}
