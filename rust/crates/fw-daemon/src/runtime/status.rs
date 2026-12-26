use super::{config::load_skill_config, resolve_skill_dir_for_state_dir};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc};

pub(super) fn empty_status() -> Value {
    json!({"weekly_pct":null,"weekly_left_m":null,"weekly_elapsed_pct":null,"session_pct":null,
        "session_window":null,"session_window_src":null,"session_left_m":null,"session_budget_m":null,
        "session_budget_src":null,"reset":null,"reset_src":null,"reading":null,"level":null,"pace_line":null})
}

/// Read the live `status.json` from `dir` and overlay persisted pacing modes and
/// pre-reset burn windows. Returns `None` if `status.json` is missing, unreadable,
/// or not a JSON object.
pub(crate) fn load_live_status(dir: &Path) -> Option<Value> {
    let status_path = dir.join("status.json");
    let raw = std::fs::read_to_string(&status_path).ok()?;
    let mut status: Value = serde_json::from_str(&raw).ok()?;
    if !status.is_object() {
        return None;
    }
    // Persisted operator pacing holds are read live on every dispatch so a hold set
    // after the last status write is still strictly honored.
    let config = resolve_skill_dir_for_state_dir(dir)
        .map(|skill| load_skill_config(&skill))
        .unwrap_or(Value::Null);
    let toggles = crate::toggles::ToggleStore::new(dir).load();
    overlay_persisted_pacing_modes(&mut status, &config, toggles.as_ref().ok());
    match toggles {
        Ok(toggles) => {
            crate::dispatch_eval::overlay_pre_reset_burn_windows(&mut status, &toggles)
        }
        Err(_) => {
            if let Some(status) = status.as_object_mut() {
                status.insert(
                    "pre_reset_burn_settings_unavailable".into(),
                    Value::Bool(true),
                );
            }
        }
    }
    Some(status)
}

/// Live `(status, providers)` source for scheduled `"auto"` cloud fallback: the daemon's
/// own freshly written `status.json` plus the loaded provider registry.
pub(super) fn schedule_cloud_snapshot(
    dir: &Path,
    providers: Value,
) -> Arc<crate::web_host_routes::ScheduleCloudSnapshot> {
    let dir = dir.to_path_buf();
    Arc::new(move || Some((load_live_status(&dir)?, providers.clone())))
}

/// Resolve each provider from toggles, then legacy config, then the status snapshot.
pub(crate) fn overlay_persisted_pacing_modes(
    status: &mut Value,
    config: &Value,
    toggles: Option<&crate::toggles::ToggleState>,
) {
    let mut persisted: Vec<(String, String)> = Vec::new();
    if let Some(modes) = config
        .get("provider_pacing_modes")
        .and_then(Value::as_object)
    {
        for (k, v) in modes {
            if let Some(m) = v.as_str() {
                persisted.push((k.to_ascii_lowercase(), m.trim().to_owned()));
            }
        }
    }
    let legacy_count = persisted.len();
    if let Some(t) = toggles {
        for (k, v) in &t.provider_pacing {
            if let Some(m) = v.mode.as_deref() {
                persisted.push((k.to_ascii_lowercase(), m.trim().to_owned()));
            }
        }
    }
    if persisted.is_empty() {
        return;
    }
    let Some(obj) = status.as_object_mut() else {
        return;
    };
    let entry = obj
        .entry("provider_pacing_modes")
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    if !entry.is_object() {
        *entry = Value::Object(serde_json::Map::new());
    }
    let Some(modes) = entry.as_object_mut() else {
        return;
    };
    for (k, m) in persisted.drain(..legacy_count) {
        // Without an explicit toggle, retain the conservative snapshot fallback.
        if !modes.get(&k).and_then(Value::as_str).is_some_and(|v| v.trim().eq_ignore_ascii_case("hold")) {
            modes.insert(k, Value::String(m));
        }
    }
    // Dispatch checks every cloud alias. Drop stale snapshot/config aliases first,
    // then restore every explicit toggle, including independent operator holds.
    for (key, _) in &persisted {
        clear_cloud_aliases(modes, key);
    }
    for (k, m) in persisted {
        modes.insert(k, Value::String(m));
    }
}

