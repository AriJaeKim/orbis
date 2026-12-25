//! Read-only probe collector behind `fw-daemon --doctor`.
//!
//! [`fw_core::headless_doctor`] owns the checks, targets and rendering. This module
//! only gathers readings. A probe that cannot be read stays unknown, never zero.
use crate::{
    api::live_status,
    rag_sqlite::{probe_sqlite_stats_native, sqlite_db_and_wal_bytes},
    runtime::{
        paths::{default_runtime_fw_dir, detect_local_rag_index},
        resolve_skill_dir_for_state_dir,
    },
    schedules::{SCHEDULES_FILE_NAME, ScheduleStore},
    storage::regular_exists_no_follow,
    tailscale::{SystemTailscaleProbe, TailscaleProbe, TailscaleProbeError, collect_status},
};
use fw_core::headless_doctor::{
    HeadlessDoctorProbe, HeadlessDoctorReport, RagIndexProbe, ScheduleStoreProbe,
    TailscaleServeProbe,
};
use fw_meters::resource_monitor::ProcessSampler;
use serde_json::{Map, Value, json};
use std::{
    fs::File,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

/// One doctor run: the JSON result and the matching human-readable table.
pub struct DoctorRun {
    /// `ok` is true only when the daemon answered and no check failed.
    pub json: Value,
    pub table: String,
}

/// Probe the daemon that owns `state_dir` without changing any state.
pub fn run(state_dir: &Path) -> DoctorRun {
    let skill_dir = resolve_skill_dir_for_state_dir(state_dir);
    let fw_dir = default_runtime_fw_dir().or_else(|| skill_dir.clone());
    let index = detect_local_rag_index(
        fw_dir.as_deref(),
        state_dir,
        skill_dir.as_deref().unwrap_or(Path::new(".")),
    );
    run_with(state_dir, index.as_deref(), &SystemTailscaleProbe)
}

fn run_with(state_dir: &Path, index: Option<&Path>, tailscale: &dyn TailscaleProbe) -> DoctorRun {
    let live = live_status(state_dir);
    let status = live.as_ref().ok();
    let sample = status
        .and_then(|s| u32::try_from(s["pid"].as_u64()?).ok())
        .and_then(ProcessSampler::attach)
        .and_then(|mut sampler| sampler.sample());
    let report = HeadlessDoctorReport::evaluate(&HeadlessDoctorProbe {
        daemon_rss_bytes: sample.as_ref().map(|s| s.resident_bytes),
        // A CPU sample does not show that the daemon was idle while it was taken.
        idle_cpu_pct: None,
        tailscale_serve: serve_probe(tailscale),
        connected_providers: status.and_then(connected_providers),
        schedule_store: schedule_probe(&state_dir.join(SCHEDULES_FILE_NAME)),
        rag_index: index.map(rag_probe).unwrap_or_default(),
    });
    let daemon = match &live {
        Ok(_) => json!({"running": true}),
        Err(e) => json!({"running": false, "error": e.to_string()}),
    };
    let rendered: Value = serde_json::from_str(&report.render_json()).unwrap_or(Value::Null);
    let running = live.is_ok();
    DoctorRun {
        json: json!({
            "ok": running && !rendered.is_null() && !report.has_failures(),
            "action": "doctor",
            "daemon": daemon,
            "sampled_cpu_pct": sample.map(|s| s.cpu_percent),
            "report": rendered,
        }),
        table: format!(
            "Daemon: {}\n{}",
            if running { "running" } else { "not reachable" },
            report.render_table()
        ),
    }
}

/// Providers whose latest meter read succeeded and is fresh. When none did, failed reads
/// do not prove that nothing is connected, so the answer is unknown.
fn connected_providers(status: &Value) -> Option<Vec<String>> {
    let connected: Vec<String> = status["meters"]
        .as_object()?
        .iter()
        .filter(|(_, meter)| meter["ok"] == true && meter["stale"] == false)
        .map(|(name, _)| name.clone())
        .collect();
    (!connected.is_empty()).then_some(connected)
}

fn schedule_probe(path: &Path) -> ScheduleStoreProbe {
    match regular_exists_no_follow(path) {
        Ok(false) => return ScheduleStoreProbe::Missing,
        // An unreadable file says nothing about the integrity of its contents.
        Ok(true) if File::open(path).is_ok() => {}
        _ => return ScheduleStoreProbe::Unknown,
    }
    match ScheduleStore::open(path) {
        Ok(store) => ScheduleStoreProbe::Intact {
            job_count: store.list().ok().map(|jobs| jobs.len()),
        },
        Err(e) => ScheduleStoreProbe::Corrupt {
            reason: Some(e.to_string()),
        },
    }
}

fn rag_probe(path: &Path) -> RagIndexProbe {
    let (db, wal) = sqlite_db_and_wal_bytes(path);
    let stats = probe_sqlite_stats_native(path);
    RagIndexProbe {
        size_bytes: db.map(|bytes| bytes.saturating_add(wal.unwrap_or(0))),
        file_count: stats.as_ref().and_then(|s| s.files_indexed),
        chunk_count: stats.as_ref().and_then(|s| s.chunks),
    }
}

/// `collect_status` reports a failed Serve query as inactive. Remember whether the query
/// returned a readable answer so that a failure stays unknown.
struct ServeAnswer<'a> {
    inner: &'a dyn TailscaleProbe,
    readable: AtomicBool,
}

impl TailscaleProbe for ServeAnswer<'_> {
    fn status_json(&self) -> Result<Vec<u8>, TailscaleProbeError> {
        self.inner.status_json()
    }

    fn serve_status_json(&self) -> Result<Vec<u8>, TailscaleProbeError> {
        let bytes = self.inner.serve_status_json()?;
        let readable = serde_json::from_slice::<Map<String, Value>>(&bytes).is_ok();
        self.readable.store(readable, Ordering::Relaxed);
        Ok(bytes)
    }
}

