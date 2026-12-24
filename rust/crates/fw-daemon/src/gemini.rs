//! Gemini quota from the dedicated Antigravity CLI usage subcommand.
//! Older builds that only support print-mode prompts are left alone.
use crate::{clock::Zone, meters::MIN_POLL_S, storage};
use fw_meters::{
    ChildGuard, MAX_QUOTA_RESPONSE_BYTES, Meter, MeterError, MeterLimits, MeterSource,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    env,
    ffi::OsString,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant, UNIX_EPOCH},
};

/// Seconds between `/usage` probes (`gemini_meter.CLI_CADENCE_S`).
const CLI_CADENCE_S: f64 = 600.0;
/// Slightly above the CLI's own print timeout, so it ends cleanly first.
const CLI_TIMEOUT: Duration = Duration::from_secs(65);
const QUOTA_MAX_AGE: Duration = Duration::from_secs(60);
/// For the background meter only: a cold antivirus scan or the first launch after an
/// update can exceed 5 s. Request paths pass their own shorter limit.
const HELP_TIMEOUT: Duration = Duration::from_secs(30);
const HELP_MAX_BYTES: usize = 4 * 1024 * 1024;
/// Consecutive failed runs before the probe backs off.
const BACKOFF_THRESHOLD: u32 = 2;
const BACKOFF_S: f64 = 1800.0;
const STATE_SCHEMA_VERSION: u64 = 2;
const STATE_MAX_BYTES: usize = 1024 * 1024;

mod diagnostics;
use diagnostics::StderrTail;

const BACKOFF_REASONS: [&str; 3] = ["cli_timeout", "cli_failed", "cli_output_overflow"];

pub(crate) fn cadence(language_server: bool, interval: f64) -> f64 {
    if language_server {
        interval.max(MIN_POLL_S)
    } else {
        CLI_CADENCE_S
    }
}

fn reason(code: &str) -> Value {
    json!({ "reason": code })
}

fn existing_file(path: PathBuf) -> Option<PathBuf> {
    (path.is_absolute() && path.is_file()).then_some(path)
}

/// The agy binary: `$AGY_BIN` when set (and nothing else then), otherwise the
/// Windows install under `%LOCALAPPDATA%`, then absolute PATH directories.
fn cli_path_from(
    agy_bin: Option<OsString>,
    local_app_data: Option<OsString>,
    path: Option<OsString>,
) -> Option<PathBuf> {
    if let Some(explicit) = agy_bin {
        let text = explicit.to_string_lossy();
        let trimmed = text.trim();
        return (!trimmed.is_empty())
            .then(|| existing_file(PathBuf::from(trimmed)))
            .flatten();
    }
    if !cfg!(windows) {
        return None;
    }
    local_app_data
        .and_then(|local| existing_file(PathBuf::from(local).join("agy/bin/agy.exe")))
        .or_else(|| env::split_paths(&path?).find_map(|dir| existing_file(dir.join("agy.exe"))))
}

#[cfg(target_os = "macos")]
fn macos_cli_path(explicit: Option<OsString>, path: Option<OsString>) -> Option<PathBuf> {
    if explicit.is_some() {
        return cli_path_from(explicit, None, None);
    }
    let crate::web_host_routes::ResolvedCliTarget::Direct(exe) =
        crate::web_host_routes::resolve_cli_target("agy", path.as_deref())?;
    Some(exe)
}

pub(crate) fn cli_path() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    return macos_cli_path(env::var_os("AGY_BIN"), env::var_os("PATH"));
    #[cfg(not(target_os = "macos"))]
    cli_path_from(
        env::var_os("AGY_BIN"),
        env::var_os("LOCALAPPDATA"),
        env::var_os("PATH"),
    )
}

/// Where the Python collector keeps what it learned about each agy binary.
fn state_file_from(
    local_app_data: Option<OsString>,
    xdg_state: Option<OsString>,
    home: Option<OsString>,
) -> Option<PathBuf> {
    let set = |v: Option<OsString>| v.filter(|s| !s.is_empty()).map(PathBuf::from);
    match set(local_app_data).or_else(|| set(xdg_state)) {
        Some(base) => Some(
            base.join("claude-usage-watch")
                .join("gemini_cli_state.json"),
        ),
        None => Some(
            set(home)?
                .join(".claude-usage-watch")
                .join("gemini_cli_state.json"),
        ),
    }
}

fn state_file() -> Option<PathBuf> {
    state_file_from(
        env::var_os("LOCALAPPDATA"),
        env::var_os("XDG_STATE_HOME"),
        env::var_os("HOME").or_else(|| env::var_os("USERPROFILE")),
    )
}

/// One build of the CLI: a replaced binary is checked again from scratch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Identity {
    path: PathBuf,
    mtime_ns: u128,
    size: u64,
}

impl Identity {
    pub(crate) fn of(exe: &Path) -> Option<Self> {
        let meta = fs::metadata(exe).ok()?;
        Some(Self {
            path: exe.to_path_buf(),
            mtime_ns: meta
                .modified()
                .ok()?
                .duration_since(UNIX_EPOCH)
                .ok()?
                .as_nanos(),
            size: meta.len(),
        })
    }

    /// The key the Python collector files this binary under (`os.path.normcase`).
    fn key(&self) -> String {
        let text = self.path.to_string_lossy();
        if cfg!(windows) {
            text.replace('/', "\\").to_lowercase()
        } else {
            text.into_owned()
        }
    }
}

/// The reason the Python collector recorded for not running this same binary now:
/// a rejection, or a failure back-off that has not run out.
fn recorded_block(state: &Value, id: &Identity, now: f64) -> Option<&'static str> {
    let entry = state["entries"][id.key()].as_object()?;
    let same = entry
        .get("mtime_ns")
        .and_then(Value::as_u64)
        .map(u128::from)
        == Some(id.mtime_ns)
        && entry.get("size").and_then(Value::as_u64) == Some(id.size);
    if !same {
        return None;
    }
    // An older schema could record a false rejection; only the current one counts.
    if state["version"].as_u64() == Some(STATE_SCHEMA_VERSION)
        && entry.get("rejected") == Some(&Value::Bool(true))
    {
        return Some("cli_not_slash_command");
    }
    let until = entry.get("backoff_until").and_then(Value::as_f64)?;
    let why = entry.get("backoff_reason").and_then(Value::as_str)?;
    let why = BACKOFF_REASONS.into_iter().find(|r| *r == why)?;
    (until - now > 0.0 && until - now <= BACKOFF_S + 60.0).then_some(why)
}

fn supports_usage_subcommand(help: &str) -> bool {
    help.contains("--output-format")
        && help
            .lines()
            .skip_while(|line| line.trim_end() != "Available subcommands:")
            .skip(1)
            .take_while(|line| line.starts_with([' ', '\t']))
            .any(|line| line.split_whitespace().next() == Some("usage"))
}

/// Normalized quota and optional account identifier from official `agy usage --output-format json`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct UsageReport {
    gemini: Option<Meter>,
    claude: Option<Meter>,
    pub(crate) account: Option<String>,
}

/// The two ways the collector touches the CLI, so tests can stand in for it.
pub(crate) trait Cli {
    /// Run `--help`: whether it exited 0, and its stdout and stderr together.
    fn help(&mut self, exe: &Path) -> Result<(bool, String), &'static str>;
    /// Run `agy usage --output-format json` and normalize its answer.
    fn usage(&mut self, exe: &Path, now: f64) -> Result<UsageReport, MeterError>;
    /// What the last failed run looked like, once.
    fn take_diagnostics(&mut self) -> Option<Value> {
        None
    }
}

pub(crate) struct SystemCli {
    quota: Option<crate::t3_quota::T3QuotaConfig>,
    help_timeout: Duration,
    diagnostics: Option<Value>,
}

impl SystemCli {
    pub(crate) fn new(quota: Option<crate::t3_quota::T3QuotaConfig>) -> Self {
        Self {
            quota,
            help_timeout: HELP_TIMEOUT,
            diagnostics: None,
        }
    }

    pub(crate) fn with_help_timeout(mut self, timeout: Duration) -> Self {
        self.help_timeout = timeout;
        self
    }
}

fn agy_command(exe: &Path) -> Command {
    let mut command = fw_core::child_env::command(exe, fw_core::child_env::Child::Agy);
    // A probe must never replace the binary it is probing.
    command.env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
    command
}