pub(crate) fn clear_cloud_aliases(modes: &mut serde_json::Map<String, Value>, key: &str) {
    if matches!(key, "gemini" | "antigravity" | "agy" | "claude" | "anthropic" | "openai" | "codex") {
        let aliases = crate::web_host_routes::provider_name_aliases(key);
        modes.retain(|id, _| !aliases.iter().any(|alias| id.eq_ignore_ascii_case(alias)));
    }
}

const MAX_DAEMON_LOG_BYTES: u64 = 1024 * 1024;

/// Both startup writers run under the corresponding primary or staging daemon lock.
pub(super) fn append_daemon_log(dir: &Path, name: &str, message: &str) -> std::io::Result<()> {
    let dir = fw_core::storage::VerifiedDir::strict(&crate::storage::to_absolute_no_collapse(dir)?)?;
    let backup = format!("{}.1.log", name.strip_suffix(".log").unwrap_or(name));
    let mut line = crate::logging::log_line(&format!("{} {message}", chrono::Utc::now()));
    line.push('\n');
    // rotating_append compares the existing size strictly against the supplied limit.
    let limit = MAX_DAEMON_LOG_BYTES - line.len() as u64;
    dir.rotating_append(name, &backup, limit, line.as_bytes())
}

/// Evaluate `context_precedence` at daemon startup, emit redacted diagnostics to the daemon log
/// and stderr when non-`ok`, and attach the structured result to the startup status snapshot.
pub(crate) fn record_startup_context_precedence(
    state_dir: &Path,
    skill_dir: &Path,
    log_name: &str,
    status: &mut Value,
) -> fw_core::context_precedence::ContextPrecedenceReport {
    let (host_home, explicit_home) = crate::context_policy::resolve_policy_write_host_home();
    let report = run_startup_context_precedence(
        state_dir,
        skill_dir,
        host_home.as_deref(),
        explicit_home,
    );
    if report.state != fw_core::context_precedence::PrecedenceState::Ok {
        let line = format!(
            "fw-daemon: startup context_precedence={} reason={}",
            report.state.as_str(),
            report.reason
        );
        eprintln!("{}", crate::logging::log_line(&line));
        let _ = append_daemon_log(state_dir, log_name, &line);
    }
    status["context_precedence"] = report.to_status_json();
    report
}