fn serve_probe(inner: &dyn TailscaleProbe) -> TailscaleServeProbe {
    let probe = ServeAnswer {
        inner,
        readable: AtomicBool::new(false),
    };
    let status = collect_status(&probe);
    if status.serve_active {
        TailscaleServeProbe::Active {
            endpoint: status.pairing_url,
        }
    } else if status.connected && probe.readable.load(Ordering::Relaxed) {
        TailscaleServeProbe::Disabled
    } else {
        TailscaleServeProbe::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::TempDir;
    use std::fs;

    /// `None` is a failed command.
    struct FakeTailscale(Option<&'static str>, Option<&'static str>);
    impl TailscaleProbe for FakeTailscale {
        fn status_json(&self) -> Result<Vec<u8>, TailscaleProbeError> {
            self.0.map(Into::into).ok_or(TailscaleProbeError::Unavailable)
        }
        fn serve_status_json(&self) -> Result<Vec<u8>, TailscaleProbeError> {
            self.1.map(Into::into).ok_or(TailscaleProbeError::Unavailable)
        }
    }
    const OFFLINE: FakeTailscale = FakeTailscale(None, None);
    const CONNECTED: Option<&str> =
        Some(r#"{"BackendState":"Running","Self":{"DNSName":"host.example.ts.net."}}"#);

    #[test]
    fn unreachable_daemon_reports_unknown_readings_and_is_not_ok() {
        let dir = TempDir::new("fw-doctor-empty");
        let run = run_with(dir.path(), None, &OFFLINE);
        assert_eq!(run.json["ok"], false);
        assert_eq!(run.json["daemon"]["running"], false);
        assert_eq!(run.json["sampled_cpu_pct"], Value::Null);
        let report = run.json["report"].to_string();
        assert!(report.contains("\"unknown\""), "{report}");
        assert_eq!(run.json["report"]["summary"]["unknown"], 5);
        assert_eq!(run.json["report"]["summary"]["warn"], 1);
        assert!(run.table.starts_with("Daemon: not reachable\n"));
        assert!(run.table.contains("missing"));
        // Read-only: probing an empty state directory creates nothing.
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn serve_failures_stay_unknown_and_only_a_readable_answer_is_disabled() {
        let serve = |status, serve| serve_probe(&FakeTailscale(status, serve));
        assert_eq!(serve(None, Some("{}")), TailscaleServeProbe::Unknown);
        assert_eq!(serve(CONNECTED, None), TailscaleServeProbe::Unknown);
        assert_eq!(serve(CONNECTED, Some("oops")), TailscaleServeProbe::Unknown);
        assert_eq!(serve(CONNECTED, Some("{}")), TailscaleServeProbe::Disabled);
        let active = r#"{"Web":{"host.example.ts.net:8444":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:39180"}}}}}"#;
        assert!(matches!(
            serve(CONNECTED, Some(active)),
            TailscaleServeProbe::Active { endpoint: Some(_) }
        ));
        assert_eq!(
            serve(Some(r#"{"BackendState":"Stopped"}"#), Some("{}")),
            TailscaleServeProbe::Unknown
        );
    }

    #[test]
    fn providers_need_a_fresh_successful_meter() {
        assert_eq!(connected_providers(&json!({})), None);
        assert_eq!(
            connected_providers(&json!({"meters": {"codex": {"ok": false, "stale": true}}})),
            None
        );
        assert_eq!(
            connected_providers(&json!({"meters": {
                "claude": {"ok": true, "stale": false},
                "codex": {"ok": true, "stale": true},
                "gemini": {"ok": true},
            }})),
            Some(vec!["claude".to_owned()])
        );
    }

    #[test]
    fn schedule_store_distinguishes_missing_intact_and_corrupt() {
        let dir = TempDir::new("fw-doctor-schedules");
        let path = dir.path().join(SCHEDULES_FILE_NAME);
        assert_eq!(schedule_probe(&path), ScheduleStoreProbe::Missing);
        fs::write(&path, r#"{"version":1,"items":[]}"#).unwrap();
        assert_eq!(
            schedule_probe(&path),
            ScheduleStoreProbe::Intact { job_count: Some(0) }
        );
        fs::write(&path, "{broken").unwrap();
        assert!(matches!(
            schedule_probe(&path),
            ScheduleStoreProbe::Corrupt { reason: Some(_) }
        ));
        let run = run_with(dir.path(), None, &OFFLINE);
        assert_eq!(run.json["report"]["summary"]["fail"], 1);
        // The probe never repairs or rewrites the store.
        assert_eq!(fs::read_to_string(&path).unwrap(), "{broken");
    }

    #[test]
    fn rag_index_size_is_measured_and_unreadable_counts_stay_unknown() {
        let dir = TempDir::new("fw-doctor-rag");
        let path = dir.path().join("symbols.sqlite3");
        assert_eq!(rag_probe(&path), RagIndexProbe::default());
        fs::write(&path, b"not a database").unwrap();
        let probe = rag_probe(&path);
        assert_eq!(probe.size_bytes, Some(14));
        assert_eq!((probe.file_count, probe.chunk_count), (None, None));

        fs::remove_file(&path).unwrap();
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE files(path TEXT); INSERT INTO files VALUES ('a.rs'),('b.rs');",
        )
        .unwrap();
        drop(conn);
        let probe = rag_probe(&path);
        assert_eq!(probe.size_bytes, Some(fs::metadata(&path).unwrap().len()));
        assert_eq!(probe.file_count, Some(2));
    }
}
