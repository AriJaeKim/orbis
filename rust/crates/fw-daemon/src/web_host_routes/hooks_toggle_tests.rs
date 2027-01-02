use super::*;
use crate::{http::route_with_live_services, live_routes::LiveServices, storage::tests::TempDir};
use fw_hooks::registry::{HOOK_MODE_COUNT, PRE_TOOL_USE, STATUS_LINE, USER_PROMPT_SUBMIT};
use std::fs;

const OBSERVED_AT: &str = "2026-12-15T01:02:03Z";

fn scratch(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "fw-hooks-registry-{tag}-{}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn entry<'a>(report: &'a HooksStatusReport, key: &str) -> &'a HookModeStatus {
    report.registry.iter().find(|m| m.key == key).unwrap()
}

fn write_config(fw: &Path) {
    let doc = json!({"enabled":true,"modules":{
        "guard_paths":{"enabled":true},
        "rag_inject":{"enabled":true},
        "handoff_snapshot":{"enabled":false}
    }});
    fs::write(
        fw.join(hook_registry::CANONICAL_CONFIG_FILE),
        doc.to_string(),
    )
    .unwrap();
}

#[test]
fn hooks_toggle_allowlist_matches_registry_guard_overlays() {
    let guards: Vec<_> = hook_registry::guard_overlay_names().collect();
    assert_eq!(guards, ALLOWED_HOOK_NAMES);
    let independent = hook_registry::HOOK_MODES
        .iter()
        .filter(|m| !is_toggleable(m.name));
    for mode in independent {
        assert!(!is_valid_hook_name(mode.name), "{}", mode.name);
        let body = json!({"hook":mode.name,"enabled":true}).to_string();
        let response = respond_hooks_toggle(None, body.as_bytes(), None, None, Utc::now());
        assert_eq!(response.status, 400);
    }
}

#[test]
fn hooks_toggle_registry_reports_every_mode_with_unknown_signals() {
    let fw = scratch("modes");
    write_config(&fw);
    let report = read_hooks_status_with(None, Some(&fw), &HookSignals::default());
    assert!(report.available);
    assert_eq!(report.registry.len(), HOOK_MODE_COUNT);
    assert_eq!(report.total_count, ALLOWED_HOOK_NAMES.len());
    assert_eq!(report.modules.len(), ALLOWED_HOOK_NAMES.len());
    let paths = entry(&report, "guard_paths");
    assert_eq!((paths.configured, paths.enabled), (Some(true), Some(true)));
    let commands = entry(&report, "guard_commands");
    assert_eq!(
        (commands.configured, commands.enabled),
        (Some(false), Some(false))
    );
    let rag = entry(&report, "rag_inject");
    assert_eq!((rag.configured, rag.enabled), (Some(true), Some(true)));
    let handoff = entry(&report, "handoff_snapshot");
    assert_eq!(
        (handoff.configured, handoff.enabled),
        (Some(true), Some(false))
    );
    let lesson = entry(&report, "lesson_prompt_inject");
    assert_eq!(
        (lesson.configured, lesson.enabled),
        (Some(false), Some(false))
    );
    let usage = entry(&report, "usage_hook");
    assert_eq!((usage.configured, usage.enabled), (Some(true), Some(true)));
    assert_eq!(usage.config_source, ConfigSource::SkillState);
    for mode in &report.registry {
        assert_eq!(mode.registered, None, "{}", mode.key);
        assert_eq!((mode.observed, mode.last_observed.as_deref()), (None, None));
        let guard = mode.kind == HookKind::GuardOverlay;
        assert_eq!(mode.toggleable, guard || mode.key == "polymath_research");
    }
    let status = entry(&report, "usage_statusline");
    assert_eq!(
        status.supported_events,
        BTreeMap::from([("claude".to_owned(), vec![STATUS_LINE.to_owned()])])
    );
    assert_eq!(
        entry(&report, "prompt_cache_guard").supported_events["codex"],
        [PRE_TOOL_USE, USER_PROMPT_SUBMIT]
    );
    let encoded = serde_json::to_value(&report).unwrap();
    assert_eq!(encoded["registry"][0]["registered"], Value::Null);
    assert_eq!(encoded["registry"][0]["kind"], "guard_overlay");
    assert_eq!(report.host_registered, None);
    let _ = fs::remove_dir_all(fw);
}

