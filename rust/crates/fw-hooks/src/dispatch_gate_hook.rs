//! Native `dispatch_gate_hook` (`PreToolUse`) matching `origin/main` `dispatch_gate_hook.py`.
//!
//! Framing parity: emits PreToolUse deny JSON envelope WITHOUT trailing newline on deny,
//! empty stdout on allow, and always exits 0. Enforces 1 MiB stdin bound, depth 128 strict JSON,
//! single-snapshot config consistency, step-down/pace-exemption admission, and verified-directory
//! bounded log rotation.

use crate::core_compat::json::{
    parse_strict, to_python_json, JsonError, JsonLimits, NonFinitePolicy,
};
use crate::core_compat::pacing::casefold;
use crate::core_compat::storage::{
    abspath, open_verified_dir, read_bytes_bounded, resolve_path, ReadState, MCP_MAX_BYTES,
};
use crate::saved_view::ProjectedWindow;
use crate::team_gate::{
    self as tg, Destination, GateSettings, HookSettings, PoolConfig, CONFIG_FILE, DAEMON_DIR,
    HOOK_STDIN_MAX_BYTES, HOOK_TEXT_MAX_CHARS, UNREADABLE,
};
use chrono::Local;
use regex::RegexBuilder;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub const LOG: &str = "dispatch_gate_hook.log";
pub const LOG_KEEP: &str = "dispatch_gate_hook.log.1";
pub const EVENT: &str = "PreToolUse";
pub const STDIN_MAX: usize = HOOK_STDIN_MAX_BYTES;
pub const TEXT_MAX: usize = HOOK_TEXT_MAX_CHARS;
pub const MAX_JSON_DEPTH: usize = 128;
const TITLE_ARGS: [&str; 2] = ["ExpectTitle", "SidebarItem"];
const THREAD_ARGS: [&str; 1] = ["ThreadId"];

fn take_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

fn py_str(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => if *b { "True" } else { "False" }.to_owned(),
        Some(Value::Number(n)) => n.as_str().to_owned(),
        Some(other) => other.to_string(),
    }
}

