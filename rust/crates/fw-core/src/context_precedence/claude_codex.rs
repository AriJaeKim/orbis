use super::{
    ANTIGRAVITY_DEFAULT_CLEAR_TOKENS, ANTIGRAVITY_DEFAULT_COMPACT_TOKENS,
    CLAUDE_DEFAULT_CLEAR_TOKENS, CLAUDE_DEFAULT_COMPACT_TOKENS, CODEX_DEFAULT_CLEAR_TOKENS,
    CODEX_DEFAULT_COMPACT_TOKENS, ContextPrecedencePaths, ContextPrecedenceReport,
    DEFAULT_CLAUDE_WINDOW_TOKENS, DEFAULT_CODEX_WINDOW_TOKENS, PrecedenceFinding, PrecedenceState,
    check_threshold_pair,
    providers::{
        FileLoad, ParsedLimit, lookup_limit_in_sections, lookup_u64_in_sections,
        parse_non_negative_u64, parse_optional_positive_u64, parse_positive_u64, read_json_object,
        read_safe_file, value_contains_handoff_snapshot_hook, workflow_handoff_enabled,
    },
    runtime::{self, DEFAULT_CLEAR_PCT, DEFAULT_COMPACT_PCT},
};
use chrono::{DateTime, Utc};
use serde_json::{Map, Value};

fn claude_settings_model_is_1m(settings: &Map<String, Value>) -> bool {
    let is_1m = |v: Option<&Value>| {
        v.and_then(Value::as_str)
            .is_some_and(|m| m.to_ascii_lowercase().contains("[1m]"))
    };
    is_1m(settings.get("model"))
        || settings
            .get("env")
            .and_then(Value::as_object)
            .is_some_and(|env| is_1m(env.get("ANTHROPIC_MODEL")))
}

/// Extract Claude's resolved `(window_tokens, effective_compact, unreadable, has_cfg)` from settings.
fn resolve_claude_settings_compact(
    settings: Option<&Map<String, Value>>,
    base_window: u64,
) -> (u64, Option<u64>, bool, bool) {
    let mut window = base_window;
    let Some(s) = settings else {
        return (window, None, false, false);
    };
    if claude_settings_model_is_1m(s) {
        window = 1_000_000;
    }
    let Some(env) = s.get("env").and_then(Value::as_object) else {
        return (window, None, false, false);
    };
    let mut has_cfg = false;
    let mut unreadable = false;
    let win_override = match env.get("CLAUDE_CODE_AUTO_COMPACT_WINDOW") {
        Some(raw) => {
            has_cfg = true;
            match parse_positive_u64(raw) {
                Some(n) => Some(n),
                None => {
                    unreadable = true;
                    None
                }
            }
        }
        None => None,
    };
    let pct_override = match env.get("CLAUDE_AUTOCOMPACT_PCT_OVERRIDE") {
        Some(raw) => {
            has_cfg = true;
            match parse_positive_u64(raw).filter(|&p| p <= 100) {
                Some(p) => Some(p),
                None => {
                    unreadable = true;
                    None
                }
            }
        }
        None => None,
    };
    let compact = if unreadable {
        None
    } else {
        match (win_override, pct_override) {
            (Some(win_cap), Some(pct)) => Some(win_cap.saturating_mul(pct) / 100),
            (Some(win_cap), None) => Some(win_cap),
            (None, Some(pct)) => Some(window.saturating_mul(pct) / 100),
            (None, None) => None,
        }
    };
    (window, compact, unreadable, has_cfg)
}

/// Claude's configured model window from `workflow.json`, before any `[1m]` model marker.
fn claude_base_window(workflow: Option<&Map<String, Value>>) -> u64 {
    workflow
        .and_then(|w| {
            lookup_u64_in_sections(
                w,
                &["model_window_tokens", "context_window_tokens", "window_tokens"],
            )
        })
        .unwrap_or(DEFAULT_CLAUDE_WINDOW_TOKENS)
}

