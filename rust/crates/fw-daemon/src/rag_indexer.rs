//! Incremental source inventory for the repositories registered in symbols.sqlite3.
use crate::{
    dynamic_rag::{RagPolicyStore, truncate_utf8_bytes},
    file_policy,
    http::{Head, Response, error, json_response},
    live_routes::LiveServices,
    personal_rag, storage,
};
use fw_core::{redact::scrub_for_export, secrets::redact_string};
use rusqlite::{Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant, UNIX_EPOCH},
};

const SYNC_TIMEOUT: Duration = Duration::from_secs(60);
/// Env override for the background auto-sync period in seconds (`0`/invalid = off).
pub(crate) const AUTO_SYNC_ENV: &str = "FW_RAG_AUTO_SYNC_SECS";
/// `config.json` section (`enabled`, `interval_secs`) for the opt-in auto-sync ticker.
const AUTO_SYNC_CONFIG_KEY: &str = "daemon_rag_sync";
/// Shortest allowed auto-sync period (seconds); smaller configured values are raised to it.
const MIN_RAG_AUTO_SYNC_SECS: u64 = 60;
/// Longest allowed auto-sync period (seconds, 24 h); larger configured values are lowered to it.
const MAX_RAG_AUTO_SYNC_SECS: u64 = 86_400;
/// Period used when auto-sync is enabled without an explicit interval (seconds).
const DEFAULT_RAG_AUTO_SYNC_SECS: u64 = 300;
/// A tick is skipped while host RAM usage is above this percentage.
const RAG_AUTO_SYNC_MAX_RAM_PCT: f64 = 85.0;
const SKIP_RAM_CEILING: &str = "ram_ceiling";
const SKIP_SYNC_RUNNING: &str = "sync_running";
const SKIP_WORKER_UNAVAILABLE: &str = "worker_unavailable";
const SKIP_PRESSURE: &str = "background_pressure";
const PROJECT_RETRY: Duration = Duration::from_secs(5);
const AUTO_SYNC_THREAD_NAME: &str = "rag-auto-sync";
/// Largest `POST /v1/rag/sync/config` body (bytes); `{"enabled":true,"interval_secs":86400}` is 41.
pub(crate) const MAX_CONFIG_BODY_BYTES: usize = 256;
/// `config.json` file name inside the skill directory (the daemon's persistent configuration).
const CONFIG_FILE: &str = "config.json";
pub(crate) const MAX_FILE: usize = 4 * 1024 * 1024;
const MAX_BYTES: usize = 512 * 1024 * 1024;
const MAX_ENTRIES: usize = 100_000;
const MAX_SYMBOLS: usize = 500_000;

#[derive(Default, Clone, Serialize)]
struct Progress {
    files_scanned: usize,
    files_updated: usize,
    files_skipped_unchanged: usize,
    files_pruned: usize,
    symbols_indexed: usize,
    languages: BTreeSet<&'static str>,
}

/// Manual/auto sync job state, the daemon-lifetime auto-sync ticker status (also the live
/// cadence the worker follows), and the condvar that wakes the worker when it changes.
#[derive(Default)]
pub(crate) struct SyncJob(Mutex<Job>, Mutex<AutoStatus>, Condvar);
/// What `GET /v1/rag/sync` reports about the ticker; unlike `Job` it survives new runs.
#[derive(Default)]
struct AutoStatus {
    /// Live cadence; `None` = auto-sync off.
    interval: Option<Duration>,
    /// Bumped on every cadence change so the worker restarts its countdown immediately.
    generation: u64,
    /// `FW_RAG_AUTO_SYNC_SECS` is set, so it overrides `config.json` and edits are refused.
    env_locked: bool,
    skipped_reason: Option<&'static str>,
    retry_projects: bool,
    background: crate::resource_telemetry::Background,
}

impl AutoStatus {
    fn set_interval(&mut self, interval: Option<Duration>) {
        if self.interval != interval {
            self.generation += 1;
        }
        self.interval = interval;
        if interval.is_none() {
            self.skipped_reason = None;
        }
    }
}
#[derive(Default)]
struct Job {
    projects_pending: bool,
    id: u64,
    running: bool,
    error: Option<&'static str>,
    progress: Progress,
}