fn py_repr_str(s: &str) -> String {
    let use_double = s.contains('\'') && !s.contains('"');
    let quote = if use_double { '"' } else { '\'' };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// Append one timestamped line to `<skill>/daemon/dispatch_gate_hook.log` via a handle-verified directory.
/// Never panics or propagates I/O errors.
pub fn log(skill: &Path, settings: &GateSettings, msg: &str) {
    let Ok(root) = resolve_path(skill) else {
        return;
    };
    let daemon_dir = root.join(DAEMON_DIR);
    let Ok(vdir) = open_verified_dir(&daemon_dir) else {
        return;
    };
    let ts = Local::now().format("%Y-%m-%dT%H:%M:%S");
    let truncated = take_chars(msg, TEXT_MAX);
    let text = format!("{ts} {truncated}\n");
    let _ = vdir.append_rotating(LOG, LOG_KEEP, settings.hook_log_max_bytes, &text);
}

fn shell_args(cmd: &str, names: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    for name in names {
        let pattern = format!(r#"-{name}\s*[:\s]\s*(?:"([^"]*)"|'([^']*)'|(\S+))"#);
        if let Ok(re) = RegexBuilder::new(&pattern).case_insensitive(true).build() {
            for cap in re.captures_iter(cmd) {
                if let Some(m) = cap.get(1).or_else(|| cap.get(2)).or_else(|| cap.get(3)) {
                    out.push(m.as_str().to_owned());
                }
            }
        }
    }
    out
}

/// Returns `(Some(Destination), note)` for recognized dispatch calls, or `(None, "")` when unrelated.
pub fn identify(
    tool: &str,
    args: Option<&Value>,
    hook: &HookSettings,
    pools: &BTreeMap<String, PoolConfig>,
    policy: &GateSettings,
    config: &Map<String, Value>,
) -> (Option<Destination>, &'static str) {
    identify_tool(tool, hook.tool_kind(tool), args, hook, pools, policy, config)
}

fn identify_tool(
    tool: &str,
    kind: Option<&str>,
    args: Option<&Value>,
    hook: &HookSettings,
    pools: &BTreeMap<String, PoolConfig>,
    policy: &GateSettings,
    config: &Map<String, Value>,
) -> (Option<Destination>, &'static str) {
    let empty_map = Map::new();
    let args_map = args.and_then(Value::as_object).unwrap_or(&empty_map);
    let roster = tg::dispatch_roster(config, policy);

    if let Some(kind) = kind {
        if kind == "thread" {
            let tids: Vec<String> = args_map
                .get("threadId")
                .and_then(Value::as_str)
                .map(|s| vec![s.to_owned()])
                .unwrap_or_default();
            let dest = tg::resolve_destination(pools, &[], &tids, None, true, &roster, policy);
            return (Some(dest), "thread has no known destination");
        }
        if kind == "delegate" || kind == "launch" {
            let selection = if kind == "delegate" {
                args_map.get("target")
            } else {
                args_map.get("modelSelection")
            }
            .and_then(Value::as_object);
            let titles: Vec<String> = args_map
                .get("title")
                .and_then(Value::as_str)
                .map(|s| vec![s.to_owned()])
                .unwrap_or_default();
            let dest =
                tg::resolve_destination(pools, &titles, &[], selection, false, &roster, policy);
            return (Some(dest), "no known agent label or selection");
        }
    }

    if hook.has_shell_tool(tool) {
        // Classify the whole command. STDIN_MAX already bounds it, and a shorter prefix would
        // let padding hide a send script from the ESTOP and pacing checks.
        let cmd = py_str(args_map.get("command"));
        let cmd_cf = casefold(&cmd);
        if hook.scripts.iter().any(|s| cmd_cf.contains(&casefold(s))) {
            let titles = shell_args(&cmd, &TITLE_ARGS);
            let tids = shell_args(&cmd, &THREAD_ARGS);
            let dest = tg::resolve_destination(pools, &titles, &tids, None, true, &roster, policy);
            return (
                Some(dest),
                "send script call names no known title or thread",
            );
        }
    }

    (None, "")
}

pub fn deny(reason: &str) -> Value {
    let mut inner = Map::new();
    inner.insert("hookEventName".to_owned(), Value::String(EVENT.to_owned()));
    inner.insert(
        "permissionDecision".to_owned(),
        Value::String("deny".to_owned()),
    );
    inner.insert(
        "permissionDecisionReason".to_owned(),
        Value::String(reason.to_owned()),
    );
    let mut outer = Map::new();
    outer.insert("hookSpecificOutput".to_owned(), Value::Object(inner));
    Value::Object(outer)
}

fn off_hint(skill: &Path) -> String {
    let skill_abs = abspath(skill);
    let cfg_path = skill_abs.join(CONFIG_FILE);
    match fs::symlink_metadata(&cfg_path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => format!(
            "To switch enforcement off, create \"{}\" with {{\"dispatch_gate\":{{\"enforce\":false}}}}",
            cfg_path.display()
        ),
        Err(_) => format!(
            "Check access to \"{}\" before changing enforcement.",
            cfg_path.display()
        ),
        Ok(_) => format!(
            "To switch enforcement off, set dispatch_gate.enforce to false in \"{}\".",
            cfg_path.display()
        ),
    }
}

fn estop_deny(skill: &Path, settings: &GateSettings, tool: &str) -> Value {
    log(skill, settings, &format!("deny {tool} (estop_active)"));
    deny("Dispatch gate: global ESTOP active. Clear ESTOP before dispatching new work.")
}

fn unreadable_deny(skill: &Path, settings: &GateSettings, tool: &str) -> Value {
    log(skill, settings, &format!("deny {tool} ({UNREADABLE})"));
    let cfg_path = abspath(skill).join(CONFIG_FILE);
    deny(&format!(
        "Dispatch gate: {UNREADABLE}; cannot verify dispatch to this target. Repair \"{}\".",
        cfg_path.display()
    ))
}

fn classify_unresolved_config(
    resolve_err_kind: io::ErrorKind,
    cfg_meta_err_kind: Option<io::ErrorKind>,
) -> Vec<String> {
    if resolve_err_kind == io::ErrorKind::NotFound
        && cfg_meta_err_kind == Some(io::ErrorKind::NotFound)
    {
        Vec::new()
    } else {
        vec![format!("{UNREADABLE}:unreadable")]
    }
}

fn load_config(skill: &Path) -> (Map<String, Value>, Vec<String>) {
    let root = match resolve_path(skill) {
        Ok(root) => root,
        Err(resolve_err) => {
            if resolve_err.kind() != io::ErrorKind::NotFound {
                return (
                    Map::new(),
                    classify_unresolved_config(resolve_err.kind(), None),
                );
            }
            let cfg_path = abspath(skill).join(CONFIG_FILE);
            let cfg_meta_err = fs::symlink_metadata(&cfg_path).err().map(|e| e.kind());
            return (
                Map::new(),
                classify_unresolved_config(resolve_err.kind(), cfg_meta_err),
            );
        }
    };
    let (raw_opt, mut state) =
        read_bytes_bounded(&root.join(CONFIG_FILE), Some(&root), MCP_MAX_BYTES);
    if state == ReadState::Missing {
        return (Map::new(), Vec::new());
    }
    if state == ReadState::Ok {
        if let Some(raw) = raw_opt {
            if let Ok(Value::Object(map)) =
                parse_strict(&raw, JsonLimits::strict(MCP_MAX_BYTES, MAX_JSON_DEPTH))
            {
                return (map, Vec::new());
            }
        }
        state = ReadState::Malformed;
    }
    (Map::new(), vec![format!("{UNREADABLE}:{}", state.as_str())])
}

pub(crate) fn estop_active(skill: &Path) -> bool {
    let root = match resolve_path(skill) {
        Ok(root) => root,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            // Only treat as inactive when the skill directory itself is genuinely absent
            // (not a dangling symlink or unreadable ancestor).
            return !matches!(
                fs::symlink_metadata(skill),
                Err(meta_err) if meta_err.kind() == io::ErrorKind::NotFound
            );
        }
        Err(_) => return true,
    };
    fw_core::storage::estop_active(&root, DAEMON_DIR)
}

/// Evaluate one PreToolUse event and return `Some(deny_envelope)` or `None` (allow).
pub fn decide(
    event: &Value,
    skill: &Path,
    now: Option<f64>,
    rows_override: Option<&[ProjectedWindow]>,
) -> Option<Value> {
    let obj = event.as_object()?;
    let call = crate::event::ToolName::from_event(event)?;
    let tool = call.name;

    let (config, errors) = load_config(skill);
    let (s, setting_errors) = tg::settings(&config);
    let hook = &s.hook;
    let kind = hook.kind_for(call);
    if kind.is_none() && !hook.has_shell_tool(tool) {
        return None;
    }

    let (pools, pool_errors) = tg::load_pools(&config);
    let (dest_opt, why) = identify_tool(tool, kind, obj.get("tool_input"), hook, &pools, &s, &config);
    let destination = dest_opt?;

    let any_unreadable = errors
        .iter()
        .chain(setting_errors.iter())
        .chain(pool_errors.iter())
        .any(|e| e.starts_with(UNREADABLE));
    if any_unreadable {
        return Some(unreadable_deny(skill, &s, tool));
    }
    if estop_active(skill) {
        return Some(estop_deny(skill, &s, tool));
    }
    if !s.enforce || !s.enabled {
        return None;
    }
    if !destination.identified && destination.pools.is_empty() && destination.issue.is_none() {
        log(skill, &s, &format!("allow (unidentified) {tool}: {why}"));
        return None;
    }

    let is_launch = matches!(kind, Some("delegate" | "launch"));
    let clock = match now {
        Some(t) if t.is_finite() => t,
        Some(_) => {
            return Some(deny(&format!(
                "Dispatch gate: could not evaluate {} (ValueError). {}",
                destination.pools.join(", "),
                off_hint(skill)
            )));
        }
        None => SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0),
    };

    let doc = tg::evaluate_with_snapshot(skill, clock, &config, &errors, rows_override);
    if doc.errors.iter().any(|e| e.starts_with(UNREADABLE)) {
        return Some(unreadable_deny(skill, &s, tool));
    }
    let verdict = tg::admit_dispatch(&doc, &destination, is_launch, &s);
    if !verdict.allowed {
        if verdict.reason == UNREADABLE {
            return Some(unreadable_deny(skill, &s, tool));
        }
        if verdict.reason == "unknown_pool" {
            let pool = verdict.pool.as_deref().unwrap_or("");
            let repr = py_repr_str(pool);
            log(skill, &s, &format!("deny {tool} -> unknown pool {repr}"));
            return Some(deny(&format!(
                "Dispatch gate: mapped pool {repr} is missing. Repair the mapping. {}",
                off_hint(skill)
            )));
        }
        let Some(p) = verdict.row else {
            log(skill, &s, &format!("deny {tool} ({})", verdict.reason));
            return Some(deny(&format!(
                "Dispatch gate: cannot resolve the destination ({}). {}",
                verdict.reason,
                off_hint(skill)
            )));
        };
        let pool = verdict.pool.as_deref().unwrap_or("");
        log(skill, &s, &format!("deny {tool} -> {pool} ({})", p.reason));
        return Some(deny(&format!(
            "Dispatch gate: pool {pool} holds new work ({}). Wait until it reopens. {}",
            tg::line(pool, &p),
            off_hint(skill)
        )));
    }
    for (pool, reason) in &verdict.admissions {
        log(skill, &s, &format!("allow {tool} -> {pool} ({reason})"));
    }
    None
}