#[test]
fn hooks_toggle_overlay_and_host_signals_are_reported_separately() {
    let fw = scratch("signals");
    write_config(&fw);
    let daemon = fw.join(hook_registry::DAEMON_DIR_NAME);
    fs::create_dir(&daemon).unwrap();
    fs::write(
        daemon.join(HOOKS_TOGGLES_FILE_NAME),
        br#"{"schema_version":1,"hooks":{"guard_paths":false,"rag_inject":true}}"#,
    )
    .unwrap();
    let signals = HookSignals {
        registered: Some(BTreeMap::from([(
            "usage_hook".to_owned(),
            BTreeSet::from([USER_PROMPT_SUBMIT.to_owned()]),
        )])),
        observed: BTreeMap::from([("usage_hook".to_owned(), OBSERVED_AT.to_owned())]),
    };
    let report = read_hooks_status_with(Some(&daemon), Some(&fw), &signals);
    let paths = entry(&report, "guard_paths");
    assert_eq!((paths.configured, paths.enabled), (Some(true), Some(false)));
    assert_eq!(entry(&report, "rag_inject").enabled, Some(true));
    let usage = entry(&report, "usage_hook");
    assert_eq!((usage.registered, usage.observed), (Some(true), Some(true)));
    assert_eq!(usage.last_observed.as_deref(), Some(OBSERVED_AT));
    let rag = entry(&report, "rag_inject");
    assert_eq!((rag.registered, rag.observed), (Some(false), None));
    assert_eq!(report.host_registered, Some(true));
    assert_eq!(report.last_invocation.as_deref(), Some(OBSERVED_AT));
    let _ = fs::remove_dir_all(fw);
}

#[test]
fn hooks_toggle_registered_modules_scans_installer_output() {
    let fw = scratch("hosts");
    let doc = json!({
        "statusLine":{"type":"command","command":"fw-hook-shim --module usage_statusline --skill-dir \"/s\""},
        "hooks":{
            "PreToolUse":[{"hooks":[
                {"type":"command","command":"fw-hook-shim --module guard_paths --config \"/s/hooks-config.json\""},
                {"type":"command","command":"other-tool --module guard_commands"}
            ]}],
            "UserPromptSubmit":[{"hooks":[
                {"type":"command","command":"fw-hook-shim --module prompt_cache_guard --config \"/s/hooks-config.json\""},
                {"type":"command","command":"fw-hook-shim --module not_a_mode --skill-dir \"/s\""}
            ]}]
        }
    });
    let found = registered_modules(&doc, false);
    assert_eq!(
        found.keys().map(String::as_str).collect::<Vec<_>>(),
        ["guard_paths", "prompt_cache_guard", "usage_statusline"]
    );
    assert!(found["usage_statusline"].contains(STATUS_LINE));
    let file = fw.join("settings.json");
    fs::write(&file, doc.to_string()).unwrap();
    let merged = read_host_registrations(&[file, fw.join("missing.json")]);
    assert_eq!(merged, Some(found));
    assert_eq!(read_host_registrations(&[fw.join("missing.json")]), None);
    let _ = fs::remove_dir_all(fw);
}

#[test]
fn hooks_toggle_registered_modules_reads_enabled_antigravity_packs() {
    let snapshot = json!({"type":"command","command":"\"/opt/Orbis bin/fw-hook-shim\" --module handoff_snapshot --skill-dir /s"});
    let found = registered_modules(&json!({
        "hooks": {"SessionStart":[{"hooks":[{"command":"fw-hook-shim --module usage_hook --skill-dir /s"}]}]},
        "local:handoff": {
            "enabled":true, "PreInvocation":[snapshot], "SessionStart":[snapshot], "Stop":[snapshot]
        },
        "fleet-watch:guard_paths": {
            "PreToolUse":[{"matcher":"*", "hooks":[{"type":"command","command":"fw-hook-shim --module guard_paths --config /s/hooks-config.json"}]}]
        },
        "fleet-watch:rag_inject": {
            "enabled":false, "PreInvocation":[{"type":"command","command":"fw-hook-shim --module rag_inject --skill-dir /s"}]
        },
        "custom:windows": {
            "PreInvocation":[{"commandWindows":"fw-hook-shim.exe --config /s/config.json --module lesson_prompt_inject"}]
        }
    }), true);
    assert_eq!(found.contains_key("lesson_prompt_inject"), cfg!(windows));
    assert!(!found.contains_key("rag_inject"));
    assert_eq!(found.len(), if cfg!(windows) { 3 } else { 2 });
    assert_eq!(
        found["handoff_snapshot"],
        BTreeSet::from(["PreInvocation", "SessionStart", "Stop"].map(String::from))
    );
    assert!(found["guard_paths"].contains(PRE_TOOL_USE));
}