pub(crate) fn respond(
    head: &Head<'_>,
    live: Option<&LiveServices>,
    policy: Option<&RagPolicyStore>,
) -> Response {
    let Some(live) = live else {
        return error(503, "rag_unavailable");
    };
    if head.query.is_some()
        || (!head.body.is_empty() && serde_json::from_slice(head.body).ok() != Some(json!({})))
    {
        return error(400, "invalid_request");
    }
    let mut job = live.sync.0.lock().unwrap_or_else(|e| e.into_inner());
    if head.method == "POST" && !job.running {
        let Some(path) = live
            .rag
            .as_ref()
            .and_then(|r| r.sync_path())
            .map(Path::to_owned)
        else {
            return error(503, "symbol_index_unavailable");
        };
        let Some(store) = policy.cloned() else {
            return error(503, "policy_unavailable");
        };
        let root = live.rag_root().map(Path::to_owned);
        if let Err(reason) = launch(&mut job, &live.sync, path, root, store, Trigger::Manual) {
            return error(503, reason);
        }
    }
    let out = report(&job, &live.sync);
    drop(job);
    json_response(200, &out)
}

/// The `GET /v1/rag/sync` body. Lock order is job, then auto status; never the reverse.
fn report(job: &Job, sync: &SyncJob) -> Value {
    let state = if job.running {
        "running"
    } else if job.error.is_some() {
        "failed"
    } else if job.id == 0 {
        "idle"
    } else {
        "complete"
    };
    let mut out = json!(job.progress);
    out["id"] = json!(job.id);
    out["state"] = json!(state);
    out["error"] = json!(job.error);
    let auto = lock(&sync.1);
    out["auto_sync_enabled"] = json!(auto.interval.is_some());
    out["auto_sync_interval_secs"] = json!(auto.interval.map(|d| d.as_secs()));
    out["auto_sync_env_override"] = json!(auto.env_locked);
    out["last_auto_sync_skipped_reason"] = json!(auto.skipped_reason);
    out
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigRequest {
    enabled: bool,
    interval_secs: Option<u64>,
}

/// `POST /v1/rag/sync/config`: persists `daemon_rag_sync` into `config.json` and retunes the
/// live worker, so the new cadence applies at once. Replies with the `GET /v1/rag/sync` body.
pub(crate) fn respond_config(head: &Head<'_>, live: Option<&LiveServices>) -> Response {
    let Some(live) = live else {
        return error(503, "rag_unavailable");
    };
    let limits = fw_core::json::Limits {
        max_bytes: MAX_CONFIG_BODY_BYTES,
        ..Default::default()
    };
    let Some(request) = fw_core::json::parse_strict(head.body, limits)
        .ok()
        .and_then(|value| serde_json::from_value::<ConfigRequest>(value).ok())
        .filter(|_| head.query.is_none())
    else {
        return error(400, "invalid_request");
    };
    let interval = match (request.enabled, request.interval_secs) {
        (false, _) => None,
        (true, secs) => {
            let secs = secs.unwrap_or(DEFAULT_RAG_AUTO_SYNC_SECS);
            if !(MIN_RAG_AUTO_SYNC_SECS..=MAX_RAG_AUTO_SYNC_SECS).contains(&secs) {
                return error(400, "invalid_interval");
            }
            Some(Duration::from_secs(secs))
        }
    };
    if live.rag.as_ref().and_then(|r| r.sync_path()).is_none() {
        return error(503, "symbol_index_unavailable");
    }
    let Some(skill_dir) = live.skill_dir.as_deref() else {
        return error(503, "config_unavailable");
    };
    // Held across the file write so concurrent edits cannot interleave or reorder.
    let mut auto = lock(&live.sync.1);
    if auto.env_locked {
        return error(409, "auto_sync_env_override");
    }
    if let Err(code) = persist_config(skill_dir, interval) {
        return error(500, code);
    }
    auto.set_interval(interval);
    drop(auto);
    live.sync.2.notify_all();
    let job = lock(&live.sync.0);
    let out = report(&job, &live.sync);
    drop(job);
    json_response(200, &out)
}

/// Atomically rewrites `<skill_dir>/config.json` with the new `daemon_rag_sync` section and
/// every other key untouched. A missing file starts empty; an unreadable or non-object one is
/// left alone rather than overwritten.
fn persist_config(skill_dir: &Path, interval: Option<Duration>) -> Result<(), &'static str> {
    let path = skill_dir.join(CONFIG_FILE);
    let limits = fw_core::json::Limits::default();
    storage::verify_dir_no_reparse(skill_dir).map_err(|_| "config_unreadable")?;
    let mut config = match storage::read(&path, limits.max_bytes) {
        Ok(bytes) => fw_core::json::parse_config(&bytes, limits).map_err(|_| "config_invalid")?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(_) => return Err("config_unreadable"),
    };
    let root = config.as_object_mut().ok_or("config_invalid")?;
    let mut section = match root.remove(AUTO_SYNC_CONFIG_KEY) {
        Some(Value::Object(section)) => section,
        _ => Default::default(),
    };
    section.insert("enabled".into(), json!(interval.is_some()));
    // A leftover `interval_secs` would keep the ticker on, so it only exists while enabled.
    match interval {
        Some(interval) => section.insert("interval_secs".into(), json!(interval.as_secs())),
        None => section.remove("interval_secs"),
    };
    root.insert(AUTO_SYNC_CONFIG_KEY.into(), Value::Object(section));
    let bytes = serde_json::to_vec_pretty(&config).map_err(|_| "config_write_failed")?;
    storage::atomic(&path, &bytes, None).map_err(|_| "config_write_failed")
}

