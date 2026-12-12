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
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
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
const MAX_FILE: usize = 4 * 1024 * 1024;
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

/// Manual/auto sync job state plus the daemon-lifetime auto-sync ticker status.
#[derive(Default)]
pub(crate) struct SyncJob(Mutex<Job>, Mutex<AutoStatus>);
/// What `GET /v1/rag/sync` reports about the ticker; unlike `Job` it survives new runs.
#[derive(Default)]
struct AutoStatus {
    interval_secs: Option<u64>,
    skipped_reason: Option<&'static str>,
}
#[derive(Default)]
struct Job {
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
            .and_then(|r| r.symbol_rebuild_path())
            .map(Path::to_owned)
        else {
            return error(503, "symbol_index_unavailable");
        };
        let Some(store) = policy.cloned() else {
            return error(503, "policy_unavailable");
        };
        if launch(&mut job, &live.sync, path, store).is_err() {
            return error(503, "worker_unavailable");
        }
    }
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
    drop(job);
    let auto = live.sync.1.lock().unwrap_or_else(|e| e.into_inner());
    out["auto_sync_enabled"] = json!(auto.interval_secs.is_some());
    out["auto_sync_interval_secs"] = json!(auto.interval_secs);
    out["last_auto_sync_skipped_reason"] = json!(auto.skipped_reason);
    json_response(200, &out)
}

