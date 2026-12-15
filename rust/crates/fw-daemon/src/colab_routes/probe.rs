//! Explicit, read-only runtime check. Normal status polling never opens a socket.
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
    let request = TransportRequest {
        method: HttpMethod::Get,
        url: format!("{}/health", endpoint(tier)),
        headers: vec![],
        body: vec![],
        timeout: HEALTH_TIMEOUT,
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
