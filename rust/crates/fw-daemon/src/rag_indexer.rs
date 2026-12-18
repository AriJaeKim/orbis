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
        if launch(&mut job, &live.sync, path, live.fw_dir.clone(), store).is_err() {
            return error(503, "worker_unavailable");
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
        Ok(bytes) => fw_core::json::parse_strict(&bytes, limits).map_err(|_| "config_invalid")?,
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

/// Starts a detached `rag-sync` worker; the caller holds the job lock and has checked `!running`.
mod projects;
pub(crate) use projects::projects_changed;

fn launch(
    job: &mut Job,
    state: &Arc<SyncJob>,
    path: PathBuf,
    fw_dir: Option<PathBuf>,
    store: RagPolicyStore,
) -> std::io::Result<()> {
    let state = Arc::clone(state);
    thread::Builder::new()
        .name("rag-sync".into())
        .spawn(move || {
            let result = std::panic::catch_unwind(|| sync(&path, &store, &state, fw_dir.as_deref()))
                .unwrap_or(Err("worker_failed"));
            let mut job = state.0.lock().unwrap_or_else(|e| e.into_inner());
            if job.projects_pending {
                job.projects_pending = false;
                if launch(&mut job, &state, path, fw_dir, store).is_ok() {
                    return;
                }
                job.running = false;
                job.error = Some("worker_unavailable");
                return;
            }
            job.running = false;
            match result {
                Ok(progress) => job.progress = progress,
                Err(err) => {
                    job.error = Some(err);
                    job.progress = Progress::default();
                }
            }
        })?;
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
                    let Some(interval) = auto.interval else {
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
            )
            .err()
            .map(|_| SKIP_WORKER_UNAVAILABLE)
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

fn sync(
    path: &Path,
    store: &RagPolicyStore,
    state: &SyncJob,
    fw_dir: Option<&Path>,
) -> Result<Progress, &'static str> {
    let deadline = Instant::now() + SYNC_TIMEOUT;
    let policy = purge::Policy::load(store)?;
    let mut progress = Progress::default();

    let docs = path.with_file_name("docs.sqlite3");
    if path == docs {
        progress.files_pruned = purge::documents(
            &docs,
            &Default::default(),
            &BTreeSet::new(),
            deadline,
            &policy,
            fw_dir,
        )?;
        return Ok(progress);
    }
    let (removed, pending) = crate::rag_rebuild::sync_index(path, deadline, |tx| {
        progress = Progress::default();
        let mut entries = 0;
        let mut bytes = 0;
        let mut last_report = Instant::now();
        policy.revalidate()?;
        projects::register(tx, store.state_dir(), &policy)?;
        let repos = file_policy::registered_roots(tx, "repos")?;
        let edges: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='edges')",
            [],
            |r| r.get(0),
        )?;
        if edges {
            tx.execute_batch("CREATE INDEX IF NOT EXISTS edges_source ON edges(repo,caller_file)")?;
        }
        let mut document_schema_ready = false;
        let vectors = purge::capture(tx, "symbols", "repo")?;
        let mut insert_file = tx.prepare(
            "INSERT INTO files(repo,file,language,sha,mtime_ns,size,is_test) VALUES(?,?,?,?,?,?,?)",
        )?;
        let mut insert = tx.prepare(
            "INSERT INTO symbols(repo,file,name,qualname,kind,start_line,end_line,signature,is_private,is_test,sha,name_words)
             VALUES(?1,?2,?3,?3,?4,?5,?6,?7,?8,?9,?10,?3)"
        )?;
        let mut project = tx.prepare(
            "INSERT INTO symbols_fts(rowid,name,signature,doc_summary,path)
             SELECT id,name_words,signature,doc_summary,file FROM symbols WHERE repo COLLATE BINARY=? AND file COLLATE BINARY=?",
        )?;
        for (repo, root) in &repos {
            if storage::verify_dir_no_reparse(root).is_err() {
                // Skip a replaced root, but retain the rollback guard for unsafe ancestors.
                if let Some(parent) = root.parent() {
                    storage::verify_dir_no_reparse(parent).map_err(io_error)?;
                }
                continue;
            }
            if !root.try_exists().map_err(io_error)? {
                continue;
            }
            let allowed = |p: &Path| policy.allows(p, root);
            let mut old = tx
                .prepare("SELECT file,sha FROM files WHERE repo COLLATE BINARY=? LIMIT ?")?
                .query_map(params![repo, (MAX_ENTRIES + 1) as i64], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<HashMap<_, _>>>()?;
            if old.len() > MAX_ENTRIES {
                return Err(rusqlite::Error::InvalidQuery);
            }
            let mut current_docs = None;
            let mut dirs = Vec::new();
            if allowed(root)? {
                dirs.push(root.to_owned());
            }
            while let Some(dir) = dirs.pop() {
                if !allowed(&dir)? {continue;}
                storage::verify_dir_no_reparse(&dir).map_err(io_error)?;
                for entry in fs::read_dir(&dir).map_err(io_error)? {
                    entries += 1;
                    if entries > MAX_ENTRIES || Instant::now() >= deadline {
                        return Err(rusqlite::Error::InvalidQuery);
                    }
                    let path = entry.map_err(io_error)?.path();
                    if !allowed(&path)? {
                        continue;
                    }
                    let meta = fs::symlink_metadata(&path).map_err(io_error)?;
                    if storage::is_reparse_or_symlink(&meta) {
                        continue;
                    }
                    if meta.is_dir() {
                        dirs.push(path);
                        continue;
                    }
                    let Some(lang) = language(&path) else {
                        continue;
                    };
                    if !meta.is_file() || meta.len() > MAX_FILE as u64 {
                        continue;
                    }
                    let file = path
                        .strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/");
                    let data = storage::read(&path, MAX_FILE).map_err(io_error)?;
                    if !allowed(&path)? || !storage::regular_exists_no_follow(&path).map_err(io_error)?
                    {
                        continue;
                    }
                    bytes += data.len();
                    if bytes > MAX_BYTES {
                        return Err(rusqlite::Error::InvalidQuery);
                    }
                    progress.files_scanned += 1;
                    progress.languages.insert(lang);
                    if progress.files_scanned == 1
                        || last_report.elapsed() >= Duration::from_millis(100)
                    {
                        state.0.lock().unwrap_or_else(|e| e.into_inner()).progress =
                            progress.clone();
                        last_report = Instant::now();
                    }
                    let hash = format!("blake3:{}", blake3::hash(&data).to_hex());
                    if lang == "markdown" && !document_schema_ready {
                        documents::ensure_schema(tx)?;
                        document_schema_ready = true;
                    }
                    if lang == "markdown" && current_docs.is_none() {
                        current_docs = Some(documents::current(tx, repo)?);
                    }
                    if old.get(&file) == Some(&hash)
                        && (lang != "markdown"
                            || current_docs.as_ref().and_then(|d| d.get(&file)) == Some(&hash))
                    {
                        old.remove(&file);
                        progress.files_skipped_unchanged += 1;
                        continue;
                    }
                    let Ok(text) = std::str::from_utf8(&data) else {
                        continue;
                    };
                    if text.contains('\0') {
                        continue;
                    }
                    if old.remove(&file).is_some() {
                        remove(tx, repo, &file, edges)?;
                    }
                    let remaining = MAX_SYMBOLS - progress.symbols_indexed;
                    let symbols = if lang == "markdown" {
                        documents::index(tx, repo, &file, &hash, text, remaining)?
                    } else {
                        extract(text, lang, remaining)?
                    };
                    let test = file.split('/').any(|part| {
                        matches!(part, "test" | "tests")
                            || part.starts_with("test_")
                            || part.contains(".test.")
                            || part.ends_with("_test.py")
                    });
                    let modified = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map_or(0, |d| d.as_nanos() as i64);
                    insert_file.execute(params![
                        repo,
                        file,
                        lang,
                        hash,
                        modified,
                        data.len() as i64,
                        test
                    ])?;
                    progress.files_updated += 1;
                    progress.symbols_indexed += symbols.len();
                    for sym in symbols {
                        insert.execute(params![
                            repo,
                            file,
                            sym.name,
                            sym.kind,
                            sym.start as i64,
                            sym.end as i64,
                            sym.signature,
                            sym.name.starts_with('_'),
                            test,
                            hash
                        ])?;
                    }
                    project.execute(params![repo, file])?;
                }
            }
            // Only prune after successfully enumerating this entire repository.
            for file in old.keys() {
                let target = root.join(file);
                // A failed probe aborts enumeration above. Remaining supported
                // files are absent or excluded, including below redirects.
                if language(Path::new(file)).is_some()
                    || !allowed(&target)?
                    || (Path::new(file).components().all(|c| matches!(c, std::path::Component::Normal(_)))
                        && storage::verify_parent_no_reparse(&target).is_ok()
                        && !storage::regular_exists_no_follow(&target).map_err(io_error)?)
                {
                    remove(tx, repo, file, edges)?;
                    progress.files_pruned += 1;
                }
            }
        }
        let (pruned, removed) = purge::unregistered(tx, edges)?;
        progress.files_pruned += pruned;
        let pending = vectors && purge::stage_vectors(tx, "symbols", "repo")?;
        policy.revalidate()?;
        #[cfg(test)]
        if let Some(change) = document_tests::AFTER_DISCOVERY.take() {
            change();
        }
        Ok((removed, pending))
    })?;
    let documents = purge::sync_documents(path, &docs, &removed, deadline, &policy, fw_dir);
    if pending {
        purge::prune_vectors(path, deadline, true, fw_dir)?;
    }
    progress.files_pruned += documents?;
    Ok(progress)
}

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
mod tests {
    use super::*;