fn is_valid_cli_executable(exe: &Path) -> bool {
    exe.is_absolute()
        && (!cfg!(windows)
            || exe
                .extension()
                .and_then(|name| name.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe")))
}

impl Cli for SystemCli {
    fn help(&mut self, exe: &Path) -> Result<(bool, String), &'static str> {
        self.diagnostics = None;
        if !is_valid_cli_executable(exe) {
            return Err("cli_unavailable");
        }
        let mut command = agy_command(exe);
        crate::t3_provider::discover("agy", None).map_err(|_| "cli_unavailable")?;
        command.arg("--help");
        let (started, stderr) = (Instant::now(), StderrTail::default());
        let result = command_output(command, self.help_timeout, true, HELP_MAX_BYTES, &stderr);
        let error = match &result {
            Ok((true, _)) => None,
            Ok((false, _)) => Some("cli_failed"),
            Err(why) => Some(*why),
        };
        self.diagnostics =
            error.map(|why| diagnostics::failure(exe, "help", why, started, &stderr));
        let (ok, output) = result?;
        Ok((ok, String::from_utf8_lossy(&output).into_owned()))
    }

    fn usage(&mut self, exe: &Path, now: f64) -> Result<UsageReport, MeterError> {
        self.diagnostics = None;
        if !now.is_finite() || !(1.0..=253_402_300_799.0).contains(&now) {
            return Err(MeterError::InvalidClock);
        }
        if !is_valid_cli_executable(exe) {
            return Err(MeterError::Unavailable);
        }
        let mut command = agy_command(exe);
        command.args(["usage", "--output-format", "json"]);
        let (started, stderr) = (Instant::now(), StderrTail::default());
        let result = crate::t3_provider::configure(&mut command, "agy", self.quota.as_ref())
            .map_err(|_| MeterError::Unavailable)
            .and_then(|_home| run_usage(command, now, &stderr));
        self.diagnostics = result.as_ref().err().map(|why| {
            diagnostics::failure(exe, "usage", &why.to_string(), started, &stderr)
        });
        result
    }

    fn take_diagnostics(&mut self) -> Option<Value> {
        self.diagnostics.take()
    }
}

fn run_usage(command: Command, now: f64, stderr: &StderrTail) -> Result<UsageReport, MeterError> {
    let start = Instant::now();
    let (ok, stdout) = command_output(command, CLI_TIMEOUT, false, MAX_QUOTA_RESPONSE_BYTES, stderr)
        .map_err(|why| match why {
            "cli_timeout" => MeterError::Timeout,
            "cli_output_overflow" => MeterError::InvalidData,
            _ => MeterError::Unavailable,
        })?;
    if !ok {
        return Err(MeterError::Unavailable);
    }
    parse_usage_json(&stdout, now + start.elapsed().as_secs_f64())
}

fn read_cli_pipe(
    mut pipe: impl Read,
    remaining: &Mutex<usize>,
    capture: bool,
    tail: Option<StderrTail>,
) -> Result<Vec<u8>, &'static str> {
    let mut output = Vec::new();
    let mut chunk = [0; 8192];
    loop {
        let count = match pipe.read(&mut chunk) {
            Ok(0) => return Ok(output),
            Ok(count) => count,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Err("cli_failed"),
        };
        // Stdout and stderr share the limit, even if neither stream has reached EOF.
        let mut left = remaining.lock().map_err(|_| "cli_failed")?;
        *left = left.checked_sub(count).ok_or("cli_output_overflow")?;
        drop(left);
        if let Some(tail) = &tail {
            tail.push(&chunk[..count]);
        }
        if capture {
            output.extend_from_slice(&chunk[..count]);
        }
    }
}

fn command_output(
    mut command: Command,
    timeout: Duration,
    merge_stderr: bool,
    max_bytes: usize,
    stderr: &StderrTail,
) -> Result<(bool, Vec<u8>), &'static str> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let deadline = Instant::now() + timeout;
    let mut guard = ChildGuard::spawn_in_tree(&mut command).map_err(|_| "cli_failed")?;
    let child = guard.child_mut();
    let (sender, receiver) = mpsc::channel();
    let remaining_bytes = Arc::new(Mutex::new(max_bytes));
    let mut readers = 0;
    let mut pump = |pipe: Option<Box<dyn Read + Send>>, capture, tail: Option<StderrTail>| {
        if let Some(pipe) = pipe {
            let sender = sender.clone();
            let remaining_bytes = Arc::clone(&remaining_bytes);
            readers += 1;
            thread::spawn(move || {
                let _ = sender.send(read_cli_pipe(pipe, &remaining_bytes, capture, tail));
            });
        }
    };
    pump(
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
        true,
        None,
    );
    // Always count stderr, but only help needs it in the returned output.
    pump(
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
        merge_stderr,
        Some(stderr.clone()),
    );
    drop(sender);

    let mut output = Vec::new();
    let mut status = None;
    let poll_interval = Duration::from_millis(20);
    loop {
        if status.is_none() {
            status = guard.try_wait_exited().map_err(|_| "cli_failed")?;
        }

        let remaining = deadline.saturating_duration_since(Instant::now());
        if readers == 0 {
            if let Some(status) = status {
                return Ok((status.success(), output));
            }
            if remaining.is_zero() {
                return Err("cli_timeout");
            }
            thread::sleep(remaining.min(poll_interval));
            continue;
        }

        // A reader error ends the run immediately, so dropping the guard kills the tree.
        let wait = if status.is_some() {
            remaining.min(Duration::from_secs(2))
        } else {
            remaining.min(poll_interval)
        };
        match receiver.recv_timeout(wait) {
            Ok(part) => {
                output.extend(part?);
                readers -= 1;
            }
            Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() >= deadline => {
                return Err("cli_timeout");
            }
            Err(mpsc::RecvTimeoutError::Timeout) if status.is_none() => {}
            Err(_) => return Err("cli_failed"),
        }
    }
}

#[derive(Deserialize)]
struct UsageEnvelope {
    status: Option<String>,
    finished_reason: Option<String>,
    num_turns: Option<u64>,
    conversation_id: Option<String>,
    usage: Option<ZeroUsage>,
    command: Option<EnvelopeCommand>,
}

impl UsageEnvelope {
    fn is_usage_command(&self) -> bool {
        self.num_turns == Some(0)
            && self
                .conversation_id
                .as_deref()
                .unwrap_or_default()
                .is_empty()
            && self.usage.as_ref().is_some_and(ZeroUsage::is_zero)
            && self.command.as_ref().and_then(|cmd| cmd.name.as_deref()) == Some("usage")
    }
}

#[derive(Deserialize)]
struct ZeroUsage {
    total_tokens: Option<u64>,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    thinking_tokens: Option<u64>,
    cache_read_tokens: Option<u64>,
}

impl ZeroUsage {
    fn is_zero(&self) -> bool {
        self.total_tokens == Some(0)
            && [
                self.input_tokens,
                self.output_tokens,
                self.thinking_tokens,
                self.cache_read_tokens,
            ]
            .into_iter()
            .flatten()
            .all(|n| n == 0)
    }
}

#[derive(Deserialize)]
struct EnvelopeCommand {
    name: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QuotaSource {
    Response,
    CommandData,
}

/// Mirrors `fw_meters::meter::antigravity`: an object `response` supplies the
/// quota buckets; otherwise `command.data` does.
fn selected_quota_source(payload: &Value) -> QuotaSource {
    match payload.get("response") {
        Some(Value::Object(_)) => QuotaSource::Response,
        _ => QuotaSource::CommandData,
    }
}

fn collect_accounts_in_object<'a>(value: &'a Value, out: &mut Vec<&'a str>) {
    let Some(obj) = value.as_object() else {
        return;
    };
    for key in ["account", "email", "user_email", "userEmail"] {
        if let Some(s) = obj
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            out.push(s);
        }
    }
    for container in ["account", "user", "userStatus", "user_status"] {
        if let Some(nested) = obj.get(container).and_then(Value::as_object) {
            for key in ["email", "user_email", "userEmail", "account"] {
                if let Some(s) = nested
                    .get(key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    out.push(s);
                }
            }
        }
    }
}

fn reported_account(payload: &Value) -> Option<String> {
    let (selected, unselected) = match selected_quota_source(payload) {
        QuotaSource::Response => (&payload["response"], &payload["command"]["data"]),
        QuotaSource::CommandData => (&payload["command"]["data"], &payload["response"]),
    };

    let mut bound = Vec::new();
    collect_accounts_in_object(selected, &mut bound);
    collect_accounts_in_object(payload, &mut bound);
    let primary = *bound.first()?;

    let mut all = bound;
    collect_accounts_in_object(&payload["command"], &mut all);
    collect_accounts_in_object(unselected, &mut all);

    if all
        .iter()
        .any(|identity| !identity.eq_ignore_ascii_case(primary))
    {
        return None;
    }
    Some(primary.to_owned())
}

