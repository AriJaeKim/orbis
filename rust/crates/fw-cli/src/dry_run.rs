//! Non-destructive dry-run onboarding preview (`fleet-watch doctor --dry-run`).
//!
//! Prints a plain-English preview of key paths, HTTP settings, and
//! optional hooks without modifying anything on disk.

use serde_json::{json, Value};

use crate::doctor::{DoctorInputs, DoctorOutcome, DOCTOR_SCHEMA_VERSION, OPTIONAL};
use crate::{redact, EXIT_OK};

pub const DRY_RUN_SCHEMA: &str = "fleet-watch.dry-run/1";
pub const DEFAULT_LOOPBACK_HOST: &str = "127.0.0.1";
pub const DEFAULT_LOOPBACK_PORT: u16 = 0;

fn http_preview(inputs: &DoctorInputs) -> Value {
    let default = inputs.skill_dir.join("config.json");
    let path = inputs.config_path.as_deref().unwrap_or(&default);
    let root = inputs
        .config_path
        .is_none()
        .then_some(inputs.skill_dir.as_path());
    let section =
        match crate::path_safety::read_bytes_safe(path, root, crate::doctor::CONFIG_MAX_BYTES) {
            Ok(bytes) => crate::json_strict::parse_object_strict(&bytes)
                .ok()
                .map(|mut cfg| cfg.remove("daemon_http").unwrap_or_default()),
            Err(crate::path_safety::ReadErrorKind::Missing) if root.is_some() => Some(Value::Null),
            Err(_) => None,
        };
    let enabled = section.as_ref().map(|cfg| cfg["enabled"] == true);
    let port = section.as_ref().and_then(|cfg| match &cfg["port"] {
        Value::Null => Some(DEFAULT_LOOPBACK_PORT),
        v => u16::try_from(v.as_u64()?).ok(),
    });
    let purpose = match (enabled, port) {
        (Some(false), _) => "HTTP API disabled by default. When enabled, port 0 selects an ephemeral port written to local-api.json.",
        (Some(true), Some(0)) => "HTTP API enabled. The ephemeral port is written to local-api.json.",
        (Some(true), Some(_)) => "HTTP API enabled on daemon_http.port, published in local-api.json.",
        _ => "HTTP settings unknown. Check the config path and daemon_http.port.",
    };
    json!({
        "enabled": enabled,
        "bind": port.map(|p| format!("{DEFAULT_LOOPBACK_HOST}:{p}")),
        "scope": "loopback_only",
        "purpose": purpose,
    })
}

fn display_label(path: &std::path::Path) -> String {
    let raw = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("orbis-data");
    redact::scrub(raw, None)
}

