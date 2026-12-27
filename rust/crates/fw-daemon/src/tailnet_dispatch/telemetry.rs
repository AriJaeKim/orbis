//! Passive HTTP round trips for peers whose status has no latency sample.
//! Exclude TCP/TLS setup, admission and mutations (which can run for seconds).
use std::{
    collections::BTreeMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

const MAX_PEERS: usize = 128;
type Samples = BTreeMap<String, (Instant, Duration)>;
static SAMPLES: LazyLock<Mutex<Samples>> = LazyLock::new(Mutex::default);

pub(super) fn record(host: &str, elapsed: Duration) {
    let mut samples = SAMPLES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if samples.len() >= MAX_PEERS
        && !samples.contains_key(&host)
        && let Some(oldest) = samples
            .iter()
            .min_by_key(|(_, (at, _))| *at)
            .map(|(k, _)| k.clone())
    {
        samples.remove(&oldest);
    }
    samples.insert(host, (Instant::now(), elapsed));
}

pub(crate) fn status_rtt_ms(node: &serde_json::Map<String, serde_json::Value>) -> Option<u64> {
    use serde_json::Value;
    [
        node.get("RTTMs").and_then(Value::as_f64),
        node.get("LatencySeconds")
            .and_then(Value::as_f64)
            .map(|s| s * 1000.0),
        node.get("RTT")
            .and_then(Value::as_u64)
            .map(|ns| ns as f64 / 1_000_000.0),
    ]
    .into_iter()
    .flatten()
    .find(|ms| ms.is_finite() && *ms > 0.0)
    .map(|ms| ms.ceil() as u64)
}

pub(crate) fn rtt_ms(host: &str) -> Option<u64> {
    let samples = SAMPLES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (at, elapsed) = samples.get(host)?;
    (at.elapsed() < crate::live_routes::TAILSCALE_CACHE_TTL)
        .then(|| (elapsed.as_secs_f64() * 1000.0).ceil() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_and_derp_status_preserve_observed_latency_and_unknowns() {
        let peers = crate::live_routes::parse_tailscale_status_json(
            br#"{"Peer":{
            "a":{"HostName":"a","Online":true,"Active":true,"CurAddr":"10.0.0.1:1234","Relay":"tok","RTTMs":1.25},
            "b":{"HostName":"b","Online":true,"Active":true,"Relay":"tok","RTTMs":0,"LatencySeconds":0.125},
            "c":{"HostName":"c","Online":true,"Relay":"tok","RTTMs":-1}
        }}"#,
        );
        assert_eq!(peers.len(), 3);
        assert!(peers[0].is_direct() && !peers[0].is_derp_relayed());
        assert_eq!(peers[0].rtt_ms, Some(2));
        assert!(peers[1].is_derp_relayed());
        assert_eq!(peers[1].rtt_ms, Some(125));
        assert!(!peers[2].is_derp_relayed());
        assert_eq!(peers[2].rtt_ms, None);
        record("A.test.", Duration::from_micros(2500));
        assert_eq!(rtt_ms("a.test"), Some(3));
    }
}
