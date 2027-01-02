use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};

use chrono::Utc;
use serde_json::{Map, Value, json};

use super::types::{
    CapabilityVerdict, Check, CheckState, DoctorInputs, Facts, McpRegistration,
};
use crate::json_strict;
use crate::path_safety::{self, ReadErrorKind};
use crate::ready;
use crate::redact;
use crate::status::{self, MAX_SOURCE_BYTES};

const INSTALL_RECORD_MAX_BYTES: usize = 64 * 1024;
const NANOS_PER_SECOND: f64 = 1_000_000_000.0;

enum StatusLoad {
    Loaded(Map<String, Value>),
    Missing,
    Unreadable(ReadErrorKind),
    InvalidJson,
}

fn load_status(root: &Path) -> StatusLoad {
    let path = root.join("daemon").join("status.json");
    let bytes = match path_safety::read_bytes_safe(&path, Some(root), MAX_SOURCE_BYTES) {
        Ok(b) => b,
        Err(ReadErrorKind::Missing) => return StatusLoad::Missing,
        Err(kind) => return StatusLoad::Unreadable(kind),
    };
    match json_strict::parse_object_strict(&bytes) {
        Ok(map) => StatusLoad::Loaded(map),
        Err(_) => StatusLoad::InvalidJson,
    }
}

pub(super) fn check_daemon(root: Option<&Path>, inputs: &DoctorInputs, facts: &mut Facts) -> Check {
    let status_load = root.map(load_status);
    let status = match &status_load {
        Some(StatusLoad::Loaded(map)) => Some(map),
        _ => None,
    };
    let ready_doc = ready::evaluate_ready(status, inputs.now, inputs.max_snapshot_age_s);
    let now_utc = inputs.now.with_timezone(&Utc);
    let heartbeat = status::watcher_state(status, now_utc);
    // Unknown stays null: never report a missing or unparseable age as 0.
    let heartbeat_age = status
        .and_then(|st| st.get("updated_at"))
        .and_then(Value::as_str)
        .and_then(status::parse_flexible_iso)
        .map(|dt| {
            let diff = now_utc.signed_duration_since(dt);
            diff.num_seconds() as f64 + f64::from(diff.subsec_nanos()) / NANOS_PER_SECOND
        })
        .filter(|age| age.is_finite());
    let ready_ok = ready_doc["ready"].as_bool() == Some(true);
    let reason = ready_doc["ready_reason"]
        .as_str()
        .unwrap_or(ready::REASON_STATUS_UNREADABLE)
        .to_owned();
    facts.snapshot_ready = ready_ok;
    facts.saved_status = Some(match &status_load {
        None => CapabilityVerdict::blocked(facts.skill_dir_error.unwrap_or("skill_dir_missing")),
        Some(StatusLoad::Missing) => CapabilityVerdict::blocked("status_missing"),
        Some(StatusLoad::Unreadable(kind)) => {
            CapabilityVerdict::blocked(format!("status_unreadable:{}", kind.as_code()))
        }
        Some(StatusLoad::InvalidJson) => CapabilityVerdict::blocked("status_invalid_json"),
        Some(StatusLoad::Loaded(_)) if ready_ok => CapabilityVerdict::ready(ready::REASON_OK),
        Some(StatusLoad::Loaded(_)) => CapabilityVerdict::blocked(reason.clone()),
    });
    let snapshot_at = match &ready_doc["snapshot_at"] {
        Value::String(s) => Value::String(redact::scrub(s, None)),
        _ => Value::Null,
    };
    let details = json!({
        "snapshot_at": snapshot_at,
        "snapshot_age_s": ready_doc["snapshot_age_s"].clone(),
        "max_snapshot_age_s": inputs.max_snapshot_age_s,
        "heartbeat": heartbeat,
        "heartbeat_age_s": heartbeat_age,
    });
    let check = if status.is_some_and(|s| {
        s.get("gemini_meter")
            .is_some_and(|g| g["reason"] == "cli_unavailable")
    }) {
        let state = if ready_ok {
            CheckState::Warn
        } else {
            CheckState::Blocked
        };
        Check::new("daemon", state, "cli_unavailable").fix(
            "Install agy and add its directory to the daemon PATH, or set AGY_BIN to the absolute path of agy.exe on Windows. Restart fw-daemon and run doctor again.",
        )
    } else if ready_ok {
        Check::new("daemon", CheckState::Ok, reason)
    } else {
        Check::new("daemon", CheckState::Blocked, reason).fix(
            "Start the Fleet Watch daemon (fw-daemon) and wait for it to save a fresh snapshot, then run doctor again.",
        )
    };
    check.details(details)
}

fn exe_name(base: &str) -> String {
    format!("{base}{}", std::env::consts::EXE_SUFFIX)
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

fn default_bin_dirs(root: Option<&Path>) -> Vec<(PathBuf, &'static str)> {
    let mut dirs = Vec::new();
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
    {
        dirs.push((dir, "beside_cli"));
    }
    if let Some(root) = root {
        dirs.push((root.join("bin"), "skill_bin"));
    }
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            if dir.is_absolute() {
                dirs.push((dir, "path"));
            }
        }
    }
    dirs
}

enum InstallRecordLoad {
    Loaded(Map<String, Value>),
    Missing,
    Unreadable,
    InvalidJson,
}