fn unverifiable_input(skill: &Path, what: &str, reason: &str) -> Option<Value> {
    let (config, errors) = load_config(skill);
    let (s, setting_errors) = tg::settings(&config);
    let (_, pool_errors) = tg::load_pools(&config);
    if errors
        .iter()
        .chain(setting_errors.iter())
        .chain(pool_errors.iter())
        .any(|e| e.starts_with(UNREADABLE))
    {
        return Some(unreadable_deny(skill, &s, what));
    }
    if estop_active(skill) {
        return Some(estop_deny(skill, &s, what));
    }
    if !s.enforce || !s.enabled {
        return None;
    }
    log(skill, &s, &format!("deny {what}"));
    Some(deny(&format!(
        "Dispatch gate: cannot verify {reason}. {}",
        off_hint(skill)
    )))
}

fn oversized_input(skill: &Path, stdin_max: usize) -> Option<Value> {
    unverifiable_input(
        skill,
        "oversized input",
        &format!("a hook event exceeding {stdin_max} bytes. Shorten the input"),
    )
}

fn too_deep_input(skill: &Path) -> Option<Value> {
    unverifiable_input(
        skill,
        "over-nested input",
        "a hook event nested too deeply to inspect. Flatten the input",
    )
}

fn stream_has_more(stream: &mut impl Read) -> bool {
    let mut probe = [0u8; 1];
    loop {
        match stream.read(&mut probe) {
            Ok(n) => return n > 0,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return false,
        }
    }
}

