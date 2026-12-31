//! Local loopback service probes and provider connection testing.
use super::helpers::KIB_BYTES;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex, mpsc};
use std::time::{Duration, Instant};

/// Maximum request body size for `POST /v1/providers/test` (4 KiB).
pub const MAX_PROVIDER_TEST_BODY_BYTES: usize = 4 * KIB_BYTES;

/// Allowlisted provider identifiers for `/v1/providers/test`.
pub const ALLOWED_PROVIDERS: &[&str] =
    &["claude", "codex", "codex_api", "gemini", "bonsai", "ollama"];

const LOCAL_PROBE_TIMEOUT: Duration = Duration::from_millis(400);
const SERVICE_PROBE_TIMEOUT: Duration = Duration::from_millis(50);

/// Default loopback port for the local Bonsai inference server.
pub const DEFAULT_BONSAI_PORT: u16 = 8089;
/// Default loopback port for the local llama-server / Qwen inference server.
pub use crate::ports::models::DEFAULT_LOCAL_LLM_PORT;
/// Default loopback port for the local T3 Code server.
pub const DEFAULT_T3_CODE_PORT: u16 = 3773;
/// Default loopback port for Ollama.
pub const DEFAULT_OLLAMA_PORT: u16 = 11434;

/// Loopback service ports probed on `127.0.0.1` for `/v1/live`.
pub const LOCAL_SERVICE_PORTS: &[(&str, u16)] = &[
    ("bonsai", DEFAULT_BONSAI_PORT),
    ("qwen4_local", DEFAULT_LOCAL_LLM_PORT),
    ("t3_code", DEFAULT_T3_CODE_PORT),
    ("ollama", DEFAULT_OLLAMA_PORT),
];

/// Loopback TCP probe status for one local service in `/v1/live`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LocalServiceStatus {
    pub up: bool,
    pub port: u16,
    pub latency_ms: Option<f64>,
}

/// Pluggable local loopback service prober for `/v1/live`.
pub trait ServiceProbeBackend: Send + Sync {
    fn probe_services(&self) -> BTreeMap<String, LocalServiceStatus>;
}

/// Default bounded TCP connect prober restricted strictly to `127.0.0.1`.
#[derive(Debug, Default, Clone)]
pub struct LocalServiceProber;

impl LocalServiceProber {
    /// Probe an explicit list of `(service_name, port)` targets on `127.0.0.1`
    /// with a bounded connect timeout.
    pub fn probe_ports(
        ports: &[(&str, u16)],
        timeout: Duration,
    ) -> BTreeMap<String, LocalServiceStatus> {
        let mut out = BTreeMap::new();
        for &(name, port) in ports {
            let started = Instant::now();
            let addr = SocketAddr::from(([127, 0, 0, 1], port));
            let up = TcpStream::connect_timeout(&addr, timeout).is_ok();
            out.insert(
                name.to_owned(),
                LocalServiceStatus {
                    up,
                    port,
                    latency_ms: up.then(|| elapsed_ms(started)),
                },
            );
        }
        out
    }
}

type ServiceMap = BTreeMap<String, LocalServiceStatus>;
const PROBE_REFRESH_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Default)]
struct ServiceCache {
    last: Option<(Instant, ServiceMap)>,
    pending: Option<mpsc::Receiver<(Instant, ServiceMap)>>,
}

