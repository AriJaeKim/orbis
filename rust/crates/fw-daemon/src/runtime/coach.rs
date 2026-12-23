//! One primary-daemon scheduler and one shared, nonblocking intake lock.
#![forbid(unsafe_code)]

mod process;
pub(crate) use process::diagnostic;
#[cfg(test)]
pub(crate) mod tests;

use super::{
    admission::{AdmissionGate, WorkKind},
    config::load_skill_config,
};
use crate::storage::{atomic, lock, read, verify_dir_no_reparse};
use serde_json::{Value, json};
use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const COACH_TICK_DEFAULT_INTERVAL_SECS: u64 = 300;
const COACH_TICK_MIN_INTERVAL_SECS: u64 = 60;
const COACH_TICK_MAX_INTERVAL_SECS: u64 = 3600;
// Leave room for the intake transaction, refresh and guarded dispatch budgets.
const COACH_TICK_TIMEOUT: Duration = Duration::from_secs(90);
const TICK_MAX_BYTES: usize = 4 * 1024;
pub(crate) const TICK_VERSION: u8 = 2;
pub(crate) const AUTO_FILE: &str = "coach_tick.json";
pub(crate) const AUTO_DETAIL_FILE: &str = "coach_tick_detail.json";
pub(crate) const MANUAL_FILE: &str = "coach_manual_tick.json";

struct Config {
    script: PathBuf,
    python: PathBuf,
    interval: Duration,
}

// The default skill can be a junction while the service uses a physical
// --state-dir. Keep the original paths and no-reparse checks for I/O.
pub(super) fn same_path(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(x), Ok(y)) if x == y)
}

pub(super) fn ticks_enabled(cfg: &Value) -> bool {
    let coach = &cfg["workflow_rules"]["coach"];
    let intake = &coach["intake"];
    let policy = &coach["loop"];
    matches!(coach["mode"].as_str(), Some("on" | "shadow"))
        && matches!(intake["mode"].as_str(), Some("on" | "shadow"))
        && policy["tick_enabled"] == true
        && [coach, intake, policy]
            .iter()
            .all(|v| v.get("enabled").is_none_or(|b| b == true))
        && policy.get("dispatch_enabled").is_none_or(|b| b == true)
}

impl Config {
    fn load(skill: &Path) -> Option<Self> {
        let cfg = load_skill_config(skill);
        if !ticks_enabled(&cfg) {
            return None;
        }
        let seconds = cfg["workflow_rules"]["coach"]["loop"]["tick_seconds"]
            .as_u64()
            .unwrap_or(COACH_TICK_DEFAULT_INTERVAL_SECS);
        let interval = Duration::from_secs(
            seconds.clamp(COACH_TICK_MIN_INTERVAL_SECS, COACH_TICK_MAX_INTERVAL_SECS),
        );
        // Same sibling tools directory as usage_daemon. Never search PATH for the script.
        let tools = match cfg.get("coach_tools_dir") {
            None | Some(Value::Null) => skill.parent()?.join("tools"),
            Some(dir) => skill.join(dir.as_str().filter(|s| !s.trim().is_empty())?),
        };
        let python = match cfg.get("coach_python") {
            Some(path) if !path.is_null() => {
                let path = PathBuf::from(path.as_str()?);
                if !path.is_absolute() {
                    return None;
                }
                path
            }
            _ => PathBuf::from(if cfg!(windows) {
                "python.exe"
            } else {
                "python3"
            }),
        };
        Some(Self {
            script: tools.join("coach_intake.py"),
            python,
            interval,
        })
    }
}

pub(crate) struct Runner {
    dir: PathBuf,
    skill: PathBuf,
    stop: AtomicBool,
    timeout: Duration,
}

#[derive(Debug)]
pub(crate) enum TickError {
    Busy,
    Unavailable,
    Write,
}

impl Runner {
    pub(crate) fn new(dir: &Path, skill: &Path) -> Self {
        Self {
            dir: dir.to_owned(),
            skill: skill.to_owned(),
            stop: AtomicBool::new(false),
            timeout: COACH_TICK_TIMEOUT,
        }
    }

    fn stopping(&self) -> bool {
        self.stop.load(Ordering::Acquire) || super::shutdown_requested()
    }

