//! Native `usage_statusline` matching `usage_statusline.py`, including OS lock interop
//! (`claude_meter.json.lock`), 300s future skew recovery, ties-to-even percentage rounding,
//! and concurrent stdin/stdout pumping for `--wrap`.

use crate::core_compat::json::{
    format_round_ties_even_int, json_eq_python, parse_number_lenient, parse_strict,
    round_ties_even, to_python_json_indented, JsonLimits, NonFinitePolicy,
};
use crate::core_compat::storage::{
    abspath, atomic_write_bytes, check_leaf_regular, expand_user, lock_sidecar, LockError,
};
use serde_json::{json, Map, Value};
use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const METER_FILE: &str = "claude_meter.json";
pub const FUTURE_SKEW_S: f64 = 300.0;
pub const LOCK_SUFFIX: &str = ".lock";
pub const LOCK_WAIT: Duration = Duration::from_secs(1);
const LOCK_POLL: Duration = Duration::from_millis(20);
pub const METER_REFRESH_S: f64 = 30.0;
pub const WRAP_FILE: &str = "statusline_wrapped.json";
pub const WRAP_TIMEOUT: Duration = Duration::from_secs(10);
pub const WRAP_KILL_DRAIN: Duration = Duration::from_secs(2);
pub const MAX_STDIN: usize = 8 << 20;
const MAX_JSON_DEPTH: usize = 512;

fn lenient_limits(max_bytes: usize) -> JsonLimits {
    JsonLimits {
        max_bytes,
        max_depth: MAX_JSON_DEPTH,
        allow_bom: true,
        reject_duplicate_keys: false,
        non_finite: NonFinitePolicy::Preserve,
        max_int_digits: None,
        reject_out_of_range_ints: false,
    }
}

fn now_unix() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn pct_from_val(v: Option<&Value>) -> Option<String> {
    let x = parse_number_lenient(v?)?;
    Some(format!("{}%", format_round_ties_even_int(x)))
}

fn pct_from_f64(x: f64) -> Option<String> {
    x.is_finite()
        .then(|| format!("{}%", format_round_ties_even_int(x)))
}

/// Filter `rate_limits` to dict windows of plain finite numbers/strings with a valid `used_percentage`.
pub fn clean_limits(rl: Option<&Value>) -> Map<String, Value> {
    let mut out = Map::new();
    let Some(Value::Object(map)) = rl else {
        return out;
    };
    for (k, w) in map {
        let Some(Value::Object(w_map)) = Some(w) else {
            continue;
        };
        let mut win = Map::new();
        for (a, b) in w_map {
            match b {
                Value::String(_) => {
                    win.insert(a.clone(), b.clone());
                }
                Value::Number(_) if parse_number_lenient(b).is_some() => {
                    win.insert(a.clone(), b.clone());
                }
                _ => {}
            }
        }
        if win
            .get("used_percentage")
            .and_then(parse_number_lenient)
            .is_some()
        {
            out.insert(k.clone(), Value::Object(win));
        }
    }
    out
}

fn read_json_object_checked(path: &Path) -> io::Result<Map<String, Value>> {
    let f = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(e) => return Err(e),
    };
    let mut bytes = Vec::new();
    f.take((MAX_STDIN + 1) as u64).read_to_end(&mut bytes)?;
    match parse_strict(&bytes, lenient_limits(MAX_STDIN)) {
        Ok(Value::Object(m)) => Ok(m),
        _ => Ok(Map::new()),
    }
}

fn load_object(path: &Path) -> Map<String, Value> {
    if check_leaf_regular(path).is_err() {
        return Map::new();
    }
    read_json_object_checked(path).unwrap_or_default()
}

fn atomic_write_meter(path: &Path, obj: &Value) -> io::Result<()> {
    let text = to_python_json_indented(obj, 1);
    atomic_write_bytes(path, text.as_bytes(), true, 4, 30)
}

fn sweep_temps(daemon_dir: &Path, now: f64) {
    let prefix = format!("{METER_FILE}.");
    let Ok(entries) = fs::read_dir(daemon_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.starts_with(&prefix) && name_str.ends_with(".tmp") {
            if let Ok(mtime) = entry.metadata().and_then(|m| m.modified()) {
                if let Ok(dur) = mtime.duration_since(UNIX_EPOCH) {
                    if now - dur.as_secs_f64() > 300.0 {
                        let _ = fs::remove_file(entry.path());
                    }
                }
            }
        }
    }
}

