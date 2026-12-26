use super::{
    ContextPrecedencePaths, ContextPrecedenceReport, DEFAULT_ANTIGRAVITY_WINDOW_TOKENS,
    PrecedenceFinding, PrecedenceState, check_threshold_pair, claude_codex, runtime,
};
use crate::json::{Limits, parse_strict};
use crate::storage;
use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use std::io;
use std::path::{Path, PathBuf};

const MAX_CONFIG_BYTES: usize = 1024 * 1024;
const MAX_T3_PROVIDER_HOMES: usize = 64;
const T3_HOOK_FILES: [&str; 3] = [
    "config/hooks.json",
    "antigravity-acp/config/hooks.json",
    "antigravity-acp/hooks.json",
];

pub(super) enum FileLoad {
    Missing,
    Bytes(Vec<u8>),
    Unreadable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ParsedLimit {
    Absent,
    Value(u64),
    Unreadable,
}

impl ParsedLimit {
    pub(super) fn value(self) -> Option<u64> {
        match self {
            Self::Value(n) => Some(n),
            _ => None,
        }
    }

    pub(super) fn is_unreadable(self) -> bool {
        matches!(self, Self::Unreadable)
    }
}

/// Distinguish truly missing files from dangling symlinks, symlinked parent directories,
/// or permission-denied entries so `discover` never silently skips unreadable configs.
pub(super) fn path_present_or_unreadable(path: &Path) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    match storage::open_verified_dir(parent) {
        Ok(_) => match std::fs::symlink_metadata(path) {
            Ok(_) => true,
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(_) => true,
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(_) => true,
    }
}

pub(super) fn read_safe_file(path: &Path) -> FileLoad {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str()))
    else {
        return FileLoad::Unreadable;
    };
    let dir = match storage::open_verified_dir(parent) {
        Ok(dir) => dir,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return FileLoad::Missing,
        Err(_) => return FileLoad::Unreadable,
    };
    match dir.bounded_read(name, MAX_CONFIG_BYTES) {
        Ok(bytes) => FileLoad::Bytes(bytes),
        Err(e) if e.kind() == io::ErrorKind::NotFound => FileLoad::Missing,
        Err(_) => FileLoad::Unreadable,
    }
}

pub(super) fn read_json_object(path: &Path) -> Result<Option<Map<String, Value>>, &'static str> {
    match read_safe_file(path) {
        FileLoad::Missing => Ok(None),
        FileLoad::Unreadable => Err("unreadable"),
        FileLoad::Bytes(bytes) => {
            if bytes.starts_with(b"\xef\xbb\xbf") {
                return Err("invalid_json");
            }
            let val = parse_strict(&bytes, Limits { max_bytes: MAX_CONFIG_BYTES, ..Limits::default() })
                .map_err(|_| "invalid_json")?;
            match val {
                Value::Object(map) => Ok(Some(map)),
                _ => Err("invalid_json"),
            }
        }
    }
}

pub(super) fn parse_positive_u64(val: &Value) -> Option<u64> {
    match val {
        Value::Number(n) => n.as_u64().filter(|&v| v > 0),
        Value::String(s) => s.trim().parse::<u64>().ok().filter(|&v| v > 0),
        _ => None,
    }
}

pub(super) fn parse_non_negative_u64(val: &Value) -> Option<u64> {
    match val {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    }
}

pub(super) fn parse_optional_positive_u64(val: Option<&Value>) -> ParsedLimit {
    match val {
        None | Some(Value::Null) => ParsedLimit::Absent,
        Some(v) => match parse_positive_u64(v) {
            Some(n) => ParsedLimit::Value(n),
            None => ParsedLimit::Unreadable,
        },
    }
}

pub(super) fn value_contains_handoff_snapshot_hook(val: &Value) -> bool {
    let mut found = false;
    fn walk_entry(entry: &Value, found: &mut bool) {
        if *found {
            return;
        }
        for field in ["command", "commandWindows"] {
            if entry
                .get(field)
                .and_then(Value::as_str)
                .is_some_and(|cmd| cmd.contains("handoff_snapshot"))
            {
                *found = true;
                return;
            }
        }
        if let Some(Value::Array(inner)) = entry.get("hooks") {
            for hook in inner {
                walk_entry(hook, found);
            }
        }
    }
    fn walk_events(events: &Map<String, Value>, found: &mut bool) {
        for list in events.values() {
            if let Some(entries) = list.as_array() {
                for entry in entries {
                    walk_entry(entry, found);
                }
            }
        }
    }
    if let Some(root) = val.as_object() {
        if let Some(Value::Object(hooks)) = root.get("hooks") {
            walk_events(hooks, &mut found);
        }
        for (key, group) in root {
            if key == "hooks" {
                continue;
            }
            if let Some(events) = group.as_object() {
                walk_events(events, &mut found);
            }
        }
    }
    found
}

