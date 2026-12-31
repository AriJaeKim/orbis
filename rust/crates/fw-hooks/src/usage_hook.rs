//! Native `usage_hook` (`UserPromptSubmit`, `PostToolUse`, `SessionStart`) matching `usage_hook.py`.
//!
//! Intentional parity exception (Blueprint Trap 5): if `hook_seen.lock` cannot be acquired within
//! the 350 ms lock budget, the hook still computes any context read-only and skips writing
//! `hook_seen.json` so the lock holder's cursor stays intact.

mod delivery;
mod recovery;
use crate::core_compat::json::{
    finite_number, parse_strict, strict_u64, to_python_json, to_python_json_compact, JsonLimits,
    NonFinitePolicy,
};
use crate::core_compat::pacing::parse_iso_timestamp;
use crate::core_compat::storage::{abspath, lock_sidecar};
use crate::inject::{self, InjectConfig};
use delivery::{critical, Output};
use serde_json::{json, Map, Value};
use sha1::{Digest, Sha1};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const STALE_S: f64 = 600.0;
pub const WARN_EVERY_S: f64 = 3600.0;
const MAX_SESSIONS: usize = 512;
pub const KEEP_S: f64 = 7.0 * 86400.0;
pub const SEEN_REFRESH_S: f64 = 3600.0;
pub const MAX_LINES: usize = 5;
pub const MAX_READ: usize = 256 * 1024;
pub const EVENTS_WITH_CONTEXT: [&str; 3] = ["UserPromptSubmit", "PostToolUse", "SessionStart"];
pub const MAX_JSON_DEPTH: usize = 64;
const LOCK_WAIT: Duration = Duration::from_millis(350);
const LOCK_POLL: Duration = Duration::from_millis(20);
const MAX_STDIN_BYTES: usize = 16 << 20;

fn strict_limits() -> JsonLimits {
    JsonLimits {
        max_bytes: MAX_STDIN_BYTES,
        max_depth: MAX_JSON_DEPTH,
        allow_bom: true,
        reject_duplicate_keys: true,
        non_finite: NonFinitePolicy::Reject,
        max_int_digits: None,
        reject_out_of_range_ints: false,
    }
}

fn generic_cmd(key: &str) -> &'static str {
    match key {
        "start" => "fw-daemon --start",
        "check" => "fleet-watch doctor --json",
        "update" => "install the verified platform release",
        _ => "",
    }
}

fn number(value: Option<&Value>, low: Option<f64>) -> Option<f64> {
    let x = finite_number(value?)?;
    if let Some(lo) = low {
        if x < lo {
            return None;
        }
    }
    Some(x)
}

