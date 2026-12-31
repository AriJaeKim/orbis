//! `GET /v1/doctor`: read-only readiness of this computer for the onboarding
//! "Check this computer" card. A value that cannot be measured is `unknown` or `null`,
//! never zero.

use super::*;
use crate::host::{DiskSnapshot, MemoryPressure, MemorySnapshot};
use std::path::Path;
use fw_contract::pairing::{DoctorCli, DoctorDaemon, DoctorResource, DoctorResponse};

/// Provider command-line tools the card reports: id, label, binary names.
const PROVIDER_CLIS: [(&str, &str, &[&str]); 3] = [
    ("claude", "Claude Code", &["claude"]),
    ("codex", "Codex", &["codex"]),
    ("gemini", "Gemini", &["gemini", "agy"]),
];
/// Free space under which the state disk is reported as low.
const LOW_DISK_FREE_BYTES: u64 = 1 << 30;
const UNKNOWN: &str = "unknown";
/// Memory use, in percent, from which the level is `warning` and `critical`.
const MEMORY_WARNING_PERCENT: f64 = 80.0;
const MEMORY_CRITICAL_PERCENT: f64 = 90.0;
/// Free state-disk space under which the level is `warning` and `critical`.
const DISK_WARNING_FREE_BYTES: u64 = 5 << 30;
const DISK_CRITICAL_FREE_BYTES: u64 = 1 << 30;

fn level(critical: bool, warning: bool) -> String {
    if critical { "critical" } else if warning { "warning" } else { "ok" }.into()
}

fn unknown_resource() -> DoctorResource {
    DoctorResource { status: UNKNOWN.into(), total_bytes: None, available_bytes: None, used_percent: None, level: UNKNOWN.into() }
}

fn memory_resource(memory: Option<MemorySnapshot>) -> DoctorResource {
    memory.map_or_else(unknown_resource, |m| DoctorResource {
        status: if m.pressure == MemoryPressure::Normal { "ok" } else { "low" }.into(),
        total_bytes: Some(m.total_bytes),
        available_bytes: Some(m.available_bytes),
        used_percent: Some(m.used_percent),
        level: if m.used_percent.is_finite() {
            level(m.used_percent >= MEMORY_CRITICAL_PERCENT, m.used_percent >= MEMORY_WARNING_PERCENT)
        } else {
            UNKNOWN.into()
        },
    })
}

fn disk_resource(disk: Option<DiskSnapshot>) -> DoctorResource {
    disk.map_or_else(unknown_resource, |d| DoctorResource {
        status: if d.free_bytes < LOW_DISK_FREE_BYTES { "low" } else { "ok" }.into(),
        total_bytes: Some(d.total_bytes),
        available_bytes: Some(d.free_bytes),
        used_percent: Some(d.used_pct),
        level: level(d.free_bytes < DISK_CRITICAL_FREE_BYTES, d.free_bytes < DISK_WARNING_FREE_BYTES),
    })
}

/// `found(binaries)` is `None` when the search path itself cannot be read.
pub(super) fn build(
    snapshot: &'static str,
    environment: RuntimeEnvironment,
    memory: Option<MemorySnapshot>,
    disk: Option<DiskSnapshot>,
    found: impl Fn(&[&str]) -> Option<bool>,
) -> DoctorResponse {
    let provider_clis = PROVIDER_CLIS
        .iter()
        .map(|(id, label, binaries)| DoctorCli {
            id: (*id).into(),
            label: (*label).into(),
            status: match found(binaries) {
                Some(true) => "found",
                Some(false) => "missing",
                None => UNKNOWN,
            }
            .into(),
        })
        .collect();
    DoctorResponse {
        schema_version: SCHEMA_VERSION,
        os: std::env::consts::OS.into(),
        daemon: DoctorDaemon {
            status: "connected".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            environment: environment.as_str().into(),
            snapshot: snapshot.into(),
            started_at_ms: fw_core::storage::own_start_time_s()
                .map(|seconds| seconds.saturating_mul(1000)),
        },
        provider_clis,
        memory: memory_resource(memory),
        disk: disk_resource(disk),
    }
}

