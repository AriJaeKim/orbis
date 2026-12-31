//! Local-first -> Colab -> Cloud `"auto"` provider routing for `fw-daemon`.
//!
//! Pure-std + existing workspace crates (`#![forbid(unsafe_code)]`, zero new deps).
//!
//! Routing order when `provider == "auto"` (and no explicit cloud model is pinned):
//! 1. Healthy local inference servers (`qwen4` `:8096`, `bonsai` `:8089`), respecting
//!    [`MAX_CONCURRENT_LOCAL_REQUESTS`] (`1` per server) so local VRAM never OOMs.
//! 2. Active, healthy Colab loopback server (`colab`) within CU budget.
//! 3. Cloud auto-selection (`gemini` / `claude` / `codex`).

#![forbid(unsafe_code)]

use crate::{
    auto_policy::{
        AutoClassification, AutoDelegateMode, AutoPolicy, CATEGORY_GENERAL_CHAT,
        CATEGORY_HIGH_RISK_SENSITIVE, CATEGORY_TESTING_VERIFICATION, ClassifyPromptResponse,
        PeerRole, RiskLevel as PolicyRiskLevel, validate_peer_id,
    },
    model_drift::routing::{LiveSnapshot, effective_capability_score},
    provider_eval::{BASELINE_OUTCOME_SCORE, ProviderCapabilitiesFile},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream},
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};

/// Minimum evaluated `overall_score` required for a local or Colab candidate
/// to be eligible for `"auto"` routing when a capability profile exists.
pub const MIN_AUTO_CAPABILITY_SCORE: f64 = 0.35;

/// Bounded loopback health-probe timeout in milliseconds.
pub const LOCAL_PROBE_TIMEOUT_MS: u64 = 400;
/// Cache TTL for loopback health-probe results in seconds.
pub const LOCAL_PROBE_TTL_SECS: u64 = 15;
/// Per-server concurrency cap for local LLM servers so local VRAM never OOMs.
pub const MAX_CONCURRENT_LOCAL_REQUESTS: usize = 1;
/// Global concurrency cap for Colab inference requests so concurrent prompts never
/// pile onto a busy Colab tunnel and hit `prompt_timeout`.
pub const MAX_CONCURRENT_COLAB_REQUESTS: usize = 1;

pub const LOCAL_PROVIDER_QWEN4: &str = "qwen4";
pub const LOCAL_PROVIDER_BONSAI: &str = "bonsai";
pub const LOCAL_PROVIDER_GENERIC: &str = "local";
pub const COLAB_PROVIDER: &str = "colab";

/// Returns `true` if `provider` identifies a local LLM inference server.
#[must_use]
pub fn is_local_provider(provider: &str) -> bool {
    matches!(
        provider,
        LOCAL_PROVIDER_QWEN4 | LOCAL_PROVIDER_BONSAI | LOCAL_PROVIDER_GENERIC
    )
}

/// Extract port from a strict `http://127.0.0.1:<port>` URL.
#[must_use]
pub fn parse_loopback_port(url: &str) -> Option<u16> {
    let rest = url.strip_prefix("http://127.0.0.1:")?;
    let port_str = rest.split('/').next().unwrap_or_default();
    if port_str.is_empty()
        || !port_str.bytes().all(|b| b.is_ascii_digit())
        || rest.contains('@')
        || rest
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return None;
    }
    port_str.parse::<u16>().ok().filter(|p| *p > 0)
}

/// Injectable loopback health probe so routing is deterministic and testable without real sockets.
pub trait LoopbackHealthProbe: Send + Sync {
    fn is_healthy(&self, base_url: &str, timeout: Duration) -> bool;
}

/// Production loopback health probe using a bounded TCP connect to `127.0.0.1:<port>`.
#[derive(Debug, Default)]
pub struct TcpLoopbackHealthProbe;

impl LoopbackHealthProbe for TcpLoopbackHealthProbe {
    fn is_healthy(&self, base_url: &str, timeout: Duration) -> bool {
        let Some(port) = parse_loopback_port(base_url) else {
            return false;
        };
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
        TcpStream::connect_timeout(&addr, timeout).is_ok()
    }
}

