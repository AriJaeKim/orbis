//! `GET /v1/doctor`: read-only readiness of this computer for the onboarding
//! "Check this computer" card. A value that cannot be measured is `unknown` or `null`,
//! never zero.

use super::*;
use crate::host::{DiskSnapshot, MemoryPressure, MemorySnapshot};
use std::{
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::Duration,
};
use fw_contract::pairing::{
    DoctorAuditChain, DoctorCli, DoctorDaemon, DoctorResource, DoctorResponse,
};

/// Independent timeout applied to each disk and PATH probe on `/v1/doctor`.
const DOCTOR_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
/// Upper bound on detached doctor probe threads so hung mounts never exhaust threads:
/// 5 probes per request (disk, 3 CLIs, audit chain) for 2 overlapping requests.
const MAX_IN_FLIGHT_PROBES: usize = 10;
static IN_FLIGHT_PROBES: AtomicUsize = AtomicUsize::new(0);

struct ProbeSlot;
impl ProbeSlot {
    fn acquire() -> Option<Self> {
        let mut current = IN_FLIGHT_PROBES.load(Ordering::Acquire);
        loop {
            if current >= MAX_IN_FLIGHT_PROBES {
                return None;
            }
            match IN_FLIGHT_PROBES.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(Self),
                Err(next) => current = next,
            }
        }
    }
}
impl Drop for ProbeSlot {
    fn drop(&mut self) {
        IN_FLIGHT_PROBES.fetch_sub(1, Ordering::AcqRel);
    }
}

struct PendingProbe<T> {
    rx: Option<mpsc::Receiver<Option<T>>>,
}

impl<T: Send + 'static> PendingProbe<T> {
    fn spawn(probe: impl FnOnce() -> Option<T> + Send + 'static) -> Self {
        let Some(slot) = ProbeSlot::acquire() else {
            return Self { rx: None };
        };
        let (tx, rx) = mpsc::sync_channel(1);
        let spawned = std::thread::Builder::new()
            .name("fw-doctor-probe".into())
            .spawn(move || {
                let _slot = slot;
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(probe))
                    .ok()
                    .flatten();
                let _ = tx.send(result);
            });
        Self {
            rx: spawned.ok().map(|_| rx),
        }
    }

    fn wait_until(self, deadline: std::time::Instant) -> Option<T> {
        let rx = self.rx?;
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        rx.recv_timeout(remaining).ok().flatten()
    }
}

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

fn unknown_audit_chain() -> DoctorAuditChain {
    DoctorAuditChain { estop: UNKNOWN.into(), operator: UNKNOWN.into() }
}

type AuditProbe = Box<dyn FnOnce() -> Option<DoctorAuditChain> + Send>;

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
#[cfg(test)]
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
        audit_chain: unknown_audit_chain(),
    }
}

fn on_path(binaries: &[&str]) -> Option<bool> {
    std::env::var_os("PATH")?;
    let agy = binaries.contains(&"agy") && crate::gemini::cli_path().is_some();
    Some(agy || binaries.iter().any(|bin| crate::live_routes::find_on_path(bin)))
}