fn hook_file_has_handoff_snapshot(path: &Path) -> bool {
    match read_json_object(path) {
        Ok(Some(obj)) => value_contains_handoff_snapshot_hook(&Value::Object(obj)),
        _ => false,
    }
}

fn antigravity_hook_files(paths: &ContextPrecedencePaths) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let Some(home) = paths.host_home.as_deref() else {
        return files;
    };
    files.push(home.join(".gemini/config/hooks.json"));
    let t3_root = home
        .join(".t3")
        .join("userdata")
        .join("providers")
        .join("antigravity");
    if let Ok(entries) = std::fs::read_dir(&t3_root) {
        let mut homes: Vec<PathBuf> = entries
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.path())
            .collect();
        homes.sort();
        homes.truncate(MAX_T3_PROVIDER_HOMES);
        for dir in homes {
            for rel in T3_HOOK_FILES {
                files.push(dir.join(rel));
            }
        }
    }
    files
}

fn antigravity_snapshot_registered(path: &Path) -> bool {
    let Ok(Some(packs)) = read_json_object(path) else {
        return false;
    };
    // Antigravity dispatches flat Stop handlers inside enabled named packs.
    // A Claude hooks wrapper or a disabled copy cannot save a snapshot.
    packs.iter()
        .filter(|(name, pack)| {
            *name != "hooks" && pack.get("enabled").is_none_or(|v| v.as_bool() == Some(true))
        })
        .filter_map(|(_, pack)| pack["Stop"].as_array())
        .flatten()
        .flat_map(|entry| ["command", "commandWindows"].map(|field| &entry[field]))
        .filter_map(Value::as_str)
        .any(|cmd| {
            let cmd = cmd.trim_start();
            let parts = match cmd.chars().next() {
                Some(quote @ ('"' | '\'')) => cmd[1..].split_once(quote),
                _ => cmd.split_once(char::is_whitespace),
            };
            let Some((program, args)) = parts else {
                return false;
            };
            let name = program.rsplit(['/', '\\']).next().unwrap_or_default();
            (name.eq_ignore_ascii_case("fw-hook-shim") || name.eq_ignore_ascii_case("fw-hook-shim.exe"))
                && args.split_ascii_whitespace().take(2).eq(["--module", "handoff_snapshot"])
        })
}

fn any_handoff_snapshot_registered(paths: &ContextPrecedencePaths) -> bool {
    if let Some(dir) = paths.claude_config_dir.as_deref()
        && hook_file_has_handoff_snapshot(&dir.join("settings.json"))
    {
        return true;
    }
    if let Some(dir) = paths.codex_home.as_deref()
        && hook_file_has_handoff_snapshot(&dir.join("hooks.json"))
    {
        return true;
    }
    antigravity_hook_files(paths)
        .iter()
        .any(|path| antigravity_snapshot_registered(path))
}