#[derive(Default)]
struct ProbeCacheEntry {
    result: Option<(bool, Instant)>,
    in_flight: bool,
    flight_id: u64,
}

struct ProbeFlightGuard<'a> {
    cache: &'a Mutex<HashMap<String, ProbeCacheEntry>>,
    cv: &'a Condvar,
    key: String,
    finished: bool,
}

impl Drop for ProbeFlightGuard<'_> {
    fn drop(&mut self) {
        if !self.finished {
            let mut guard = self
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = guard.get_mut(&self.key) {
                entry.in_flight = false;
                entry.flight_id = entry.flight_id.wrapping_add(1);
            }
            self.cv.notify_all();
        }
    }
}

/// TTL-cached wrapper around a [`LoopbackHealthProbe`] with single-flight
/// cache-miss deduplication and post-probe completion timestamps.
pub struct CachedLoopbackHealthProbe {
    inner: Arc<dyn LoopbackHealthProbe>,
    timeout: Duration,
    ttl: Duration,
    cache: Mutex<HashMap<String, ProbeCacheEntry>>,
    cv: Condvar,
}

impl std::fmt::Debug for CachedLoopbackHealthProbe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CachedLoopbackHealthProbe")
            .field("timeout", &self.timeout)
            .field("ttl", &self.ttl)
            .finish()
    }
}

impl CachedLoopbackHealthProbe {
    #[must_use]
    pub fn new(inner: Arc<dyn LoopbackHealthProbe>, timeout: Duration, ttl: Duration) -> Self {
        Self {
            inner,
            timeout,
            ttl,
            cache: Mutex::new(HashMap::new()),
            cv: Condvar::new(),
        }
    }

    #[must_use]
    pub fn with_defaults(inner: Arc<dyn LoopbackHealthProbe>) -> Self {
        Self::new(
            inner,
            Duration::from_millis(LOCAL_PROBE_TIMEOUT_MS),
            Duration::from_secs(LOCAL_PROBE_TTL_SECS),
        )
    }

    /// Check endpoint health using `now` for TTL cache evaluation.
    ///
    /// Concurrent misses for the same `base_url` coalesce into a single in-flight
    /// probe, and cached entries record the post-probe completion timestamp.
    pub fn is_healthy_at(&self, base_url: &str, now: Instant) -> bool {
        let mut guard = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut waited_flight: Option<u64> = None;
        loop {
            if let Some(entry) = guard.get(base_url) {
                if let Some((healthy, checked_at)) = entry.result {
                    if waited_flight.is_some_and(|seen| entry.flight_id != seen) {
                        return healthy;
                    }
                    if now.saturating_duration_since(checked_at) < self.ttl {
                        return healthy;
                    }
                }
                if entry.in_flight {
                    waited_flight = Some(entry.flight_id);
                    guard = self
                        .cv
                        .wait(guard)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    continue;
                }
            }
            let entry = guard.entry(base_url.to_owned()).or_default();
            entry.in_flight = true;
            break;
        }
        drop(guard);

        let mut flight_guard = ProbeFlightGuard {
            cache: &self.cache,
            cv: &self.cv,
            key: base_url.to_owned(),
            finished: false,
        };
        let healthy = self.inner.is_healthy(base_url, self.timeout);
        let completed_at = Instant::now().max(now);

        let mut guard = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = guard.entry(base_url.to_owned()).or_default();
        entry.result = Some((healthy, completed_at));
        entry.in_flight = false;
        entry.flight_id = entry.flight_id.wrapping_add(1);
        flight_guard.finished = true;
        self.cv.notify_all();
        healthy
    }

    /// Check endpoint health using [`Instant::now`].
    pub fn is_healthy(&self, base_url: &str) -> bool {
        self.is_healthy_at(base_url, Instant::now())
    }
}

/// Live occupancy snapshot of single-slot Local LLM and Colab provider work slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderSlotSnapshot {
    pub local_in_flight: usize,
    pub colab_in_flight: usize,
    pub max_concurrent: usize,
    pub max_concurrent_local: usize,
    pub max_concurrent_colab: usize,
}

#[derive(Debug, Default)]
struct ConcurrencyState {
    local_in_flight: HashMap<String, usize>,
    colab_in_flight: usize,
}