    #[test]
    fn extracts_supported_declarations_without_bodies_or_comment_examples() {
        for (ext, src, names) in [
            (
                "rs",
                "/*\nfn hidden() {}\n*/\npub(crate) async fn run() {\n let s = \"}\";\n}\nstruct S;\nenum E {}\ntrait T {}\nimpl T for S {}\nmod m;\nconst N: usize = 2;",
                "run S E T S m N",
            ),
            (
                "ts",
                "export interface User {}\nexport type Id = string;\nexport const get = () => 1;",
                "User Id get",
            ),
            ("tsx", "export default function Page() {}", "Page"),
            (
                "js",
                "export async function load() {}\nclass Model {}",
                "load Model",
            ),
            ("mjs", "export const size = 3;", "size"),
            ("jsx", "function View() {}", "View"),
            ("cjs", "class Service {}", "Service"),
            (
                "kt",
                "data class Card(val id: Int)\ninterface Store {}\nobject Api {\n suspend fun fetch() {}\n}",
                "Card Store Api fetch",
            ),
            (
                "java",
                "public class App {\n public static void run() {}\n}\npublic interface Service {}",
                "App run Service",
            ),
            (
                "py",
                "class Box:\n    async def read(self):\n        pass\ndef start(): pass",
                "Box read start",
            ),
        ] {
            let lang = language(Path::new(&format!("source.{ext}"))).unwrap();
            let found = extract(src, lang, 100).unwrap();
            assert_eq!(
                found
                    .iter()
                    .map(|s| s.name.as_str())
                    .collect::<Vec<_>>()
                    .join(" "),
                names,
                "{ext}"
            );
            assert!(found.iter().all(|s| s.start <= s.end));
            match ext {
                "rs" => assert_eq!((found[0].start, found[0].end, found[0].kind), (4, 6, "fn")),
                "py" => assert_eq!((found[0].end, found[1].end), (3, 3)),
                _ => {}
            }
        }
    }