fn lock_path_for(meter_path: &Path) -> PathBuf {
    let mut os = meter_path.as_os_str().to_os_string();
    os.push(LOCK_SUFFIX);
    PathBuf::from(os)
}

/// Save `rate_limits` to `<skill>/daemon/claude_meter.json` under `<meter>.lock`.
/// Returns `Ok(true)` if written, `Ok(false)` if skipped (no limits, lock busy, older/unchanged),
/// or `Err` on filesystem/non-regular-target errors (caught by CLI entrypoint so statusline never fails).
pub fn save(data: &Map<String, Value>, skill: &Path) -> io::Result<bool> {
    if let Some(now) = crate::contract_now() {
        return save_with_clock(data, skill, || now, LOCK_WAIT);
    }
    save_with_clock(data, skill, now_unix, LOCK_WAIT)
}

pub fn save_with_clock<F>(
    data: &Map<String, Value>,
    skill: &Path,
    mut clock: F,
    lock_wait: Duration,
) -> io::Result<bool>
where
    F: FnMut() -> f64,
{
    let rl = clean_limits(data.get("rate_limits"));
    if rl.is_empty() {
        return Ok(false);
    }
    let now = clock();
    let mut seen = now;
    let mut observation_provenance = "HookReceiptTime";
    if let Some(tp) = data.get("transcript_path").and_then(Value::as_str) {
        if !tp.is_empty() {
            let expanded = expand_user(tp);
            if let Ok(mtime) = fs::metadata(&expanded).and_then(|m| m.modified()) {
                if let Ok(dur) = mtime.duration_since(UNIX_EPOCH) {
                    let mtime_secs = dur.as_secs_f64();
                    if mtime_secs <= now {
                        seen = mtime_secs;
                        observation_provenance = "TranscriptMtimeProxy";
                    }
                    // Future mtime: skip — seen stays as now, provenance stays HookReceiptTime
                }
            }
        }
    }
    let daemon_dir = skill.join("daemon");
    fs::create_dir_all(&daemon_dir)?;
    let path = daemon_dir.join(METER_FILE);
    let sid = data
        .get("session_id")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    let rl_val = Value::Object(rl);
    let mut obj = Map::new();
    obj.insert("v".to_owned(), json!(1));
    obj.insert("source".to_owned(), Value::String("statusline".to_owned()));
    obj.insert("written_at".to_owned(), json!(round_ties_even(now, 3)));
    obj.insert("observed_at".to_owned(), json!(round_ties_even(seen, 3)));
    obj.insert("hook_receipt_at".to_owned(), json!(round_ties_even(now, 3)));
    obj.insert(
        "observation_provenance".to_owned(),
        Value::String(observation_provenance.to_owned()),
    );
    obj.insert(
        "session_id".to_owned(),
        sid.clone().map(Value::String).unwrap_or(Value::Null),
    );
    obj.insert("rate_limits".to_owned(), rl_val.clone());
    if let Some(ver) = data.get("version").and_then(Value::as_str) {
        obj.insert("cc_version".to_owned(), Value::String(ver.to_owned()));
    }

    let refresh_s = load_object(&skill.join("config.json"))
        .get("meter_refresh_s")
        .and_then(parse_number_lenient)
        .filter(|&v| v >= 0.0)
        .unwrap_or(METER_REFRESH_S);

    let lock_path = lock_path_for(&path);
    let _guard = match lock_sidecar(&lock_path, lock_wait, LOCK_POLL) {
        Ok(g) => g,
        Err(LockError::Busy) | Err(LockError::Io(_)) => return Ok(false),
    };

    check_leaf_regular(&path)?;
    let old = match read_json_object_checked(&path) {
        Ok(m) => m,
        Err(_) => return Ok(false), // unreadable cache may contain a newer observation
    };
    let old_seen = old.get("observed_at").and_then(parse_number_lenient);
    // Judge future skew on the clock read inside the lock (suspend/resume safety).
    let compare_now = clock();
    if let Some(os) = old_seen {
        if os <= compare_now + FUTURE_SKEW_S {
            let same = old.get("source").and_then(Value::as_str) == Some("statusline")
                && sid.is_some()
                && old.get("session_id").and_then(Value::as_str) == sid.as_deref();
            if !same && os > seen {
                return Ok(false);
            }
            if same
                && old
                    .get("rate_limits")
                    .is_some_and(|orl| json_eq_python(orl, &rl_val))
                && (seen - os) < refresh_s
            {
                return Ok(false);
            }
        }
    }
    // Statusline invocations are separate processes. Use the previous successful
    // write as the sweep marker so frequent writes cannot postpone cleanup.
    const SWEEP_INTERVAL_S: f64 = 3600.0;
    let hour = |t: f64| (t / SWEEP_INTERVAL_S).floor();
    let due = old.get("written_at").and_then(parse_number_lenient)
        .is_none_or(|previous| hour(previous) != hour(round_ties_even(now, 3)));
    let result = atomic_write_meter(&path, &Value::Object(obj));
    drop(_guard);
    if due || result.is_err() {
        sweep_temps(&daemon_dir, now);
    }
    result?;
    Ok(true)
}