pub(super) fn check_claude(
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

    let base_window = claude_base_window(workflow.as_ref());

    let (window, settings_compact, settings_unreadable, settings_has_cfg) =
        resolve_claude_settings_compact(settings.as_ref(), base_window);

    let workflow_has_claude_cfg = workflow.as_ref().is_some_and(|w| {
        w.contains_key("claude")
            || w.contains_key("context")
            || w.contains_key("auto_clear")
            || w.contains_key("handoff_snapshot")
            || w.contains_key("modules")
            || [
                "clear_threshold_tokens",
                "auto_clear_threshold_tokens",
                "clear_tokens",
                "token_limit",
                "clear_limit",
                "compact_threshold_tokens",
                "auto_compact_threshold_tokens",
                "compact_tokens",
                "compact_token_limit",
                "auto_compact_window",
                "current_tokens",
                "token_count",
            ]
            .iter()
            .any(|k| w.contains_key(*k))
            || !w.contains_key("codex")
    });

    if !settings_has_cfg && !workflow_has_claude_cfg {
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
            .with_detail(
                "CLAUDE_CODE_AUTO_COMPACT_WINDOW or CLAUDE_AUTOCOMPACT_PCT_OVERRIDE is present but unreadable",
            ),
        );
    }

    let parsed_workflow_clear = workflow.as_ref().map_or(ParsedLimit::Absent, |w| {
        lookup_limit_in_sections(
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
    if parsed_workflow_clear.is_unreadable() {
        findings.push(
            PrecedenceFinding::new(
                "claude",
                PrecedenceState::Unknown,
                "claude_clear_limit_unreadable",
            )
            .with_detail("Claude clear threshold in workflow.json is present but unreadable"),
        );
    }
    let workflow_clear = parsed_workflow_clear.value();

    let parsed_workflow_compact = workflow.as_ref().map_or(ParsedLimit::Absent, |w| {
        lookup_limit_in_sections(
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
    if parsed_workflow_compact.is_unreadable() {
        findings.push(
            PrecedenceFinding::new(
                "claude",
                PrecedenceState::Unknown,
                "claude_native_limit_unreadable",
            )
            .with_detail("Claude compact threshold in workflow.json is present but unreadable"),
        );
    }
    let workflow_compact = parsed_workflow_compact.value();

    if let Some(ref w) = workflow {
        for key in ["current_tokens", "token_count"] {
            if let Some(val) = w.get(key)
                && parse_non_negative_u64(val).is_none()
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

    if settings_unreadable {
        return;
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
        (None, None) => {
            if !parsed_workflow_compact.is_unreadable() && !parsed_workflow_clear.is_unreadable() {
                findings.push(
                    PrecedenceFinding::new(
                        "claude",
                        PrecedenceState::Unknown,
                        "claude_native_limit_unknown",
                    )
                    .with_thresholds(None, None, Some(window))
                    .with_detail(
                        "Claude context config is present with no verifiable native compact limit",
                    ),
                );
            }
        }
    }
}

pub(super) fn check_codex(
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
    let mut unreadable_clear = false;

    if let Some(ref doc) = toml_doc {
        if let Some(item) = doc.get("model_auto_compact_token_limit") {
            match item.as_integer().and_then(|v| u64::try_from(v).ok()).filter(|&v| v > 0) {
                Some(n) => compact = Some(n),
                None => unreadable_limit = true,
            }
        }
        if let Some(item) = doc.get("model_context_window") {
            match item.as_integer().and_then(|v| u64::try_from(v).ok()).filter(|&v| v > 0) {
                Some(n) => window = n,
                None => unreadable_limit = true,
            }
        }
        for key in ["auto_clear_threshold_tokens", "clear_token_limit"] {
            if let Some(item) = doc.get(key) {
                match item.as_integer().and_then(|v| u64::try_from(v).ok()).filter(|&v| v > 0) {
                    Some(n) => clear = Some(n),
                    None => unreadable_clear = true,
                }
            }
        }
    }

    if let Some(ref hooks) = hooks_doc {
        if clear.is_none() {
            match lookup_limit_in_sections(
                hooks,
                &[
                    "clear_threshold_tokens",
                    "auto_clear_threshold_tokens",
                    "clear_token_limit",
                    "token_limit",
                ],
            ) {
                ParsedLimit::Value(n) => clear = Some(n),
                ParsedLimit::Unreadable => unreadable_clear = true,
                ParsedLimit::Absent => {}
            }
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
            if let Some(raw) = codex_obj.get(key) {
                match parse_optional_positive_u64(Some(raw)) {
                    ParsedLimit::Value(n) => {
                        clear = Some(n);
                        break;
                    }
                    ParsedLimit::Unreadable => {
                        unreadable_clear = true;
                        break;
                    }
                    ParsedLimit::Absent => {}
                }
            }
        }
    }

    if compact.is_none()
        && clear.is_none()
        && !unreadable_limit
        && !unreadable_clear
        && toml_doc.is_none()
    {
        return;
    }
    if !checked.iter().any(|p| p == "codex") {
        checked.push("codex".to_owned());
    }

    if unreadable_clear {
        findings.push(
            PrecedenceFinding::new(
                "codex",
                PrecedenceState::Unknown,
                "codex_clear_limit_unreadable",
            )
            .with_detail("Codex clear threshold is present but unreadable"),
        );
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
        (None, None) => {
            if !unreadable_clear {
                findings.push(
                    PrecedenceFinding::new(
                        "codex",
                        PrecedenceState::Unknown,
                        "codex_native_limit_unknown",
                    )
                    .with_thresholds(None, None, Some(window))
                    .with_detail(
                        "Codex config.toml is present without model_auto_compact_token_limit; cannot verify 40K headroom",
                    ),
                );
            }
        }
    }
}

pub(super) fn provider_family_for_model(model: &str) -> Option<&'static str> {
    if model.starts_with("claude-") {
        Some("claude")
    } else if model.starts_with("gpt-")
        || model.starts_with("codex")
        || model.starts_with("o1")
        || model.starts_with("o3")
        || model.starts_with("o4")
    {
        Some("codex")
    } else if model.starts_with("gemini-") {
        Some("antigravity")
    } else {
        None
    }
}

/// Family for a saved thread. The model decides, as it does in `fw-daemon`.
pub(super) fn provider_family_for_thread(provider: &str, model: &str) -> Option<&'static str> {
    provider_family_for_model(model).or(match provider {
        "claude" | "claudeAgent" => Some("claude"),
        "codex" => Some("codex"),
        "gemini" | "antigravity" | "agy" => Some("antigravity"),
        _ => None,
    })
}

pub(super) fn family_defaults(family: &str) -> Option<(u64, u64)> {
    match family {
        "claude" => Some((CLAUDE_DEFAULT_CLEAR_TOKENS, CLAUDE_DEFAULT_COMPACT_TOKENS)),
        "codex" => Some((CODEX_DEFAULT_CLEAR_TOKENS, CODEX_DEFAULT_COMPACT_TOKENS)),
        "antigravity" => Some((
            ANTIGRAVITY_DEFAULT_CLEAR_TOKENS,
            ANTIGRAVITY_DEFAULT_COMPACT_TOKENS,
        )),
        _ => None,
    }
}

/// Read a provider's native compaction limit. The provider's own checks report a limit that
/// exceeds its window, so that defect is never attributed to an Orbis policy here.
fn read_provider_native_compact(paths: &ContextPrecedencePaths, provider: &str) -> Option<u64> {
    match provider {
        "claude" => {
            let settings_path = paths.claude_config_dir.as_deref()?.join("settings.json");
            let settings = read_json_object(&settings_path).ok().flatten()?;
            // A percentage override resolves against the workflow's model window.
            let workflow = paths
                .claude_workflow_path
                .as_deref()
                .and_then(|p| read_json_object(p).ok().flatten());
            let (_, compact, unreadable, _) = resolve_claude_settings_compact(
                Some(&settings),
                claude_base_window(workflow.as_ref()),
            );
            (!unreadable).then_some(compact).flatten()
        }
        "codex" => {
            let toml_path = paths.codex_home.as_deref()?.join("config.toml");
            let FileLoad::Bytes(bytes) = read_safe_file(&toml_path) else {
                return None;
            };
            let text = std::str::from_utf8(&bytes).ok()?;
            let doc = text.parse::<toml_edit::DocumentMut>().ok()?;
            doc.get("model_auto_compact_token_limit")?
                .as_integer()
                .and_then(|v| u64::try_from(v).ok())
                .filter(|&v| v > 0)
        }
        "antigravity" => {
            let cfg_path = paths.antigravity_hooks_config.as_deref()?;
            let doc = read_json_object(cfg_path).ok().flatten()?;
            if doc.get("enabled").and_then(Value::as_bool) == Some(false) {
                return None;
            }
            let clear_cfg = doc
                .get("modules")
                .and_then(Value::as_object)?
                .get("auto_clear")
                .and_then(Value::as_object)?;
            if clear_cfg.get("enabled").and_then(Value::as_bool) == Some(false) {
                return None;
            }
            let compact_mode = clear_cfg
                .get("compact_mode")
                .and_then(Value::as_str)
                .unwrap_or("off");
            if compact_mode == "t3_compact" {
                clear_cfg
                    .get("compact_token_limit")
                    .and_then(parse_positive_u64)
            } else {
                clear_cfg
                    .get("native_compact_limit")
                    .or_else(|| clear_cfg.get("native_limit"))
                    .and_then(parse_positive_u64)
            }
        }
        _ => None,
    }
}

const NATIVE_COMPACT_PROVIDERS: &[&str] = &["claude", "codex", "antigravity"];

/// Require 40K headroom between one Orbis clear limit and each provider's native compaction.
fn check_clear_vs_native_compacts(
    clear: u64,
    providers: &[&str],
    paths: &ContextPrecedencePaths,
    findings: &mut Vec<PrecedenceFinding>,
) {
    for provider in providers {
        if let Some(native_compact) = read_provider_native_compact(paths, provider)
            && let Some(finding) =
                check_threshold_pair("orbis", Some(clear), Some(native_compact), None)
        {
            findings.push(finding);
        }
    }
}

/// Whether `fw-daemon` would give `family` its default limits under this policy, which happens
/// when no token limit is saved and the percentages are untouched.
fn uses_family_defaults(policy: &Map<String, Value>, default_compact: u64) -> bool {
    let tokens = |key: &str| policy.get(key).and_then(parse_positive_u64);
    let pct = |key: &str| policy.get(key).and_then(Value::as_u64);
    tokens("auto_clear_threshold_tokens").is_none()
        && tokens("auto_compact_threshold_tokens").is_none()
        && pct("auto_clear_threshold_pct") == Some(DEFAULT_CLEAR_PCT)
        && pct("auto_compact_threshold_pct").is_none_or(|p| p == DEFAULT_COMPACT_PCT)
        && policy.get("auto_select_window").and_then(Value::as_bool) != Some(false)
        && policy.get("auto_clear_enabled").and_then(Value::as_bool) != Some(false)
        && tokens("context_window_k_tokens")
            .is_none_or(|k| k.saturating_mul(1_000) > default_compact)
}

/// Check an Orbis policy JSON object's global, default and override clear thresholds against live
/// provider native compaction limits (Claude, Codex, Antigravity). An override without a
/// `model` selector applies to every provider.
pub(super) fn check_orbis_vs_native_compacts(
    policy_json: &Value,
    paths: &ContextPrecedencePaths,
    findings: &mut Vec<PrecedenceFinding>,
) {
    let Some(obj) = policy_json.as_object() else {
        return;
    };
    let global_clear = obj
        .get("auto_clear_threshold_tokens")
        .and_then(parse_positive_u64);

    if let Some(clear) = global_clear {
        check_clear_vs_native_compacts(clear, NATIVE_COMPACT_PROVIDERS, paths, findings);
    } else {
        for family in NATIVE_COMPACT_PROVIDERS {
            if let Some((clear, compact)) = family_defaults(family)
                && uses_family_defaults(obj, compact)
            {
                let before = findings.len();
                check_clear_vs_native_compacts(clear, &[family], paths, findings);
                for finding in &mut findings[before..] {
                    if let Some(detail) = finding.detail.as_mut() {
                        detail.insert_str(0, &format!("default {family} "));
                    }
                }
            }
        }
    }

    if let Some(overrides) = obj.get("threshold_overrides").and_then(Value::as_array) {
        for ov_obj in overrides.iter().filter_map(Value::as_object) {
            // An override without its own clear inherits the global limit checked above.
            let Some(ov_clear) = ov_obj
                .get("auto_clear_threshold_tokens")
                .and_then(parse_positive_u64)
            else {
                continue;
            };
            match ov_obj.get("model").and_then(Value::as_str) {
                None => check_clear_vs_native_compacts(
                    ov_clear,
                    NATIVE_COMPACT_PROVIDERS,
                    paths,
                    findings,
                ),
                Some(model) => {
                    if let Some(provider) = provider_family_for_model(model) {
                        check_clear_vs_native_compacts(ov_clear, &[provider], paths, findings);
                    }
                }
            }
        }
    }
}

/// Validate a candidate Orbis `ContextPolicy` write: check Orbis policy invariants plus
/// direct cross-provider threshold conflicts with the candidate Orbis clear limits,
/// without blocking on unrelated provider hooks or broken host files.
pub(super) fn evaluate_orbis_policy_write_with_paths(
    policy_json: &Value,
    paths: &ContextPrecedencePaths,
    _now: DateTime<Utc>,
) -> ContextPrecedenceReport {
    let mut findings = Vec::new();
    let checked = vec!["orbis".to_owned()];

    runtime::evaluate_orbis_policy_value(policy_json, &mut findings);
    check_orbis_vs_native_compacts(policy_json, paths, &mut findings);

    ContextPrecedenceReport::from_findings(findings, checked)
}