/// Starts a detached `rag-sync` worker; the caller holds the job lock and has checked `!running`.
fn launch(
    job: &mut Job,
    state: &Arc<SyncJob>,
    path: PathBuf,
    store: RagPolicyStore,
) -> std::io::Result<()> {
    let state = Arc::clone(state);
    thread::Builder::new()
        .name("rag-sync".into())
        .spawn(move || {
            let result = std::panic::catch_unwind(|| sync(&path, &store, &state))
                .unwrap_or(Err("worker_failed"));
            let mut job = state.0.lock().unwrap_or_else(|e| e.into_inner());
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
    /// Records the configured period so `GET /v1/rag/sync` can report it (`None` = disabled).
    pub(crate) fn set_auto_interval(&self, interval: Option<Duration>) {
        self.1
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .interval_secs = interval.map(|d| d.as_secs());
    }
}

/// Opt-in background thread that starts an incremental sync every `interval`.
pub(crate) struct AutoSyncWorker {
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl AutoSyncWorker {
    /// `ram_pct` reads host RAM usage in percent (`None` = unreadable, which does not block).
    pub(crate) fn spawn(
        state: Arc<SyncJob>,
        path: PathBuf,
        store: RagPolicyStore,
        interval: Duration,
        ram_pct: impl Fn() -> Option<f64> + Send + 'static,
    ) -> std::io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let handle = thread::Builder::new()
            .name(AUTO_SYNC_THREAD_NAME.into())
            .spawn(move || {
                // `park_timeout` returns early on `unpark`, so shutdown never waits for a tick.
                // A sync that is still running is detached and never awaited here.
                loop {
                    let due = Instant::now() + interval;
                    while let Some(left) = due.checked_duration_since(Instant::now()) {
                        if worker_stop.load(Ordering::Relaxed) {
                            return;
                        }
                        thread::park_timeout(left);
                    }
                    if worker_stop.load(Ordering::Relaxed) {
                        return;
                    }
                    auto_tick(&state, &path, &store, &ram_pct);
                }
            })?;
        Ok(Self {
            stop,
            handle: Some(handle),
        })
    }

    pub(crate) fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            handle.thread().unpark();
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
            launch(&mut job, state, path.to_owned(), store.clone())
                .err()
                .map(|_| SKIP_WORKER_UNAVAILABLE)
        }
    };
    state.1.lock().unwrap_or_else(|e| e.into_inner()).skipped_reason = skipped;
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
    let mut fence = None;
    let mut last = 0;
    for (i, raw) in text.lines().enumerate() {
        last = i + 1;
        let md = lang == "markdown";
        let py = lang == "python";
        let code = if md {
            raw.to_owned()
        } else {
            lexer.code(raw, lang)
        };
        let line = code.trim();
        if line.len() > 8192 {
            continue;
        }
        if line.is_empty() {
            continue;
        }
        let indent = code.len() - code.trim_start().len();
        let (level, decl) = if md {
            if line.starts_with("```") || line.starts_with("~~~") {
                if fence == Some(line.as_bytes()[0]) {
                    fence = None;
                } else if fence.is_none() {
                    fence = Some(line.as_bytes()[0]);
                }
                continue;
            }
            if fence.is_some() {
                continue;
            }
            let Some((hash, title)) = line.split_once(char::is_whitespace) else {
                continue;
            };
            if !matches!(hash, "#" | "##" | "###") {
                continue;
            }
            (hash.len(), Some(("heading", title.trim())))
        } else {
            (indent, declaration(line, lang))
        };
        if md || py {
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
            let signature = if md {
                line
            } else {
                line.split(['{', ';', '=']).next().unwrap_or(line)
            };
            if md || py {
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
        if !md && !py {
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
    if matches!(lang, "python" | "markdown") {
        for (_, id) in stack {
            out[id].end = last;
        }
    }
    Ok(out)
}

fn sync(path: &Path, store: &RagPolicyStore, state: &SyncJob) -> Result<Progress, &'static str> {
    let deadline = Instant::now() + SYNC_TIMEOUT;
    let policy = store.load().map_err(|_| "policy_unavailable")?;
    let excluded =
        personal_rag::exclusion_keys(&policy.excluded_paths).map_err(|_| "policy_unavailable")?;
    let visibility =
        file_policy::load(Some(store.state_dir())).map_err(|_| "file_policy_blocked")?;
    let mut progress = Progress::default();
    let mut entries = 0;
    let mut bytes = 0;
    crate::rag_rebuild::write_index(path, deadline, "sync_timeout", |tx| {
        let repos = tx
            .prepare("SELECT name,root FROM repos LIMIT 65")?
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if repos.is_empty() || repos.len() > 64 {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let edges: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='edges')",
            [],
            |r| r.get(0),
        )?;
        if edges {
            tx.execute_batch("CREATE INDEX IF NOT EXISTS edges_source ON edges(repo,caller_file)")?;
        }
        let mut insert_file = tx.prepare(
            "INSERT INTO files(repo,file,language,sha,mtime_ns,size,is_test) VALUES(?,?,?,?,?,?,?)",
        )?;
        let mut insert = tx.prepare(
            "INSERT INTO symbols(repo,file,name,qualname,kind,start_line,end_line,signature,is_private,is_test,sha,name_words)
             VALUES(?1,?2,?3,?3,?4,?5,?6,?7,?8,?9,?10,?3)"
        )?;
        let mut project = tx.prepare(
            "INSERT INTO symbols_fts(rowid,name,signature,doc_summary,path)
             SELECT id,name_words,signature,doc_summary,file FROM symbols WHERE repo=? AND file=?",
        )?;
        for (repo, root) in repos {
            if !personal_rag::valid_path(&root) {
                return Err(rusqlite::Error::InvalidPath(root.into()));
            }
            let root = Path::new(&root);
            let mut old = tx
                .prepare("SELECT file,sha FROM files WHERE repo=? LIMIT 100001")?
                .query_map([&repo], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<HashMap<_, _>>>()?;
            if old.len() > MAX_ENTRIES {
                return Err(rusqlite::Error::InvalidQuery);
            }
            let allowed = |p: &Path| {
                !personal_rag::blocked(p, &excluded)
                    && !p.components().any(|c| {
                        matches!(
                            c.as_os_str()
                                .to_string_lossy()
                                .to_ascii_lowercase()
                                .as_str(),
                            "venvs" | ".venvs" | "backups"
                        )
                    })
                    && file_policy::visible_path(p, &visibility)
            };
            let mut dirs = Vec::new();
            if allowed(root) {
                dirs.push(root.to_owned());
            }
            while let Some(dir) = dirs.pop() {
                storage::verify_dir_no_reparse(&dir).map_err(io_error)?;
                for entry in fs::read_dir(&dir).map_err(io_error)? {
                    entries += 1;
                    if entries > MAX_ENTRIES || Instant::now() >= deadline {
                        return Err(rusqlite::Error::InvalidQuery);
                    }
                    let path = entry.map_err(io_error)?.path();
                    if !allowed(&path) {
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
                    bytes += data.len();
                    if bytes > MAX_BYTES {
                        return Err(rusqlite::Error::InvalidQuery);
                    }
                    progress.files_scanned += 1;
                    progress.languages.insert(lang);
                    state.0.lock().unwrap_or_else(|e| e.into_inner()).progress = progress.clone();
                    let hash = format!("blake3:{}", blake3::hash(&data).to_hex());
                    if old.get(&file) == Some(&hash) {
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
                        remove(tx, &repo, &file, edges)?;
                    }
                    let symbols = extract(text, lang, MAX_SYMBOLS - progress.symbols_indexed)?;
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
                if language(Path::new(file)).is_some() {
                    remove(tx, &repo, file, edges)?;
                    progress.files_pruned += 1;
                }
            }
        }
        let current = store.load().map_err(|_| rusqlite::Error::InvalidQuery)?;
        let rules = file_policy::load(Some(store.state_dir())).map_err(io_error)?;
        if current.excluded_paths != policy.excluded_paths || json!(rules) != json!(visibility) {
            return Err(rusqlite::Error::InvalidQuery);
        }
        Ok(progress)
    })
}

fn io_error(err: std::io::Error) -> rusqlite::Error {
    rusqlite::Error::ToSqlConversionFailure(Box::new(err))
}

fn remove(tx: &Transaction<'_>, repo: &str, file: &str, edges: bool) -> rusqlite::Result<()> {
    for sql in [
        "DELETE FROM symbols_fts WHERE rowid IN (SELECT id FROM symbols WHERE repo=? AND file=?)",
        "DELETE FROM symbols WHERE repo=? AND file=?",
        "DELETE FROM files WHERE repo=? AND file=?",
    ] {
        tx.prepare(sql)?.execute([repo, file])?;
    }
    if edges {
        tx.prepare("DELETE FROM edges WHERE repo=? AND caller_file=?")?
            .execute([repo, file])?;
    }
    Ok(())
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
            (
                "md",
                "# Title\n## First step\n### Part\n```md\n# example\n```\n#### deeper",
                "Title First step Part",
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
                "md" => assert_eq!(found[1].end, 7),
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
        let run = || sync(&path, &store, &job).unwrap();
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
        assert!(sync(&path, &store, &job).is_err());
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

    struct AutoFixture {
        _fixture: Fixture,
        root: PathBuf,
        path: PathBuf,
        store: RagPolicyStore,
        state: Arc<SyncJob>,
    }

    impl AutoFixture {
        fn new(label: &str) -> Self {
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
                store: RagPolicyStore::new(&dir),
                state: Arc::default(),
            }
        }

        fn worker(&self, interval: Duration, ram: Option<f64>) -> AutoSyncWorker {
            AutoSyncWorker::spawn(
                Arc::clone(&self.state),
                self.path.clone(),
                self.store.clone(),
                interval,
                move || ram,
            )
            .unwrap()
        }

        fn tick(&self, ram: Option<f64>) {
            auto_tick(&self.state, &self.path, &self.store, &move || ram);
        }

        fn job(&self) -> (u64, bool, Progress) {
            let job = self.state.0.lock().unwrap();
            (job.id, job.running, job.progress.clone())
        }

        fn skipped(&self) -> Option<&'static str> {
            self.state.1.lock().unwrap().skipped_reason
        }

        fn files(&self) -> i64 {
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
        assert_eq!(fx.skipped(), None);
        worker.shutdown();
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
            (auto.interval_secs, auto.skipped_reason)
        };
        assert_eq!(report(&state), (None, None));
        state.set_auto_interval(Some(Duration::from_secs(300)));
        assert_eq!(report(&state), (Some(300), None));
    }
}