fn truthy_model_name(m: Option<&Value>) -> Option<&str> {
    match m {
        Some(Value::Object(obj)) => {
            let disp = obj.get("display_name");
            let chosen = match disp {
                Some(Value::String(s)) if !s.is_empty() => Some(Value::String(s.clone())),
                Some(Value::Bool(true)) => disp.cloned(),
                Some(Value::Number(n)) if n.as_f64() != Some(0.0) => disp.cloned(),
                Some(Value::Array(a)) if !a.is_empty() => disp.cloned(),
                Some(Value::Object(o)) if !o.is_empty() => disp.cloned(),
                _ => obj.get("id").cloned(),
            };
            // Re-borrow directly from obj for the string case.
            match chosen {
                Some(Value::String(_)) => {
                    if let Some(Value::String(s)) = obj.get("display_name") {
                        if !s.is_empty() {
                            return Some(s.as_str());
                        }
                    }
                    obj.get("id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                }
                _ => None,
            }
        }
        Some(Value::String(s)) if !s.is_empty() => Some(s.as_str()),
        _ => None,
    }
}

/// Format `[model] ctx N% | 5h N% | 7d N% | spend N%` matching `usage_statusline.status_line()`.
pub fn status_line(data: &Map<String, Value>) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut head = match truthy_model_name(data.get("model")) {
        Some(name) => format!("[{name}]"),
        None => String::new(),
    };

    let (ac_pct, full_pct) = context_pct_pair(data);
    let ctx_label = match (ac_pct, full_pct) {
        (Some(ac), Some(full)) if ac != full => Some(format!("ac {ac} / full {full}")),
        (Some(only), _) | (None, Some(only)) => Some(format!("ctx {only}")),
        (None, None) => None,
    };
    if let Some(label) = ctx_label {
        if !head.is_empty() {
            head.push(' ');
        }
        head.push_str(&label);
    }
    if !head.is_empty() {
        parts.push(head);
    }

    if let Some(rl) = data.get("rate_limits").and_then(Value::as_object) {
        for (key, lab, _) in LIMIT_WINDOWS {
            if let Some(w) = rl.get(key).and_then(Value::as_object) {
                if let Some(p) = pct_from_val(w.get("used_percentage")) {
                    parts.push(format!("{lab} {p}"));
                }
            }
        }
    }

    parts.join(" | ")
}

/// Full-window usage percentage derived from `current_usage` token counts over `context_window_size`.
fn context_full_window_pct(cw: &Map<String, Value>) -> Option<f64> {
    let cu = cw.get("current_usage").and_then(Value::as_object)?;
    let sz = cw
        .get("context_window_size")
        .and_then(parse_number_lenient)?;
    if sz <= 0.0 {
        return None;
    }
    let input = cu.get("input_tokens").and_then(parse_number_lenient)?;
    let cache_create = if cu.contains_key("cache_creation_input_tokens") {
        cu.get("cache_creation_input_tokens")
            .and_then(parse_number_lenient)?
    } else {
        0.0
    };
    let cache_read = if cu.contains_key("cache_read_input_tokens") {
        cu.get("cache_read_input_tokens")
            .and_then(parse_number_lenient)?
    } else {
        0.0
    };
    if input < 0.0 || cache_create < 0.0 || cache_read < 0.0 {
        return None;
    }
    let used = input + cache_create + cache_read;
    (used.is_finite() && used <= sz).then_some(100.0 * (used / sz))
}

/// Pair of `(auto_compact_pct, full_window_pct)` strings from `context_window`.
fn context_pct_pair(data: &Map<String, Value>) -> (Option<String>, Option<String>) {
    let Some(cw) = data.get("context_window").and_then(Value::as_object) else {
        return (None, None);
    };
    let ac = cw
        .get("used_percentage")
        .and_then(parse_number_lenient)
        .and_then(pct_from_f64);
    let full = context_full_window_pct(cw).and_then(pct_from_f64);
    (ac, full)
}

/// Environment switch that turns on compact statusline output (parity with `--compact`).
pub const COMPACT_ENV: &str = "FW_COMPACT_STATUSLINE";
/// Marker printed in compact mode for a signal that is present but unreadable.
/// Unknown is never rendered as `0%`.
pub const UNKNOWN_MARK: &str = "?";
/// Rate-limit windows in render order: (input key, default label, compact label).
const LIMIT_WINDOWS: [(&str, &str, &str); 3] = [
    ("five_hour", "5h", "5h"),
    ("seven_day", "7d", "7d"),
    ("spend_limit", "spend", "sp"),
];

/// True when `value` is an affirmative switch (`1`, `true`, `yes`, `on`; case-insensitive).
pub fn env_flag_truthy(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Resolve compact mode: the CLI flag wins; otherwise `FW_COMPACT_STATUSLINE` decides.
pub fn compact_requested(cli_flag: bool) -> bool {
    cli_flag
        || env::var(COMPACT_ENV)
            .map(|v| env_flag_truthy(&v))
            .unwrap_or(false)
}

/// Collapse every whitespace/control run to one space and trim, so a model name can never
/// inject newlines or trailing whitespace into the single-line statusline.
fn single_line(text: &str) -> String {
    text.split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Compact single-line form: `model ctxN% 5hN% 7dN% spN%`, space separated, no trailing
/// whitespace. Carries every signal of [`status_line`]; a window or context block that is
/// present but unreadable renders as `?` (never `0%`); absent blocks are omitted.
pub fn status_line_compact(data: &Map<String, Value>) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(name) = truthy_model_name(data.get("model")) {
        let name = single_line(name);
        if !name.is_empty() {
            parts.push(name);
        }
    }

    let ctx_present = data
        .get("context_window")
        .is_some_and(|v| v.as_object().is_some_and(|m| !m.is_empty()));
    match context_pct_pair(data) {
        (Some(ac), Some(full)) if ac != full => {
            parts.push(format!("ac{ac}"));
            parts.push(format!("full{full}"));
        }
        (Some(only), _) | (None, Some(only)) => parts.push(format!("ctx{only}")),
        (None, None) if ctx_present => parts.push(format!("ctx{UNKNOWN_MARK}")),
        (None, None) => {}
    }

    if let Some(rl) = data.get("rate_limits").and_then(Value::as_object) {
        for (key, _, lab) in LIMIT_WINDOWS {
            let Some(w) = rl.get(key) else {
                continue;
            };
            let pct = w
                .as_object()
                .and_then(|m| pct_from_val(m.get("used_percentage")));
            parts.push(format!("{lab}{}", pct.as_deref().unwrap_or(UNKNOWN_MARK)));
        }
    }

    parts.join(" ")
}

/// Read the wrapped user status line command from `<skill>/statusline_wrapped.json`.
pub fn wrapped_command(skill: &Path) -> Option<String> {
    let doc = load_object(&skill.join(WRAP_FILE));
    let sl = doc.get("statusLine").and_then(Value::as_object)?;
    let cmd = sl.get("command").and_then(Value::as_str)?;
    if cmd.trim().is_empty() {
        return None;
    }
    let lower = cmd.to_ascii_lowercase();
    if lower.contains("usage_statusline.py")
        || (lower.contains("fw-hook-shim") && lower.contains("usage_statusline"))
    {
        return None;
    }
    Some(cmd.to_owned())
}

/// Resolve the shell used for `--wrap`: Git Bash -> noninteractive PowerShell on Windows, `/bin/sh` on Unix.
pub fn shell_for_wrap(cmd: &str) -> (PathBuf, Vec<String>) {
    #[cfg(not(windows))]
    {
        (
            PathBuf::from("/bin/sh"),
            vec!["-c".to_owned(), cmd.to_owned()],
        )
    }
    #[cfg(windows)]
    {
        let mut cands: Vec<PathBuf> = Vec::new();
        if let Some(env_bash) = env::var_os("CLAUDE_CODE_GIT_BASH_PATH") {
            if !env_bash.is_empty() {
                cands.push(PathBuf::from(env_bash));
            }
        }
        if let Some(git_exe) = which_git_windows() {
            if let Some(git_root) = git_exe.parent().and_then(Path::parent) {
                cands.push(git_root.join("bin").join("bash.exe"));
            }
        }
        for var in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(base) = env::var_os(var) {
                if !base.is_empty() {
                    cands.push(PathBuf::from(base).join("Git").join("bin").join("bash.exe"));
                }
            }
        }
        for cand in cands {
            if cand.is_file() {
                return (cand, vec!["-c".to_owned(), cmd.to_owned()]);
            }
        }
        (
            PathBuf::from("powershell.exe"),
            vec![
                "-NoProfile".to_owned(),
                "-NonInteractive".to_owned(),
                "-Command".to_owned(),
                cmd.to_owned(),
            ],
        )
    }
}

#[cfg(windows)]
fn which_git_windows() -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        for name in ["git.exe", "git.cmd", "git.bat"] {
            let cand = dir.join(name);
            if cand.is_file() {
                return Some(abspath(&cand));
            }
        }
    }
    None
}