impl ServiceCache {
    // Seed once under the cache lock. Subsequent reads never wait for a socket.
    fn snapshot(&mut self, probe: impl FnOnce() -> ServiceMap + Send + 'static) -> ServiceMap {
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(result) => {
                    self.last = Some(result);
                    self.pending = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => self.pending = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        let Some((at, services)) = &self.last else {
            let services = probe();
            self.last = Some((Instant::now(), services.clone()));
            return services;
        };
        if self.pending.is_none() && at.elapsed() >= PROBE_REFRESH_INTERVAL {
            let (tx, rx) = mpsc::channel();
            match std::thread::Builder::new()
                .name("fw-service-probe".into())
                .spawn(move || {
                    let result = probe();
                    let _ = tx.send((Instant::now(), result));
                }) {
                Ok(_) => self.pending = Some(rx),
                Err(err) => {
                    static WARN: std::sync::Once = std::sync::Once::new();
                    WARN.call_once(|| eprintln!("fw-daemon: service probe spawn failed: {err}"));
                }
            }
        }
        services.clone()
    }
}

impl ServiceProbeBackend for LocalServiceProber {
    fn probe_services(&self) -> ServiceMap {
        // These fixed loopback targets are identical across all live route aliases.
        static CACHE: LazyLock<Mutex<ServiceCache>> = LazyLock::new(Mutex::default);
        CACHE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot(|| Self::probe_ports(LOCAL_SERVICE_PORTS, SERVICE_PROBE_TIMEOUT))
    }
}

#[test]
fn live_service_snapshot_seeds_once_and_serves_stale_during_resume() {
    const WAIT: Duration = Duration::from_secs(5);
    const RESUME_AFTER: Duration = Duration::from_secs(31);
    let mut cache = ServiceCache::default();
    let measured = cache.snapshot(|| {
        ServiceMap::from([(
            "ollama".into(),
            LocalServiceStatus {
                up: true,
                port: DEFAULT_OLLAMA_PORT,
                latency_ms: Some(1.0),
            },
        )])
    });
    assert!(measured["ollama"].up);
    assert!(cache.pending.is_none());
    assert_eq!(cache.snapshot(|| panic!("still fresh")), measured);

    cache.last.as_mut().unwrap().0 -= RESUME_AFTER;
    let (release, blocked) = mpsc::channel();
    let (entered, started) = mpsc::channel();
    let mut refreshed = measured.clone();
    refreshed.get_mut("ollama").unwrap().up = false;
    let stale = cache.snapshot(move || {
        entered.send(()).unwrap();
        blocked.recv_timeout(WAIT).unwrap();
        refreshed
    });
    assert_eq!(stale, measured);
    started.recv_timeout(WAIT).unwrap();
    assert_eq!(cache.snapshot(|| panic!("duplicate refresh")), measured);
    release.send(()).unwrap();
    const CHECK_INTERVAL: Duration = Duration::from_millis(5);
    let deadline = Instant::now() + WAIT;
    loop {
        let result = cache.snapshot(|| panic!("unexpected refresh"));
        if !result["ollama"].up {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::park_timeout(CHECK_INTERVAL);
    }
    assert!(cache.pending.is_none());
}

/// Result of a single provider connection probe (`POST /v1/providers/test`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProviderTestResult {
    pub ok: bool,
    pub provider: String,
    pub status: String,
    pub latency_ms: f64,
    pub message: String,
}

/// Pluggable backend for `POST /v1/providers/test` and live provider auth summaries.
pub trait ProviderTestBackend: Send + Sync {
    fn test_provider(&self, provider: &str) -> ProviderTestResult;
}

/// Default zero-dependency local provider prober.
///
/// Checks allowlisted local TCP ports for `bonsai` (`127.0.0.1:8089`) and `ollama`
/// (`127.0.0.1:11434`). For `claude`, `codex`, and `gemini` it checks the CLI
/// executable, then CLI OAuth sign-in (the same rule `/v1/providers/auth` applies to
/// the provider registry in `skill_dir`), then API-key env-var presence (never values).
#[derive(Debug, Default, Clone)]
pub struct LocalProviderTester {
    skill_dir: Option<PathBuf>,
}

impl LocalProviderTester {
    /// Prober that reads CLI OAuth readiness from the provider registry in `skill_dir`.
    pub fn with_skill_dir(skill_dir: Option<PathBuf>) -> Self {
        Self { skill_dir }
    }

