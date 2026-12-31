//! Read-only loopback checks. The live profile projection caches its T4 observation.
use super::*;
use crate::native_harness::*;
use crate::provider_ingest::{
    HttpMethod, MAX_TRANSPORT_RESPONSE_BYTES, ProviderIngestTransport, TransportRequest,
};

const HEALTH_TIMEOUT_SECS: u64 = 2;
const HEALTH_TIMEOUT: Duration = Duration::from_secs(HEALTH_TIMEOUT_SECS);
const RUNTIME_HEALTH_TIMEOUT_MS: u64 = 350;
#[cfg(not(test))]
const CACHED_HEALTH_TIMEOUT_MS: u64 = 250;
const OBSERVATION_TTL_SECS: u64 = 5;

pub(super) fn endpoint(tier: GpuTier) -> &'static str {
    match tier {
        GpuTier::T4 => DEFAULT_QWEN4_ABLITERATED_COLAB_T4_BASE_URL,
        GpuTier::L4 => DEFAULT_QWEN4_ABLITERATED_COLAB_L4_BASE_URL,
        GpuTier::A100 => DEFAULT_QWEN4_ABLITERATED_COLAB_A100_BASE_URL,
        GpuTier::H100 => DEFAULT_QWEN4_ABLITERATED_COLAB_H100_BASE_URL,
        GpuTier::G4 => DEFAULT_QWEN4_ABLITERATED_COLAB_G4_BASE_URL,
    }
}

pub(super) fn health(
    status: &ColabStatus,
    transport: &dyn ProviderIngestTransport,
) -> &'static str {
    let (ColabRuntimeState::Running, Some(tier)) = (status.status, status.gpu_tier) else {
        return "unknown";
    };
    endpoint_health(tier, transport, HEALTH_TIMEOUT)
}

#[cfg(test)]
pub(crate) fn t4_server_health() -> &'static str {
    "unknown"
}

#[cfg(not(test))]
pub(crate) fn t4_server_health() -> &'static str {
    cached_runtime_health(GpuTier::T4)
}

pub(super) fn runtime_health(tier: GpuTier) -> &'static str {
    endpoint_health(
        tier,
        &crate::provider_ingest::LoopbackIngestTransport,
        Duration::from_millis(RUNTIME_HEALTH_TIMEOUT_MS),
    )
}

type ObservationCache = Arc<Mutex<std::collections::HashMap<&'static str, Observation>>>;

struct ColabProbeInFlightGuard {
    cache: ObservationCache,
    key: &'static str,
}

impl Drop for ColabProbeInFlightGuard {
    fn drop(&mut self) {
        let mut cache = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.entry(self.key).or_default().in_flight = false;
    }
}

fn cached_runtime_health_with<F>(cache: &ObservationCache, tier: GpuTier, probe_fn: F) -> &'static str
where
    F: FnOnce(GpuTier) -> &'static str + Send + 'static,
{
    let key = endpoint(tier);
    let stale = {
        let mut guard = cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = guard.entry(key).or_default();
        let stale = entry.last.map_or("unknown", |(_, result)| result);
        if !entry.begin() {
            return stale;
        }
        stale
    };
    let in_flight_guard = ColabProbeInFlightGuard {
        cache: Arc::clone(cache),
        key,
    };
    let cache_for_thread = Arc::clone(cache);
    let _ = thread::Builder::new()
        .name("colab-health".into())
        .spawn(move || {
            let _guard = in_flight_guard;
            let result = probe_fn(tier);
            let mut guard = cache_for_thread
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.entry(key).or_default().last = Some((Instant::now(), result));
        });
    stale
}

#[cfg(test)]
pub(crate) fn cached_runtime_health(_tier: GpuTier) -> &'static str {
    "unknown"
}

#[cfg(not(test))]
pub(crate) fn cached_runtime_health(tier: GpuTier) -> &'static str {
    static CACHE: std::sync::LazyLock<ObservationCache> =
        std::sync::LazyLock::new(|| Arc::new(Mutex::default()));
    cached_runtime_health_with(&CACHE, tier, |tier| {
        endpoint_health(
            tier,
            &crate::provider_ingest::LoopbackIngestTransport,
            Duration::from_millis(CACHED_HEALTH_TIMEOUT_MS),
        )
    })
}