pub fn event_decision_with_limit(
    mut stream: impl Read,
    skill: &Path,
    stdin_max: usize,
    now: Option<f64>,
    rows_override: Option<&[ProjectedWindow]>,
) -> Option<Value> {
    let mut raw = Vec::new();
    if (&mut stream)
        .take(stdin_max as u64)
        .read_to_end(&mut raw)
        .is_err()
        || raw.is_empty()
    {
        return None;
    }
    let limits = JsonLimits {
        max_bytes: stdin_max,
        max_depth: MAX_JSON_DEPTH,
        allow_bom: true,
        reject_duplicate_keys: true,
        non_finite: NonFinitePolicy::Reject,
        max_int_digits: Some(4300),
        reject_out_of_range_ints: false,
    };
    let error = match parse_strict(&raw, limits) {
        Ok(event @ Value::Object(_)) => {
            let wire = crate::event::Wire::detect(&event);
            let output = match crate::event::normalize(event) {
                Some(event) => decide(&event, skill, now, rows_override),
                None => unverifiable_input(
                    skill,
                    "invalid event fields",
                    "an ambiguous or malformed hook event",
                ),
            };
            return output.map(|out| wire.reply(out));
        }
        Ok(_) => return None,
        Err(error) => error,
    };
    let output = match error {
        JsonError::DepthExceeded => too_deep_input(skill),
        JsonError::TooLarge => oversized_input(skill, stdin_max),
        JsonError::Syntax | JsonError::LoneSurrogate
            if raw.len() == stdin_max && stream_has_more(&mut stream) =>
        {
            oversized_input(skill, stdin_max)
        }
        JsonError::Syntax => None,
        JsonError::LoneSurrogate
        | JsonError::InvalidUtf8
        | JsonError::DuplicateKey
        | JsonError::NonFiniteNumber
        | JsonError::IntegerTooLarge
        | JsonError::NumberOutOfRange => unverifiable_input(
            skill,
            "invalid JSON input",
            "a hook event with invalid UTF-8 or ambiguous JSON",
        ),
    };
    output.map(|out| crate::event::prefix(&raw).0.reply(out))
}