mod projects;
pub(crate) use projects::projects_changed;

enum Trigger {
    Manual,
    Timer,
    Projects,
}

/// The caller holds the job lock. Only manual requests bypass maintenance admission.
fn launch(
    job: &mut Job,
    state: &Arc<SyncJob>,
    path: PathBuf,
    fw_dir: Option<PathBuf>,
    store: RagPolicyStore,
    trigger: Trigger,
) -> Result<(), &'static str> {
    if crate::estop::active(store.state_dir()) {
        return Err(crate::estop::BLOCKED);
    }
    let permit = match trigger {
        Trigger::Manual => None,
        Trigger::Timer | Trigger::Projects => {
            let mut auto = lock(&state.1);
            let Some(permit) = auto.background.acquire() else {
                if matches!(trigger, Trigger::Projects) && !auto.retry_projects {
                    auto.retry_projects = true;
                    auto.generation += 1;
                    state.2.notify_all();
                }
                return Err(SKIP_PRESSURE);
            };
            Some(permit)
        }
    };
    let worker_state = Arc::clone(state);
    thread::Builder::new()
        .name("rag-sync".into())
        .spawn(move || {
            let state = worker_state;
            let result = std::panic::catch_unwind(|| {
                let _permit = permit;
                sync(&path, &store, &state, fw_dir.as_deref())
            }).unwrap_or(Err("worker_failed"));
            let mut job = state.0.lock().unwrap_or_else(|e| e.into_inner());
            if job.projects_pending {
                job.projects_pending = false;
                match launch(&mut job, &state, path, fw_dir, store, Trigger::Projects) {
                    Ok(()) => return,
                    Err(SKIP_PRESSURE) => lock(&state.1).skipped_reason = Some(SKIP_PRESSURE),
                    Err(reason) => {
                        job.running = false;
                        job.error = Some(reason);
                        return;
                    }
                }
            }
            job.running = false;
            match result {
                Ok(progress) => job.progress = progress,
                Err(err) => {
                    job.error = Some(err);
                    job.progress = Progress::default();
                }
            }
        }).map_err(|_| SKIP_WORKER_UNAVAILABLE)?;
    // Every sweep includes the latest project roots, including a manual sweep.
    let mut auto = lock(&state.1);
    if auto.retry_projects {
        auto.retry_projects = false;
        auto.generation += 1;
        auto.skipped_reason = None;
        state.2.notify_all();
    }
    *job = Job {
        id: job.id + 1,
        running: true,
        ..Job::default()
    };
    Ok(())
}

/// Auto-sync period from `FW_RAG_AUTO_SYNC_SECS` (wins when set) or `daemon_rag_sync`.
/// Off unless a positive `interval_secs` (or `enabled: true`, defaulting to 300 s) is given;
/// the period is clamped to `[MIN_RAG_AUTO_SYNC_SECS, MAX_RAG_AUTO_SYNC_SECS]`.
pub(crate) fn auto_sync_interval(config: &Value, env: Option<&str>) -> Option<Duration> {
    let section = &config[AUTO_SYNC_CONFIG_KEY];
    let secs = match env {
        Some(raw) => raw.trim().parse::<u64>().ok()?,
        None => match section["interval_secs"].as_u64() {
            Some(secs) => secs,
            None if section["enabled"] == Value::Bool(true) => DEFAULT_RAG_AUTO_SYNC_SECS,
            None => 0,
        },
    };
    (secs > 0)
        .then(|| Duration::from_secs(secs.clamp(MIN_RAG_AUTO_SYNC_SECS, MAX_RAG_AUTO_SYNC_SECS)))
}