#[derive(Default)]
struct Observation {
    last: Option<(Instant, &'static str)>,
    in_flight: bool,
}

impl Observation {
    fn begin(&mut self) -> bool {
        if self.in_flight
            || self
                .last
                .is_some_and(|(at, _)| at.elapsed() < Duration::from_secs(OBSERVATION_TTL_SECS))
        {
            return false;
        }
        self.in_flight = true;
        true
    }
}

#[test]
fn one_refresh_per_stale_observation() {
    let mut entry = Observation::default();
    assert!(entry.begin());
    assert!(!entry.begin());
    entry.in_flight = false;
    entry.last = Some((Instant::now(), "healthy"));
    assert!(!entry.begin());
    entry.last = Some((Instant::now() - Duration::from_secs(6), "healthy"));
    assert!(entry.begin());
    assert!(!entry.begin());
    assert_eq!(entry.last.unwrap().1, "healthy");
}

fn endpoint_health(
    tier: GpuTier,
    transport: &dyn ProviderIngestTransport,
    timeout: Duration,
) -> &'static str {
    let request = TransportRequest {
        method: HttpMethod::Get,
        url: format!("{}/health", endpoint(tier)),
        headers: vec![],
        body: vec![],
        timeout,
        max_response_bytes: MAX_TRANSPORT_RESPONSE_BYTES,
    };
    let Ok(response) = transport.execute(&request) else {
        return "unreachable";
    };
    match response.status {
        200 => match serde_json::from_slice::<Value>(&response.body) {
            Ok(body) if body["status"] == "ok" || body["ok"] == true => "healthy",
            _ => "unverified",
        },
        401 | 403 => "authorization required",
        503 => "unavailable",
        _ => "unverified",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider_ingest::{IngestTransportError, TransportResponse};

    struct Fake(u16, &'static [u8]);
    impl ProviderIngestTransport for Fake {
        fn execute(
            &self,
            request: &TransportRequest,
        ) -> Result<TransportResponse, IngestTransportError> {
            assert_eq!(
                request.url,
                format!("{DEFAULT_QWEN4_ABLITERATED_COLAB_T4_BASE_URL}/health")
            );
            assert!(request.headers.is_empty() && request.body.is_empty());
            Ok(TransportResponse {
                status: self.0,
                body: self.1.to_vec(),
                ttft_ms: 1.,
                total_ms: 1.,
            })
        }
    }

    #[test]
    fn colab_t4_probe_distinguishes_listener_from_readiness() {
        let check = |code| endpoint_health(GpuTier::T4, &Fake(code, b"{}"), HEALTH_TIMEOUT);
        assert_eq!(check(401), "authorization required");
        assert_eq!(check(403), "authorization required");
        assert_eq!(check(200), "unverified");
        assert_eq!(check(503), "unavailable");
    }

    #[test]
    fn colab_health_requires_running_tier_and_positive_response() {
        let mut status = ColabStatus::unknown();
        let healthy = Fake(200, br#"{"status":"ok"}"#);
        assert_eq!(health(&status, &healthy), "unknown");
        status.status = ColabRuntimeState::Running;
        assert_eq!(health(&status, &healthy), "unknown");
        status.gpu_tier = Some(GpuTier::T4);
        assert_eq!(health(&status, &healthy), "healthy");
        assert_eq!(health(&status, &Fake(200, b"{}")), "unverified");
        assert_eq!(health(&status, &Fake(503, healthy.1)), "unavailable");
    }

    #[test]
    fn panicking_background_colab_probe_resets_in_flight_guard() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let cache: ObservationCache = Arc::new(Mutex::default());
        let panicked = Arc::new(AtomicBool::new(false));
        let panicked_flag = Arc::clone(&panicked);
        assert_eq!(
            cached_runtime_health_with(&cache, GpuTier::T4, move |_| {
                panicked_flag.store(true, Ordering::SeqCst);
                panic!("simulated colab probe panic");
            }),
            "unknown"
        );

        let key = endpoint(GpuTier::T4);
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if panicked.load(Ordering::SeqCst)
                && !cache.lock().unwrap().entry(key).or_default().in_flight
            {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(panicked.load(Ordering::SeqCst));
        assert!(!cache.lock().unwrap().entry(key).or_default().in_flight);

        // Next call after panic unwind starts a fresh probe and records "healthy".
        assert_eq!(
            cached_runtime_health_with(&cache, GpuTier::T4, |_| "healthy"),
            "unknown"
        );
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            let guard = cache.lock().unwrap();
            if guard
                .get(key)
                .and_then(|e| e.last)
                .is_some_and(|(_, status)| status == "healthy")
            {
                break;
            }
            drop(guard);
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            cached_runtime_health_with(&cache, GpuTier::T4, |_| panic!("expected cache hit")),
            "healthy"
        );
    }
}