#[cfg(windows)]
struct WinJob(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl WinJob {
    fn attach(child: &Child) -> Option<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::JobObjects::{AssignProcessToJobObject, CreateJobObjectW};
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let ok = unsafe { AssignProcessToJobObject(handle, child.as_raw_handle() as HANDLE) };
        if ok == 0 {
            unsafe {
                CloseHandle(handle);
            }
            return None;
        }
        Some(Self(handle))
    }

    fn terminate(&self) -> bool {
        use windows_sys::Win32::System::JobObjects::TerminateJobObject;
        unsafe { TerminateJobObject(self.0, 1) != 0 }
    }
}

#[cfg(windows)]
impl Drop for WinJob {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        unsafe {
            CloseHandle(self.0);
        }
    }
}

#[cfg(windows)]
fn taskkill_tree(pid: u32, drain_deadline: Instant) {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
    let Ok(mut tk) = fw_core::child_env::command(fw_core::windows_host::system_tool("taskkill.exe").unwrap_or_default(), fw_core::child_env::Child::Tool)
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
    else {
        return;
    };
    loop {
        match tk.try_wait() {
            Ok(Some(_)) | Err(_) => break,
            Ok(None) => {
                let rem = drain_deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    let _ = tk.kill();
                    let _ = tk.wait();
                    break;
                }
                thread::sleep(rem.min(Duration::from_millis(10)));
            }
        }
    }
}