fn account_matches(reported: Option<&str>, expected: &str) -> bool {
    let expected = expected.trim();
    if expected.is_empty() {
        return false;
    }
    reported
        .map(str::trim)
        .is_some_and(|got| !got.is_empty() && got.eq_ignore_ascii_case(expected))
}

fn parse_usage_json(bytes: &[u8], observed_at: f64) -> Result<UsageReport, MeterError> {
    if !observed_at.is_finite() || !(1.0..=253_402_300_799.0).contains(&observed_at) {
        return Err(MeterError::InvalidClock);
    }
    if bytes.len() > MAX_QUOTA_RESPONSE_BYTES {
        return Err(MeterError::InvalidData);
    }
    let trimmed = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let payload: Value = serde_json::from_slice(trimmed).map_err(|_| MeterError::InvalidData)?;
    let Some(root) = payload.as_object() else {
        return Err(MeterError::InvalidData);
    };
    if matches!(root.get("usage"), Some(v) if !v.is_null() && !v.is_object())
        || matches!(root.get("command"), Some(v) if !v.is_null() && !v.is_object())
    {
        return Err(MeterError::InvalidData);
    }
    let envelope: UsageEnvelope =
        serde_json::from_slice(trimmed).map_err(|_| MeterError::InvalidData)?;
    match envelope.finished_reason.as_deref() {
        Some("print_timeout") => return Err(MeterError::Timeout),
        Some("interrupted" | "error") => return Err(MeterError::InvalidData),
        _ => {}
    }
    if envelope.status.as_deref() != Some("SUCCESS") {
        return Err(MeterError::InvalidData);
    }
    if !envelope.is_usage_command() {
        return Err(MeterError::NotSlashCommand);
    }
    if matches!(
        root.get("response"),
        Some(v) if !matches!(v, Value::Null | Value::Object(_) | Value::String(_))
    ) || matches!(
        root.get("command")
            .and_then(Value::as_object)
            .and_then(|cmd| cmd.get("data")),
        Some(v) if !v.is_null() && !v.is_object()
    ) {
        return Err(MeterError::InvalidData);
    }
    // Both selectors read the same validated response, without another CLI call.
    let pool = |claude| {
        fw_meters::poll(
            MeterSource::AntigravityBuckets {
                json: trimmed,
                observed_at,
                claude,
            },
            observed_at,
            QUOTA_MAX_AGE,
        )
    };
    let claude = pool(true).ok();
    let gemini = match pool(false) {
        Ok(meter) => Some(meter),
        Err(MeterError::Unavailable) if claude.is_some() => None,
        Err(err) => return Err(err),
    };
    Ok(UsageReport {
        gemini,
        claude,
        account: reported_account(&payload),
    })
}

fn window(minutes: u32, w: &fw_meters::Window) -> Option<Value> {
    let [percent, reset] = fw_meters::compact_window(w)?;
    let pct: f64 = format!("{percent:.2}").parse().ok()?;
    Some(
        json!({"window_min": minutes, "pct": if pct == 0.0 { 0.0 } else { pct },
                "resets_at_epoch": reset.trunc() as i64}),
    )
}

fn pool_value(meter: &Meter) -> Option<Value> {
    let MeterLimits::Subscription { five_hour, weekly } = &meter.limits else {
        return None;
    };
    let primary = five_hour.as_ref().and_then(|w| window(300, w));
    let secondary = weekly.as_ref().and_then(|w| window(10_080, w));
    if primary.is_none() && secondary.is_none() {
        return None;
    }
    let mut out = json!({"as_of": meter.observed_at.trunc() as i64, "source": "agy_cli"});
    if let Some(primary) = primary {
        out["primary"] = primary;
    }
    if let Some(secondary) = secondary {
        out["secondary"] = secondary;
    }
    Some(out)
}

/// Both pools share one observation clock and account verification.
fn meter_value(report: &UsageReport, account_verified: bool) -> Value {
    let gemini = report.gemini.as_ref().and_then(pool_value);
    let claude = report.claude.as_ref().and_then(pool_value);
    let mut out = match (gemini, &claude) {
        (Some(mut value), _) => {
            value["reason"] = json!("ok");
            value
        }
        (None, Some(pool)) => json!({
            "reason": "missing_buckets", "source": "agy_cli", "as_of": pool["as_of"]
        }),
        (None, None) => return reason("missing_buckets"),
    };
    out["ok"] = json!(true);
    out["stale"] = json!(false);
    out["checked_at"] = out["as_of"].clone();
    out["account_verified"] = json!(account_verified);
    if let Some(claude) = claude {
        out["antigravity_claude"] = claude;
    }
    out
}