    fn probe_cli(
        &self,
        provider: &str,
        binaries: &[&str],
        env_var: &str,
        started: Instant,
    ) -> ProviderTestResult {
        let agy = provider == "gemini" && crate::gemini::cli_path().is_some();
        let installed = agy || binaries.iter().any(|bin| find_on_path(bin));
        let skill = self.skill_dir.as_deref();
        let oauth_ready = installed
            && (provider != "gemini" || agy || find_on_path("agy"))
            && skill.is_none_or(|dir| crate::http::provider_cli_oauth_ready(dir, provider))
            && (crate::t3_provider::native_oauth_ready(provider)
                || skill
                    .map(crate::t3_quota::T3QuotaConfig::load)
                    .transpose()
                    .is_ok_and(|quota| {
                        crate::t3_provider::discover(provider, Some(&quota.unwrap_or_default()))
                            .is_ok_and(|auth| auth.is_some_and(|a| a.oauth_ready()))
                    }));
        let env_set = std::env::var_os(env_var).is_some_and(|v| !v.is_empty());
        probe_cli_presence(
            provider,
            CliAuthEvidence {
                installed,
                oauth_ready,
                env_set,
            },
            started,
        )
    }
}

impl ProviderTestBackend for LocalProviderTester {
    fn test_provider(&self, provider: &str) -> ProviderTestResult {
        let started = Instant::now();
        match provider {
            "bonsai" => probe_loopback_port("bonsai", DEFAULT_BONSAI_PORT, started),
            "ollama" => probe_loopback_port("ollama", DEFAULT_OLLAMA_PORT, started),
            "claude" => self.probe_cli("claude", &["claude"], "ANTHROPIC_API_KEY", started),
            "codex" => self.probe_cli("codex", &["codex"], "OPENAI_API_KEY", started),
            id if fw_core::providers::codex_api_id(id).is_some() => {
                let view = self
                    .skill_dir
                    .as_deref()
                    .and_then(|dir| crate::codex_api::views(dir).ok())
                    .and_then(|mut views| views.remove(id))
                    .unwrap_or_default();
                let status = view["status"].as_str().unwrap_or("unknown");
                ProviderTestResult {
                    ok: status == "connected",
                    provider: id.into(),
                    status: status.into(),
                    latency_ms: elapsed_ms(started),
                    message: match status {
                        "connected" => {
                            "Codex CLI and API key found locally. No API request was sent."
                        }
                        "not_installed" => "Install the Codex CLI.",
                        "offline" => "Enable this API profile first.",
                        "auth_required" => "Configure an API key for this endpoint.",
                        _ => "API profile unavailable.",
                    }
                    .into(),
                }
            }
            "gemini" => self.probe_cli("gemini", &["gemini", "agy"], "GEMINI_API_KEY", started),
            other => ProviderTestResult {
                ok: false,
                provider: other.to_owned(),
                status: "unknown".to_owned(),
                latency_ms: elapsed_ms(started),
                message: "Unknown provider.".to_owned(),
            },
        }
    }
}

pub(super) fn elapsed_ms(started: Instant) -> f64 {
    (started.elapsed().as_secs_f64() * 1000.0 * 10.0).round() / 10.0
}

fn probe_loopback_port(provider: &str, port: u16, started: Instant) -> ProviderTestResult {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let connected = TcpStream::connect_timeout(&addr, LOCAL_PROBE_TIMEOUT).is_ok();
    ProviderTestResult {
        ok: connected,
        provider: provider.to_owned(),
        status: if connected {
            "connected"
        } else {
            "unavailable"
        }
        .to_owned(),
        latency_ms: elapsed_ms(started),
        message: if connected {
            "Local service responded."
        } else {
            "Local service is unavailable."
        }
        .to_owned(),
    }
}

/// What the local prober found for one CLI provider.
#[derive(Debug, Clone, Copy)]
pub(super) struct CliAuthEvidence {
    pub(super) installed: bool,
    pub(super) oauth_ready: bool,
    pub(super) env_set: bool,
}

pub(super) fn probe_cli_presence(
    provider: &str,
    evidence: CliAuthEvidence,
    started: Instant,
) -> ProviderTestResult {
    let CliAuthEvidence {
        installed,
        oauth_ready,
        env_set,
    } = evidence;
    let (ok, status, message) = if installed && oauth_ready {
        (true, "connected", "CLI OAuth sign-in detected.")
    } else if installed && env_set {
        (true, "connected", "Local authentication setup detected.")
    } else if installed {
        (
            false,
            "auth_required",
            "Local authentication setup is required.",
        )
    } else {
        (false, "not_installed", "Provider CLI was not found.")
    };
    ProviderTestResult {
        ok,
        provider: provider.to_owned(),
        status: status.to_owned(),
        latency_ms: elapsed_ms(started),
        message: message.to_owned(),
    }
}

pub(crate) fn find_on_path(bin: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(bin);
        if candidate.is_file() {
            return true;
        }
        #[cfg(windows)]
        for ext in [".exe", ".cmd", ".bat"] {
            if dir.join(format!("{bin}{ext}")).is_file() {
                return true;
            }
        }
    }
    false
}