    #[test]
    fn incremental_sync_preserves_unchanged_rows_and_prunes_fts() {
        let fixture = Fixture::new();
        let root = &fixture.0;
        let state = storage::tests::temp_root("sync-index");
        let store = RagPolicyStore::new(&state);
        let path = state.join("symbols.sqlite3");
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(crate::rag_sqlite::tests::SYMBOL_SCHEMA)
            .unwrap();
        db.execute(
            "INSERT INTO repos VALUES('demo',?)",
            [root.to_str().unwrap()],
        )
        .unwrap();
        let job = SyncJob::default();
        let run = || sync(&path, &store, &job, None).unwrap();
        fs::write(root.join("one.rs"), "pub fn before() {}").unwrap();
        fs::write(
            root.join("two.py"),
            "def safe(token='sentinel_private_value'): pass",
        )
        .unwrap();
        for name in [
            ".git",
            "node_modules",
            "dist",
            "build",
            "target",
            "venvs",
            "backups",
            "private",
        ] {
            fs::create_dir(root.join(name)).unwrap();
            fs::write(root.join(name).join("secret.md"), "# Hidden").unwrap();
        }
        fs::write(state.join("outside.md"), "# Outside").unwrap();
        storage::tests::create_dir_redirect(&root.join("redirect"), &state).unwrap();
        let exclude = |paths: Vec<std::path::PathBuf>| {
            fs::write(
                store.policy_path(),
                json!({"schema_version":1,"excluded_paths":paths}).to_string(),
            )
            .unwrap()
        };
        exclude(vec![root.join("private")]);
        let first = run();
        assert_eq!((first.files_updated, first.symbols_indexed), (2, 2));
        assert_eq!(first.languages, BTreeSet::from(["python", "rust"]));
        let hits = |q: &str| {
            db.query_row(
                "SELECT count(*) FROM symbols_fts WHERE symbols_fts MATCH ?",
                [q],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
        };
        assert_eq!(hits("before"), 1);
        assert_eq!(hits("sentinel"), 0);
        db.execute("UPDATE symbols SET in_degree=42 WHERE name='safe'", [])
            .unwrap();
        let second = run();
        assert_eq!(
            (
                second.files_updated,
                second.files_skipped_unchanged,
                second.symbols_indexed
            ),
            (0, 2, 0)
        );
        fs::write(root.join("one.rs"), "pub fn afters() {}").unwrap();
        // Reject a replacement after its old FTS row has been removed.
        db.execute_batch(
            "CREATE UNIQUE INDEX force_failure ON symbols((1)) WHERE name='afters' OR name='safe'",
        )
        .unwrap();
        assert!(sync(&path, &store, &job, None).is_err());
        assert_eq!((hits("before"), hits("afters")), (1, 0));
        db.execute_batch("DROP INDEX force_failure").unwrap();
        assert_eq!(run().files_updated, 1);
        assert_eq!((hits("before"), hits("afters")), (0, 1));
        assert_eq!(
            db.query_row("SELECT in_degree FROM symbols WHERE name='safe'", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            42
        );
        fs::remove_file(root.join("one.rs")).unwrap();
        exclude(vec![root.join("private"), root.join("two.py")]);
        assert_eq!(run().files_pruned, 2);
        assert_eq!((hits("afters"), hits("safe")), (0, 0));
        for table in ["files", "symbols", "symbols_fts"] {
            assert_eq!(
                db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                    .get::<_, i64>(0))
                    .unwrap(),
                0
            );
        }
    }

    const TEST_WAIT: Duration = Duration::from_secs(10);
    const TEST_TICK: Duration = Duration::from_millis(40);
    const TEST_POLL: Duration = Duration::from_millis(5);

    pub(super) struct AutoFixture {
        _fixture: Fixture,
        pub(super) root: PathBuf,
        pub(super) path: PathBuf,
        pub(super) fw_dir: PathBuf,
        pub(super) store: RagPolicyStore,
        pub(super) state: Arc<SyncJob>,
    }

    impl AutoFixture {
        pub(super) fn new(label: &str) -> Self {
            let fixture = Fixture::new();
            let dir = storage::tests::temp_root(label);
            let path = dir.join("symbols.sqlite3");
            let db = rusqlite::Connection::open(&path).unwrap();
            db.execute_batch(crate::rag_sqlite::tests::SYMBOL_SCHEMA)
                .unwrap();
            let root = fixture.0.clone();
            db.execute("INSERT INTO repos VALUES('demo',?)", [root.to_str().unwrap()])
                .unwrap();
            Self {
                _fixture: fixture,
                root,
                path,
                fw_dir: dir.join("fw"),
                store: RagPolicyStore::new(&dir),
                state: Arc::default(),
            }
        }

        pub(super) fn sync(&self) -> Result<Progress, &'static str> {
            sync(&self.path, &self.store, &self.state, Some(&self.fw_dir))
        }

        fn worker(&self, interval: Duration, ram: Option<f64>) -> AutoSyncWorker {
            self.state.set_auto_interval(Some(interval));
            AutoSyncWorker::spawn(
                Arc::clone(&self.state),
                self.path.clone(),
                self.fw_dir.clone(),
                self.store.clone(),
                move || ram,
            )
            .unwrap()
        }

        fn tick(&self, ram: Option<f64>) {
            auto_tick(&self.state, &self.path, &self.fw_dir, &self.store, &move || ram);
        }

        fn job(&self) -> (u64, bool, Progress) {
            let job = self.state.0.lock().unwrap();
            (job.id, job.running, job.progress.clone())
        }

        fn skipped(&self) -> Option<&'static str> {
            self.state.1.lock().unwrap().skipped_reason
        }