/// Decides when `/usage` may run and remembers what earlier runs showed.
pub(crate) struct Prober<C: Cli = SystemCli> {
    cli: C,
    state_file: Option<PathBuf>,
    /// The build whose help advertised a dedicated usage subcommand.
    verified: Option<Identity>,
    /// A build not to run again in this process, and the reason reported for it.
    blocked: Option<(Identity, &'static str)>,
    failures: u32,
    backoff: Option<(f64, &'static str)>,
    /// The last failed run, kept while the probe backs off.
    diagnostics: Option<Value>,
}

impl Prober<SystemCli> {
    pub(crate) fn system(quota: Option<crate::t3_quota::T3QuotaConfig>) -> Self {
        Self::new(SystemCli::new(quota), state_file())
    }
}

impl<C: Cli> Prober<C> {
    fn new(cli: C, state_file: Option<PathBuf>) -> Self {
        Self {
            cli,
            state_file,
            verified: None,
            blocked: None,
            failures: 0,
            backoff: None,
            diagnostics: None,
        }
    }

    fn failed(&mut self, why: &'static str, now: f64) -> Value {
        self.failures += 1;
        if self.failures >= BACKOFF_THRESHOLD {
            self.backoff = Some((now + BACKOFF_S, why));
        }
        self.diagnostics = self.cli.take_diagnostics();
        self.diagnosed(why)
    }

    fn diagnosed(&self, why: &str) -> Value {
        let mut out = reason(why);
        if let Some(diagnostics) = &self.diagnostics {
            out["diagnostics"] = diagnostics.clone();
        }
        out
    }

    /// One collection at Unix time `now`: the `gemini_meter` object, or
    /// `{"reason": ...}` when no quota was read. May block for the CLI timeout.
    ///
    /// When `expected_account` is configured, the official `agy usage --output-format json`
    /// payload must report a matching account; otherwise this fails closed with
    /// `account_unverified`.
    pub(crate) fn collect(
        &mut self,
        exe: Option<&Path>,
        now: f64,
        expected_account: Option<&str>,
    ) -> Value {
        let Some((exe, id)) = exe.and_then(|exe| Some((exe, Identity::of(exe)?))) else {
            return reason("cli_unavailable");
        };
        if let Some((_, why)) = self.blocked.as_ref().filter(|(blocked, _)| *blocked == id) {
            return reason(why);
        }
        let recorded = self
            .state_file
            .as_deref()
            .and_then(|path| storage::read(path, STATE_MAX_BYTES).ok())
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .and_then(|state| recorded_block(&state, &id, now));
        if let Some(why) = recorded {
            return reason(why);
        }
        if let Some((until, why)) = self.backoff {
            if now < until {
                return self.diagnosed(why);
            }
            self.backoff = None;
        }
        if self.verified.as_ref() != Some(&id) {
            match self.cli.help(exe) {
                Err(why) => return self.failed(why, now),
                Ok((false, _)) => return self.failed("cli_failed", now),
                Ok((true, help)) if !supports_usage_subcommand(&help) => {
                    self.blocked = Some((id, "cli_not_slash_command"));
                    return reason("cli_not_slash_command");
                }
                Ok(_) => self.verified = Some(id.clone()),
            }
        }
        match self.cli.usage(exe, now) {
            Ok(report) => {
                self.failures = 0;
                self.diagnostics = None;
                if let Some(expected) = expected_account.map(str::trim).filter(|s| !s.is_empty()) {
                    if !account_matches(report.account.as_deref(), expected) {
                        return reason("account_unverified");
                    }
                    return meter_value(&report, true);
                }
                meter_value(&report, false)
            }
            Err(MeterError::Timeout) => self.failed("cli_timeout", now),
            Err(MeterError::NotSlashCommand) => {
                // The successful answer lacked proof that it ran as /usage.
                self.blocked = Some((id, "cli_not_slash_command"));
                reason("cli_not_slash_command")
            }
            Err(_) => self.failed("cli_failed", now),
        }
    }
}

/// What `status.json` shows at `now` for the latest collection: an ok result with
/// `checked_at` moved to now, anything else as is; `cli_pending` before the first.
pub(crate) fn status_value(latest: Option<&Value>, now: f64, interval: f64) -> Value {
    match latest {
        None => reason("cli_pending"),
        Some(result) if result["ok"] == Value::Bool(true) => {
            let mut out = result.clone();
            let as_of = result["as_of"].as_f64();
            out["checked_at"] = json!(as_of.map_or(now, |at| now.max(at)).trunc() as i64);
            let every = cadence(result["source"] == "language_server", interval);
            out["stale"] = json!(as_of.is_none_or(|at| !(0.0..=3.0 * every).contains(&(now - at))));
            out
        }
        Some(result) => result.clone(),
    }
}

/// A collection as a `meters.gemini` entry, in the form of the other meters:
/// ISO times, `ok`, and the failure reason as `error`.
pub(crate) fn meter_entry(result: &Value, zone: &Zone) -> Value {
    let source = if result["source"] == "language_server" {
        "language_server"
    } else {
        "agy_cli"
    };
    let fail = |why| json!({"ok": false, "source": source, "error": why});
    if result["ok"] != Value::Bool(true) {
        let mut out = fail(result["reason"].as_str().unwrap_or("discovery_failed"));
        if result["diagnostics"].is_object() {
            out["diagnostics"] = result["diagnostics"].clone();
        }
        return out;
    }
    let Some(as_of) = result["as_of"].as_f64().and_then(|t| zone.iso(t)) else {
        return fail("invalid meter observation clock");
    };
    let mut out = json!({"ok": true, "source": source, "as_of": as_of});
    for (slot, duration) in [("primary", 300), ("secondary", 10_080)] {
        let window = &result[slot];
        let pct = window["pct"].as_f64().filter(|p| (0.0..=100.0).contains(p));
        let epoch = window["resets_at_epoch"].as_f64();
        if let Some((pct, (epoch, reset))) =
            pct.zip(epoch.and_then(|r| zone.iso(r).map(|at| (r, at))))
            && window["window_min"].as_u64() == Some(duration)
        {
            out[slot] = json!({"pct": pct, "window_min": duration,
                "resets_at_epoch": epoch.trunc() as i64, "resets_at": reset});
        }
    }
    if out["primary"].is_null() && out["secondary"].is_null() {
        return fail("missing_buckets");
    }
    out
}

#[cfg(test)]
mod diagnostics_tests;
#[cfg(test)]
mod window_tests;
#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::temp_root;
    use fw_meters::{Provider, Window};
    use serde_json::Map;

    const NOW: f64 = 1_796_421_600.0; // 2026-12-04T22:00:00Z
    const GOOD_HELP: &str = "Usage: agy [options]\n  --output-format <f>\n\nAvailable subcommands:\n  usage  Show quota\n";

    struct Fake {
        help: Result<(bool, String), &'static str>,
        usage: Vec<Result<UsageReport, MeterError>>,
        help_calls: usize,
        usage_calls: usize,
    }

    impl Fake {
        fn new(help: &str, usage: Vec<Result<UsageReport, MeterError>>) -> Self {
            Self {
                help: Ok((true, help.to_owned())),
                usage,
                help_calls: 0,
                usage_calls: 0,
            }
        }
    }

    impl Cli for Fake {
        fn help(&mut self, _: &Path) -> Result<(bool, String), &'static str> {
            self.help_calls += 1;
            self.help.clone()
        }
        fn usage(&mut self, _: &Path, _: f64) -> Result<UsageReport, MeterError> {
            self.usage_calls += 1;
            self.usage.remove(0)
        }
    }

    fn report(meter: Meter, account: Option<&str>) -> UsageReport {
        UsageReport {
            gemini: Some(meter),
            claude: None,
            account: account.map(str::to_owned),
        }
    }

    fn quota(five: Option<(f64, f64)>, week: Option<(f64, f64)>) -> Meter {
        let window = |w: Option<(f64, f64)>| {
            w.map(|(usage_percent, reset_at)| Window {
                usage_percent,
                reset_at,
            })
        };
        Meter {
            provider: Provider::Gemini,
            observed_at: NOW + 3.7,
            limits: MeterLimits::Subscription {
                five_hour: window(five),
                weekly: window(week),
            },
        }
    }

    fn binary(prefix: &str) -> (PathBuf, PathBuf) {
        let dir = temp_root(prefix);
        let exe = dir.join("agy.exe");
        fs::write(&exe, b"binary").unwrap();
        (dir, exe)
    }