fn check_antigravity(
    paths: &ContextPrecedencePaths,
    findings: &mut Vec<PrecedenceFinding>,
    checked: &mut Vec<String>,
) {
    let Some(cfg_path) = paths.antigravity_hooks_config.as_deref() else {
        return;
    };
    checked.push("antigravity".to_owned());
    let doc = match read_json_object(cfg_path) {
        Ok(Some(doc)) => doc,
        Ok(None) => return,
        Err(_) => {
            findings.push(PrecedenceFinding::new(
                "antigravity",
                PrecedenceState::Blocked,
                "antigravity_config_unreadable",
            ));
            return;
        }
    };
    if doc.get("enabled").and_then(Value::as_bool) == Some(false) {
        return;
    }
    let Some(modules) = doc.get("modules").and_then(Value::as_object) else {
        return;
    };
    if let Some(handoff) = modules.get("handoff_snapshot").and_then(Value::as_object)
        && handoff.get("enabled").and_then(Value::as_bool) == Some(true)
        && !any_handoff_snapshot_registered(paths)
    {
        findings.push(
            PrecedenceFinding::new(
                "antigravity",
                PrecedenceState::Blocked,
                "handoff_snapshot_not_registered",
            )
            .with_detail("handoff_snapshot is enabled in hooks-config.json but not registered in any hook file"),
        );
    }
    let Some(clear_cfg) = modules.get("auto_clear").and_then(Value::as_object) else {
        return;
    };
    if clear_cfg.get("enabled").and_then(Value::as_bool) == Some(false) {
        return;
    }
    let parsed_clear = parse_optional_positive_u64(clear_cfg.get("token_limit"));
    if parsed_clear.is_unreadable() {
        findings.push(
            PrecedenceFinding::new(
                "antigravity",
                PrecedenceState::Unknown,
                "antigravity_clear_limit_unreadable",
            )
            .with_detail("auto_clear.token_limit is present but unreadable"),
        );
    }
    let clear_limit = parsed_clear.value();
    let compact_mode = clear_cfg
        .get("compact_mode")
        .and_then(Value::as_str)
        .unwrap_or("off");
    let compact_limit = clear_cfg
        .get("compact_token_limit")
        .and_then(parse_positive_u64);
    let has_schedule = clear_cfg
        .get("compact_schedule")
        .is_some_and(Value::is_object);
    let window = clear_cfg
        .get("model_window_tokens")
        .or_else(|| clear_cfg.get("context_window_tokens"))
        .and_then(parse_positive_u64)
        .unwrap_or(DEFAULT_ANTIGRAVITY_WINDOW_TOKENS);

    if let Some(metric_path) = clear_cfg
        .get("metric_path")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        let field = clear_cfg
            .get("metric_field")
            .and_then(Value::as_str)
            .unwrap_or("context_tokens");
        let readable = read_json_object(Path::new(metric_path))
            .ok()
            .flatten()
            .and_then(|obj| {
                let root = Value::Object(obj);
                resolve_dot_field(&root, field).and_then(parse_non_negative_u64)
            })
            .is_some();
        if !readable {
            findings.push(
                PrecedenceFinding::new(
                    "antigravity",
                    PrecedenceState::Unknown,
                    "token_count_unreadable",
                )
                .with_detail("configured metric_path token count is unreadable"),
            );
        }
    }

    let check_thread_limits = |effective_compact: u64, findings: &mut Vec<PrecedenceFinding>| {
        if let Some(overrides) = clear_cfg
            .get("thread_token_limits")
            .and_then(Value::as_object)
        {
            let mut keys: Vec<&String> = overrides.keys().collect();
            keys.sort();
            for key in keys {
                let val = &overrides[key];
                match parse_optional_positive_u64(Some(val)) {
                    ParsedLimit::Value(t_clear) => {
                        if let Some(finding) = check_threshold_pair(
                            "antigravity",
                            Some(t_clear),
                            Some(effective_compact),
                            Some(window),
                        ) {
                            findings.push(finding);
                        }
                    }
                    ParsedLimit::Unreadable => {
                        findings.push(
                            PrecedenceFinding::new(
                                "antigravity",
                                PrecedenceState::Unknown,
                                "antigravity_clear_limit_unreadable",
                            )
                            .with_detail("thread_token_limits contains an unreadable threshold"),
                        );
                    }
                    ParsedLimit::Absent => {}
                }
            }
        }
    };

    if compact_mode == "t3_compact" {
        if !has_schedule {
            findings.push(
                PrecedenceFinding::new(
                    "antigravity",
                    PrecedenceState::Blocked,
                    "clear_cannot_fire_t3_compact_no_schedule",
                )
                .with_thresholds(clear_limit, compact_limit, Some(window))
                .with_detail("t3_compact is active without compact_schedule, preventing clear from firing"),
            );
        }
        let Some(compact) = compact_limit else {
            findings.push(
                PrecedenceFinding::new(
                    "antigravity",
                    PrecedenceState::Blocked,
                    "t3_compact_missing_limit",
                )
                .with_thresholds(clear_limit, None, Some(window)),
            );
            return;
        };
        if clear_limit.is_none() && !parsed_clear.is_unreadable() {
            findings.push(
                PrecedenceFinding::new(
                    "antigravity",
                    PrecedenceState::Blocked,
                    "clear_cannot_fire_missing_token_limit",
                )
                .with_thresholds(None, Some(compact), Some(window)),
            );
        } else if let Some(finding) =
            check_threshold_pair("antigravity", clear_limit, Some(compact), Some(window))
        {
            findings.push(finding);
        }
        check_thread_limits(compact, findings);
    } else {
        if clear_cfg.get("trigger").and_then(Value::as_str) == Some("token_only")
            && clear_limit.is_none()
            && !parsed_clear.is_unreadable()
        {
            findings.push(
                PrecedenceFinding::new(
                    "antigravity",
                    PrecedenceState::Blocked,
                    "clear_cannot_fire_missing_token_limit",
                )
                .with_thresholds(None, None, Some(window)),
            );
        }
        let native_val = clear_cfg
            .get("native_compact_limit")
            .or_else(|| clear_cfg.get("native_limit"));
        match native_val.and_then(parse_positive_u64) {
            Some(native_compact) => {
                if let Some(finding) = check_threshold_pair(
                    "antigravity",
                    clear_limit,
                    Some(native_compact),
                    Some(window),
                ) {
                    findings.push(finding);
                }
                check_thread_limits(native_compact, findings);
            }
            None => {
                findings.push(
                    PrecedenceFinding::new(
                        "antigravity",
                        PrecedenceState::Unknown,
                        "antigravity_native_limit_unknown",
                    )
                    .with_thresholds(clear_limit, None, Some(window))
                    .with_detail(
                        "Antigravity native compaction limit is unknown or unreadable; cannot verify 40K headroom",
                    ),
                );
            }
        }
    }
}