#[test]
fn hooks_toggle_registered_modules_handles_paths_exe_quotes_and_flag_order() {
    let doc = json!({
        "statusLine": {"type": "command", "command": "\"C:\\Program Files\\Orbis\\fw-hook-shim.Exe\" --module usage_statusline --skill-dir \"C:\\Users\\example-user\\.fleet-watch\""},
        "hooks": {
            "PreToolUse": [
                {"hooks": [
                    {"type": "command", "command": "C:\\Users\\example-user\\.local\\bin\\fw-hook-shim.exe --config \"/s/hooks-config.json\" --module \"guard_paths\""},
                    {"type": "command", "command": "/usr/local/bin/fw-hook-shim   --module   guard_commands --config /s/hooks-config.json"},
                    {"type": "command", "command": "\"C:\\bin\\other-fw-hook-shim.exe\" --module guard_branches"},
                    {"type": "command", "command": "fw-hook-shim.exe --module not_a_real_mode"}
                ]},
                {"type": "command", "command": "fw-hook-shim.exe --module=prompt_cache_guard --config \"/s/hooks-config.json\""}
            ],
            "UserPromptSubmit": [
                {"type": "command", "command": "'/opt/orbis/fw-hook-shim' --module rag_inject --skill-dir /s"}
            ]
        }
    });
    let found = registered_modules(&doc, false);
    assert_eq!(
        found.keys().map(String::as_str).collect::<Vec<_>>(),
        [
            "guard_commands",
            "guard_paths",
            "rag_inject",
            "usage_statusline"
        ]
    );
    assert!(found["usage_statusline"].contains(STATUS_LINE));
    assert!(found["guard_paths"].contains(PRE_TOOL_USE));
    assert!(!found.contains_key("prompt_cache_guard"));
    assert!(found["rag_inject"].contains(USER_PROMPT_SUBMIT));
    assert!(!found.contains_key("guard_branches"));
}

#[test]
fn hooks_toggle_status_prefers_the_installer_config_over_the_guard_file() {
    let fw = scratch("priority");
    let guard_file = json!({"enabled":false,"modules":{"guard_commands":{"enabled":true}}});
    fs::write(
        fw.join(hook_registry::GUARD_CONFIG_FILE),
        guard_file.to_string(),
    )
    .unwrap();
    write_config(&fw);
    let report = read_hooks_status_with(None, Some(&fw), &HookSignals::default());
    assert_eq!(report.enabled, Some(true));
    assert_eq!(entry(&report, "guard_paths").enabled, Some(true));
    assert_eq!(entry(&report, "guard_commands").configured, Some(false));
    fs::remove_file(fw.join(hook_registry::CANONICAL_CONFIG_FILE)).unwrap();
    let fallback = read_hooks_status_with(None, Some(&fw), &HookSignals::default());
    assert_eq!(fallback.enabled, Some(false));
    assert_eq!(entry(&fallback, "guard_commands").configured, Some(true));
    let _ = fs::remove_dir_all(fw);
}

