use super::*;
use serde_json::json;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

mod coach_and_rag;
mod colab_gate_hardware;
mod live_cache;
mod live_projection_and_cache;
mod prs_and_fleet;
mod routes_and_providers;

pub(super) const TOKEN: &str = "0123456789abcdef0123456789abcdef";

pub(super) fn auth_hdr() -> String {
    format!("Authorization: Bearer {TOKEN}\r\n")
}

pub(super) fn http_get(target: &str, extra_hdrs: &str) -> Vec<u8> {
    format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1\r\n{extra_hdrs}\r\n").into_bytes()
}

pub(super) fn http_post(target: &str, body: &[u8], extra_hdrs: &str) -> Vec<u8> {
    format!(
        "POST {target} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{extra_hdrs}\r\n",
        body.len()
    )
    .into_bytes()
    .into_iter()
    .chain(body.iter().copied())
    .collect()
}


pub(super) struct StubTester;
impl ProviderTestBackend for StubTester {
    fn test_provider(&self, provider: &str) -> ProviderTestResult {
        ProviderTestResult {
            ok: provider == "claude",
            provider: provider.to_owned(),
            status: if provider == "claude" {
                "connected"
            } else {
                "unavailable"
            }
            .to_owned(),
            latency_ms: 4.2,
            message: "stubbed".to_owned(),
        }
    }
}


pub(super) struct StubRag;
impl RagBackend for StubRag {
    fn contents(&self, _force_refresh: bool) -> RagContentsReport {
        RagContentsReport {
            available: true,
            index_path: Some("symbols.sqlite3".to_owned()),
            size_bytes: Some(1024),
            db_bytes: None,
            wal_bytes: None,
            total_files: Some(12),
            total_chunks: Some(140),
            vectors: Some(90),
            updated_at: Some("2026-12-08T19:00:00Z".to_owned()),
            sources: vec![json!({"name": "fw/rust", "files": 12, "chunks": 140})],
            collections: vec![],
            files: vec![
                json!({"path": std::env::temp_dir().join("secret.env")}),
                json!({"path": std::env::temp_dir().join("visible.txt")}),
            ],
            files_truncated: false,
            languages: Some(BTreeMap::from([("rust".to_owned(), 12)])),
            backend: Some("fts5".to_owned()),
            stats_stale: false,
        }
    }

    fn probe(&self, terms: &[String]) -> RagProbeReport {
        RagProbeReport {
            available: true,
            terms: terms.to_vec(),
            k: RAG_PROBE_TOP_K,
            hits: vec![RagProbeHit {
                path: "fw/rust/crates/fw-daemon/src/http.rs".to_owned(),
                source: "fw/rust".to_owned(),
                kind: "fn".to_owned(),
                lines: 24,
                score: Some(1.0),
                tokens_est: 180,
            }],
            latency_ms: Some(1.5),
            topk_tokens_est: Some(180),
            full_file_tokens_est: Some(1800),
            savings_pct_est: Some(90.0),
        }
    }
}


pub(super) struct StubServiceProber;
impl ServiceProbeBackend for StubServiceProber {
    fn probe_services(&self) -> BTreeMap<String, LocalServiceStatus> {
        let mut map = BTreeMap::new();
        map.insert(
            "bonsai".to_owned(),
            LocalServiceStatus {
                up: true,
                port: DEFAULT_BONSAI_PORT,
                latency_ms: Some(1.4),
            },
        );
        map.insert(
            "qwen4_local".to_owned(),
            LocalServiceStatus {
                up: false,
                port: DEFAULT_LOCAL_LLM_PORT,
                latency_ms: None,
            },
        );
        map.insert(
            "t3_code".to_owned(),
            LocalServiceStatus {
                up: true,
                port: DEFAULT_T3_CODE_PORT,
                latency_ms: Some(2.1),
            },
        );
        map.insert(
            "ollama".to_owned(),
            LocalServiceStatus {
                up: false,
                port: DEFAULT_OLLAMA_PORT,
                latency_ms: None,
            },
        );
        map
    }
}


pub(super) struct StubHardwareProber {
    pub(super) report: HardwareReport,
}

impl HardwareProbeBackend for StubHardwareProber {
    fn probe_hardware(&self) -> HardwareReport {
        self.report.clone()
    }
}


pub(super) struct StubFleetPeers(pub(super) Vec<FleetPeer>);
impl FleetPeersBackend for StubFleetPeers {
    fn list_peers(&self) -> Vec<FleetPeer> {
        self.0.clone()
    }
}


pub(super) fn create_sqlite_fixture(db_path: &Path, sql: &str) -> bool {
    let exe = if cfg!(windows) { "python" } else { "python3" };
    let script = r#"import sqlite3, sys
from pathlib import Path
p = Path(sys.argv[1])
p.parent.mkdir(parents=True, exist_ok=True)
con = sqlite3.connect(str(p))
try:
    con.executescript(sys.argv[2])
    con.commit()
finally:
    con.close()"#;
    let Ok(out) = Command::new(exe)
        .args(["-I", "-X", "utf8", "-c", script])
        .arg(db_path.as_os_str())
        .arg(sql)
        .output()
    else {
        return false;
    };
    assert!(
        out.status.success(),
        "create_sqlite_fixture failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    true
}