impl SyncJob {
    /// Only share admission when a worker will retry blocked project changes.
    pub(crate) fn prepare_worker(
        &self,
        shared_state: bool,
        background: &crate::resource_telemetry::Background,
    ) -> bool {
        if shared_state {
            return false;
        }
        lock(&self.1).background = background.clone();
        true
    }

    /// Sets the live period (`None` = off), reports it from `GET /v1/rag/sync` and wakes the
    /// worker so the new cadence applies at once.
    pub(crate) fn set_auto_interval(&self, interval: Option<Duration>) {
        lock(&self.1).set_interval(interval);
        self.2.notify_all();
    }

    #[cfg(test)]
    pub(crate) fn report_interval_secs(&self) -> Option<u64> {
        lock(&self.1).interval.map(|d| d.as_secs())
    }

    /// Marks `FW_RAG_AUTO_SYNC_SECS` as controlling the cadence, so config edits are refused.
    pub(crate) fn lock_auto_interval_to_env(&self) {
        lock(&self.1).env_locked = true;
    }
}

/// Background thread that starts an incremental sync every live interval. It always runs
/// (idle while auto-sync is off) so a cadence set at runtime takes effect without a restart.
pub(crate) struct AutoSyncWorker {
    stop: Arc<AtomicBool>,
    state: Arc<SyncJob>,
    handle: Option<thread::JoinHandle<()>>,
}

impl AutoSyncWorker {
    /// `ram_pct` reads host RAM usage in percent (`None` = unreadable, which does not block).
    /// The cadence comes from `state` ([`SyncJob::set_auto_interval`]).
    pub(crate) fn spawn(
        state: Arc<SyncJob>,
        path: PathBuf,
        fw_dir: PathBuf,
        store: RagPolicyStore,
        ram_pct: impl Fn() -> Option<f64> + Send + 'static,
    ) -> std::io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let worker_state = Arc::clone(&state);
        let handle = thread::Builder::new()
            .name(AUTO_SYNC_THREAD_NAME.into())
            .spawn(move || {
                // The condvar wakes on shutdown and on every cadence change, so neither waits
                // for a tick. A sync that is still running is detached and never awaited here.
                let state = worker_state;
                let wait = |auto, timeout: Option<Duration>| match timeout {
                    Some(left) => state
                        .2
                        .wait_timeout(auto, left)
                        .unwrap_or_else(|e| e.into_inner())
                        .0,
                    None => state.2.wait(auto).unwrap_or_else(|e| e.into_inner()),
                };
                let mut auto = lock(&state.1);
                loop {
                    if worker_stop.load(Ordering::Relaxed) {
                        return;
                    }
                    let interval = if auto.retry_projects {
                        PROJECT_RETRY
                    } else if let Some(interval) = auto.interval {
                        interval
                    } else {
                        auto = wait(auto, None);
                        continue;
                    };
                    let generation = auto.generation;
                    let due = Instant::now() + interval;
                    let tick_due = loop {
                        if worker_stop.load(Ordering::Relaxed) {
                            return;
                        }
                        if auto.generation != generation {
                            break false;
                        }
                        let Some(left) = due.checked_duration_since(Instant::now()) else {
                            break true;
                        };
                        auto = wait(auto, Some(left));
                    };
                    if tick_due {
                        drop(auto);
                        auto_tick(&state, &path, &fw_dir, &store, &ram_pct);
                        auto = lock(&state.1);
                    }
                }
            })?;
        Ok(Self {
            stop,
            state,
            handle: Some(handle),
        })
    }

    pub(crate) fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Taking the lock orders this wakeup after the worker either saw `stop` or is waiting.
        drop(lock(&self.state.1));
        self.state.2.notify_all();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for AutoSyncWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// One tick: start a sync, or record why it was skipped. Never waits on a running sync.