pub(super) fn build_with_timeouts(
    snapshot: &'static str,
    environment: RuntimeEnvironment,
    memory: Option<MemorySnapshot>,
    disk_probe: Option<Box<dyn FnOnce() -> Option<DiskSnapshot> + Send>>,
    audit_probe: Option<AuditProbe>,
    cli_probe: impl Fn(&'static [&'static str]) -> Box<dyn FnOnce() -> Option<bool> + Send>,
    timeout: Duration,
) -> DoctorResponse {
    // Launch every probe independently before waiting so one hung mount or
    // PATH entry cannot consume the other probes' budgets or stall the response.
    let deadline = std::time::Instant::now() + timeout;
    let disk = disk_probe.map(PendingProbe::spawn);
    let audit = audit_probe.map(PendingProbe::spawn);
    let cli_probes: Vec<_> = PROVIDER_CLIS
        .iter()
        .map(|(id, label, binaries)| (*id, *label, PendingProbe::spawn(cli_probe(binaries))))
        .collect();
    let disk = disk.and_then(|probe| probe.wait_until(deadline));
    let audit_chain = audit
        .and_then(|probe| probe.wait_until(deadline))
        .unwrap_or_else(unknown_audit_chain);
    let provider_clis = cli_probes
        .into_iter()
        .map(|(id, label, probe)| DoctorCli {
            id: id.into(),
            label: label.into(),
            status: match probe.wait_until(deadline) {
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
        audit_chain,
    }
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
    let disk_probe = state_dir.map(|dir| {
        let dir = dir.to_path_buf();
        Box::new(move || crate::host::sample_disk(&dir))
            as Box<dyn FnOnce() -> Option<DiskSnapshot> + Send>
    });
    let audit_probe = state_dir.map(|dir| {
        let dir = dir.to_path_buf();
        Box::new(move || {
            Some(DoctorAuditChain {
                estop: crate::estop::audit::chain_status(&dir).into(),
                operator: crate::operator_outcomes::chain_status(&dir).into(),
            })
        }) as AuditProbe
    });
    let response = build_with_timeouts(
        snapshot,
        environment,
        memory,
        disk_probe,
        audit_probe,
        |binaries| Box::new(move || on_path(binaries)),
        DOCTOR_PROBE_TIMEOUT,
    );
    json_response(200, &json!(response))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doctor_audit_is_lazy_and_reports_only_chain_status() {
        let tmp = crate::storage::tests::TempDir::new("doctor-audit");
        let dir = tmp.path();
        let report = || {
            let response = respond(
                &Snapshot { status: &json!({}).into(), providers: &json!({}) },
                RuntimeEnvironment::Production, None, Some(dir), Utc::now(),
            );
            assert_eq!(response.status, 200);
            serde_json::from_slice::<Value>(&response.body).unwrap()["audit_chain"].clone()
        };
        assert_eq!(report(), json!({"estop":"absent", "operator":"absent"}));
        assert_eq!(std::fs::read_dir(dir).unwrap().count(), 0);
        let secret = "example-private-value";
        let reason = format!("Authorization: Bearer {secret}");
        crate::estop::audit::mutate(dir, true, Some(reason), Utc::now()).unwrap();
        let path = dir.join(crate::estop::audit::AUDIT_FILE);
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains(secret));
        assert_eq!(report()["estop"], "verified");
        std::fs::write(&path, raw.replace("engage", "clear")).unwrap();
        std::fs::write(dir.join(crate::operator_outcomes::OUTCOMES_FILE), secret).unwrap();
        assert_eq!(report(), json!({"estop":"invalid", "operator":"invalid"}));
        assert!(crate::estop::audit::mutate(dir, false, None, Utc::now()).is_err());
        assert!(crate::estop::active(dir));
    }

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
        assert_eq!(value["audit_chain"], json!({"estop": "unknown", "operator": "unknown"}));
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

    #[test]
    fn slow_disk_or_cli_probe_times_out_independently_without_stalling_other_probes() {
        let disk_snap = DiskSnapshot {
            total_bytes: 100 << 30,
            free_bytes: 20 << 30,
            used_bytes: 80 << 30,
            used_pct: 80.0,
        };
        let (release_tx, release_rx) = mpsc::sync_channel::<()>(0);
        let release_rx = std::sync::Arc::new(std::sync::Mutex::new(release_rx));
        let disk_rx = std::sync::Arc::clone(&release_rx);
        let start = std::time::Instant::now();
        let response = build_with_timeouts(
            "ready",
            RuntimeEnvironment::Production,
            None,
            Some(Box::new(move || {
                let _ = disk_rx.lock().unwrap().recv_timeout(Duration::from_secs(2));
                Some(disk_snap)
            })),
            Some(Box::new(|| {
                Some(DoctorAuditChain { estop: "verified".into(), operator: "absent".into() })
            })),
            |binaries| Box::new(move || Some(binaries.contains(&"codex"))),
            Duration::from_millis(60),
        );
        assert!(start.elapsed() < Duration::from_millis(500));
        assert_eq!(response.disk.status, "unknown");
        assert!(response.disk.total_bytes.is_none());
        assert_eq!(
            (response.audit_chain.estop.as_str(), response.audit_chain.operator.as_str()),
            ("verified", "absent")
        );
        let status = |resp: &DoctorResponse, id: &str| {
            resp.provider_clis.iter().find(|cli| cli.id == id).unwrap().status.clone()
        };
        assert_eq!(status(&response, "codex"), "found");
        assert_eq!(status(&response, "claude"), "missing");
        let _ = release_tx.send(());

        let (cli_release_tx, cli_release_rx) = mpsc::sync_channel::<()>(0);
        let cli_rx = std::sync::Arc::new(std::sync::Mutex::new(cli_release_rx));
        let start = std::time::Instant::now();
        let response = build_with_timeouts(
            "ready",
            RuntimeEnvironment::Production,
            None,
            Some(Box::new(move || Some(disk_snap))),
            Some(Box::new(|| {
                std::thread::sleep(Duration::from_millis(300));
                Some(DoctorAuditChain { estop: "verified".into(), operator: "verified".into() })
            })),
            |binaries| {
                let rx = std::sync::Arc::clone(&cli_rx);
                Box::new(move || {
                    if binaries.contains(&"claude") {
                        let _ = rx.lock().unwrap().recv_timeout(Duration::from_secs(2));
                        Some(true)
                    } else {
                        Some(binaries.contains(&"codex"))
                    }
                })
            },
            Duration::from_millis(60),
        );
        assert!(start.elapsed() < Duration::from_millis(500));
        assert_eq!(response.disk.status, "ok");
        assert_eq!(response.audit_chain.estop, "unknown");
        assert_eq!(response.audit_chain.operator, "unknown");
        assert_eq!(status(&response, "claude"), "unknown");
        assert_eq!(status(&response, "codex"), "found");
        assert_eq!(status(&response, "gemini"), "missing");
        let _ = cli_release_tx.send(());
    }
}
