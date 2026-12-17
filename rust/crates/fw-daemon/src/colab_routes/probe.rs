//! Read-only loopback checks. The live profile projection caches its T4 observation.
use super::*;
use crate::native_harness::*;
use crate::provider_ingest::{
    HttpMethod, MAX_TRANSPORT_RESPONSE_BYTES, ProviderIngestTransport, TransportRequest,
};

const HEALTH_TIMEOUT: Duration = Duration::from_secs(2);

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
    // Bound repeated /v1/live requests, including when the local tunnel is down.
    static CACHE: Mutex<Option<(Instant, &'static str)>> = Mutex::new(None);
    let Ok(mut cache) = CACHE.lock() else {
        return "unknown";
    };
    if let Some((at, result)) = *cache
        && at.elapsed() < Duration::from_secs(5)
    {
        return result;
    }
    let result = endpoint_health(
        GpuTier::T4,
        &crate::provider_ingest::LoopbackIngestTransport,
        Duration::from_millis(250),
    );
    *cache = Some((Instant::now(), result));
    result
}

pub(super) fn runtime_health(tier: GpuTier) -> &'static str {
    endpoint_health(
        tier,
        &crate::provider_ingest::LoopbackIngestTransport,
        Duration::from_millis(350),
    )
}

#[cfg(test)]
pub(super) fn cached_runtime_health(_tier: GpuTier) -> &'static str {
    "unknown"
}

#[cfg(not(test))]
pub(super) fn cached_runtime_health(tier: GpuTier) -> &'static str {
    use std::collections::HashMap;
    static CACHE: Mutex<Option<HashMap<&'static str, (Instant, &'static str)>>> = Mutex::new(None);
    let Ok(mut guard) = CACHE.lock() else {
        return "unknown";
    };
    let key = endpoint(tier);
    let map = guard.get_or_insert_with(HashMap::new);
    if let Some(&(at, result)) = map.get(key)
        && at.elapsed() < Duration::from_secs(5)
    {
        return result;
    }
    let result = endpoint_health(
        tier,
        &crate::provider_ingest::LoopbackIngestTransport,
        Duration::from_millis(250),
    );
    map.insert(key, (Instant::now(), result));
    result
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
}