#[test]
fn hooks_toggle_registry_survives_missing_or_unreadable_guard_config() {
    let fw = scratch("no-guard");
    let home = fw.join("home");
    let files = host_registration_files(Some(&home), |_| None);
    assert_eq!(files.len(), 3);
    assert_eq!(
        read_hooks_status_with(None, Some(&fw), &HookSignals::default()).host_registered,
        None
    );
    fs::create_dir_all(home.join(".claude")).unwrap();
    let cmd = "fw-hook-shim --module usage_hook --skill-dir \"/s\"";
    let doc = json!({"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":cmd}]}]}});
    fs::write(&files[0], doc.to_string()).unwrap();
    let signals = HookSignals {
        registered: read_host_registrations(&files),
        ..HookSignals::default()
    };
    for corrupt in [false, true] {
        if corrupt {
            fs::write(fw.join(hook_registry::CANONICAL_CONFIG_FILE), b"{").unwrap();
        }
        let report = read_hooks_status_with(None, Some(&fw), &signals);
        assert!(!report.available && report.modules.is_empty());
        assert_eq!(report.registry.len(), HOOK_MODE_COUNT);
        assert_eq!(report.host_registered, Some(true));
        assert_eq!(entry(&report, "usage_hook").registered, Some(true));
        assert_eq!(entry(&report, "rag_inject").registered, Some(false));
        let guard = entry(&report, "guard_paths");
        let known = (!corrupt).then_some(false);
        assert_eq!((guard.configured, guard.enabled), (known, None));
    }
    // Production callers probe the host instead of reporting `null`.
    assert_eq!(
        read_hooks_status(None, Some(&fw)).registry.len(),
        HOOK_MODE_COUNT
    );
    let _ = fs::remove_dir_all(fw);
}

const TEST_TOKEN: &str = "0123456789abcdef0123456789abcdef";
const CUSTOM: &str = r#"{"name":"My guard","trigger":"PreToolUse","matcher":"Bash|Write","command":"check.sh","enabled":true}"#;

fn request(
    services: &LiveServices,
    method: &str,
    path: &str,
    body: &str,
    auth: Option<&str>,
    configured: bool,
) -> Response {
    let auth = auth
        .map(|token| format!("Authorization: Bearer {token}\r\n"))
        .unwrap_or_default();
    let raw = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n{auth}Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let snap = Snapshot {
        status: &Value::Null.into(),
        providers: &Value::Null,
    };
    let token = configured.then(|| BearerToken::new(TEST_TOKEN).unwrap());
    route_with_live_services(
        raw.as_bytes(),
        &snap,
        Some(services),
        token.as_ref(),
        Utc::now(),
    )
}

fn post(services: &LiveServices, path: &str, body: &str) -> Response {
    request(services, "POST", path, body, Some(TEST_TOKEN), true)
}