/// Produce a strictly read-only onboarding preview with zero host mutations.
pub fn run_dry_run(inputs: &DoctorInputs) -> DoctorOutcome {
    let selected: Vec<String> = inputs.selected.clone().unwrap_or_default();
    let root_label = display_label(&inputs.skill_dir);
    let config_exists = inputs
        .config_path
        .as_deref()
        .unwrap_or(&inputs.skill_dir.join("config.json"))
        .is_file();
    let daemon_dir_exists = inputs.skill_dir.join("daemon").is_dir();

    let directories = vec![
        json!({
            "path": format!("<skill-dir> ({root_label})"),
            "access": if inputs.skill_dir.is_dir() { "read" } else { "create_if_missing" },
            "purpose": "Root local data directory for config and daemon state",
        }),
        json!({
            "path": "<skill-dir>/daemon",
            "access": if daemon_dir_exists { "read_write" } else { "create_if_missing" },
            "purpose": "Loopback API descriptor, status snapshot, and lock file",
        }),
    ];

    let mut files = vec![
        json!({
            "path": inputs.config_path.as_ref().map_or_else(
                || "<skill-dir>/config.json".to_owned(),
                |path| redact::scrub(&path.to_string_lossy(), None),
            ),
            "access": if config_exists { "read" } else { "optional_create" },
            "purpose": "User settings and provider env-var names (never raw secrets)",
        }),
        json!({
            "path": "<skill-dir>/daemon/status.json",
            "access": "write_by_daemon",
            "purpose": "Latest local usage snapshot (skipped in --demo mode)",
        }),
        json!({
            "path": "<skill-dir>/daemon/local-api.json",
            "access": "write_by_daemon",
            "purpose": "Loopback port and per-session bearer token (owner-only permissions)",
        }),
        json!({
            "path": "<skill-dir>/daemon/daemon.lock",
            "access": "write_by_daemon",
            "purpose": "Single-instance process lock file",
        }),
    ];

    if selected
        .iter()
        .any(|s| s == "advisory_hooks" || s == "statusline")
    {
        files.push(json!({
            "path": "<skill-dir>/hooks-config.json",
            "access": "read_write_when_enabled",
            "purpose": "Guard hook rules (only touched when you run hooks install)",
        }));
    }

    let ports = vec![http_preview(inputs)];

    let hooks: Vec<Value> = OPTIONAL
        .iter()
        .map(|name| {
            let active = selected.iter().any(|s| s == name);
            let detail = match *name {
                "watcher" => "Background daemon service registration (opt-in)",
                "statusline" => "Terminal statusline integration (opt-in)",
                "advisory_hooks" => "Agent client guard hooks via fw-hook-shim (opt-in)",
                "collaboration" => "Local collaboration ledger integration (opt-in)",
                "mcp" => "Local MCP tool server registration via fw-mcp (opt-in)",
                _ => "Optional component",
            };
            json!({
                "component": name,
                "selected": active,
                "status": if active { "would_configure" } else { "skipped_unless_selected" },
                "detail": detail,
            })
        })
        .collect();

    let doc = json!({
        "schema": DRY_RUN_SCHEMA,
        "schema_version": DOCTOR_SCHEMA_VERSION,
        "ok": true,
        "dry_run": true,
        "mutates": false,
        "checked_at": inputs.now.to_rfc3339(),
        "selected": selected,
        "directories": directories,
        "files": files,
        "ports": ports,
        "hooks": hooks,
        "summary": "Dry-run only: 0 files created, 0 files modified, 0 hooks installed.",
    });

    let mut lines = vec![
        "Orbis Onboarding Dry-Run Preview (read-only — nothing written to disk)".to_owned(),
        String::new(),
        "Key paths — directories:".to_owned(),
    ];
    for d in &directories {
        lines.push(format!(
            "  - {} [{}]: {}",
            d["path"].as_str().unwrap_or(""),
            d["access"].as_str().unwrap_or(""),
            d["purpose"].as_str().unwrap_or("")
        ));
    }
    lines.push("Files:".to_owned());
    for f in &files {
        lines.push(format!(
            "  - {} [{}]: {}",
            f["path"].as_str().unwrap_or(""),
            f["access"].as_str().unwrap_or(""),
            f["purpose"].as_str().unwrap_or("")
        ));
    }
    lines.push("Network & Ports:".to_owned());
    for p in &ports {
        lines.push(format!(
            "  - {} ({}): {}",
            p["bind"].as_str().unwrap_or("unknown"),
            p["scope"].as_str().unwrap_or(""),
            p["purpose"].as_str().unwrap_or("")
        ));
    }
    lines.push("Hooks & Optional Components:".to_owned());
    for h in &hooks {
        let mark = if h["selected"].as_bool() == Some(true) {
            "WOULD CONFIGURE"
        } else {
            "SKIPPED"
        };
        lines.push(format!(
            "  - [{}] {}: {}",
            mark,
            h["component"].as_str().unwrap_or(""),
            h["detail"].as_str().unwrap_or("")
        ));
    }
    lines.push(String::new());
    lines.push("Dry-run only: 0 files created, 0 files modified, 0 hooks installed.".to_owned());

    DoctorOutcome {
        exit_code: EXIT_OK,
        json_output: doc,
        text_output: lines.join("\n"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status::parse_zoned_iso;
    use crate::tests::TempSkill;

    #[test]
    fn dry_run_creates_zero_files_even_for_missing_dir() {
        let fixture = TempSkill::new("dry-run");
        let missing = fixture.path.join("missing");
        let inputs = DoctorInputs {
            skill_dir: missing.clone(),
            config_path: None,
            bin_dirs: Vec::new(),
            max_snapshot_age_s: 300.0,
            now: parse_zoned_iso("2026-12-15T12:00:00Z").unwrap(),
            selected: Some(vec!["watcher".into(), "advisory_hooks".into()]),
        };
        let out = run_dry_run(&inputs);
        assert_eq!(out.exit_code, EXIT_OK);
        assert!(
            !missing.exists(),
            "dry-run must never create directories or files"
        );
        assert_eq!(out.json_output["dry_run"], true);
        assert_eq!(out.json_output["mutates"], false);
        assert!(out
            .text_output
            .contains("0 files created, 0 files modified, 0 hooks installed"));
        assert!(out.text_output.contains("127.0.0.1:0"));
        assert!(out.text_output.contains("disabled by default"));
        assert_eq!(out.json_output["ports"][0]["enabled"], false);
        assert!(out.text_output.contains("[WOULD CONFIGURE] advisory_hooks"));

        let config = fixture.path.join("alternate.json");
        let mut inputs = inputs;
        inputs.config_path = Some(config.clone());
        for (section, expected) in [
            (json!({"enabled": true}), json!("127.0.0.1:0")),
            (
                json!({"enabled": true, "port": 8765}),
                json!("127.0.0.1:8765"),
            ),
            (json!({"enabled": true, "port": 65536}), Value::Null),
        ] {
            let bytes = json!({"daemon_http": section}).to_string();
            std::fs::write(&config, &bytes).unwrap();
            let out = run_dry_run(&inputs);
            assert_eq!(out.json_output["ports"][0]["bind"], expected);
            assert!(out.text_output.contains("alternate.json"));
            assert!(!out.text_output.contains("<skill-dir>/config.json"));
            assert_eq!(std::fs::read_to_string(&config).unwrap(), bytes);
        }
    }
}