/// Run the hook over arbitrary readers/writers. Note: emits NO trailing newline on deny!
pub fn run_io(skill: &Path, stdin: impl Read, mut stdout: impl Write) {
    if let Some(out) =
        event_decision_with_limit(stdin, skill, STDIN_MAX, crate::contract_now(), None)
    {
        let encoded = to_python_json(&out);
        let _ = stdout.write_all(encoded.as_bytes());
        let _ = stdout.flush();
    }
}

pub fn run(skill: &Path) {
    run_io(skill, io::stdin().lock(), io::stdout().lock());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn antigravity_pre_tool_use_checks_the_destination_and_rejects_ambiguous_keys() {
        let dir = std::env::temp_dir().join(format!("fw-dispatch-agy-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("daemon")).unwrap();
        std::fs::write(
            dir.join("config.json"),
            r#"{"dispatch_gate":{"enabled":true,"enforce":true,
                "pools":{"worker":{"agents":["Worker 1"],"meters":["openai/weekly"]}}}}"#,
        )
        .unwrap();
        let decide = |event: &Value| {
            event_decision_with_limit(
                event.to_string().as_bytes(),
                &dir,
                2048,
                Some(1_700_000_000.0),
                Some(&[]),
            )
        };
        let event = serde_json::json!({
            "hookEventName":"PreToolUse",
            "toolName":"mcp__t3-code__delegate_task",
            "toolInput":{"title":"Worker 1: run"}
        });
        let deny = decide(&event).expect("missing meter must deny a dispatch");
        let output = &deny["hookSpecificOutput"];
        assert_eq!(output["permissionDecision"], "deny");
        assert!(output["permissionDecisionReason"].as_str().unwrap().contains("pool worker"));
        for (key, value) in [
            ("tool_name", serde_json::json!("unrelated")),
            ("tool_input", serde_json::json!({})),
            ("hook_event_name", serde_json::json!("Stop")),
        ] {
            let mut ambiguous = event.clone();
            ambiguous[key] = value;
            let denial = decide(&ambiguous).expect("ambiguous event must be unverifiable");
            let output = &denial["hookSpecificOutput"];
            assert_eq!(output["permissionDecision"], "deny");
            assert!(output["permissionDecisionReason"].as_str().unwrap().contains("cannot verify"));
        }
        for call in [
            serde_json::json!({"name":"call_mcp_tool","args":{"ServerName":"t3-code",
                "ToolName":"delegate_task","Arguments":{"title":"Worker 1: run"}}}),
            serde_json::json!({"name":"mcp_t3_code_direct_delegate_task",
                "args":{"title":"Worker 1: run"}}),
        ] {
            let mut native = serde_json::json!({"hookEventName":"PreToolUse", "toolCall":call});
            let denied = decide(&native).expect("missing destination meter");
            assert_eq!(denied["decision"], "deny");
            assert!(denied["reason"].as_str().unwrap().contains("pool worker"));
            native["tool_input"] = serde_json::json!({});
            let denied = decide(&native).expect("ambiguous native input");
            assert_eq!(denied["decision"], "deny");
            assert!(denied["reason"].as_str().unwrap().contains("cannot verify"));
        }
        assert_eq!(decide(&Value::Null), None);
        assert_eq!(decide(&serde_json::json!([])), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unresolved_config_only_maps_not_found_to_missing() {
        assert!(
            classify_unresolved_config(io::ErrorKind::NotFound, Some(io::ErrorKind::NotFound),)
                .is_empty()
        );

        for (resolve_kind, cfg_kind) in [
            (
                io::ErrorKind::PermissionDenied,
                Some(io::ErrorKind::NotFound),
            ),
            (io::ErrorKind::PermissionDenied, None),
            (
                io::ErrorKind::NotFound,
                Some(io::ErrorKind::PermissionDenied),
            ),
            (io::ErrorKind::NotFound, None),
            (io::ErrorKind::Other, Some(io::ErrorKind::NotFound)),
        ] {
            assert_eq!(
                classify_unresolved_config(resolve_kind, cfg_kind),
                vec![format!("{UNREADABLE}:unreadable")],
                "resolve={resolve_kind:?} cfg={cfg_kind:?}"
            );
        }
    }

    fn check_unverifiable(dir: &Path, paused: bool) {
        let deep = format!("{}0{}", "[".repeat(130), "]".repeat(130));
        for (raw, limit) in [
            (r#"{"task":"oversized"}"#, 8),
            (deep.as_str(), 1024),
            (r#"{"a":1,"a":2}"#, 1024),
            (r#"{"a":"\ud800"}"#, 1024),
        ] {
            let result = event_decision_with_limit(raw.as_bytes(), dir, limit, None, Some(&[]));
            if paused {
                let denial = result.unwrap();
                let output = &denial["hookSpecificOutput"];
                assert_eq!(output["permissionDecision"], "deny");
                assert!(output["permissionDecisionReason"]
                    .as_str()
                    .unwrap()
                    .contains("global ESTOP active"));
            } else {
                assert_eq!(result, None);
            }
        }
    }

    #[test]
    fn estop_overrides_disabled_and_advisory_dispatch_gate() {
        let dir = std::env::temp_dir().join(format!("fw-estop-advisory-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        std::fs::create_dir(dir.join("daemon")).unwrap();
        let event = serde_json::json!({
            "tool_name": "mcp__t3-code__delegate_task",
            "tool_input": {"target": {"providerInstanceId": "codex"}, "task": "go"}
        });
        let check = || decide(&event, &dir, Some(1_700_000_000.0), Some(&[]));
        for enabled in [false, true] {
            let config = serde_json::json!({"dispatch_gate":{"enabled":enabled,"enforce":false}});
            std::fs::write(dir.join("config.json"), config.to_string()).unwrap();
            assert_eq!(check(), None);
            for marker in ["daemon/ESTOP", ".daemon.estop-latch"] {
                let path = dir.join(marker);
                std::fs::write(&path, b"Orbis ESTOP\n").unwrap();
                let denial = check().unwrap();
                let output = &denial["hookSpecificOutput"];
                assert_eq!(output["permissionDecision"], "deny");
                assert!(output["permissionDecisionReason"].as_str().unwrap().contains("global ESTOP active"));
                check_unverifiable(&dir, true);
                std::fs::remove_file(path).unwrap();
                check_unverifiable(&dir, false);
                assert_eq!(check(), None);
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn send_script_after_long_padding_is_still_gated() {
        let dir = std::env::temp_dir().join(format!("fw-dispatch-long-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("daemon")).unwrap();
        std::fs::write(
            dir.join("config.json"),
            r#"{"dispatch_gate":{"enabled":true,"enforce":true,
                "pools":{"worker":{"agents":["Worker 1"],"meters":["openai/weekly"]}}}}"#,
        )
        .unwrap();
        let padding = format!("# {}\n", "x".repeat(TEXT_MAX));
        let reason = |command: String| {
            let event = serde_json::json!({
                "hook_event_name": "PreToolUse", "tool_name": "Bash",
                "tool_input": {"command": command}
            });
            let raw = event.to_string();
            event_decision_with_limit(raw.as_bytes(), &dir, STDIN_MAX, Some(1_700_000_000.0), Some(&[]))
                .map(|out| {
                    let output = &out["hookSpecificOutput"];
                    assert_eq!(output["permissionDecision"], "deny");
                    output["permissionDecisionReason"].as_str().unwrap().to_owned()
                })
        };
        let send = format!("{padding}powershell -File codex_send.ps1 -ExpectTitle \"Worker 1: run\"");
        assert!(send.find("codex_send.ps1").unwrap() > TEXT_MAX);

        // Pacing: the title after the padding still selects the pool, whose meter is missing.
        assert!(reason(send.clone()).expect("pacing").contains("pool worker"));
        std::fs::write(dir.join("daemon/ESTOP"), b"{}").unwrap();
        assert!(reason(send).expect("ESTOP").contains("global ESTOP active"));
        assert_eq!(reason(format!("{padding}echo done")), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn estop_sentinel_and_latch_deny_dispatch_gate_when_enforced() {
        let dir = std::env::temp_dir().join(format!(
            "fw-dispatch-gate-estop-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let daemon = dir.join("daemon");
        std::fs::create_dir_all(&daemon).unwrap();
        std::fs::write(
            dir.join("config.json"),
            r#"{"team_gate":{"enabled":true,"enforce":true,"pools":{"claude":{"providers":["claude"]}}}}"#,
        )
        .unwrap();
        let event = serde_json::json!({
            "tool_name": "mcp__t3-code__delegate_task",
            "tool_input": {"target": {"providerInstanceId": "claude", "model": "claude-opus-5-6"}, "task": "go"}
        });
        assert!(!estop_active(&dir));

        std::fs::write(daemon.join("ESTOP"), b"{}").unwrap();
        let denied = decide(&event, &dir, Some(1_700_000_000.0), Some(&[])).unwrap();
        let reason = denied["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .unwrap();
        assert!(reason.contains("global ESTOP active"), "{denied}");

        std::fs::remove_file(daemon.join("ESTOP")).unwrap();
        let latch = fw_core::storage::estop_latch_path(&daemon).unwrap();
        std::fs::write(&latch, b"Orbis ESTOP\n").unwrap();
        let denied_latch = decide(&event, &dir, Some(1_700_000_000.0), Some(&[])).unwrap();
        assert!(
            denied_latch["hookSpecificOutput"]["permissionDecisionReason"]
                .as_str()
                .unwrap()
                .contains("global ESTOP active")
        );

        std::fs::remove_file(&latch).unwrap();
        assert!(!estop_active(&dir));

        // Replacing <skill>/daemon with a symlink/junction pointing to an empty
        // directory must fail closed.
        let decoy = dir.join("decoy-empty");
        std::fs::create_dir_all(&decoy).unwrap();
        std::fs::remove_dir_all(&daemon).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&decoy, &daemon).unwrap();
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let status = std::process::Command::new("cmd")
                .creation_flags(0x08000000)
                .args(["/C", "mklink", "/J"])
                .arg(&daemon)
                .arg(&decoy)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .unwrap();
            assert!(status.success());
        }
        assert!(estop_active(&dir), "redirected <skill>/daemon must fail closed");
        let denied_link = decide(&event, &dir, Some(1_700_000_000.0), Some(&[])).unwrap();
        assert!(
            denied_link["hookSpecificOutput"]["permissionDecisionReason"]
                .as_str()
                .unwrap()
                .contains("global ESTOP active")
        );
        for enabled in [false, true] {
            let config = serde_json::json!({"dispatch_gate":{"enabled":enabled,"enforce":false}});
            std::fs::write(dir.join("config.json"), config.to_string()).unwrap();
            check_unverifiable(&dir, true);
        }
        #[cfg(windows)]
        std::fs::remove_dir(&daemon).unwrap();
        #[cfg(unix)]
        std::fs::remove_file(&daemon).unwrap();
        check_unverifiable(&dir, false);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