fn load_json(path: &Path) -> Map<String, Value> {
    let Ok(f) = File::open(path) else {
        return Map::new();
    };
    let mut bytes = Vec::new();
    if f.take((MAX_STDIN_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return Map::new();
    }
    match parse_strict(&bytes, strict_limits()) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

fn install_cmd(doc: &Map<String, Value>, key: &str) -> String {
    if let Some(s) = doc.get(key).and_then(Value::as_str) {
        if !s.trim().is_empty() {
            return s.to_owned();
        }
    }
    generic_cmd(key).to_owned()
}

// Reserve a slot for the current cursor even on clock rollback or timestamp ties.
pub(crate) fn prune_sessions(sessions: &mut Map<String, Value>, now: f64) {
    let seen = |v: &Value| number(v.get("seen"), Some(0.0));
    sessions.retain(|_, v| seen(v).is_some_and(|t| now - t <= KEEP_S));
    if sessions.len() >= MAX_SESSIONS {
        let mut entries: Vec<_> = std::mem::take(sessions).into_iter().collect();
        entries.select_nth_unstable_by(MAX_SESSIONS - 1, |(ka, a), (kb, b)| {
            seen(b)
                .partial_cmp(&seen(a))
                .unwrap()
                .then_with(|| ka.cmp(kb))
        });
        sessions.extend(entries.into_iter().take(MAX_SESSIONS - 1));
    }
}

fn file_size(path: &Path) -> u64 {
    fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// Identity of an events file: first 16 lowercase hex chars of SHA-1 of its first complete line
/// (including `\n` / `\r\n`), or `""` while it has none.
pub fn file_id(path: &Path) -> String {
    let Ok(mut f) = File::open(path) else {
        return String::new();
    };
    let mut buf = [0u8; 4096];
    let n = match f.read(&mut buf) {
        Ok(n) => n,
        Err(_) => return String::new(),
    };
    let slice = &buf[..n];
    let Some(i) = slice.iter().position(|&b| b == b'\n') else {
        return String::new();
    };
    let mut hasher = Sha1::new();
    hasher.update(&slice[..=i]);
    let digest = format!("{:x}", hasher.finalize());
    digest[..16].to_owned()
}

/// Raw-byte offset just past the last complete line (`\n`).
pub fn end_offset(path: &Path) -> u64 {
    let n = file_size(path);
    if n == 0 {
        return 0;
    }
    let Ok(mut f) = File::open(path) else {
        return 0;
    };
    let start = n.saturating_sub(8192);
    if f.seek(SeekFrom::Start(start)).is_err() {
        return 0;
    }
    let mut buf = Vec::new();
    if f.read_to_end(&mut buf).is_err() {
        return 0;
    }
    match buf.iter().rposition(|&b| b == b'\n') {
        Some(i) => n.saturating_sub(buf.len() as u64) + i as u64 + 1,
        None => n.saturating_sub(buf.len() as u64),
    }
}

/// Match Python `bytes.splitlines()` on a slice ending with `\n`.
fn split_bytes_lines(slice: &[u8]) -> Vec<Vec<u8>> {
    let mut lines = Vec::new();
    let mut i = 0;
    let mut start = 0;
    while i < slice.len() {
        if slice[i] == b'\r' {
            lines.push(slice[start..i].to_vec());
            i += 1;
            if i < slice.len() && slice[i] == b'\n' {
                i += 1;
            }
            start = i;
        } else if slice[i] == b'\n' {
            lines.push(slice[start..i].to_vec());
            i += 1;
            start = i;
        } else {
            i += 1;
        }
    }
    if start < slice.len() {
        lines.push(slice[start..].to_vec());
    }
    lines
}

/// `(complete lines from off, offset after them, skipped_some)`.
pub fn read_from(path: &Path, off: u64) -> (Vec<Vec<u8>>, u64, bool) {
    let (bytes, next, skipped) = read_chunk(path, off);
    (split_bytes_lines(&bytes), next, skipped)
}

fn read_chunk(path: &Path, mut off: u64) -> (Vec<u8>, u64, bool) {
    let sz = file_size(path);
    let skipped = sz > off && (sz - off) > MAX_READ as u64;
    if skipped {
        off = sz - MAX_READ as u64;
    }
    let Ok(mut f) = File::open(path) else {
        return (Vec::new(), off, false);
    };
    if f.seek(SeekFrom::Start(off)).is_err() {
        return (Vec::new(), off, false);
    }
    let mut buf = Vec::new();
    if f.take(MAX_READ as u64).read_to_end(&mut buf).is_err() {
        return (Vec::new(), off, false);
    }
    let mut slice: &[u8] = &buf;
    if skipped {
        let cut = match slice.iter().position(|&b| b == b'\n') {
            Some(pos) => pos + 1,
            None => 0,
        };
        slice = &slice[cut..];
        off += cut as u64;
    }
    let Some(end) = slice.iter().rposition(|&b| b == b'\n') else {
        return (Vec::new(), off, skipped);
    };
    (slice[..=end].to_vec(), off + end as u64 + 1, skipped)
}

pub fn threshold_lines(raw: &[Vec<u8>]) -> Vec<String> {
    raw.iter()
        .filter_map(|bytes| {
            let doc = parse_strict(bytes, strict_limits()).ok()?;
            threshold_line(&doc)
        })
        .collect()
}

fn threshold_line(doc: &Value) -> Option<String> {
    let line = doc.get("line")?.as_str()?;
    let kind = doc.get("kind").and_then(Value::as_str);
    if (matches!(kind, Some("pace" | "meter"))
        || (kind.is_none() && line.starts_with("USAGE PACE ")))
        && !critical(line)
    {
        return None;
    }
    if let Some(tag) = kind.filter(|k| {
        critical(k) && (!critical(line) || (delivery::warning(k) && !delivery::warning(line)))
    }) {
        Some(format!("{tag}: {line}"))
    } else {
        Some(line.to_owned())
    }
}

fn status_age(st: &Map<String, Value>, now: f64) -> (Option<f64>, Option<String>) {
    let Some(raw) = st.get("updated_at").and_then(Value::as_str) else {
        return (None, None);
    };
    let Some((ts, hhmm)) = parse_iso_timestamp(raw, true, false) else {
        return (None, None);
    };
    (Some(now - ts), Some(hhmm))
}

pub(crate) fn now_unix() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn compute(skill: &Path, sid: &str) -> String {
    if let Some(now) = crate::contract_now() {
        return compute_with_opts(skill, sid, now, LOCK_WAIT);
    }
    compute_with_clock(skill, sid, now_unix, LOCK_WAIT)
}

pub fn compute_with_opts(skill: &Path, sid: &str, now: f64, lock_wait: Duration) -> String {
    compute_with_clock(skill, sid, || now, lock_wait)
}

pub fn compute_with_clock<F>(skill: &Path, sid: &str, clock: F, lock_wait: Duration) -> String
where
    F: FnMut() -> f64,
{
    compute_with_config(skill, sid, clock, lock_wait, &InjectConfig::default())
}

/// [`compute`] with the session's injection settings (see [`crate::inject`]).
pub fn compute_cfg(skill: &Path, sid: &str, cfg: &InjectConfig) -> String {
    compute_with_config(
        skill,
        sid,
        || crate::contract_now().unwrap_or_else(now_unix),
        LOCK_WAIT,
        cfg,
    )
}

/// Read-only preview. A preview must never consume the delivery cursor.
pub fn compute_with_config<F>(
    skill: &Path,
    sid: &str,
    clock: F,
    lock_wait: Duration,
    cfg: &InjectConfig,
) -> String
where
    F: FnMut() -> f64,
{
    let key = crate::turn_budget::session(&json!({"session_id":sid})).unwrap_or_else(|| "?".into());
    compute_with_config_inner(skill, &key, clock, lock_wait, cfg, DeliveryMode::Preview)
}

enum DeliveryMode<'a> {
    Preview,
    Reserve { start: bool },
    Deliver(Output<'a>),
}

/// Optional shims can arrive before usage. Inspect the same pending safety
/// messages without taking the cursor lock (RAG may already hold it).
pub(crate) fn reservation(skill: &Path, sid: &str, start: bool) -> usize {
    let text = compute_with_config_inner(
        skill,
        sid,
        || crate::contract_now().unwrap_or_else(now_unix),
        Duration::ZERO,
        &InjectConfig::default(),
        DeliveryMode::Reserve { start },
    );
    // The standard, spaced JSON reply is the largest supported envelope.
    let event = if start {
        "SessionStart"
    } else {
        "UserPromptSubmit"
    };
    delivery::encode(crate::event::Wire::Standard, event, false, &text).len()
}

fn compute_with_config_inner<F>(
    skill: &Path,
    sid: &str,
    mut clock: F,
    lock_wait: Duration,
    cfg: &InjectConfig,
    mode: DeliveryMode<'_>,
) -> String
where
    F: FnMut() -> f64,
{
    let reserve = matches!(mode, DeliveryMode::Reserve { .. });
    let force_refresh = match &mode {
        DeliveryMode::Deliver(o) => o.event["hook_event_name"] == "SessionStart",
        DeliveryMode::Reserve { start } => *start,
        DeliveryMode::Preview => false,
    } || sid == "?";
    let skill_abs = abspath(skill);
    let d = skill_abs.join("daemon");
    if !reserve && !d.is_dir() {
        let _ = fs::create_dir_all(&d);
    }
    let install = std::cell::LazyCell::new(|| load_json(&d.join("install.json")));

    let ev = d.join("events.jsonl");
    let ev1 = d.join("events.1.jsonl");
    let dir = fw_core::storage::open_verified_dir(&skill_abs)
        .and_then(|root| root.open_subdir("daemon"))
        .ok();
    let lock_path = d.join("hook_seen.lock");

    // Blueprint Trap 5: acquire sidecar lock up to lock_wait; if lock cannot be acquired,
    // proceed read-only and skip writing hook_seen.json so the cursor stays intact.
    let lock_guard = dir
        .as_ref()
        .filter(|_| !reserve)
        .and_then(|_| lock_sidecar(&lock_path, lock_wait, LOCK_POLL).ok());
    let lock_acquired = lock_guard.is_some();
    let now = clock();

    let mut seen = dir
        .as_ref()
        .and_then(|dir| dir.bounded_read("hook_seen.json", MAX_STDIN_BYTES).ok())
        .and_then(|bytes| parse_strict(&bytes, strict_limits()).ok())
        .filter(|v| v["v"] == 1)
        .unwrap_or_default();
    let mut sess = match seen.get_mut("sessions").map(Value::take) {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    };
    let existing_me = match sess.remove(sid) {
        Some(Value::Object(m)) => Some(m),
        _ => None,
    };
    let st = load_json(&d.join("status.json"));
    let mut out: Vec<String> = Vec::new();
    let mut alerts = Vec::new();

    let (age, at) = if !st.is_empty() {
        status_age(&st, now)
    } else {
        (None, None)
    };
    let interval = number(st.get("interval_s"), Some(0.0));
    let span = interval.and_then(|iv| {
        let s = 3.0 * iv;
        s.is_finite().then_some(s)
    });
    let limit = span.map(|s| STALE_S.max(s)).unwrap_or(STALE_S);
    let stale = age.map(|a| a > limit).unwrap_or(true);

    let mut cur = file_id(&ev);
    let mut me = existing_me.unwrap_or_default();
    // Even a failed or partial SessionStart must invalidate pre-compaction RAG
    // history. Keep a copy with no other cursor changes for that case.
    let reset_session = if force_refresh && !me.is_empty() {
        me.remove(crate::rag_inject::MODULE_NAME);
        // An alert acknowledged before compaction must remain retryable if
        // only the short safety directive fits during the restart.
        me.remove("alert");
        me.remove("err");
        Some(me.clone())
    } else {
        None
    };
    let off: u64;

    // RAG can create a session before the usage hook records its first cursor.
    let saved_off = me.get("off").and_then(strict_u64);
    let first_look = {
        saved_off.is_none()
            || me.get("id").and_then(Value::as_str).is_none()
            || number(me.get("seen"), Some(0.0)).is_none_or(|t| t > now)
    };
    let recovery_end = me
        .remove("recovery_end")
        .as_ref()
        .and_then(strict_u64)
        .filter(|end| {
            me.get("id").and_then(Value::as_str) == Some(cur.as_str())
                && saved_off.is_some_and(|o| o < *end)
                && *end <= file_size(&ev)
        });
    let old_alert = me.get("alert").cloned();
    let refresh = first_look || force_refresh;
    let pending_pace = me.remove("pending_pace") == Some(Value::Bool(true));
    let mut nominal = None;
    if first_look {
        for key in ["err", "warned", inject::STATE_KEY] {
            me.remove(key);
        }
    }
    if let Some((pace, escalated)) = delivery::pace(&st, stale) {
        if escalated {
            let hash = inject::line_hash(&pace);
            if refresh || me.get("alert").and_then(Value::as_str) != Some(&hash) {
                alerts.push(pace);
            }
            me.insert("alert".into(), Value::String(hash));
        } else {
            me.remove("alert");
            if refresh || pending_pace {
                nominal = Some(pace);
            }
        }
    } else {
        me.remove("alert");
    }
    alerts.dedup();
    if refresh {
        if let Some(Value::Object(up)) = st.get("update") {
            if up.get("available") == Some(&Value::Bool(true)) {
                if let Some(msg) = up.get("message").and_then(Value::as_str) {
                    if !msg.is_empty() {
                        out.push(format!(
                            "USAGE UPDATE | {msg} (tell the user; apply only after they say yes, with: {})",
                            install_cmd(&install, "update")
                        ));
                    }
                }
            }
        }
    }

    let err = if !stale
        || st
            .get("error")
            .and_then(Value::as_str)
            .is_some_and(critical)
    {
        st.get("error").and_then(Value::as_str).map(str::to_owned)
    } else {
        None
    };
    let prev_err = me.get("err").and_then(Value::as_str).map(str::to_owned);
    if let Some(ref e) = err {
        if !e.is_empty() && (force_refresh || prev_err.as_deref() != Some(e.as_str())) {
            let line = format!("usage daemon error: {e}");
            if critical(e) {
                alerts.push(line);
            } else {
                out.push(line);
            }
        }
    }

    let budget = match &mode {
        DeliveryMode::Deliver(o) => o.budget(skill),
        _ => None,
    };
    let fits = |text: &str| match &mode {
        DeliveryMode::Deliver(o) => {
            delivery::encode(o.wire, o.event_name(), cfg.compact, text).len()
                <= o.limit(budget.as_ref())
        }
        _ => text.len() <= inject::TURN_ONE_HOOK_BUDGET_BYTES,
    };
    let mut lines = Vec::new();
    let mut batch = recovery::Batch {
        now,
        status: &st,
        alerts: &mut alerts,
        lines: &mut lines,
        fits: &fits,
    };
    if first_look || recovery_end.is_some() {
        let start = if first_look {
            0
        } else {
            saved_off.unwrap_or(0)
        };
        let chunk = read_chunk(&ev, start);
        let end = recovery_end.filter(|_| !first_look).unwrap_or(chunk.1);
        off = batch.collect(chunk, Some(end));
        if off < end {
            me.insert("recovery_end".into(), json!(end));
        }
    } else {
        let o = saved_off.unwrap_or(0);
        let saved_id = me.get("id").and_then(Value::as_str).unwrap_or_default();
        let same = saved_id == cur && o <= file_size(&ev);
        let mut skipped = false;
        let mut rotated = None;
        if !same && !saved_id.is_empty() && file_id(&ev1) == saved_id && o <= file_size(&ev1) {
            let chunk = read_chunk(&ev1, o);
            let end = chunk.1;
            skipped = chunk.2;
            let next = batch.collect(chunk, None);
            if next < end {
                rotated = Some(next);
            }
        }
        if let Some(next) = rotated {
            cur = saved_id.to_owned();
            off = next;
        } else {
            let chunk = read_chunk(&ev, if same { o } else { 0 });
            skipped |= chunk.2;
            off = batch.collect(chunk, None);
        }
        let extra = lines.len().saturating_sub(MAX_LINES);
        if extra > 0 || (skipped && !lines.is_empty()) {
            let label = if extra > 0 {
                format!("{extra} more")
            } else {
                "older".to_owned()
            };
            out.push(format!(
                "({label} usage events not shown; see {})",
                ev.display()
            ));
        }
        let start = lines.len().saturating_sub(MAX_LINES);
        out.extend_from_slice(&lines[start..]);
    }
    if reserve {
        alerts.extend(nominal);
        return alerts.join("\n");
    }

    let warned = number(me.get("warned"), Some(0.0));
    if stale && (force_refresh || warned.is_none_or(|w| w > now || now - w >= WARN_EVERY_S)) {
        let last = at
            .map(|hhmm| format!("last update {hhmm}"))
            .unwrap_or_else(|| "no status.json yet".to_owned());
        out.push(format!(
            "usage daemon is not running ({last}); start it: {}; if it stays down, run: {}",
            install_cmd(&install, "start"),
            install_cmd(&install, "check")
        ));
        me.insert("warned".to_owned(), json!(now));
    }

    let refreshed = force_refresh && me.remove(inject::STATE_KEY).is_some();
    let mut inject_state: Option<Value> = None;
    let emitted: Vec<String> = if cfg.compact {
        let lines = inject::compact_lines(&out);
        if cfg.dedup {
            let (emit, state) =
                inject::dedup(&lines, me.get(inject::STATE_KEY), now, cfg.dedup_ttl_s);
            inject_state = state;
            emit
        } else {
            lines
        }
    } else {
        out.clone()
    };

    // Rewrite hook_seen.json only when this session entry changed or last-seen is >= SEEN_REFRESH_S old
    // (matches origin/main usage_hook.py), and only when the OS sidecar lock was acquired (Trap 5).
    let prev_off_int = me.get("off").and_then(strict_u64);
    let prev_id = me.get("id").and_then(Value::as_str);
    let last_seen = number(me.get("seen"), Some(0.0));
    let dirty = sess.len() >= MAX_SESSIONS
        || nominal.is_some()
        || old_alert.as_ref() != me.get("alert")
        || reset_session.is_some()
        || pending_pace
        || refreshed
        || !out.is_empty()
        || prev_off_int != Some(off)
        || prev_id != Some(cur.as_str())
        || prev_err != err
        || last_seen.is_none_or(|ls| ls > now || now - ls >= SEEN_REFRESH_S);

    let other = emitted.join("\n");
    let delivering = matches!(mode, DeliveryMode::Deliver(_));
    let delivered = match mode {
        DeliveryMode::Deliver(mut o) => o.deliver(skill, cfg, budget, &alerts, nominal.as_deref(), &other),
        _ => None,
    };
    if let Some(pace) = nominal {
        if delivered == Some(false) {
            me.insert("pending_pace".into(), Value::Bool(true));
        }
        alerts.push(pace);
    }
    if dirty
        && lock_acquired
        && delivering
        && sid != "?"
        && (delivered.is_some() || reset_session.is_some())
    {
        if delivered.is_some() {
            me.insert(
                "err".to_owned(),
                err.map(Value::String).unwrap_or(Value::Null),
            );
            me.insert("off".to_owned(), json!(off));
            me.insert("id".to_owned(), Value::String(cur));
            me.insert("seen".to_owned(), json!(now));
            if let Some(state) = inject_state {
                me.insert(inject::STATE_KEY.to_owned(), state);
            }
        } else if let Some(reset) = reset_session {
            me = reset;
        }
        prune_sessions(&mut sess, now);
        sess.insert(sid.to_owned(), Value::Object(me));

        let mut root = Map::new();
        root.insert("v".to_owned(), json!(1));
        root.insert("sessions".to_owned(), Value::Object(sess));
        let bytes = to_python_json_compact(&Value::Object(root));
        if let Some(dir) = dir.filter(|_| bytes.len() <= MAX_STDIN_BYTES) {
            let _ = dir.atomic_replace("hook_seen.json", bytes.as_bytes());
        }
    }
    drop(lock_guard);

    alerts.extend(emitted);
    alerts.join("\n")
}

/// Hook entry with settings from `<skill>/config.json` (compaction off unless configured).
pub fn run_io(skill: &Path, stdin: impl Read, stdout: impl Write) {
    let cfg = InjectConfig::load(&abspath(skill), false);
    run_io_cfg(skill, stdin, stdout, &cfg);
}

/// Configured caps apply to ordinary text. Safety and the nominal usage line
/// have first claim on the shared wire allowance.
pub fn run_io_cfg(skill: &Path, stdin: impl Read, stdout: impl Write, cfg: &InjectConfig) {
    run_io_with_clock(
        skill,
        stdin,
        stdout,
        cfg,
        || crate::contract_now().unwrap_or_else(now_unix),
        LOCK_WAIT,
    );
}

/// Same delivery path with a deterministic clock and sidecar deadline.
pub fn run_io_with_clock(
    skill: &Path,
    stdin: impl Read,
    mut stdout: impl Write,
    cfg: &InjectConfig,
    clock: impl FnMut() -> f64,
    lock_wait: Duration,
) {
    let mut raw = Vec::new();
    if stdin
        .take(MAX_STDIN_BYTES as u64 + 1)
        .read_to_end(&mut raw)
        .is_err()
    {
        return;
    }
    let (wire, data) = if raw.iter().any(|b| !b.is_ascii_whitespace()) {
        let Some(decoded) = parse_strict(&raw, strict_limits())
            .ok()
            .and_then(crate::event::decode)
        else {
            return;
        };
        decoded
    } else {
        (crate::event::Wire::Standard, json!({}))
    };
    let event = data["hook_event_name"]
        .as_str()
        .unwrap_or("UserPromptSubmit");
    if !EVENTS_WITH_CONTEXT.contains(&event) {
        return;
    }
    let sid = crate::turn_budget::session(&data).unwrap_or_else(|| "?".into());
    if event == "SessionStart" && sid != "?" {
        crate::lesson_prompt_inject::dedup::reset(skill, &sid);
    }
    compute_with_config_inner(
        skill,
        &sid,
        clock,
        lock_wait,
        cfg,
        DeliveryMode::Deliver(Output {
            event: &data,
            wire,
            writer: &mut stdout,
        }),
    );
}

pub fn run(skill: &Path) {
    run_with(skill, false);
}

/// Binary entry point. Advisory hook: fails open like `usage_hook.py` (`except BaseException:
/// pass`): a panic anywhere injects nothing, prints nothing and the process exits 0.
pub fn run_with(skill: &Path, force_compact: bool) {
    std::panic::set_hook(Box::new(|_| {}));
    let _ = std::panic::catch_unwind(|| {
        let cfg = InjectConfig::load(&abspath(skill), force_compact);
        run_io_cfg(skill, io::stdin().lock(), io::stdout().lock(), &cfg);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_newest_cursors_and_reserves_current_slot() {
        let now = KEEP_S * 2.0;
        let mut sessions: Map<_, _> = (0..MAX_SESSIONS + 10)
            .map(|i| (i.to_string(), json!({"seen": now - i as f64})))
            .collect();
        sessions.insert("old".into(), json!({"seen": 0}));
        sessions.insert("bad".into(), Value::Null);
        prune_sessions(&mut sessions, now);
        assert_eq!(sessions.len(), MAX_SESSIONS - 1);
        for i in 0..MAX_SESSIONS - 1 {
            assert!(sessions.contains_key(&i.to_string()));
        }
        prune_sessions(&mut sessions, now + KEEP_S + 1.0);
        assert!(sessions.is_empty());
    }
}