#[test]
fn edit_routes_require_auth_even_without_a_configured_token() {
    let root = TempDir::new("hooks-auth");
    let services = LiveServices::new()
        .with_fw_dir(root.path())
        .with_daemon_dir(root.path());
    for (method, path, body) in [
        (
            "POST",
            API_HOOKS_CONFIG_PATH,
            r#"{"hook":"guard_commands","config":{}}"#,
        ),
        ("POST", API_HOOKS_CUSTOM_PATH, CUSTOM),
        ("GET", API_HOOKS_CUSTOM_PATH, ""),
        ("GET", API_HOOKS_WRITE_SCAN_PATH, ""),
        ("PUT", API_HOOKS_WRITE_SCAN_PATH, r#"{"waivers":[]}"#),
    ] {
        for (auth, configured) in [
            (None, true),
            (Some("wrong"), true),
            (Some(TEST_TOKEN), false),
        ] {
            assert_eq!(
                request(&services, method, path, body, auth, configured).status,
                401,
                "{method} {path}"
            );
        }
    }
    assert_eq!(
        request(
            &services,
            "GET",
            API_HOOKS_CONFIG_PATH,
            "",
            Some(TEST_TOKEN),
            true
        )
        .status,
        405
    );
    for path in [API_HOOKS_CONFIG_PATH, API_HOOKS_CUSTOM_PATH] {
        assert_eq!(
            post(&services, path, &"x".repeat(MAX_HOOKS_EDIT_BODY_BYTES + 1)).status,
            413
        );
        assert_eq!(
            post(&services, &format!("{path}?extra=1"), "{}").status,
            400
        );
    }
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn all_mode_edits_merge_into_consumer_files_by_atomic_replacement() {
    let root = TempDir::new("hooks-config");
    let dir = root.path();
    let services = LiveServices::new().with_fw_dir(dir);
    let config = dir.join("config.json");
    let hooks = dir.join("hooks-config.json");
    let original = r#"{"unrelated":{"x":1},"hook_compact":{"dedup":false}}"#;
    fs::write(&config, original).unwrap();
    // A second name keeps the old file visible without holding a Windows handle open.
    let before = dir.join("original-config.json");
    fs::hard_link(&config, &before).unwrap();
    fs::write(&hooks, br#"{"enabled":false,"modules":{"rag_inject":{"max_bytes":512},"other":{"preserved":true}}}"#).unwrap();
    for mode in hook_registry::HOOK_MODES {
        let settings = match mode.name {
            "guard_paths" => json!({"enabled":true,"rules":[{"id":"dir","prefixes":["/data"]}]}),
            "guard_protected_branches" => json!({"enabled":true,"branches":["main"]}),
            "child_checkpoint" => json!({"enabled":true,"threshold_tokens":120_000}),
            _ => json!({"enabled":true}),
        };
        let body = json!({"hook":mode.name,"config":settings});
        let response = post(&services, API_HOOKS_CONFIG_PATH, &body.to_string());
        assert_eq!(response.status, 200, "{} {response:?}", mode.name);
    }
    let update = r#"{"hook":"usage_statusline","config":{"meter_refresh_s":60}}"#;
    assert_eq!(post(&services, API_HOOKS_CONFIG_PATH, update).status, 200);
    assert_eq!(fs::read_to_string(before).unwrap(), original);
    let doc: Value = serde_json::from_slice(&fs::read(config).unwrap()).unwrap();
    assert_eq!(doc["unrelated"], json!({"x":1}));
    assert_eq!(doc["meter_refresh_s"], 60);
    let compact = fw_hooks::inject::InjectConfig::load(dir, false);
    assert!(compact.compact && !compact.dedup);
    for key in ["usage_statusline", "dispatch_gate", "slot_refill"] {
        assert_eq!(doc[key]["enabled"], true);
    }
    assert!(doc.get("modules").is_none());
    let doc: Value = serde_json::from_slice(&fs::read(hooks).unwrap()).unwrap();
    assert_eq!(doc["enabled"], false);
    assert_eq!(doc["modules"]["other"]["preserved"], true);
    assert_eq!(doc["modules"]["rag_inject"]["max_bytes"], 512);
    for mode in hook_registry::HOOK_MODES {
        assert_eq!(
            doc["modules"][mode.name]["enabled"] == true,
            mode.config != ConfigSource::SkillState,
            "{}",
            mode.name
        );
    }
}

#[test]
fn invalid_edits_and_unreadable_state_leave_files_untouched() {
    let root = TempDir::new("hooks-invalid");
    let dir = root.path();
    let services = LiveServices::new().with_fw_dir(dir);
    for body in [
        r#"{"hook":"../guard_paths","config":{}}"#,
        r#"{"hook":"unknown","config":{}}"#,
        r#"["usage_hook", {}]"#,
        r#"{"hook":"usage_hook","config":[]}"#,
        r#"{"hook":"usage_hook","config":null}"#,
        r#"{"hook":"usage_hook","config":{"enabled":"yes"}}"#,
        r#"{"hook":"usage_hook","config":{},"extra":true}"#,
        r#"{"hook":"usage_hook","config":{"x":1,"x":2}}"#,
        r#"{"hook":"usage_statusline","config":{"meter_refresh_s":-1}}"#,
    ] {
        assert_eq!(
            post(&services, API_HOOKS_CONFIG_PATH, body).status,
            400,
            "{body}"
        );
    }
    assert_eq!(fs::read_dir(dir).unwrap().count(), 0);
    for bad_module in [
        r#"{"hook":"guard_paths","config":{"enabled":true,"rules":"wrong"}}"#,
        r#"{"hook":"child_checkpoint","config":{"threshold_tokens":9999}}"#,
        r#"{"hook":"child_checkpoint","config":{"threshold_tokens":"100000"}}"#,
    ] {
        let response = post(&services, API_HOOKS_CONFIG_PATH, bad_module);
        assert_eq!(response.status, 400, "{bad_module}");
    }
    assert!(!dir.join("hooks-config.json").exists());
    // `null` means the default threshold to the hook, the daemon and this check alike.
    let reset = r#"{"hook":"child_checkpoint","config":{"threshold_tokens":null}}"#;
    assert_eq!(post(&services, API_HOOKS_CONFIG_PATH, reset).status, 200);
    fs::remove_file(dir.join("hooks-config.json")).unwrap();
    let edit = r#"{"hook":"rag_inject","config":{"enabled":true}}"#;
    let file = dir.join("hooks-config.json");
    for invalid in [
        "{",
        "[]",
        r#"{"modules":null}"#,
        r#"{"modules":{"rag_inject":false}}"#,
        r#"{"k":1,"k":2}"#,
    ] {
        fs::write(&file, invalid).unwrap();
        assert_eq!(post(&services, API_HOOKS_CONFIG_PATH, edit).status, 503);
        assert_eq!(fs::read_to_string(&file).unwrap(), invalid);
    }
    let prefix = r#"{"pad":""#;
    let suffix = r#""}"#;
    let oversized = format!(
        "{prefix}{}{suffix}",
        "x".repeat(MAX_HOOKS_CONFIG_FILE_BYTES - prefix.len() - suffix.len())
    );
    fs::write(&file, &oversized).unwrap();
    assert_eq!(post(&services, API_HOOKS_CONFIG_PATH, edit).status, 413);
    assert_eq!(fs::read_to_string(&file).unwrap(), oversized);
    let skill = dir.join("config.json");
    fs::write(&skill, b"{}").unwrap();
    let _lock = lock_for_edit(&skill).unwrap();
    assert_eq!(
        post(
            &services,
            API_HOOKS_CONFIG_PATH,
            r#"{"hook":"usage_hook","config":{}}"#
        )
        .status,
        503
    );
    assert_eq!(fs::read(&skill).unwrap(), b"{}");
}

#[test]
fn custom_create_validate_and_list_from_fresh_store() {
    let root = TempDir::new("hooks-custom");
    let services = LiveServices::new().with_daemon_dir(root.path());
    let path = API_HOOKS_CUSTOM_PATH;
    let list = || request(&services, "GET", path, "", Some(TEST_TOKEN), true);
    let decode = |r: Response| serde_json::from_slice::<Value>(&r.body).unwrap();
    assert_eq!(decode(list())["hooks"], json!([]));
    for bad in [
        CUSTOM.replace("PreToolUse", "unknown"),
        CUSTOM.replace("My guard", " "),
        r#"["Hook","Stop","","script",true]"#.to_owned(),
        CUSTOM.replace("check.sh", ""),
        CUSTOM.replace("check.sh", r"bad\u0000command"),
        CUSTOM.replace("true", "42"),
        CUSTOM.replace("true", r#"true,"id":"forged""#),
    ] {
        assert_eq!(post(&services, path, &bad).status, 400);
    }
    let first = post(&services, path, CUSTOM);
    assert_eq!(first.status, 201, "{first:?}");
    let hook = decode(first)["hook"].clone();
    assert!(hook["id"].as_str().is_some_and(|id| !id.is_empty()));
    assert_eq!(hook["command"], "check.sh");
    assert_eq!(hook["enabled"], true);
    let file = root.path().join("custom-hooks.json");
    let before = root.path().join("original-custom.json");
    fs::hard_link(&file, &before).unwrap();
    let original = fs::read(&file).unwrap();
    assert_eq!(
        post(&services, path, &CUSTOM.replace("My guard", "Second")).status,
        201
    );
    assert_eq!(fs::read(before).unwrap(), original);
    let doc = decode(list());
    let items = doc["hooks"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert!(items.contains(&hook));
    assert!(
        items
            .iter()
            .any(|h| h["name"] == "Second" && h["id"] != hook["id"])
    );
    fs::write(&file, b"[]").unwrap();
    assert_eq!(list().status, 503);
    assert_eq!(post(&services, path, CUSTOM).status, 503);
    assert_eq!(fs::read(file).unwrap(), b"[]");
}

#[test]
fn hooks_write_scan_waivers_round_trip_and_a_corrupt_store_is_kept() {
    let root = TempDir::new("hooks-write-scan");
    let services = LiveServices::new().with_daemon_dir(root.path());
    let path = API_HOOKS_WRITE_SCAN_PATH;
    let put = |body: &Value| {
        let body = body.to_string();
        request(&services, "PUT", path, &body, Some(TEST_TOKEN), true)
    };
    let list = || request(&services, "GET", path, "", Some(TEST_TOKEN), true);
    let decode = |r: Response| serde_json::from_slice::<Value>(&r.body).unwrap();
    let empty = decode(list());
    assert_eq!((&empty["waivers"], &empty["max_waivers"]), (&json!([]), &json!(256)));
    let rules = empty["rules"].as_array().unwrap();
    assert_eq!(rules.len(), fw_hooks::write_security_scan::RULE_COUNT + 1);
    assert!(rules.iter().any(|rule| rule["id"] == "unsafe_install_command"));
    let file = if cfg!(windows) { "C:/work/a.py" } else { "/work/a.py" };
    let file = fw_hooks::write_security_scan::normalized_path(file, None).unwrap();
    let waiver = |line: usize| {
        json!({"rule_id":"eval_injection","path":file,"line":line,
            "line_sha256":"a".repeat(64),"reason":"Constant input"})
    };
    let saved = put(&json!({"waivers":[waiver(1)]}));
    assert_eq!(saved.status, 200, "{saved:?}");
    assert_eq!(decode(list())["waivers"], json!([waiver(1)]));
    let many: Vec<_> = (1..=257).map(waiver).collect();
    for (body, status) in [
        (json!({"waivers":[["eval_injection"]]}), 400),
        (json!({"waivers":[waiver(1), waiver(1)]}), 400),
        (json!({"waivers":[waiver(0)]}), 400),
        (json!({"waivers":[],"extra":1}), 400),
        (json!([]), 400),
        (json!({"waivers":many}), 409),
    ] {
        assert_eq!(put(&body).status, status, "{status}");
    }
    assert_eq!(decode(list())["waivers"], json!([waiver(1)]));
    assert_eq!(post(&services, path, "{}").status, 405);
    let store = root.path().join("write_scan.json");
    fs::write(&store, b"[]").unwrap();
    assert_eq!(list().status, 503);
    assert_eq!(put(&json!({"waivers":[]})).status, 503);
    assert_eq!(fs::read(store).unwrap(), b"[]");
}

#[test]
fn hooks_toggle_antigravity_file_ignores_wrappers_and_incomplete_commands() {
    let home = scratch("agy-host");
    let path = home.join(".gemini/config/hooks.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let cmd = "fw-hook-shim --skill-dir /s --module handoff_snapshot";
    let mut doc = json!({
        "hooks":{"Stop":[{"hooks":[{"command":cmd}]}]},
        "custom":{"Stop":[{"command":"fw-hook-shim --module handoff_snapshot"}]},
        "disabled":{"enabled":false,"Stop":[{"commandWindows":cmd}]}
    });
    fs::write(&path, doc.to_string()).unwrap();
    assert_eq!(read_host_registrations(std::slice::from_ref(&path)), Some(BTreeMap::new()));
    doc["custom"]["Stop"][0] = json!({"commandWindows":cmd});
    fs::write(&path, doc.to_string()).unwrap();
    let found = read_host_registrations(std::slice::from_ref(&path)).unwrap();
    assert_eq!(found.contains_key("handoff_snapshot"), cfg!(windows));
    doc["custom"]["Stop"][0] = json!({"command":cmd});
    fs::write(&path, doc.to_string()).unwrap();
    assert!(read_host_registrations(&[path]).unwrap()["handoff_snapshot"].contains("Stop"));
    let _ = fs::remove_dir_all(home);
}

#[test]
fn polymath_research_switch_saves_and_overrides_only_its_module() {
    let fw = scratch("polymath");
    let daemon = fw.join("daemon");
    fs::create_dir_all(&daemon).unwrap();
    let config = |root: bool, module: bool| {
        let doc = json!({"enabled":root,"modules":{"polymath_research":{"enabled":module}}});
        fs::write(fw.join(hook_registry::CANONICAL_CONFIG_FILE), doc.to_string()).unwrap();
    };
    let enabled = || {
        let report = read_hooks_status_with(Some(&daemon), Some(&fw), &HookSignals::default());
        entry(&report, "polymath_research").enabled
    };
    config(true, false);
    assert_eq!(enabled(), Some(false));
    for (on, root, shown) in [(true, true, true), (true, false, false), (false, true, false)] {
        config(root, true);
        let body = json!({"hook":"polymath_research","enabled":on}).to_string();
        let reply = respond_hooks_toggle(None, body.as_bytes(), Some(&daemon), None, Utc::now());
        assert_eq!(reply.status, 200, "{}", String::from_utf8_lossy(&reply.body));
        assert_eq!(enabled(), Some(shown), "{on} {root}");
        // The hook reads the same files and agrees.
        let hook = fw_hooks::polymath_research::load_config(None, Some(&fw));
        assert_eq!(hook.enabled, shown, "{on} {root}");
    }
}