/// Per-server local LLM and global Colab in-flight request tracker enforcing
/// [`MAX_CONCURRENT_LOCAL_REQUESTS`] per local endpoint and [`MAX_CONCURRENT_COLAB_REQUESTS`] for Colab.
#[derive(Debug)]
pub struct LocalConcurrencyTracker {
    max_concurrent: usize,
    max_concurrent_colab: usize,
    state: Mutex<ConcurrencyState>,
}

impl Default for LocalConcurrencyTracker {
    fn default() -> Self {
        Self::new(MAX_CONCURRENT_LOCAL_REQUESTS)
    }
}

impl LocalConcurrencyTracker {
    #[must_use]
    pub fn new(max_concurrent: usize) -> Self {
        Self::with_limits(max_concurrent, MAX_CONCURRENT_COLAB_REQUESTS)
    }

    /// Construct a tracker with explicit per-local-server and global-Colab concurrency caps.
    #[must_use]
    pub fn with_limits(max_concurrent_local: usize, max_concurrent_colab: usize) -> Self {
        Self {
            max_concurrent: max_concurrent_local,
            max_concurrent_colab,
            state: Mutex::new(ConcurrencyState::default()),
        }
    }

    /// Configured default maximum concurrent in-flight requests per local server.
    #[must_use]
    pub fn max_concurrent(&self) -> usize {
        self.max_concurrent
    }

    /// Configured maximum concurrent in-flight requests for Colab.
    #[must_use]
    pub fn max_concurrent_colab(&self) -> usize {
        self.max_concurrent_colab
    }

    /// Current in-flight request count for local endpoint `base_url`.
    #[must_use]
    pub fn in_flight_count(&self, base_url: &str) -> usize {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .local_in_flight
            .get(base_url)
            .copied()
            .unwrap_or(0)
    }

    /// Total in-flight requests across all local LLM endpoints.
    #[must_use]
    pub fn local_in_flight_total(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .local_in_flight
            .values()
            .copied()
            .sum()
    }

    /// Current in-flight request count for Colab.
    #[must_use]
    pub fn colab_in_flight_count(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .colab_in_flight
    }

    /// Atomic snapshot of active local and Colab slot occupancy.
    #[must_use]
    pub fn snapshot(&self) -> ProviderSlotSnapshot {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let local_in_flight = guard.local_in_flight.values().copied().sum();
        ProviderSlotSnapshot {
            local_in_flight,
            colab_in_flight: guard.colab_in_flight,
            max_concurrent: self.max_concurrent.min(self.max_concurrent_colab),
            max_concurrent_local: self.max_concurrent,
            max_concurrent_colab: self.max_concurrent_colab,
        }
    }

    /// Returns `true` when `base_url` is below `self.max_concurrent`.
    #[must_use]
    pub fn is_available(&self, base_url: &str) -> bool {
        self.is_available_with_limit(base_url, self.max_concurrent)
    }

    /// Returns `true` when `base_url` is below `max_concurrent`.
    #[must_use]
    pub fn is_available_with_limit(&self, base_url: &str, max_concurrent: usize) -> bool {
        self.in_flight_count(base_url) < max_concurrent
    }

    /// Returns `true` when Colab is below `self.max_concurrent_colab`.
    #[must_use]
    pub fn is_colab_available(&self) -> bool {
        self.is_colab_available_with_limit(self.max_concurrent_colab)
    }

    /// Returns `true` when Colab is below `max_concurrent`.
    #[must_use]
    pub fn is_colab_available_with_limit(&self, max_concurrent: usize) -> bool {
        self.colab_in_flight_count() < max_concurrent
    }

    /// Try to acquire an in-flight slot for `base_url` using `self.max_concurrent`.
    /// Returns `None` when saturated.
    pub fn try_acquire(self: &Arc<Self>, base_url: &str) -> Option<LocalConcurrencyPermit> {
        self.try_acquire_with_limit(base_url, self.max_concurrent)
    }