fn auto_tick(
    state: &Arc<SyncJob>,
    path: &Path,
    fw_dir: &Path,
    store: &RagPolicyStore,
    ram_pct: &impl Fn() -> Option<f64>,
) {
    let skipped = if ram_pct().is_some_and(|pct| pct > RAG_AUTO_SYNC_MAX_RAM_PCT) {
        Some(SKIP_RAM_CEILING)
    } else {
        let mut job = state.0.lock().unwrap_or_else(|e| e.into_inner());
        if job.running {
            Some(SKIP_SYNC_RUNNING)
        } else {
            launch(
                &mut job,
                state,
                path.to_owned(),
                Some(fw_dir.to_owned()),
                store.clone(),
                Trigger::Timer,
            )
            .err()
        }
    };
    lock(&state.1).skipped_reason = skipped;
}

fn language(path: &Path) -> Option<&'static str> {
    Some(
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "rs" => "rust",
            "ts" | "tsx" => "typescript",
            "js" | "jsx" | "mjs" | "cjs" => "javascript",
            "kt" => "kotlin",
            "java" => "java",
            "py" => "python",
            "md" => "markdown",
            _ => return None,
        },
    )
}

#[derive(Debug)]
struct Symbol {
    name: String,
    kind: &'static str,
    signature: String,
    start: usize,
    end: usize,
}

fn clean(s: &str) -> String {
    let scrubbed = redact_string(&scrub_for_export(s, None));
    truncate_utf8_bytes(scrubbed.trim(), 512).to_owned()
}

fn ident(s: &str) -> Option<&str> {
    let name = s
        .trim_start()
        .split(|c: char| !c.is_alphanumeric() && !matches!(c, '_' | '$'))
        .next()?;
    (!name.is_empty() && !name.starts_with(|c: char| c.is_numeric())).then_some(name)
}

fn declaration<'a>(line: &'a str, lang: &str) -> Option<(&'static str, &'a str)> {
    let mut tail = line;
    if lang == "rust"
        && let Some(generic) = line.strip_prefix("impl<")
    {
        let (_, ty) = generic.split_once('>')?;
        return Some((
            "impl",
            ident(ty.rsplit_once(" for ").map_or(ty, |(_, ty)| ty))?,
        ));
    }
    let mut public = false;
    let mut exported = false;
    while let Some((word, rest)) = tail.split_once(char::is_whitespace) {
        let rest = rest.trim_start();
        let kind = match (lang, word) {
            ("rust", "fn") => "fn",
            ("rust", "struct") => "struct",
            ("rust", "enum") => "enum",
            ("rust", "trait") => "trait",
            ("rust", "mod") => "mod",
            ("rust", "const") if !rest.starts_with("fn ") => "const",
            ("rust", "impl") => {
                return Some((
                    "impl",
                    ident(rest.rsplit_once(" for ").map_or(rest, |(_, ty)| ty))?,
                ));
            }
            ("python", "def") => "def",
            ("javascript" | "typescript", "function") => "function",
            ("typescript" | "javascript", "const") if exported => "const",
            ("typescript" | "javascript", "type") => "type",
            ("typescript" | "javascript" | "kotlin" | "java", "interface") => "interface",
            ("typescript" | "javascript" | "kotlin" | "java" | "python", "class") => "class",
            ("kotlin", "object") => "object",
            ("kotlin", "fun") => "fun",
            (
                _,
                "export" | "default" | "declare" | "async" | "abstract" | "public" | "private"
                | "protected" | "static" | "final" | "open" | "override" | "internal" | "suspend"
                | "inline" | "data" | "sealed" | "pub" | "pub(crate)" | "pub(super)" | "unsafe"
                | "extern" | "const" | "synchronized",
            ) => {
                public |= word == "public";
                exported |= word == "export";
                tail = rest;
                continue;
            }
            _ => break,
        };
        return Some((kind, ident(rest.trim_start_matches('*'))?));
    }
    if public && lang == "java" {
        let prefix = tail.split_once('(')?.0;
        if !prefix.contains('=') {
            return Some(("method", ident(prefix.split_whitespace().last()?)?));
        }
    }
    None
}