    #[test]
    fn a_supported_cli_reports_both_windows() {
        let (dir, exe) = binary("fw-gemini-ok");
        let good = report(
            quota(Some((12.345_6, NOW + 3600.0)), Some((40.0, NOW + 86_400.9))),
            None,
        );
        let mut prober = Prober::new(Fake::new(GOOD_HELP, vec![Ok(good.clone()), Ok(good)]), None);
        let result = prober.collect(Some(&exe), NOW, None);
        assert_eq!(
            result,
            json!({"reason": "ok", "ok": true, "stale": false, "source": "agy_cli",
                   "as_of": 1_796_421_603_i64, "checked_at": 1_796_421_603_i64,
                   "account_verified": false,
                   "primary": {"window_min": 300, "pct": 12.35, "resets_at_epoch": 1_796_425_200_i64},
                   "secondary": {"window_min": 10_080, "pct": 40.0, "resets_at_epoch": 1_796_508_000_i64}})
        );
        // The help check runs once per build, not before every probe.
        prober.collect(Some(&exe), NOW + 600.0, None);
        assert_eq!((prober.cli.help_calls, prober.cli.usage_calls), (1, 2));

        // status.json keeps the observation time and moves checked_at.
        let shown = status_value(Some(&result), NOW + 30.0, 30.0);
        assert_eq!(shown["as_of"], 1_796_421_603_i64);
        assert_eq!(shown["checked_at"], 1_796_421_630_i64);
        assert_eq!(
            status_value(None, NOW, 30.0),
            json!({"reason": "cli_pending"})
        );
        let failed = json!({"reason": "cli_timeout"});
        assert_eq!(status_value(Some(&failed), NOW, 30.0), failed);

        // The meters entry carries the same windows with ledger-time stamps.
        let zone = Zone::get("America/Los_Angeles").unwrap();
        assert_eq!(
            meter_entry(&result, &zone),
            json!({"ok": true, "source": "agy_cli", "as_of": "2026-12-04T14:00:03-08:00",
                   "primary": {"window_min": 300, "pct": 12.35, "resets_at_epoch": 1_796_425_200_i64,
                               "resets_at": "2026-12-04T15:00:00-08:00"},
                   "secondary": {"window_min": 10_080, "pct": 40.0, "resets_at_epoch": 1_796_508_000_i64,
                                 "resets_at": "2026-12-05T14:00:00-08:00"}})
        );
        assert_eq!(
            meter_entry(&failed, &zone),
            json!({"ok": false, "source": "agy_cli", "error": "cli_timeout"})
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_binary_means_unavailable_and_nothing_is_run() {
        let dir = temp_root("fw-gemini-none");
        let mut prober = Prober::new(Fake::new(GOOD_HELP, vec![]), None);
        assert_eq!(
            prober.collect(None, NOW, None),
            json!({"reason": "cli_unavailable"})
        );
        assert_eq!(
            prober.collect(Some(&dir.join("absent.exe")), NOW, None),
            json!({"reason": "cli_unavailable"})
        );
        assert_eq!((prober.cli.help_calls, prober.cli.usage_calls), (0, 0));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn usage_is_never_sent_to_a_cli_without_a_dedicated_usage_command() {
        let (dir, exe) = binary("fw-gemini-old");
        for help in [
            "Usage: agy [prompt]\n  --output-format <f>\n",
            "Usage: agy\n  --print-timeout\n  --output-format\n",
            "",
        ] {
            let mut prober = Prober::new(Fake::new(help, vec![]), None);
            for _ in 0..3 {
                assert_eq!(
                    prober.collect(Some(&exe), NOW, None),
                    json!({"reason": "cli_not_slash_command"})
                );
            }
            assert_eq!(
                (prober.cli.help_calls, prober.cli.usage_calls),
                (1, 0),
                "{help}"
            );
        }
        // A failed help request skips the usage probe and is retried.
        let mut fake = Fake::new(GOOD_HELP, vec![]);
        fake.help = Ok((false, GOOD_HELP.to_owned()));
        let mut prober = Prober::new(fake, None);
        assert_eq!(
            prober.collect(Some(&exe), NOW, None),
            json!({"reason": "cli_failed"})
        );
        assert_eq!(prober.cli.usage_calls, 0);
        prober.cli.help = Ok((true, GOOD_HELP.to_owned()));
        prober.cli.usage = vec![Ok(report(quota(Some((1.0, NOW + 60.0)), None), None))];
        assert_eq!(prober.collect(Some(&exe), NOW + 600.0, None)["ok"], true);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_answer_that_is_not_a_usage_result_stops_all_further_probes() {
        let (dir, exe) = binary("fw-gemini-prompt");
        let usage = vec![Err(MeterError::NotSlashCommand)];
        let mut prober = Prober::new(Fake::new(GOOD_HELP, usage), None);
        for at in [NOW, NOW + 600.0, NOW + 7200.0] {
            assert_eq!(
                prober.collect(Some(&exe), at, None),
                json!({"reason": "cli_not_slash_command"})
            );
        }
        assert_eq!(prober.cli.usage_calls, 1);
        fs::write(&exe, b"a newer and longer binary").unwrap();
        prober.cli.usage = vec![Ok(report(quota(Some((1.0, NOW + 60.0)), None), None))];
        assert_eq!(prober.collect(Some(&exe), NOW + 7800.0, None)["ok"], true);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_data_and_clock_errors_do_not_reject_a_build() {
        let (dir, exe) = binary("fw-gemini-retry");
        for error in [MeterError::InvalidData, MeterError::InvalidClock] {
            let good = report(quota(Some((1.0, NOW + 60.0)), None), None);
            let mut prober = Prober::new(Fake::new(GOOD_HELP, vec![Err(error), Ok(good)]), None);
            assert_eq!(prober.collect(Some(&exe), NOW, None), reason("cli_failed"));
            assert_eq!(
                prober.collect(Some(&exe), NOW + CLI_CADENCE_S, None)["ok"],
                true
            );
            assert_eq!((prober.cli.help_calls, prober.cli.usage_calls), (1, 2));
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn repeated_failures_back_off_and_a_success_clears_the_count() {
        let (dir, exe) = binary("fw-gemini-backoff");
        let good = report(quota(None, Some((5.0, NOW + 86_400.0))), None);
        let usage = vec![
            Err(MeterError::Timeout),
            Ok(good.clone()),
            Err(MeterError::Unavailable),
            Err(MeterError::Timeout),
            Ok(good),
        ];
        let mut prober = Prober::new(Fake::new(GOOD_HELP, usage), None);
        assert_eq!(
            prober.collect(Some(&exe), NOW, None),
            json!({"reason": "cli_timeout"})
        );
        // One failure does not back off; the success resets the count.
        assert_eq!(prober.collect(Some(&exe), NOW + 600.0, None)["ok"], true);
        assert_eq!(
            prober.collect(Some(&exe), NOW + 1200.0, None),
            json!({"reason": "cli_failed"})
        );
        assert_eq!(
            prober.collect(Some(&exe), NOW + 1800.0, None),
            json!({"reason": "cli_timeout"})
        );
        assert_eq!(prober.cli.usage_calls, 4);
        // Two in a row: no run for the next 30 minutes, the last reason stands.
        assert_eq!(
            prober.collect(Some(&exe), NOW + 2400.0, None),
            json!({"reason": "cli_timeout"})
        );
        assert_eq!(prober.cli.usage_calls, 4);
        let after = prober.collect(Some(&exe), NOW + 1800.0 + BACKOFF_S, None);
        assert_eq!(after["ok"], true);
        assert!(after.get("primary").is_none());
        assert_eq!(after["secondary"]["pct"], 5.0);
        // A help run that cannot finish counts as a failure too.
        let mut fake = Fake::new(GOOD_HELP, vec![]);
        fake.help = Err("cli_timeout");
        let mut prober = Prober::new(fake, None);
        assert_eq!(
            prober.collect(Some(&exe), NOW, None),
            json!({"reason": "cli_timeout"})
        );
        assert_eq!(
            prober.collect(Some(&exe), NOW + 1.0, None),
            json!({"reason": "cli_timeout"})
        );
        assert_eq!(
            prober.collect(Some(&exe), NOW + 2.0, None),
            json!({"reason": "cli_timeout"})
        );
        assert_eq!((prober.cli.help_calls, prober.cli.usage_calls), (2, 0));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_quota_with_no_usable_window_is_missing_not_zero() {
        let (dir, exe) = binary("fw-gemini-empty");
        let usage = vec![
            Ok(report(quota(None, None), None)),
            Ok(report(
                quota(
                    Some((250.0, NOW + 60.0)),
                    Some((f64::NAN, NOW + 60.0)),
                ),
                None,
            )),
            Ok(report(
                Meter {
                    provider: Provider::Gemini,
                    observed_at: NOW,
                    limits: MeterLimits::Unmetered,
                },
                None,
            )),
        ];
        let mut prober = Prober::new(Fake::new(GOOD_HELP, usage), None);
        for at in [NOW, NOW + 600.0, NOW + 1200.0] {
            assert_eq!(
                prober.collect(Some(&exe), at, None),
                json!({"reason": "missing_buckets"})
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_rejection_or_backoff_the_python_collector_recorded_is_honoured() {
        let (dir, exe) = binary("fw-gemini-state");
        let id = Identity::of(&exe).unwrap();
        let state_path = dir.join("gemini_cli_state.json");
        let write = |version: u64, entry: Value| {
            let mut entries = Map::new();
            entries.insert(id.key(), entry);
            fs::write(
                &state_path,
                json!({"version": version, "entries": entries}).to_string(),
            )
            .unwrap();
        };
        let entry = |extra: Value| {
            let mut entry = json!({"mtime_ns": id.mtime_ns as u64, "size": id.size});
            for (k, v) in extra.as_object().unwrap() {
                entry[k] = v.clone();
            }
            entry
        };
        let run = |at: f64| {
            let good = report(quota(Some((1.0, NOW + 60.0)), None), None);
            let mut prober = Prober::new(
                Fake::new(GOOD_HELP, vec![Ok(good)]),
                Some(state_path.clone()),
            );
            let result = prober.collect(Some(&exe), at, None);
            (result, prober.cli.help_calls + prober.cli.usage_calls)
        };

        write(2, entry(json!({"rejected": true})));
        assert_eq!(run(NOW), (json!({"reason": "cli_not_slash_command"}), 0));
        // Valid JSON with trailing padding is ignored once it exceeds the read limit.
        use std::io::Write;
        fs::OpenOptions::new()
            .append(true)
            .open(&state_path)
            .unwrap()
            .write_all(&vec![b' '; STATE_MAX_BYTES])
            .unwrap();
        assert_eq!(run(NOW).0["ok"], true);
        // An older schema's rejection may be false: the check runs again.
        write(1, entry(json!({"rejected": true})));
        assert_eq!(run(NOW).0["ok"], true);
        // A record for another build of the binary does not apply.
        let mut other = entry(json!({"rejected": true}));
        other["size"] = json!(id.size + 1);
        write(2, other);
        assert_eq!(run(NOW).0["ok"], true);

        write(
            2,
            entry(json!({"backoff_until": NOW + 900.0, "backoff_reason": "cli_failed"})),
        );
        assert_eq!(run(NOW), (json!({"reason": "cli_failed"}), 0));
        // Run out, absurdly far ahead, or with an unknown reason: no hold.
        assert_eq!(run(NOW + 900.0).0["ok"], true);
        assert_eq!(run(NOW - 7200.0).0["ok"], true);
        write(
            2,
            entry(json!({"backoff_until": NOW + 900.0, "backoff_reason": "whatever"})),
        );
        assert_eq!(run(NOW).0["ok"], true);
        // An unreadable state file is no reason to hold back.
        fs::write(&state_path, b"{broken").unwrap();
        assert_eq!(run(NOW).0["ok"], true);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn gemini_freshness_uses_the_source_cadence_in_both_status_views() {
        use crate::meters::View;

        let zone = Zone::get("America/Los_Angeles").unwrap();
        for (source, interval, expected) in [
            ("language_server", 30.0, 60.0),
            ("language_server", 120.0, 120.0),
            ("agy_cli", 30.0, 600.0),
            ("agy_cli", 900.0, 600.0),
        ] {
            assert_eq!(cadence(source == "language_server", interval), expected);
            let result = json!({"ok": true, "source": source, "as_of": NOW,
                "primary": {"window_min": 300, "pct": 1.0, "resets_at_epoch": NOW + 3600.0}});
            let mut view = View::default();
            view.record("gemini", NOW, meter_entry(&result, &zone));
            for (age, stale) in [(3.0 * expected, false), (3.0 * expected + 1.0, true)] {
                let now = NOW + age;
                assert_eq!(status_value(Some(&result), now, interval)["stale"], stale);
                assert_eq!(
                    view.render(&["gemini"], &zone, now, interval)["gemini"]["stale"],
                    stale
                );
            }
        }
    }

    #[test]
    fn status_without_a_numeric_observation_is_stale() {
        for result in [
            json!({"ok": true, "stale": false}),
            json!({"ok": true, "as_of": NOW.to_string(), "stale": false}),
            json!({"ok": true, "as_of": null, "stale": false}),
        ] {
            let shown = status_value(Some(&result), NOW, 30.0);
            assert_eq!(shown["stale"], true);
            assert_eq!(shown["as_of"], result["as_of"]);
        }
    }

    #[test]
    fn official_cli_json_matching_expected_account_passes_cleanly() {
        let (dir, exe) = binary("fw-gemini-account-match");
        let raw = json!({
            "status": "SUCCESS",
            "num_turns": 0,
            "conversation_id": "",
            "usage": {"total_tokens": 0, "thinking_tokens": 0},
            "account": {"email": "Alice@Example.COM"},
            "command": {
                "name": "usage",
                "data": {
                    "groups": [{
                        "displayName": "Gemini",
                        "buckets": [
                            {
                                "bucketId": "gemini-5h",
                                "window": "5h",
                                "remainingFraction": 0.75,
                                "resetTime": "2026-12-04T23:00:00Z"
                            },
                            {
                                "bucketId": "gemini-weekly",
                                "window": "weekly",
                                "remainingFraction": 0.60,
                                "resetTime": "2026-12-06T22:00:00Z"
                            }
                        ]
                    }]
                }
            }
        });
        let parsed = parse_usage_json(raw.to_string().as_bytes(), NOW).unwrap();
        assert_eq!(parsed.account.as_deref(), Some("Alice@Example.COM"));
        let mut prober = Prober::new(Fake::new(GOOD_HELP, vec![Ok(parsed)]), None);
        let result = prober.collect(Some(&exe), NOW, Some("  alice@example.com  "));
        assert_eq!(result["ok"], true);
        assert_eq!(result["reason"], "ok");
        assert_eq!(result["source"], "agy_cli");
        assert_eq!(result["account_verified"], true);
        assert_eq!(result["primary"]["pct"], 25.0);
        assert_eq!(result["secondary"]["pct"], 40.0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_or_mismatched_account_fails_closed_without_scraping() {
        let (dir, exe) = binary("fw-gemini-account-fail-closed");
        let missing = parse_usage_json(
            json!({
                "status": "SUCCESS",
                "num_turns": 0,
                "usage": {"total_tokens": 0},
                "command": {
                    "name": "usage",
                    "data": {
                        "groups": [{
                            "displayName": "Gemini",
                            "buckets": [{
                                "bucketId": "gemini-5h",
                                "window": "5h",
                                "remainingFraction": 0.80,
                                "resetTime": "2026-12-04T23:00:00Z"
                            }]
                        }]
                    }
                }
            })
            .to_string()
            .as_bytes(),
            NOW,
        )
        .unwrap();
        assert_eq!(missing.account, None);

        let mismatched = parse_usage_json(
            json!({
                "status": "SUCCESS",
                "num_turns": 0,
                "usage": {"total_tokens": 0},
                "command": {
                    "name": "usage",
                    "data": {
                        "email": "other@example.com",
                        "groups": [{
                            "displayName": "Gemini",
                            "buckets": [{
                                "bucketId": "gemini-5h",
                                "window": "5h",
                                "remainingFraction": 0.80,
                                "resetTime": "2026-12-04T23:00:00Z"
                            }]
                        }]
                    }
                }
            })
            .to_string()
            .as_bytes(),
            NOW,
        )
        .unwrap();
        assert_eq!(mismatched.account.as_deref(), Some("other@example.com"));

        let mut prober = Prober::new(
            Fake::new(GOOD_HELP, vec![Ok(missing), Ok(mismatched)]),
            None,
        );
        for at in [NOW, NOW + CLI_CADENCE_S] {
            let result = prober.collect(Some(&exe), at, Some("alice@example.com"));
            assert_eq!(result, json!({"reason": "account_unverified"}));
            assert!(result.get("ok").is_none());
            assert!(result.get("primary").is_none());
            assert!(result.get("secondary").is_none());
        }
        assert_eq!((prober.cli.help_calls, prober.cli.usage_calls), (1, 2));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn conflicting_or_unbound_identities_across_quota_sources_fail_closed() {
        let (dir, exe) = binary("fw-gemini-account-conflict");
        let groups_with_fraction = |fraction: f64| {
            json!([{
                "displayName": "Gemini",
                "buckets": [{
                    "bucketId": "gemini-5h",
                    "window": "5h",
                    "remainingFraction": fraction,
                    "resetTime": "2026-12-04T23:00:00Z"
                }]
            }])
        };

        // Both quota sources present (`response` selected by parser, `command.data` unselected)
        // with conflicting identities (`bob@example.com` vs `alice@example.com`).
        let conflicting = parse_usage_json(
            json!({
                "status": "SUCCESS",
                "num_turns": 0,
                "usage": {"total_tokens": 0},
                "response": {
                    "email": "bob@example.com",
                    "groups": groups_with_fraction(0.20)
                },
                "command": {
                    "name": "usage",
                    "data": {
                        "email": "alice@example.com",
                        "groups": groups_with_fraction(0.80)
                    }
                }
            })
            .to_string()
            .as_bytes(),
            NOW,
        )
        .unwrap();
        assert_eq!(conflicting.account, None);

        // Selected quota source (`response`) has no identity; unselected `command.data`
        // identity must not verify `response`'s quota.
        let unbound = parse_usage_json(
            json!({
                "status": "SUCCESS",
                "num_turns": 0,
                "usage": {"total_tokens": 0},
                "response": {
                    "groups": groups_with_fraction(0.20)
                },
                "command": {
                    "name": "usage",
                    "data": {
                        "email": "alice@example.com",
                        "groups": groups_with_fraction(0.80)
                    }
                }
            })
            .to_string()
            .as_bytes(),
            NOW,
        )
        .unwrap();
        assert_eq!(unbound.account, None);

        // Both quota sources agree case-insensitively: verification passes and uses `response`.
        let agreeing = parse_usage_json(
            json!({
                "status": "SUCCESS",
                "num_turns": 0,
                "usage": {"total_tokens": 0},
                "response": {
                    "email": "alice@example.com",
                    "groups": groups_with_fraction(0.25)
                },
                "command": {
                    "name": "usage",
                    "data": {
                        "email": "Alice@Example.COM",
                        "groups": groups_with_fraction(0.90)
                    }
                }
            })
            .to_string()
            .as_bytes(),
            NOW,
        )
        .unwrap();
        assert_eq!(agreeing.account.as_deref(), Some("alice@example.com"));

        let mut prober = Prober::new(
            Fake::new(
                GOOD_HELP,
                vec![
                    Ok(conflicting.clone()),
                    Ok(conflicting),
                    Ok(unbound),
                    Ok(agreeing),
                ],
            ),
            None,
        );
        // Conflicting identities fail closed regardless of which identity is expected.
        assert_eq!(
            prober.collect(Some(&exe), NOW, Some("alice@example.com")),
            json!({"reason": "account_unverified"})
        );
        assert_eq!(
            prober.collect(Some(&exe), NOW + CLI_CADENCE_S, Some("bob@example.com")),
            json!({"reason": "account_unverified"})
        );
        // Unbound identity on unselected source fails closed.
        assert_eq!(
            prober.collect(Some(&exe), NOW + 2.0 * CLI_CADENCE_S, Some("alice@example.com")),
            json!({"reason": "account_unverified"})
        );
        // Agreeing identities succeed and report the selected `response` quota (75% used).
        let ok = prober.collect(Some(&exe), NOW + 3.0 * CLI_CADENCE_S, Some("alice@example.com"));
        assert_eq!(ok["ok"], true);
        assert_eq!(ok["account_verified"], true);
        assert_eq!(ok["primary"]["pct"], 75.0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn malformed_num_turns_is_retryable_and_does_not_permanently_block() {
        let (dir, exe) = binary("fw-gemini-malformed-retry");
        let malformed_bytes = json!({
            "status": "SUCCESS",
            "num_turns": "0",
            "conversation_id": "",
            "usage": {"total_tokens": 0},
            "command": {
                "name": "usage",
                "data": {
                    "groups": [{
                        "displayName": "Gemini",
                        "buckets": [{
                            "bucketId": "gemini-5h",
                            "window": "5h",
                            "remainingFraction": 0.70,
                            "resetTime": "2026-12-04T23:00:00Z"
                        }]
                    }]
                }
            }
        })
        .to_string()
        .into_bytes();
        let valid_bytes = json!({
            "status": "SUCCESS",
            "num_turns": 0,
            "conversation_id": "",
            "usage": {"total_tokens": 0},
            "command": {
                "name": "usage",
                "data": {
                    "groups": [{
                        "displayName": "Gemini",
                        "buckets": [{
                            "bucketId": "gemini-5h",
                            "window": "5h",
                            "remainingFraction": 0.70,
                            "resetTime": "2026-12-04T23:00:00Z"
                        }]
                    }]
                }
            }
        })
        .to_string()
        .into_bytes();
        let non_usage_bytes = json!({
            "status": "SUCCESS",
            "num_turns": 1,
            "conversation_id": "conv-1",
            "usage": {"total_tokens": 12},
            "response": "hello"
        })
        .to_string()
        .into_bytes();

        let malformed_err = parse_usage_json(&malformed_bytes, NOW);
        assert_eq!(malformed_err, Err(MeterError::InvalidData));
        assert_eq!(
            parse_usage_json(&non_usage_bytes, NOW),
            Err(MeterError::NotSlashCommand)
        );
        let valid = parse_usage_json(&valid_bytes, NOW + CLI_CADENCE_S);
        assert!(valid.is_ok());

        let mut prober = Prober::new(Fake::new(GOOD_HELP, vec![malformed_err, valid]), None);
        assert_eq!(prober.collect(Some(&exe), NOW, None), reason("cli_failed"));
        let next = prober.collect(Some(&exe), NOW + CLI_CADENCE_S, None);
        assert_eq!(next["ok"], true);
        assert_eq!(next["primary"]["pct"], 30.0);
        assert_eq!((prober.cli.help_calls, prober.cli.usage_calls), (1, 2));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn text_table_response_saves_both_pools_from_one_verified_usage_call() {
        let mut payload = json!({
            "status": "SUCCESS",
            "num_turns": 0,
            "conversation_id": "",
            "usage": {"total_tokens": 0},
            "response": concat!(
                "Gemini Models\tWeekly Limit Remaining\t81%\t2026-12-10T06:47:42Z\n",
                "Gemini Models\tFive Hour Limit Remaining\t93%\t2026-12-04T23:03:53Z\n"
            ),
            "command": {
                "name": "usage",
                "data": {
                    "email": "Alice@Example.com",
                    "groups": [{
                        "displayName": "Gemini Models",
                        "buckets": [{
                            "id": "gemini-weekly",
                            "window": "weekly",
                            "remaining_fraction": 0.81,
                            "reset_time": "2026-12-10T06:47:42Z"
                        }, {
                            "id": "gemini-5h",
                            "window": "5h",
                            "remaining_fraction": 0.93,
                            "reset_time": "2026-12-04T23:03:53Z"
                        }]
                    }, {
                        "buckets": [{
                            "id": "3p-weekly", "window": "weekly",
                            "remaining_fraction": 0.67, "reset_time": "2026-12-09T22:00:00Z"
                        }, {
                            "id": "3p-5h", "window": "5h",
                            "remaining_fraction": 0.88, "reset_time": "2026-12-04T23:00:00Z"
                        }]
                    }]
                }
            }
        });
        let (dir, exe) = binary("fw-gemini-text-table");
        let matching = parse_usage_json(payload.to_string().as_bytes(), NOW).unwrap();
        payload["command"]["data"]["email"] = json!("other@example.com");
        let mismatched = parse_usage_json(payload.to_string().as_bytes(), NOW).unwrap();
        let mut prober = Prober::new(
            Fake::new(GOOD_HELP, vec![Ok(matching), Ok(mismatched)]),
            None,
        );
        let reading = prober.collect(Some(&exe), NOW, Some("alice@example.com"));
        assert_eq!(reading["account_verified"], true);
        assert_eq!(reading["primary"]["pct"], 7.0);
        assert_eq!(reading["secondary"]["pct"], 19.0);
        assert_eq!(prober.cli.usage_calls, 1);
        let saved = status_value(Some(&reading), NOW + 30.0, 30.0);
        let claude = &saved["antigravity_claude"];
        assert_eq!(claude["as_of"], NOW as i64);
        assert_eq!(claude["primary"]["pct"], 12.0);
        assert_eq!(claude["secondary"]["pct"], 33.0);
        assert_eq!(claude["primary"]["resets_at_epoch"], 1_796_425_200_i64);
        assert_eq!(claude["secondary"]["resets_at_epoch"], 1_796_853_600_i64);
        assert_eq!(
            prober.collect(Some(&exe), NOW + CLI_CADENCE_S, Some("alice@example.com")),
            json!({"reason": "account_unverified"})
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn claude_only_response_does_not_invent_gemini_windows() {
        let payload = json!({
            "status": "SUCCESS", "num_turns": 0, "usage": {"total_tokens": 0},
            "command": {"name": "usage", "data": {"groups": [{"buckets": [{
                "id": "3p-weekly", "window": "weekly", "remaining_fraction": 0.75,
                "reset_time": "2026-12-09T22:00:00Z"
            }]}]}}
        });
        let report = parse_usage_json(payload.to_string().as_bytes(), NOW).unwrap();
        let result = meter_value(&report, false);
        assert_eq!(result["reason"], "missing_buckets");
        assert!(result.get("secondary").is_none());
        assert_eq!(result["antigravity_claude"]["secondary"]["pct"], 25.0);
        assert_eq!(result["as_of"], result["antigravity_claude"]["as_of"]);
    }

    #[test]
    fn array_valued_response_or_command_data_is_rejected_as_invalid_data() {
        let groups = json!([{
            "displayName": "Gemini",
            "buckets": [{
                "bucketId": "gemini-5h",
                "window": "5h",
                "remainingFraction": 0.25,
                "resetTime": "2026-12-04T23:00:00Z"
            }]
        }]);
        let array_response = json!({
            "status": "SUCCESS",
            "num_turns": 0,
            "conversation_id": "",
            "usage": {"total_tokens": 0},
            "response": [groups],
            "command": {
                "name": "usage",
                "data": {
                    "email": "alice@example.com",
                    "groups": groups
                }
            }
        });
        assert_eq!(
            parse_usage_json(array_response.to_string().as_bytes(), NOW),
            Err(MeterError::InvalidData)
        );

        let array_command_data = json!({
            "status": "SUCCESS",
            "num_turns": 0,
            "conversation_id": "",
            "usage": {"total_tokens": 0},
            "command": {
                "name": "usage",
                "data": [groups]
            }
        });
        assert_eq!(
            parse_usage_json(array_command_data.to_string().as_bytes(), NOW),
            Err(MeterError::InvalidData)
        );
    }

    #[test]
    fn array_valued_envelope_or_usage_is_rejected_as_invalid_data() {
        let array_usage = json!({
            "status": "SUCCESS",
            "num_turns": 0,
            "conversation_id": "",
            "usage": [1, 2, 3],
            "command": {
                "name": "usage",
                "data": {}
            }
        });
        assert_eq!(
            parse_usage_json(array_usage.to_string().as_bytes(), NOW),
            Err(MeterError::InvalidData)
        );

        let array_command = json!({
            "status": "SUCCESS",
            "num_turns": 0,
            "conversation_id": "",
            "usage": {"total_tokens": 0},
            "command": ["usage"]
        });
        assert_eq!(
            parse_usage_json(array_command.to_string().as_bytes(), NOW),
            Err(MeterError::InvalidData)
        );

        let array_root = json!(["SUCCESS", null, 0, "", [0, 0, 0, 0, 0], ["usage"]]);
        assert_eq!(
            parse_usage_json(array_root.to_string().as_bytes(), NOW),
            Err(MeterError::InvalidData)
        );
    }

    #[test]
    fn no_tos_noncompliant_gemini_scraper_references_remain_in_fw_daemon_src() {
        let src_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let forbidden = [
            concat!("bound_account", "_script"),
            concat!("collect_bound", "_account"),
            concat!("gemini_meter", ".py"),
            concat!("--daemon-app", "-only"),
        ];
        for entry in fs::read_dir(&src_dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().and_then(|s| s.to_str()) != Some("rs") {
                continue;
            }
            let content = fs::read_to_string(&path).unwrap();
            for needle in forbidden {
                assert!(
                    !content.contains(needle),
                    "forbidden reference {needle:?} found in {}",
                    path.display()
                );
            }
        }
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn command_output_rejects_oversized_stalling_cli_promptly() {
        use std::io::{self, Write};

        const MODE_ENV: &str = "FW_TEST_GEMINI_OUTPUT_MODE";
        if let Ok(mode) = env::var(MODE_ENV) {
            if mode == "stdout" {
                io::stdout().write_all(&[b'x'; 2048]).unwrap();
            } else if mode == "stderr" {
                io::stderr().write_all(&[b'x'; 2048]).unwrap();
            } else {
                io::stdout().write_all(&[b'x'; 768]).unwrap();
                io::stderr().write_all(&[b'x'; 768]).unwrap();
            }
            io::stdout().flush().unwrap();
            io::stderr().flush().unwrap();
            thread::sleep(Duration::from_secs(12));
            return;
        }

        for (mode, merge_stderr) in [
            ("stdout", false),
            ("stderr", true),
            ("combined", true),
            ("stderr", false),
            ("combined", false),
        ] {
            let mut command = Command::new(env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "gemini::tests::command_output_rejects_oversized_stalling_cli_promptly",
                    "--nocapture",
                ])
                .env(MODE_ENV, mode);
            let start = Instant::now();
            let result = command_output(
                command,
                Duration::from_secs(6),
                merge_stderr,
                1024,
                &StderrTail::default(),
            );
            assert_eq!(
                result,
                Err("cli_output_overflow"),
                "{mode}, merge_stderr={merge_stderr}"
            );
            assert!(
                start.elapsed() < Duration::from_secs(3),
                "{mode}, merge_stderr={merge_stderr}"
            );
        }
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn usage_rejects_invalid_utf8_in_cli_json_stdout() {
        let dir = temp_root("fw-gemini-utf8");
        let path = dir.join("usage.json");
        let mut bytes = json!({
            "status": "SUCCESS",
            "num_turns": 0,
            "usage": {"total_tokens": 0},
            "command": {
                "name": "usage",
                "data": {
                    "groups": [{
                        "displayName": "Gemini",
                        "buckets": [{
                            "bucketId": "gemini-5h",
                            "window": "5h",
                            "remainingFraction": 0.7,
                            "resetTime": "2026-12-04T23:00:00Z"
                        }]
                    }]
                }
            }
        })
        .to_string()
        .into_bytes();
        let command = || {
            #[cfg(unix)]
            let mut cmd = Command::new("sh");
            #[cfg(unix)]
            cmd.args(["-c", "echo diagnostic >&2; cat \"$1\"", "sh"])
                .arg(&path);
            #[cfg(windows)]
            let mut cmd = Command::new("powershell.exe");
            #[cfg(windows)]
            cmd.args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "[Console]::Error.WriteLine('diagnostic'); $bytes = [IO.File]::ReadAllBytes($env:FW_TEST_GEMINI_JSON); [Console]::OpenStandardOutput().Write($bytes, 0, $bytes.Length)",
            ])
            .env("FW_TEST_GEMINI_JSON", &path);
            cmd
        };

        fs::write(&path, &bytes).unwrap();
        run_usage(command(), NOW, &StderrTail::default()).unwrap();
        let index = bytes.windows(6).position(|part| part == b"Gemini").unwrap();
        bytes[index] = 0xff;
        fs::write(&path, &bytes).unwrap();
        let result = run_usage(command(), NOW, &StderrTail::default());
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(result, Err(MeterError::InvalidData));
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn command_output_timeout_reaps_the_process_tree() {
        use std::fs::TryLockError;

        const DIR_ENV: &str = "FW_TEST_GEMINI_PROCESS_TREE_DIR";
        const GRANDCHILD_ENV: &str = "FW_TEST_GEMINI_GRANDCHILD";
        let test_command = || {
            let mut cmd = Command::new(env::current_exe().unwrap());
            cmd.args([
                "--exact",
                "gemini::tests::command_output_timeout_reaps_the_process_tree",
            ]);
            cmd
        };
        if let Some(dir) = env::var_os(DIR_ENV).map(PathBuf::from) {
            if env::var_os(GRANDCHILD_ENV).is_some() {
                let lock = fs::File::options()
                    .read(true)
                    .write(true)
                    .open(dir.join("lock"))
                    .unwrap();
                lock.lock().unwrap();
                fs::write(dir.join("ready"), []).unwrap();
                thread::sleep(Duration::from_secs(12));
                return;
            }
            let mut child = test_command().env(GRANDCHILD_ENV, "1").spawn().unwrap();
            let _ = child.wait();
            return;
        }

        let dir = temp_root("fw-gemini-tree");
        let lock = fs::File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(dir.join("lock"))
            .unwrap();
        let mut command = test_command();
        command.env(DIR_ENV, &dir);
        let result = command_output(
            command,
            Duration::from_secs(3),
            false,
            HELP_MAX_BYTES,
            &StderrTail::default(),
        );
        assert!(
            dir.join("ready").is_file(),
            "grandchild did not acquire its lock"
        );
        assert_eq!(result, Err("cli_timeout"));

        // The OS releases the lock when the grandchild exits, even if its PID is still a zombie.
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(20));
                }
                Err(err) => panic!("grandchild lock was not released after timeout: {err}"),
            }
        }
        drop(lock);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_agy_uses_path_only_without_an_override() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_root("fw-agy-mac");
        let exe = root.join("agy");
        fs::write(&exe, "").unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        let path = Some(root.as_os_str().to_owned());
        assert_eq!(macos_cli_path(None, path.clone()), Some(exe));
        assert_eq!(macos_cli_path(Some("missing".into()), path), None);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cli_and_state_paths_follow_the_python_collector() {
        let (dir, exe) = binary("fw-gemini-paths");
        let os = |p: &Path| Some(p.as_os_str().to_owned());
        // AGY_BIN, when set, is the only candidate.
        assert_eq!(cli_path_from(os(&exe), None, None), Some(exe.clone()));
        assert_eq!(
            cli_path_from(os(&dir.join("absent.exe")), os(&dir), os(&dir)),
            None
        );
        assert_eq!(
            cli_path_from(Some(OsString::from("  ")), os(&dir), None),
            None
        );
        assert_eq!(
            cli_path_from(Some(OsString::from("agy.exe")), os(&dir), None),
            None
        );
        let installed = dir.join("agy").join("bin");
        fs::create_dir_all(&installed).unwrap();
        fs::write(installed.join("agy.exe"), b"x").unwrap();
        let found = cli_path_from(None, os(&dir), os(&dir));
        if cfg!(windows) {
            assert_eq!(found, Some(installed.join("agy.exe")));
            let path = env::join_paths([Path::new("."), &dir]).unwrap();
            assert_eq!(
                cli_path_from(None, os(&dir.join("missing")), Some(path)),
                Some(exe.clone())
            );
        } else {
            assert_eq!(found, None);
        }
        assert_eq!(cli_path_from(None, None, None), None);

        let text = |s: &str| Some(OsString::from(s));
        let tail = Path::new("claude-usage-watch").join("gemini_cli_state.json");
        assert_eq!(
            state_file_from(text("L"), text("X"), text("H")),
            Some(Path::new("L").join(&tail))
        );
        assert_eq!(
            state_file_from(text(""), text("X"), text("H")),
            Some(Path::new("X").join(&tail))
        );
        assert_eq!(
            state_file_from(None, None, text("H")),
            Some(
                Path::new("H")
                    .join(".claude-usage-watch")
                    .join("gemini_cli_state.json")
            )
        );
        assert_eq!(state_file_from(None, None, None), None);
        assert!(supports_usage_subcommand(GOOD_HELP));
        assert!(!supports_usage_subcommand(
            "--print-timeout --output-format"
        ));
        let _ = fs::remove_dir_all(&dir);
    }
}