    /// Try to acquire an in-flight slot for `base_url` enforcing a dynamic `max_concurrent` limit.
    /// Returns `None` when saturated (or when `max_concurrent == 0`).
    pub fn try_acquire_with_limit(
        self: &Arc<Self>,
        base_url: &str,
        max_concurrent: usize,
    ) -> Option<LocalConcurrencyPermit> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let count = guard.local_in_flight.get(base_url).copied().unwrap_or(0);
        if count >= max_concurrent {
            return None;
        }
        guard.local_in_flight.insert(base_url.to_owned(), count + 1);
        Some(LocalConcurrencyPermit {
            tracker: Arc::clone(self),
            kind: ConcurrencyPermitKind::Local(base_url.to_owned()),
        })
    }

    /// Reserve across all local endpoints before persisting an automatic delegate.
    pub(crate) fn reserve_local_delegate(
        self: &Arc<Self>,
        base_url: &str,
        limit: usize,
    ) -> Option<LocalConcurrencyPermit> {
        let mut guard = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.local_in_flight.values().sum::<usize>() >= limit
            || guard.local_in_flight.get(base_url).copied().unwrap_or_default() >= self.max_concurrent
        {
            return None;
        }
        *guard.local_in_flight.entry(base_url.to_owned()).or_default() += 1;
        Some(LocalConcurrencyPermit {
            tracker: Arc::clone(self),
            kind: ConcurrencyPermitKind::Local(base_url.to_owned()),
        })
    }

    /// Try to acquire the global Colab in-flight work slot using `self.max_concurrent_colab`.
    /// Returns `None` when saturated.
    pub fn try_acquire_colab(self: &Arc<Self>) -> Option<LocalConcurrencyPermit> {
        self.try_acquire_colab_with_limit(self.max_concurrent_colab)
    }

    /// Try to acquire the global Colab in-flight work slot enforcing `max_concurrent`.
    /// Returns `None` when saturated (or when `max_concurrent == 0`).
    pub fn try_acquire_colab_with_limit(
        self: &Arc<Self>,
        max_concurrent: usize,
    ) -> Option<LocalConcurrencyPermit> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.colab_in_flight >= max_concurrent {
            return None;
        }
        guard.colab_in_flight += 1;
        Some(LocalConcurrencyPermit {
            tracker: Arc::clone(self),
            kind: ConcurrencyPermitKind::Colab,
        })
    }
}

#[derive(Debug)]
enum ConcurrencyPermitKind {
    Local(String),
    Colab,
}

/// RAII permit that releases a local or Colab concurrency slot when dropped
/// (on success, error, timeout, or panic unwind).
#[derive(Debug)]
pub struct LocalConcurrencyPermit {
    tracker: Arc<LocalConcurrencyTracker>,
    kind: ConcurrencyPermitKind,
}

impl Drop for LocalConcurrencyPermit {
    fn drop(&mut self) {
        let mut guard = self
            .tracker
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match &self.kind {
            ConcurrencyPermitKind::Local(base_url) => {
                if let Some(count) = guard.local_in_flight.get_mut(base_url) {
                    if *count <= 1 {
                        guard.local_in_flight.remove(base_url);
                    } else {
                        *count -= 1;
                    }
                }
            }
            ConcurrencyPermitKind::Colab => {
                guard.colab_in_flight = guard.colab_in_flight.saturating_sub(1);
            }
        }
    }
}

/// Injectable Colab availability & CU-budget checker.
pub trait ColabAvailabilityChecker: Send + Sync {
    fn is_colab_available(&self) -> bool;
    fn endpoint_available(&self, _url:&str) -> bool {
        self.is_colab_available()
    }
}

/// Injectable cloud auto-provider selector (`gemini` / `claude` / `codex`).
pub trait CloudAutoSelector: Send + Sync {
    fn select_cloud(&self) -> Result<(String, Option<String>), &'static str>;
}

/// Endpoint candidate descriptor used by [`resolve_auto_route_with_policy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoRouteEndpoint {
    pub provider: String,
    pub base_url: String,
    pub model: String,
}

/// Resolved target selected by [`resolve_auto_route_with_policy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoRouteTarget {
    Local {
        provider: String,
        base_url: String,
        model: String,
    },
    Colab {
        base_url: String,
        model: String,
    },
    Cloud {
        provider: String,
        model: Option<String>,
    },
}

mod delegate;
mod policy;
pub use delegate::*;
pub use policy::*;

#[cfg(test)]
mod tests;