/// Install record (`<skill-dir>/daemon/install.json`) written by install.py.
fn load_install_record(root: Option<&Path>) -> InstallRecordLoad {
    let Some(root) = root else {
        return InstallRecordLoad::Missing;
    };
    let path = root.join("daemon").join("install.json");
    let bytes = match path_safety::read_bytes_safe(&path, Some(root), INSTALL_RECORD_MAX_BYTES) {
        Ok(b) => b,
        Err(ReadErrorKind::Missing) => return InstallRecordLoad::Missing,
        Err(_) => return InstallRecordLoad::Unreadable,
    };
    match json_strict::parse_object_strict(&bytes) {
        Ok(map) => InstallRecordLoad::Loaded(map),
        Err(_) => InstallRecordLoad::InvalidJson,
    }
}

fn find_binary(
    names: &[&str],
    recorded: Option<&str>,
    dirs: &[(PathBuf, &'static str)],
) -> Option<&'static str> {
    if let Some(rec) = recorded {
        let p = Path::new(rec);
        if p.is_absolute() && is_executable_file(p) {
            return Some("install_record");
        }
    }
    for (dir, source) in dirs {
        for name in names {
            if is_executable_file(&dir.join(exe_name(name))) {
                return Some(source);
            }
        }
    }
    None
}

pub(super) fn check_binaries(
    root: Option<&Path>,
    inputs: &DoctorInputs,
    facts: &mut Facts,
) -> Vec<Check> {
    let dirs: Vec<(PathBuf, &'static str)> = if inputs.bin_dirs.is_empty() {
        default_bin_dirs(root)
    } else {
        inputs
            .bin_dirs
            .iter()
            .map(|d| (d.clone(), "bin_dir"))
            .collect()
    };
    let record_load = load_install_record(root);
    let record = match &record_load {
        InstallRecordLoad::Loaded(r) => Some(r),
        _ => None,
    };
    let rec_str = |key: &str| record.and_then(|r| r.get(key)).and_then(Value::as_str);
    facts.hooks_engine_rust = rec_str("hooks_engine") == Some("rust");
    facts.mcp_engine_rust = rec_str("mcp_engine") == Some("rust");
    facts.mcp_registration = match &record_load {
        InstallRecordLoad::Missing => McpRegistration::Unknown("install_record_missing"),
        InstallRecordLoad::Unreadable => McpRegistration::Unknown("install_record_unreadable"),
        InstallRecordLoad::InvalidJson => McpRegistration::Unknown("install_record_invalid_json"),
        InstallRecordLoad::Loaded(r) => match r.get("mcp_engine") {
            Some(Value::String(s)) if s == "rust" => McpRegistration::Rust,
            Some(Value::String(s)) if matches!(s.as_str(), "python" | "none" | "disabled") => {
                McpRegistration::NonRust
            }
            None | Some(Value::Null) => McpRegistration::Unknown("mcp_registration_missing"),
            Some(_) => McpRegistration::Unknown("mcp_registration_unknown"),
        },
    };

    let specs: [(&'static str, &[&str], Option<&str>, bool); 3] = [
        ("fw-daemon", &["fw-daemon"], None, true),
        (
            "fw-hooks",
            &["fw-hooks", "fw-hook-shim"],
            rec_str("rust_hook_bin"),
            facts.hooks_engine_rust,
        ),
        (
            "fw-mcp",
            &["fw-mcp"],
            rec_str("rust_mcp_bin"),
            facts.mcp_engine_rust,
        ),
    ];
    let mut checks = Vec::new();
    for (label, names, recorded, required) in specs {
        let found = find_binary(names, recorded, &dirs);
        facts.binaries.push((label, found.is_some()));
        let details = json!({
            "binary": label,
            "found": found.is_some(),
            "source": found,
            "required": required,
        });
        let check = match (found, required) {
            (Some(_), _) => Check::new("binary", CheckState::Ok, format!("{label}_found")),
            (None, true) => Check::new("binary", CheckState::Blocked, format!("{label}_missing")).fix(
                "Install the native Fleet Watch binaries beside the fleet-watch CLI, in the skill bin folder, or on PATH.",
            ),
            (None, false) => {
                Check::new("binary", CheckState::Warn, format!("{label}_missing_optional"))
                    .fix("Optional: install this native binary to enable the matching integration.")
            }
        };
        checks.push(check.details(details));
    }
    checks
}

pub(super) fn check_state_dir(root: Option<&Path>) -> Check {
    let Some(root) = root else {
        return Check::new("state_dir", CheckState::Blocked, "skill_dir_missing");
    };
    let daemon = root.join("daemon");
    match path_safety::is_reparse_or_symlink(&daemon) {
        Ok(true) => {
            return Check::new("state_dir", CheckState::Blocked, "state_dir_redirected")
                .fix("The daemon state folder is a link. Replace it with a real folder.");
        }
        Ok(false) => {}
        Err(ReadErrorKind::Missing) => {
            return Check::new("state_dir", CheckState::Blocked, "state_dir_missing").fix(
                "The daemon state folder does not exist yet. Run the installer or start fw-daemon once.",
            );
        }
        Err(_) => return Check::new("state_dir", CheckState::Blocked, "state_dir_unreadable"),
    }
    if !daemon.is_dir() {
        return Check::new("state_dir", CheckState::Blocked, "state_dir_not_directory");
    }
    let nanos = Utc::now().timestamp_nanos_opt().unwrap_or_default();
    let probe = daemon.join(format!(".fw-doctor-probe-{}-{nanos}.tmp", std::process::id()));
    match fw_core::daemon_fs::regular(&probe, OpenOptions::new().write(true).create_new(true)) {
        Ok((file, _)) => {
            drop(file);
            let _ = fs::remove_file(&probe);
            Check::new("state_dir", CheckState::Ok, "state_dir_writable")
        }
        Err(_) => Check::new("state_dir", CheckState::Blocked, "state_dir_not_writable").fix(
            "Fleet Watch cannot write its state and lock files. Give your user write access to the daemon folder.",
        ),
    }
}
