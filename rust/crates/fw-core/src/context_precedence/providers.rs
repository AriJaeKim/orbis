use super::{
    ContextPrecedencePaths, ContextPrecedenceReport, DEFAULT_ANTIGRAVITY_WINDOW_TOKENS,
    DEFAULT_CLAUDE_WINDOW_TOKENS, DEFAULT_CODEX_WINDOW_TOKENS, PrecedenceFinding, PrecedenceState,
    check_threshold_pair, runtime,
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

fn value_contains_handoff_snapshot_hook(val: &Value) -> bool {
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
    files.push(home.join(".gemini").join("antigravity").join("hooks.json"));
    files.push(home.join(".gemini").join("hooks.json"));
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
            .take(MAX_T3_PROVIDER_HOMES)
            .collect();
        homes.sort();
        for dir in homes {
            for rel in T3_HOOK_FILES {
                files.push(dir.join(rel));
            }
        }
    }
    files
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
        .any(|p| hook_file_has_handoff_snapshot(p))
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
    let clear_limit = clear_cfg.get("token_limit").and_then(parse_positive_u64);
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
                resolve_dot_field(&root, field).and_then(parse_positive_u64)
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
        if clear_limit.is_none() {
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
        if let Some(overrides) = clear_cfg
            .get("thread_token_limits")
            .and_then(Value::as_object)
        {
            for val in overrides.values() {
                if let Some(t_clear) = parse_positive_u64(val)
                    && let Some(finding) = check_threshold_pair(
                        "antigravity",
                        Some(t_clear),
                        Some(compact),
                        Some(window),
                    )
                {
                    findings.push(finding);
                }
            }
        }
    } else {
        if clear_cfg.get("trigger").and_then(Value::as_str) == Some("token_only")
            && clear_limit.is_none()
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

fn lookup_u64_in_sections(doc: &Map<String, Value>, keys: &[&str]) -> Option<u64> {
    for key in keys {
        if let Some(v) = doc.get(*key).and_then(parse_positive_u64) {
            return Some(v);
        }
    }
    for section in ["claude", "context", "auto_clear"] {
        if let Some(obj) = doc.get(section).and_then(Value::as_object) {
            for key in keys {
                if let Some(v) = obj.get(*key).and_then(parse_positive_u64) {
                    return Some(v);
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
            if let Some(v) = ac.get(*key).and_then(parse_positive_u64) {
                return Some(v);
            }
        }
    }
    None
}

fn workflow_handoff_enabled(doc: &Map<String, Value>) -> bool {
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

fn check_claude(
    paths: &ContextPrecedencePaths,
    findings: &mut Vec<PrecedenceFinding>,
    checked: &mut Vec<String>,
) {
    let settings_path = paths
        .claude_config_dir
        .as_deref()
        .map(|d| d.join("settings.json"));
    let settings = match settings_path.as_deref() {
        Some(p) => match read_json_object(p) {
            Ok(opt) => opt,
            Err(_) => {
                checked.push("claude".to_owned());
                findings.push(PrecedenceFinding::new(
                    "claude",
                    PrecedenceState::Unknown,
                    "claude_settings_unreadable",
                ));
                return;
            }
        },
        None => None,
    };
    let workflow = match paths.claude_workflow_path.as_deref() {
        Some(p) => match read_json_object(p) {
            Ok(opt) => opt,
            Err(_) => {
                checked.push("claude".to_owned());
                findings.push(PrecedenceFinding::new(
                    "claude",
                    PrecedenceState::Unknown,
                    "claude_workflow_unreadable",
                ));
                return;
            }
        },
        None => None,
    };

    let mut window = workflow
        .as_ref()
        .and_then(|w| {
            lookup_u64_in_sections(
                w,
                &["model_window_tokens", "context_window_tokens", "window_tokens"],
            )
        })
        .unwrap_or(DEFAULT_CLAUDE_WINDOW_TOKENS);

    let mut settings_compact: Option<u64> = None;
    let mut settings_unreadable = false;
    let mut has_claude_context_cfg = workflow.is_some();

    if let Some(ref s) = settings
        && let Some(env) = s.get("env").and_then(Value::as_object)
    {
        if let Some(raw_win) = env.get("CLAUDE_CODE_AUTO_COMPACT_WINDOW") {
            has_claude_context_cfg = true;
            match parse_positive_u64(raw_win) {
                Some(n) => settings_compact = Some(n),
                None => settings_unreadable = true,
            }
        } else if let Some(raw_pct) = env.get("CLAUDE_AUTOCOMPACT_PCT_OVERRIDE") {
            has_claude_context_cfg = true;
            match parse_positive_u64(raw_pct).filter(|&p| p <= 100) {
                Some(pct) => settings_compact = Some(window * pct / 100),
                None => settings_unreadable = true,
            }
        }
        if let Some(model_str) = env
            .get("ANTHROPIC_MODEL")
            .and_then(Value::as_str)
            .filter(|m| m.contains("[1m]"))
        {
            let _ = model_str;
            window = 1_000_000;
        }
    }

    if !has_claude_context_cfg {
        return;
    }
    checked.push("claude".to_owned());

    if settings_unreadable {
        findings.push(
            PrecedenceFinding::new(
                "claude",
                PrecedenceState::Unknown,
                "claude_native_limit_unreadable",
            )
            .with_detail("CLAUDE_CODE_AUTO_COMPACT_WINDOW is present but unreadable"),
        );
        return;
    }

    let workflow_clear = workflow.as_ref().and_then(|w| {
        lookup_u64_in_sections(
            w,
            &[
                "clear_threshold_tokens",
                "auto_clear_threshold_tokens",
                "clear_tokens",
                "token_limit",
                "clear_limit",
            ],
        )
    });
    let workflow_compact = workflow.as_ref().and_then(|w| {
        lookup_u64_in_sections(
            w,
            &[
                "compact_threshold_tokens",
                "auto_compact_threshold_tokens",
                "compact_tokens",
                "compact_token_limit",
                "auto_compact_window",
            ],
        )
    });
    if let Some(ref w) = workflow {
        for key in ["current_tokens", "token_count"] {
            if let Some(val) = w.get(key)
                && parse_positive_u64(val).is_none()
                && val.as_u64() != Some(0)
            {
                findings.push(PrecedenceFinding::new(
                    "claude",
                    PrecedenceState::Unknown,
                    "token_count_unreadable",
                ));
            }
        }
        if workflow_handoff_enabled(w) {
            let registered = settings
                .as_ref()
                .is_some_and(|s| value_contains_handoff_snapshot_hook(&Value::Object(s.clone())));
            if !registered {
                findings.push(
                    PrecedenceFinding::new(
                        "claude",
                        PrecedenceState::Blocked,
                        "handoff_snapshot_not_registered",
                    )
                    .with_detail("handoff_snapshot enabled in workflow.json but not registered in Claude settings.json hooks"),
                );
            }
        }
    }

    let compact = settings_compact.or(workflow_compact);
    match (workflow_clear, compact) {
        (Some(clear), Some(compact)) => {
            if let Some(finding) =
                check_threshold_pair("claude", Some(clear), Some(compact), Some(window))
            {
                findings.push(finding);
            }
        }
        (None, Some(compact)) => {
            if let Some(finding) = check_threshold_pair("claude", None, Some(compact), Some(window))
            {
                findings.push(finding);
            }
        }
        (Some(clear), None) => {
            findings.push(
                PrecedenceFinding::new(
                    "claude",
                    PrecedenceState::Unknown,
                    "claude_native_limit_unknown",
                )
                .with_thresholds(Some(clear), None, Some(window))
                .with_detail("Claude clear limit is set but CLAUDE_CODE_AUTO_COMPACT_WINDOW is absent"),
            );
        }
        (None, None) => {}
    }
}

fn check_codex(
    paths: &ContextPrecedencePaths,
    findings: &mut Vec<PrecedenceFinding>,
    checked: &mut Vec<String>,
) {
    let Some(codex_dir) = paths.codex_home.as_deref() else {
        return;
    };
    let toml_path = codex_dir.join("config.toml");
    let hooks_path = codex_dir.join("hooks.json");

    let toml_doc = match read_safe_file(&toml_path) {
        FileLoad::Missing => None,
        FileLoad::Unreadable => {
            checked.push("codex".to_owned());
            findings.push(PrecedenceFinding::new(
                "codex",
                PrecedenceState::Unknown,
                "codex_config_unreadable",
            ));
            return;
        }
        FileLoad::Bytes(bytes) => {
            let Ok(text) = std::str::from_utf8(&bytes) else {
                checked.push("codex".to_owned());
                findings.push(PrecedenceFinding::new(
                    "codex",
                    PrecedenceState::Unknown,
                    "codex_config_unreadable",
                ));
                return;
            };
            match text.parse::<toml_edit::DocumentMut>() {
                Ok(doc) => Some(doc),
                Err(_) => {
                    checked.push("codex".to_owned());
                    findings.push(PrecedenceFinding::new(
                        "codex",
                        PrecedenceState::Unknown,
                        "codex_config_unreadable",
                    ));
                    return;
                }
            }
        }
    };

    let hooks_doc = match read_json_object(&hooks_path) {
        Ok(opt) => opt,
        Err(_) => {
            checked.push("codex".to_owned());
            findings.push(PrecedenceFinding::new(
                "codex",
                PrecedenceState::Unknown,
                "codex_hooks_unreadable",
            ));
            return;
        }
    };

    if toml_doc.is_none() && hooks_doc.is_none() {
        return;
    }

    let mut compact: Option<u64> = None;
    let mut clear: Option<u64> = None;
    let mut window = DEFAULT_CODEX_WINDOW_TOKENS;
    let mut unreadable_limit = false;

    if let Some(ref doc) = toml_doc {
        if let Some(item) = doc.get("model_auto_compact_token_limit") {
            match item.as_integer().and_then(|v| u64::try_from(v).ok()).filter(|&v| v > 0) {
                Some(n) => compact = Some(n),
                None => unreadable_limit = true,
            }
        }
        if let Some(item) = doc.get("model_context_window")
            && let Some(n) = item.as_integer().and_then(|v| u64::try_from(v).ok()).filter(|&v| v > 0)
        {
            window = n;
        }
        for key in ["auto_clear_threshold_tokens", "clear_token_limit"] {
            if let Some(item) = doc.get(key)
                && let Some(n) = item.as_integer().and_then(|v| u64::try_from(v).ok()).filter(|&v| v > 0)
            {
                clear = Some(n);
            }
        }
    }

    if let Some(ref hooks) = hooks_doc {
        if clear.is_none() {
            clear = lookup_u64_in_sections(
                hooks,
                &[
                    "clear_threshold_tokens",
                    "auto_clear_threshold_tokens",
                    "clear_token_limit",
                    "token_limit",
                ],
            );
        }
        if workflow_handoff_enabled(hooks)
            && !value_contains_handoff_snapshot_hook(&Value::Object(hooks.clone()))
        {
            checked.push("codex".to_owned());
            findings.push(
                PrecedenceFinding::new(
                    "codex",
                    PrecedenceState::Blocked,
                    "handoff_snapshot_not_registered",
                )
                .with_detail("handoff_snapshot enabled in Codex config but not registered in hooks.json"),
            );
        }
    }

    if clear.is_none()
        && let Some(wf_path) = paths.claude_workflow_path.as_deref()
        && let Ok(Some(wf)) = read_json_object(wf_path)
        && let Some(codex_obj) = wf.get("codex").and_then(Value::as_object)
    {
        for key in [
            "clear_threshold_tokens",
            "auto_clear_threshold_tokens",
            "clear_tokens",
            "token_limit",
            "clear_limit",
        ] {
            if let Some(n) = codex_obj.get(key).and_then(parse_positive_u64) {
                clear = Some(n);
                break;
            }
        }
    }

    if compact.is_none() && clear.is_none() && !unreadable_limit {
        return;
    }
    if !checked.iter().any(|p| p == "codex") {
        checked.push("codex".to_owned());
    }

    if unreadable_limit {
        findings.push(
            PrecedenceFinding::new(
                "codex",
                PrecedenceState::Unknown,
                "codex_native_limit_unreadable",
            )
            .with_detail("model_auto_compact_token_limit in ~/.codex/config.toml is unreadable"),
        );
        return;
    }

    match (clear, compact) {
        (Some(cl), Some(co)) => {
            if let Some(finding) = check_threshold_pair("codex", Some(cl), Some(co), Some(window))
            {
                findings.push(finding);
            }
        }
        (None, Some(co)) => {
            if let Some(finding) = check_threshold_pair("codex", None, Some(co), Some(window)) {
                findings.push(finding);
            }
        }
        (Some(cl), None) => {
            findings.push(
                PrecedenceFinding::new(
                    "codex",
                    PrecedenceState::Unknown,
                    "codex_native_limit_unknown",
                )
                .with_thresholds(Some(cl), None, Some(window))
                .with_detail("Codex clear limit is set but model_auto_compact_token_limit is absent"),
            );
        }
        (None, None) => {}
    }
}

pub(super) fn evaluate_from_paths(
    paths: &ContextPrecedencePaths,
    now: DateTime<Utc>,
    override_orbis_policy: Option<&Value>,
) -> ContextPrecedenceReport {
    let mut findings = Vec::new();
    let mut checked = Vec::new();

    check_antigravity(paths, &mut findings, &mut checked);
    check_claude(paths, &mut findings, &mut checked);
    check_codex(paths, &mut findings, &mut checked);
    runtime::check_orbis(paths, now, override_orbis_policy, &mut findings, &mut checked);

    ContextPrecedenceReport::from_findings(findings, checked)
}