// Blank quoted values and comments before recognizing declarations or counting braces.
#[derive(Default)]
struct Lexer {
    block: bool,
    quote: Option<char>,
    triple: bool,
}
impl Lexer {
    fn code(&mut self, line: &str, lang: &str) -> String {
        let mut result = String::new();
        let mut chars = line.chars();
        while let Some(c) = chars.next() {
            let rest = chars.as_str();
            if self.block {
                if c == '*' && rest.starts_with('/') {
                    chars.next();
                    self.block = false;
                }
            } else if let Some(q) = self.quote {
                if c == '\\' {
                    chars.next();
                } else if c == q && (!self.triple || rest.chars().take(2).eq([q, q])) {
                    if self.triple {
                        chars.next();
                        chars.next();
                    }
                    self.quote = None;
                    self.triple = false;
                }
            } else if (lang == "python" && c == '#')
                || (lang != "python" && c == '/' && rest.starts_with('/'))
            {
                break;
            } else if lang != "python" && c == '/' && rest.starts_with('*') {
                self.block = true;
                chars.next();
                result.push(' ');
            } else if matches!(c, '"' | '`' | '\'')
                && !(lang == "rust" && c == '\'' && rest.chars().nth(1) != Some('\''))
            {
                self.quote = Some(c);
                self.triple = rest.chars().take(2).eq([c, c]);
                if self.triple {
                    chars.next();
                    chars.next();
                }
                result.push(' ');
            } else {
                result.push(c);
            }
        }
        if !self.triple && self.quote != Some('`') {
            self.quote = None;
        }
        result
    }
}

fn extract(text: &str, lang: &str, limit: usize) -> rusqlite::Result<Vec<Symbol>> {
    let mut out: Vec<Symbol> = Vec::new();
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let mut depth = 0usize;
    let mut lexer = Lexer::default();
    let mut last = 0;
    for (i, raw) in text.lines().enumerate() {
        last = i + 1;
        let py = lang == "python";
        let code = lexer.code(raw, lang);
        let line = code.trim();
        if line.len() > 8192 {
            continue;
        }
        if line.is_empty() {
            continue;
        }
        let indent = code.len() - code.trim_start().len();
        let level = indent;
        let decl = declaration(line, lang);
        if py {
            while stack.last().is_some_and(|&(n, _)| level <= n) {
                let (_, id) = stack.pop().unwrap();
                out[id].end = i;
            }
        }
        if let Some((kind, name)) = decl
            && !name.is_empty()
        {
            if out.len() >= limit {
                return Err(rusqlite::Error::InvalidQuery);
            }
            let signature = line.split(['{', ';', '=']).next().unwrap_or(line);
            if py {
                stack.push((level, out.len()));
            } else if line.contains('{')
                || (!line.contains([';', '=']) && !matches!(kind, "const" | "type"))
            {
                stack.push((depth, out.len()));
            }
            out.push(Symbol {
                name: clean(name),
                kind,
                signature: clean(signature),
                start: last,
                end: last,
            });
        }
        if !py {
            for c in line.chars() {
                if c == '{' {
                    depth += 1;
                }
                if c == '}' {
                    depth = depth.saturating_sub(1);
                    while stack.last().is_some_and(|&(n, _)| depth <= n) {
                        let (_, id) = stack.pop().unwrap();
                        out[id].end = last;
                    }
                }
            }
        }
    }
    if lang == "python" {
        for (_, id) in stack {
            out[id].end = last;
        }
    }
    Ok(out)
}

pub(crate) mod documents;
mod markdown;
#[cfg(test)]
mod document_tests;
mod purge;
use purge::remove;

mod sweep;
use sweep::sync;
pub(crate) use sweep::reindex;

fn io_error(err: std::io::Error) -> rusqlite::Error {
    rusqlite::Error::ToSqlConversionFailure(Box::new(err))
}

#[cfg(test)]
pub(crate) struct Fixture(pub std::path::PathBuf);

#[cfg(test)]
impl Fixture {
    pub(crate) fn new() -> Self {
        // Windows temp lives under AppData, deliberately outside the scan boundary.
        let fixture = Fixture(
            std::env::current_dir()
                .unwrap()
                .join(format!(".sync-test-{}", storage::nonce().unwrap())),
        );
        fs::create_dir(&fixture.0).unwrap();
        fixture
    }
}

#[cfg(test)]
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod retrieval;

#[cfg(test)]
mod withdrawal;

#[cfg(test)]
mod tests;