#[cfg(windows)]
fn end_tree(child: &mut Child, job: Option<&WinJob>, drain_deadline: Instant) {
    let mut job_ok = false;
    if let Some(j) = job {
        job_ok = j.terminate();
    }
    if job_ok {
        let grace = (Instant::now() + Duration::from_millis(50)).min(drain_deadline);
        while Instant::now() < grace {
            if !matches!(child.try_wait(), Ok(None)) {
                return;
            }
            let rem = grace.saturating_duration_since(Instant::now());
            thread::sleep(rem.min(Duration::from_millis(5)));
        }
    }
    // Only invoke taskkill while the child itself is still alive (never on an exited PID).
    if matches!(child.try_wait(), Ok(None)) {
        taskkill_tree(child.id(), drain_deadline);
    }
    let _ = child.kill();
}

#[cfg(unix)]
fn end_tree(child: &mut Child, _drain_deadline: Instant) {
    if let Ok(pid) = libc::pid_t::try_from(child.id()) {
        if pid > 1 {
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
    }
    let _ = child.kill();
}

fn run_wrapped_with_limits(
    cmd: &str,
    raw: &[u8],
    timeout: Duration,
    kill_drain: Duration,
) -> Option<Vec<u8>> {
    let (program, args) = shell_for_wrap(cmd);
    let mut command = fw_core::child_env::command(program, fw_core::child_env::Child::Operator);
    command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 && libc::setpgid(0, 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }

    let mut child = command.spawn().ok()?;
    #[cfg(windows)]
    let job = WinJob::attach(&child);

    let mut child_stdin = child.stdin.take()?;
    let mut child_stdout = child.stdout.take()?;

    let (writer_tx, writer_rx) = mpsc::channel::<()>();
    let (reader_tx, reader_rx) = mpsc::channel::<Vec<u8>>();

    let input_bytes = raw.to_vec();
    let writer = thread::spawn(move || {
        let _ = child_stdin.write_all(&input_bytes);
        let _ = child_stdin.flush();
        drop(child_stdin);
        let _ = writer_tx.send(());
    });
    let reader = thread::spawn(move || {
        let mut out = Vec::new();
        let _ = child_stdout.read_to_end(&mut out);
        drop(child_stdout);
        let _ = reader_tx.send(out);
    });

    let deadline = Instant::now() + timeout;
    let mut child_exited = false;
    let mut writer_done = false;
    let mut stdout_bytes: Option<Vec<u8>> = None;
    let mut timed_out = false;

    loop {
        match child.try_wait() {
            Ok(Some(_status)) => {
                child_exited = true;
                break;
            }
            Ok(None) => {
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    timed_out = true;
                    break;
                }
                thread::sleep(rem.min(Duration::from_millis(10)));
            }
            Err(_) => {
                timed_out = true;
                break;
            }
        }
    }

    if !timed_out {
        let rem = deadline.saturating_duration_since(Instant::now());
        match writer_rx.recv_timeout(rem) {
            Ok(()) => writer_done = true,
            Err(_) => timed_out = true,
        }
    }
    if !timed_out {
        let rem = deadline.saturating_duration_since(Instant::now());
        match reader_rx.recv_timeout(rem) {
            Ok(bytes) => stdout_bytes = Some(bytes),
            Err(_) => timed_out = true,
        }
    }

    if timed_out {
        let drain_deadline = Instant::now() + kill_drain;
        #[cfg(windows)]
        end_tree(&mut child, job.as_ref(), drain_deadline);
        #[cfg(unix)]
        end_tree(&mut child, drain_deadline);

        if !child_exited {
            loop {
                match child.try_wait() {
                    Ok(Some(_)) | Err(_) => {
                        child_exited = true;
                        break;
                    }
                    Ok(None) => {
                        let rem = drain_deadline.saturating_duration_since(Instant::now());
                        if rem.is_zero() {
                            break;
                        }
                        thread::sleep(rem.min(Duration::from_millis(10)));
                    }
                }
            }
        }
        if !writer_done {
            let rem = drain_deadline.saturating_duration_since(Instant::now());
            if writer_rx.recv_timeout(rem).is_ok() {
                writer_done = true;
            }
        }
        let mut reader_done = stdout_bytes.is_some();
        if !reader_done {
            let rem = drain_deadline.saturating_duration_since(Instant::now());
            if reader_rx.recv_timeout(rem).is_ok() {
                reader_done = true;
            }
        }
        if writer_done {
            let _ = writer.join();
        }
        if reader_done {
            let _ = reader.join();
        }
        let _ = child_exited;
        return None;
    }

    let _ = writer.join();
    let _ = reader.join();
    stdout_bytes
}