        pub(super) fn files(&self) -> i64 {
            let db = rusqlite::Connection::open(&self.path).unwrap();
            db.busy_timeout(TEST_WAIT).unwrap();
            db.query_row("SELECT count(*) FROM files", [], |r| r.get(0))
                .unwrap()
        }

        fn wait(&self, what: &str, done: impl Fn(&Self) -> bool) {
            let deadline = Instant::now() + TEST_WAIT;
            while !done(self) {
                assert!(Instant::now() < deadline, "timed out waiting for {what}");
                thread::sleep(TEST_POLL);
            }
        }

        /// Waits for a finished job that scanned `skipped` unchanged files and updated none.
        fn wait_unchanged_tick(&self, skipped: usize) {
            self.wait("an unchanged tick", |f| {
                let (id, running, progress) = f.job();
                id > 0
                    && !running
                    && progress.files_updated == 0
                    && progress.files_skipped_unchanged == skipped
            });
        }
    }

    #[test]
    fn auto_sync_indexes_new_files_then_skips_unchanged_on_later_ticks() {
        let fx = AutoFixture::new("auto-sync-schedule");
        let mut worker = fx.worker(TEST_TICK, Some(10.0));
        thread::sleep(TEST_TICK / 2);
        assert_eq!(fx.job().0, 0, "nothing runs before the first interval");
        fs::write(fx.root.join("one.rs"), "pub fn first() {}").unwrap();
        fx.wait("first file indexed", |f| f.files() == 1);
        fx.wait_unchanged_tick(1);
        fs::write(fx.root.join("two.py"), "def second(): pass").unwrap();
        fx.wait("new file indexed", |f| f.files() == 2);
        fx.wait_unchanged_tick(2);
        worker.shutdown();
        // A periodic tick can legitimately skip while the previous scan is still running.
        // Check the skip reason after an uncontended tick with the timer stopped.
        fx.wait("idle indexer", |f| !f.job().1);
        fx.tick(Some(10.0));
        assert_eq!(fx.skipped(), None);
        fx.wait_unchanged_tick(2);
    }

    #[test]
    fn auto_sync_skips_above_ram_ceiling_and_recovers() {
        let fx = AutoFixture::new("auto-sync-ram");
        fs::write(fx.root.join("one.rs"), "pub fn first() {}").unwrap();
        let mut worker = fx.worker(TEST_TICK, Some(RAG_AUTO_SYNC_MAX_RAM_PCT + 5.0));
        fx.wait("ram skip", |f| f.skipped() == Some("ram_ceiling"));
        assert_eq!((fx.job().0, fx.files()), (0, 0), "no sync was started");
        worker.shutdown();
        // The ceiling is exclusive, an unreadable sample does not block, and a started
        // sync clears the recorded reason.
        fx.tick(Some(RAG_AUTO_SYNC_MAX_RAM_PCT + 0.1));
        assert_eq!((fx.skipped(), fx.job().0), (Some("ram_ceiling"), 0));
        fx.tick(Some(RAG_AUTO_SYNC_MAX_RAM_PCT));
        assert_eq!((fx.skipped(), fx.job().0), (None, 1));
        fx.wait("sync finish", |f| !f.job().1);
        assert_eq!(fx.files(), 1);
        fx.tick(None);
        assert_eq!((fx.skipped(), fx.job().0), (None, 2));
    }

    #[test]
    fn auto_sync_skips_while_a_sync_runs_and_stops_promptly() {
        let fx = AutoFixture::new("auto-sync-busy");
        fx.state.0.lock().unwrap().running = true;
        let mut worker = fx.worker(TEST_TICK, Some(10.0));
        fx.wait("busy skip", |f| f.skipped() == Some("sync_running"));
        assert_eq!(fx.job().0, 0, "the running job was left alone");
        let started = Instant::now();
        worker.shutdown();
        assert!(started.elapsed() < Duration::from_secs(2));
        // Even a far-off tick is interrupted immediately.
        let mut idle = fx.worker(Duration::from_secs(MAX_RAG_AUTO_SYNC_SECS), Some(10.0));
        let started = Instant::now();
        idle.shutdown();
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(fx.job().0, 0);
    }

    #[test]
    fn auto_sync_config_is_off_by_default_and_clamped() {
        let secs = |config: Value, env: Option<&str>| {
            auto_sync_interval(&config, env).map(|d| d.as_secs())
        };
        assert_eq!(secs(json!({}), None), None);
        assert_eq!(secs(Value::Null, None), None);
        assert_eq!(secs(json!({"daemon_rag_sync": {"enabled": false}}), None), None);
        assert_eq!(secs(json!({"daemon_rag_sync": {"interval_secs": 0}}), None), None);
        assert_eq!(secs(json!({"daemon_rag_sync": {"interval_secs": "90"}}), None), None);
        assert_eq!(secs(json!({"daemon_rag_sync": {"enabled": true}}), None), Some(300));
        let interval = |n: u64| json!({"daemon_rag_sync": {"interval_secs": n}});
        assert_eq!(secs(interval(1), None), Some(MIN_RAG_AUTO_SYNC_SECS));
        assert_eq!(secs(interval(600), None), Some(600));
        assert_eq!(secs(interval(u64::MAX), None), Some(MAX_RAG_AUTO_SYNC_SECS));
        // The env var wins when set; zero or garbage turns auto-sync off.
        assert_eq!(secs(interval(600), Some(" 120 ")), Some(120));
        assert_eq!(secs(json!({}), Some("5")), Some(MIN_RAG_AUTO_SYNC_SECS));
        assert_eq!(secs(json!({}), Some("999999")), Some(MAX_RAG_AUTO_SYNC_SECS));
        assert_eq!(secs(interval(600), Some("0")), None);
        assert_eq!(secs(interval(600), Some("soon")), None);
        assert_eq!(secs(interval(600), Some("")), None);
        let state = SyncJob::default();
        let report = |s: &SyncJob| {
            let auto = s.1.lock().unwrap();
            (auto.interval.map(|d| d.as_secs()), auto.skipped_reason)
        };
        assert_eq!(report(&state), (None, None));
        state.set_auto_interval(Some(Duration::from_secs(300)));
        assert_eq!(report(&state), (Some(300), None));
    }

    #[test]
    fn live_cadence_changes_enable_retune_and_disable_the_running_worker() {
        let fx = AutoFixture::new("auto-sync-live");
        let mut worker = AutoSyncWorker::spawn(
            Arc::clone(&fx.state),
            fx.path.clone(),
            fx.fw_dir.clone(),
            fx.store.clone(),
            || Some(10.0),
        )
        .unwrap();
        thread::sleep(TEST_TICK * 3);
        assert_eq!(fx.job().0, 0, "an idle worker never syncs while auto-sync is off");
        // Off -> on wakes the idle worker.
        fx.state.set_auto_interval(Some(TEST_TICK));
        fx.wait("first tick after enabling", |f| f.job().0 > 0);
        // On -> off stops further ticks (a tick already in flight may still finish).
        fx.state.set_auto_interval(None);
        fx.wait("in-flight sync finish", |f| !f.job().1);
        let stopped_at = fx.job().0;
        thread::sleep(TEST_TICK * 4);
        assert_eq!(fx.job().0, stopped_at, "disabled worker must not start syncs");
        assert_eq!(fx.skipped(), None);
        // A far-off cadence is abandoned at once when retuned to a short one.
        fx.state.set_auto_interval(Some(Duration::from_secs(MAX_RAG_AUTO_SYNC_SECS)));
        thread::sleep(TEST_TICK * 2);
        assert_eq!(fx.job().0, stopped_at);
        fx.state.set_auto_interval(Some(TEST_TICK));
        fx.wait("tick after retune", |f| f.job().0 > stopped_at);
        let started = Instant::now();
        worker.shutdown();
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    fn config_fixture(label: &str, raw: Option<&str>) -> PathBuf {
        let dir = storage::tests::temp_root(label);
        if let Some(raw) = raw {
            fs::write(dir.join(CONFIG_FILE), raw).unwrap();
        }
        dir
    }

    fn read_config(dir: &Path) -> Value {
        serde_json::from_slice(&fs::read(dir.join(CONFIG_FILE)).unwrap()).unwrap()
    }

    #[test]
    fn persist_config_keeps_other_keys_and_drops_a_stale_interval() {
        let dir = config_fixture(
            "auto-sync-persist",
            Some(r#"{"daemon_http":{"enabled":true,"port":7777},"daemon_rag_sync":{"interval_secs":600,"note":"mine"},"z":[1,2]}"#),
        );
        persist_config(&dir, Some(Duration::from_secs(900))).unwrap();
        let on = read_config(&dir);
        assert_eq!(on["daemon_http"], json!({"enabled": true, "port": 7777}));
        assert_eq!(on["z"], json!([1, 2]));
        assert_eq!(
            on["daemon_rag_sync"],
            json!({"interval_secs": 900, "note": "mine", "enabled": true})
        );
        assert_eq!(auto_sync_interval(&on, None), Some(Duration::from_secs(900)));
        persist_config(&dir, None).unwrap();
        let off = read_config(&dir);
        assert_eq!(off["daemon_rag_sync"], json!({"note": "mine", "enabled": false}));
        assert_eq!(off["daemon_http"], on["daemon_http"]);
        assert_eq!(auto_sync_interval(&off, None), None, "off must survive a restart");
        let leftovers = fs::read_dir(&dir).unwrap().filter_map(Result::ok).count();
        assert_eq!(leftovers, 1, "the temp file was renamed away");
    }

    #[test]
    fn persist_config_creates_a_missing_file_and_never_clobbers_a_bad_one() {
        let fresh = config_fixture("auto-sync-fresh", None);
        persist_config(&fresh, Some(Duration::from_secs(60))).unwrap();
        assert_eq!(
            read_config(&fresh),
            json!({"daemon_rag_sync": {"enabled": true, "interval_secs": 60}})
        );
        for raw in ["{broken", "[1]", r#"{"a":1,"a":2}"#] {
            let dir = config_fixture("auto-sync-bad", Some(raw));
            assert_eq!(persist_config(&dir, None), Err("config_invalid"), "{raw}");
            assert_eq!(fs::read_to_string(dir.join(CONFIG_FILE)).unwrap(), raw);
        }
    }
}