fn resolve_dot_field<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cur = root;
    for part in path.split('.') {
        cur = cur.as_object()?.get(part)?;
    }
    Some(cur)
}

pub(super) fn lookup_limit_in_sections(doc: &Map<String, Value>, keys: &[&str]) -> ParsedLimit {
    for key in keys {
        if let Some(raw) = doc.get(*key) {
            let parsed = parse_optional_positive_u64(Some(raw));
            if parsed != ParsedLimit::Absent {
                return parsed;
            }
        }
    }
    for section in ["claude", "context", "auto_clear"] {
        if let Some(obj) = doc.get(section).and_then(Value::as_object) {
            for key in keys {
                if let Some(raw) = obj.get(*key) {
                    let parsed = parse_optional_positive_u64(Some(raw));
                    if parsed != ParsedLimit::Absent {
                        return parsed;
                    }
                }
            }
        }
    }
    if let Some(ac) = doc
        .get("modules")
        .and_then(Value::as_object)
        .and_then(|m| m.get("auto_clear"))
        .and_then(Value::as_object)
    {
        for key in keys {
            if let Some(raw) = ac.get(*key) {
                let parsed = parse_optional_positive_u64(Some(raw));
                if parsed != ParsedLimit::Absent {
                    return parsed;
                }
            }
        }
    }
    ParsedLimit::Absent
}

pub(super) fn lookup_u64_in_sections(doc: &Map<String, Value>, keys: &[&str]) -> Option<u64> {
    lookup_limit_in_sections(doc, keys).value()
}

pub(super) fn workflow_handoff_enabled(doc: &Map<String, Value>) -> bool {
    if doc.get("handoff_snapshot").and_then(Value::as_bool) == Some(true) {
        return true;
    }
    if doc
        .get("handoff_snapshot")
        .and_then(Value::as_object)
        .and_then(|o| o.get("enabled"))
        .and_then(Value::as_bool)
        == Some(true)
    {
        return true;
    }
    doc.get("modules")
        .and_then(Value::as_object)
        .and_then(|m| m.get("handoff_snapshot"))
        .and_then(Value::as_object)
        .and_then(|h| h.get("enabled"))
        .and_then(Value::as_bool)
        == Some(true)
}

pub(super) fn evaluate_from_paths(
    paths: &ContextPrecedencePaths,
    now: DateTime<Utc>,
    override_orbis_policy: Option<&Value>,
) -> ContextPrecedenceReport {
    let mut findings = Vec::new();
    let mut checked = Vec::new();

    check_antigravity(paths, &mut findings, &mut checked);
    claude_codex::check_claude(paths, &mut findings, &mut checked);
    claude_codex::check_codex(paths, &mut findings, &mut checked);
    runtime::check_orbis(paths, now, override_orbis_policy, &mut findings, &mut checked);

    ContextPrecedenceReport::from_findings(findings, checked)
}