/// Run the wrapped status line command with concurrent stdin/stdout pumping and a bounded deadline.
pub fn run_wrapped_with_timeout(cmd: &str, raw: &[u8], timeout: Duration) -> Option<Vec<u8>> {
    run_wrapped_with_limits(cmd, raw, timeout, WRAP_KILL_DRAIN)
}

pub fn run_wrapped(cmd: &str, raw: &[u8]) -> Option<Vec<u8>> {
    run_wrapped_with_timeout(cmd, raw, WRAP_TIMEOUT)
}

pub fn run_io(skill: &Path, quiet: bool, wrap: bool, stdin: impl Read, stdout: impl Write) {
    run_io_with(skill, quiet, wrap, false, stdin, stdout);
}

/// Like [`run_io`], with `compact` selecting [`status_line_compact`] for the built-in line.
/// `--quiet` still prints nothing and `--wrap` output from the user's command is passed
/// through untouched; compact only changes the fallback line. Unreadable or corrupt stdin
/// prints nothing (fail closed), exactly as the default mode does.
pub fn run_io_with(
    skill: &Path,
    quiet: bool,
    wrap: bool,
    compact: bool,
    stdin: impl Read,
    mut stdout: impl Write,
) {
    let skill_abs = abspath(&expand_user(&skill.to_string_lossy()));
    let mut raw = Vec::new();
    let _ = stdin.take((MAX_STDIN + 1) as u64).read_to_end(&mut raw);

    let data: Option<Map<String, Value>> =
        if raw.len() <= MAX_STDIN && raw.iter().any(|b| !b.is_ascii_whitespace()) {
            match parse_strict(&raw, lenient_limits(MAX_STDIN)) {
                Ok(Value::Object(m)) => Some(m),
                _ => None,
            }
        } else {
            None
        };

    if let Some(ref map) = data {
        let _ = save(map, &skill_abs);
    }
    if quiet {
        return;
    }
    if wrap {
        if let Some(cmd) = wrapped_command(&skill_abs) {
            let slice = &raw[..raw.len().min(MAX_STDIN)];
            if let Some(got) = run_wrapped(&cmd, slice) {
                let _ = stdout.write_all(&got);
                let _ = stdout.flush();
                return;
            }
        }
    }
    if let Some(ref map) = data {
        let line = if compact {
            status_line_compact(map)
        } else {
            status_line(map)
        };
        if !line.is_empty() {
            let _ = stdout.write_all(line.as_bytes());
            let _ = stdout.write_all(b"\n");
            let _ = stdout.flush();
        }
    }
}