pub(crate) fn run_startup_context_precedence(
    state_dir: &Path,
    skill_dir: &Path,
    host_home: Option<&Path>,
    explicit_home: bool,
) -> fw_core::context_precedence::ContextPrecedenceReport {
    let paths = fw_core::context_precedence::ContextPrecedencePaths::discover(
        Some(skill_dir),
        Some(state_dir),
        host_home,
        explicit_home,
    );
    fw_core::context_precedence::evaluate_from_paths(&paths, chrono::Utc::now())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primary_and_staging_rotate_independently_before_crossing_one_mib() {
        let dir = crate::storage::tests::TempDir::new("daemon-log-rotation");
        for (name, backup) in [
            ("daemon.log", "daemon.1.log"),
            ("daemon.staging.log", "daemon.staging.1.log"),
        ] {
            let active = dir.path().join(name);
            let previous = dir.path().join(backup);
            append_daemon_log(dir.path(), name, "first").unwrap();
            assert!(!previous.exists());
            let full = vec![b'a'; 1024 * 1024];
            std::fs::write(&active, &full).unwrap();
            append_daemon_log(dir.path(), name, "started pid=123").unwrap();
            assert_eq!(std::fs::read(&previous).unwrap(), full);
            let line = std::fs::read_to_string(&active).unwrap();
            assert!(line.ends_with(" started pid=123\n"));
            assert_eq!(line.lines().count(), 1);

            // A partially full file that cannot fit the next record also rotates.
            std::fs::write(&active, &full[1..]).unwrap();
            append_daemon_log(dir.path(), name, "next").unwrap();
            assert_eq!(std::fs::read(&previous).unwrap(), &full[1..]);
            assert!(std::fs::read_to_string(active).unwrap().ends_with(" next\n"));
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 4);
    }

    #[test]
    fn daemon_log_keeps_one_bounded_utf8_record_and_redacts_secrets() {
        let dir = crate::storage::tests::TempDir::new("daemon-log-line");
        let message = format!(
            "reason=bad\r\nforged\u{2028}line\u{2029}\x1b[31m\0 password=hunter2 {}",
            "問題 ".repeat(2000)
        );
        append_daemon_log(dir.path(), "daemon.log", &message).unwrap();
        let line = std::fs::read_to_string(dir.path().join("daemon.log")).unwrap();
        assert!(line.len() <= crate::logging::MAX_LINE_BYTES);
        assert!(line.ends_with("...\n"));
        assert!(line.contains("reason=bad") && line.contains("問題"));
        assert!(!line.contains("hunter2"));
        assert!(!line.trim_end_matches('\n').contains(char::is_control));
        assert_eq!(line.matches('\n').count(), 1);
        assert!(!line.contains(['\u{2028}', '\u{2029}']));
    }

    #[test]
    fn pacing_toggle_supersedes_stale_holds() {
        for mode in fw_contract::settings::ProviderPacingMode::ALL.map(|mode| mode.as_str()) {
            let mut status = json!({"provider_pacing_modes":{"gemini":"hold","antigravity":"hold"}});
            let config = json!({"provider_pacing_modes":{"gemini":"hold","codex":"slow"}});
            let mut state = crate::toggles::ToggleState::default();
            state
                .provider_pacing
                .entry("gemini".into())
                .or_default()
                .mode = Some(mode.into());
            overlay_persisted_pacing_modes(&mut status, &config, Some(&state));
            assert_eq!(
                status["provider_pacing_modes"],
                json!({"gemini":mode,"codex":"slow"})
            );
        }
    }

    #[test]
    fn startup_context_precedence_detects_blocked_and_unknown_configs() {
        let dir = crate::storage::tests::TempDir::new("startup-ctx-prec");
        let skill = dir.path();
        let state = skill.join("daemon");
        let home = skill.join("home");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::write(
            home.join(".claude/workflow.json"),
            json!({"clear_threshold_tokens": 150_000}).to_string(),
        )
        .unwrap();
        std::fs::write(
            home.join(".claude/settings.json"),
            json!({"env": {"CLAUDE_CODE_AUTO_COMPACT_WINDOW": "155000"}}).to_string(),
        )
        .unwrap();
        let report = run_startup_context_precedence(&state, skill, Some(&home), true);
        assert_eq!(
            report.state,
            fw_core::context_precedence::PrecedenceState::Blocked
        );
        assert_eq!(report.reason, "clear_compact_headroom_violated");
    }

    #[test]
    fn startup_findings_never_outgrow_the_heartbeat() {
        let dir = crate::storage::tests::TempDir::new("startup-ctx-many");
        let skill = dir.path();
        let state = skill.join("daemon");
        let profiles = state.join("sessions/profiles");
        std::fs::create_dir_all(&profiles).unwrap();
        for i in 0..256 {
            let overrides = json!({
                "auto_clear_threshold_pct": 80, "auto_compact_threshold_pct": 70,
                "auto_clear_threshold_tokens": 150_000, "auto_compact_threshold_tokens": 155_000
            });
            let profile = json!({"thread_key": format!("orbis:t{i}"), "overrides": overrides});
            std::fs::write(profiles.join(format!("orbis-{i}.json")), profile.to_string()).unwrap();
        }
        std::fs::write(
            state.join("sessions/context-policy.json"),
            json!({"schema_version": 1, "context_policy": {"schema_version": 3}}).to_string(),
        )
        .unwrap();
        let limits: serde_json::Map<String, Value> =
            (0..1_000).map(|i| (format!("thread-{i}"), json!(170_000))).collect();
        std::fs::write(
            skill.join("hooks-config.json"),
            json!({"modules": {"auto_clear": {
                "enabled": true, "token_limit": 150_000, "native_compact_limit": 190_000,
                "thread_token_limits": limits
            }}})
            .to_string(),
        )
        .unwrap();
        let mut status = json!({});
        let report = record_startup_context_precedence(&state, skill, "test.log", &mut status);
        assert_eq!(report.findings.len(), 1_000 + 2 * 256);
        assert!(report.to_json().to_string().len() > 192 * 1024);
        let saved = &status["context_precedence"];
        assert_eq!(saved["findings_total"], 1_512);
        assert_eq!(saved["findings"].as_array().unwrap().len(), 20);
        assert!(saved.to_string().len() < 16 * 1024);
    }
}