    pub(crate) fn spawn(self: &Arc<Self>, gate: AdmissionGate) -> io::Result<Worker> {
        let runner = Arc::clone(self);
        let (wake, wait) = mpsc::channel();
        let handle = thread::Builder::new()
            .name("coach-tick".into())
            .spawn(move || {
                while !runner.stopping() {
                    let start = Instant::now();
                    let mut interval = Duration::from_secs(COACH_TICK_DEFAULT_INTERVAL_SECS);
                    if let Some(cfg) = Config::load(&runner.skill) {
                        interval = cfg.interval;
                        if !crate::estop::active(&runner.dir)
                            && let Ok(_permit) = gate.try_enter(WorkKind::Coach)
                            && let Err(TickError::Write) = runner.run(&cfg, None)
                        {
                            eprintln!("coach: automatic tick telemetry write failed");
                        }
                    }
                    if wait
                        .recv_timeout(interval.saturating_sub(start.elapsed()))
                        .is_ok()
                    {
                        break;
                    }
                }
            })?;
        Ok(Worker {
            runner: Arc::clone(self),
            wake,
            handle: Some(handle),
        })
    }

    pub(crate) fn manual(&self, fw: &Path) -> Result<Value, TickError> {
        let cfg = Config::load(&self.skill).ok_or(TickError::Unavailable)?;
        self.run(&cfg, Some(fw))
    }

    // Keep the lock through the post-intake SQLite read and atomic publication.
    // A separate process using the same daemon directory also observes this lock.
    fn run(&self, cfg: &Config, manual_fw: Option<&Path>) -> Result<Value, TickError> {
        let dir = &self.dir;
        verify_dir_no_reparse(dir).map_err(|_| TickError::Unavailable)?;
        let _guard = lock(&dir.join(".coach-tick.lock"))
            .map_err(|_| TickError::Unavailable)?
            .ok_or(TickError::Busy)?;
        if self.stopping() {
            return Err(TickError::Unavailable);
        }
        let started = Instant::now();
        let result = match process::invoke(self, cfg) {
            Ok(Some(result)) => result,
            Ok(None) => return Err(TickError::Unavailable),
            Err(message) => json!({"outcome":"error", "detail":message}),
        };
        let mut outcome = result["outcome"].as_str().unwrap_or("error");
        let mut detail = result["detail"].as_str().map(process::diagnostic);
        let pending = manual_fw.and_then(|fw| {
            crate::coach_lessons::load_canonical_snapshot(None, Some(fw), None, None)
                .ok()?
                .pending_l2_count
        });
        if manual_fw.is_some() && pending.is_none() && outcome == "success" {
            outcome = "error";
            detail = Some("coach lesson counts unavailable".into());
        }

        let manual = manual_fw.is_some();
        let path = dir.join(if manual { MANUAL_FILE } else { AUTO_FILE });
        let attempt = crate::clock::epoch_now();
        let ok = outcome == "success";
        let previous = read(&path, TICK_MAX_BYTES)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .filter(|tick| {
                if manual {
                    tick["source"] == "manual"
                } else {
                    tick.get("source").is_none() || tick["source"] == "auto"
                }
            })
            .and_then(|tick| tick["last_success_at"].as_f64())
            .filter(|last| *last > 0.0 && *last <= attempt);
        let mut tick = json!({
            "version": TICK_VERSION, "attempt_at": attempt, "outcome": outcome,
            "last_success_at": if ok { Some(attempt) } else { previous },
            "elapsed_s": started.elapsed().as_secs_f64(),
        });
        let error = (!ok).then(|| detail.unwrap_or_else(|| format!("coach intake {outcome}")));
        if manual {
            tick["source"] = json!("manual");
            tick["pending_l2_count"] = json!(pending);
            tick["ok"] = json!(ok);
            tick["error"] = json!(error);
        } else if !ok {
            // Python's v2 reader requires exactly five keys. Match diagnostics by attempt.
            let details =
                json!({"attempt_at": attempt, "outcome": outcome, "ok": false, "error": error});
            if atomic(
                &dir.join(AUTO_DETAIL_FILE),
                details.to_string().as_bytes(),
                None,
            )
            .is_err()
            {
                eprintln!("coach: automatic tick diagnostic write failed");
            }
        }
        atomic(&path, tick.to_string().as_bytes(), None).map_err(|_| TickError::Write)?;
        Ok(tick)
    }
}

pub(crate) struct Worker {
    runner: Arc<Runner>,
    wake: mpsc::Sender<()>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.runner.stop.store(true, Ordering::Release);
        let _ = self.wake.send(());
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}