pub fn run(skill: &Path, quiet: bool, wrap: bool) {
    run_io(skill, quiet, wrap, io::stdin().lock(), io::stdout().lock());
}

/// CLI entry with compact support: `compact` is the `--compact` flag, OR-ed with
/// `FW_COMPACT_STATUSLINE` via [`compact_requested`].
pub fn run_with(skill: &Path, quiet: bool, wrap: bool, compact: bool) {
    run_io_with(
        skill,
        quiet,
        wrap,
        compact_requested(compact),
        io::stdin().lock(),
        io::stdout().lock(),
    );
}

#[cfg(test)]
mod provenance_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

    fn temp_skill() -> PathBuf {
        let path = env::temp_dir().join(format!(
            "fw-statusline-provenance-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn sweep_runs_on_hour_change_only() {
        let skill = temp_skill();
        let data = json!({"rate_limits": {"five_hour": {"used_percentage": 42}}});
        let save_at = |now| save_with_clock(data.as_object().unwrap(), &skill, || now, LOCK_WAIT);
        let start = (now_unix() / 3600.0).ceil() * 3600.0 + 600.0;
        assert!(save_at(start).unwrap());
        let stale = skill.join("daemon").join(format!("{METER_FILE}.orphan.tmp"));
        fs::write(&stale, b"").unwrap();
        assert!(save_at(start + 1.0).unwrap());
        assert!(stale.exists());
        assert!(save_at(start + 3600.0).unwrap());
        assert!(!stale.exists());
        let _ = fs::remove_dir_all(skill);
    }

    #[test]
    fn transcript_mtime_is_labeled_as_a_proxy_and_write_time_is_retained() {
        let skill = temp_skill();
        let transcript = skill.join("transcript.jsonl");
        fs::write(&transcript, b"{}\n").unwrap();
        let mtime = fs::metadata(&transcript)
            .unwrap()
            .modified()
            .unwrap()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        let now = mtime + 45.0 * 60.0;
        let data = serde_json::from_value::<Map<String, Value>>(json!({
            "transcript_path": transcript,
            "rate_limits": {"five_hour": {"used_percentage": 42}}
        }))
        .unwrap();

        assert!(save_with_clock(&data, &skill, || now, LOCK_WAIT).unwrap());
        let saved = load_object(&skill.join("daemon").join(METER_FILE));
        assert_eq!(saved["observation_provenance"], "TranscriptMtimeProxy");
        assert!((saved["observed_at"].as_f64().unwrap() - mtime).abs() < 1.0);
        assert!((saved["written_at"].as_f64().unwrap() - now).abs() < 1.0);
        let _ = fs::remove_dir_all(skill);
    }

    #[test]
    fn future_transcript_mtime_is_labeled_hook_receipt_not_proxy() {
        let skill = temp_skill();
        let transcript = skill.join("transcript.jsonl");
        fs::write(&transcript, b"{}\n").unwrap();
        let mtime = fs::metadata(&transcript)
            .unwrap()
            .modified()
            .unwrap()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        // Simulate now being before the transcript mtime (clock skew / future file).
        let now = mtime - 60.0;
        let data = serde_json::from_value::<Map<String, Value>>(json!({
            "transcript_path": transcript,
            "rate_limits": {"five_hour": {"used_percentage": 42}}
        }))
        .unwrap();

        assert!(save_with_clock(&data, &skill, || now, LOCK_WAIT).unwrap());
        let saved = load_object(&skill.join("daemon").join(METER_FILE));
        assert_eq!(saved["observation_provenance"], "HookReceiptTime");
        assert!((saved["observed_at"].as_f64().unwrap() - now).abs() < 1.0);
        assert!((saved["hook_receipt_at"].as_f64().unwrap() - now).abs() < 1.0);
        let _ = fs::remove_dir_all(skill);
    }

    #[test]
    fn missing_transcript_is_labeled_receipt_time_not_observed_sample() {
        let skill = temp_skill();
        let now = 1_800_000_000.0;
        let data = serde_json::from_value::<Map<String, Value>>(json!({
            "rate_limits": {"five_hour": {"used_percentage": 42}}
        }))
        .unwrap();

        assert!(save_with_clock(&data, &skill, || now, LOCK_WAIT).unwrap());
        let saved = load_object(&skill.join("daemon").join(METER_FILE));
        assert_eq!(saved["observation_provenance"], "HookReceiptTime");
        assert_eq!(saved["observed_at"], json!(now));
        assert_eq!(saved["hook_receipt_at"], json!(now));
        assert_eq!(saved["written_at"], json!(now));
        let _ = fs::remove_dir_all(skill);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(v: Value) -> Map<String, Value> {
        v.as_object().cloned().unwrap()
    }

    #[test]
    fn env_flag_truthy_accepts_only_affirmatives() {
        for yes in ["1", "true", "TRUE", " yes ", "On"] {
            assert!(env_flag_truthy(yes), "{yes:?}");
        }
        for no in ["", "0", "false", "no", "off", "2", "enabled"] {
            assert!(!env_flag_truthy(no), "{no:?}");
        }
    }

    #[test]
    fn compact_carries_every_default_signal() {
        let data = obj(json!({
            "model": {"display_name": "Sonnet"},
            "context_window": {"used_percentage": 22.5},
            "rate_limits": {
                "five_hour": {"used_percentage": 15.5},
                "seven_day": {"used_percentage": 44},
                "spend_limit": {"used_percentage": 0.5}
            }
        }));
        assert_eq!(
            status_line(&data),
            "[Sonnet] ctx 22% | 5h 16% | 7d 44% | spend 0%"
        );
        assert_eq!(status_line_compact(&data), "Sonnet ctx22% 5h16% 7d44% sp0%");
    }

    #[test]
    fn compact_marks_present_but_unreadable_as_unknown() {
        let data = obj(json!({
            "context_window": {"current_usage": {"input_tokens": "x"}},
            "rate_limits": {
                "five_hour": {"used_percentage": "n/a"},
                "seven_day": "garbage",
                "spend_limit": {}
            }
        }));
        assert_eq!(status_line(&data), "");
        assert_eq!(status_line_compact(&data), "ctx? 5h? 7d? sp?");
    }

    #[test]
    fn compact_model_name_is_single_line_without_trailing_space() {
        let data = obj(json!({"model": {"display_name": " Big\n\tModel \r\n"}}));
        assert_eq!(status_line_compact(&data), "Big Model");
    }

    #[test]
    fn divergent_auto_compact_and_full_window_are_labeled_separately() {
        let data = obj(json!({
            "model": {"display_name": "Sonnet"},
            "context_window": {
                "used_percentage": 80,
                "context_window_size": 200_000,
                "current_usage": {
                    "input_tokens": 100_000,
                    "cache_creation_input_tokens": 14_000,
                    "cache_read_input_tokens": 20_000
                }
            },
            "rate_limits": {"five_hour": {"used_percentage": 15}}
        }));
        assert_eq!(status_line(&data), "[Sonnet] ac 80% / full 67% | 5h 15%");
        assert_eq!(status_line_compact(&data), "Sonnet ac80% full67% 5h15%");
    }

    #[test]
    fn matching_rounded_percentages_render_single_ctx_label() {
        let data = obj(json!({
            "context_window": {
                "used_percentage": 50.2,
                "context_window_size": 1000,
                "current_usage": {"input_tokens": 504}
            }
        }));
        assert_eq!(status_line(&data), "ctx 50%");
        assert_eq!(status_line_compact(&data), "ctx50%");
    }
}