fn on_path(binaries: &[&str]) -> Option<bool> {
    std::env::var_os("PATH")?;
    let agy = binaries.contains(&"agy") && crate::gemini::cli_path().is_some();
    Some(agy || binaries.iter().any(|bin| crate::live_routes::find_on_path(bin)))
}

pub(super) fn respond(
    snap: &Snapshot,
    environment: RuntimeEnvironment,
    host_memory: Option<MemorySnapshot>,
    state_dir: Option<&Path>,
    now: DateTime<Utc>,
) -> Response {
    let snapshot = match readiness(snap.status, now, READY_DEFAULT_MAX_AGE_S) {
        (true, ..) => "ready",
        (false, "status_missing_or_unreadable", _) => UNKNOWN,
        _ => "not_ready",
    };
    let memory = host_memory.or_else(crate::host::sample_memory);
    let disk = state_dir.and_then(crate::host::sample_disk);
    json_response(200, &json!(build(snapshot, environment, memory, disk, on_path)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unmeasured_values_are_unknown_never_zero() {
        let value = json!(build(UNKNOWN, RuntimeEnvironment::Production, None, None, |_| None));
        assert_eq!(value["daemon"]["status"], "connected");
        assert_eq!(value["daemon"]["snapshot"], "unknown");
        for part in ["memory", "disk"] {
            assert_eq!(value[part]["status"], "unknown");
            assert_eq!(value[part]["level"], "unknown");
            for field in ["total_bytes", "available_bytes", "used_percent"] {
                assert!(value[part][field].is_null(), "{part}.{field} must be null, not 0");
            }
        }
        let clis = value["provider_clis"].as_array().unwrap();
        assert_eq!(clis.len(), PROVIDER_CLIS.len());
        assert!(clis.iter().all(|cli| cli["status"] == "unknown"));
    }

    #[test]
    fn measured_values_report_ok_low_found_and_missing() {
        let memory = |pressure| MemorySnapshot {
            total_bytes: 16 << 30,
            available_bytes: 4 << 30,
            used_percent: 75.0,
            pressure,
        };
        let disk = |free_bytes| DiskSnapshot {
            total_bytes: 100 << 30,
            free_bytes,
            used_bytes: (100 << 30) - free_bytes,
            used_pct: 50.0,
        };
        let found = |binaries: &[&str]| Some(binaries.contains(&"codex"));
        let ok = build(
            "ready",
            RuntimeEnvironment::Production,
            Some(memory(MemoryPressure::Normal)),
            Some(disk(LOW_DISK_FREE_BYTES)),
            found,
        );
        assert_eq!((ok.memory.status.as_str(), ok.disk.status.as_str()), ("ok", "ok"));
        assert_eq!(ok.memory.available_bytes, Some(4 << 30));
        assert_eq!(ok.disk.available_bytes, Some(LOW_DISK_FREE_BYTES));
        let status = |id: &str| ok.provider_clis.iter().find(|cli| cli.id == id).unwrap().status.clone();
        assert_eq!((status("codex").as_str(), status("claude").as_str()), ("found", "missing"));
        let low = build(
            "not_ready",
            RuntimeEnvironment::Production,
            Some(memory(MemoryPressure::Critical)),
            Some(disk(LOW_DISK_FREE_BYTES - 1)),
            found,
        );
        assert_eq!((low.memory.status.as_str(), low.disk.status.as_str()), ("low", "low"));
        assert_eq!(low.daemon.snapshot, "not_ready");
        assert_eq!((ok.memory.level.as_str(), ok.disk.level.as_str()), ("ok", "warning"));
        assert_eq!((low.memory.level.as_str(), low.disk.level.as_str()), ("ok", "critical"));
    }
}
