use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

const MODEL_CATALOG_CACHE_TTL_SECS: u64 = 30;
const MAX_CATALOG_CACHE_ENTRIES: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct CatalogCacheKey {
    t3_home: PathBuf,
    codex_home: PathBuf,
    provider_instance_ids: std::collections::BTreeMap<String, String>,
    runtimes: std::collections::BTreeMap<String, String>,
}

impl CatalogCacheKey {
    fn from_probe(probe: &LocalProbe) -> Self {
        Self {
            t3_home: probe.t3_home.clone(),
            codex_home: probe.codex_home.clone(),
            provider_instance_ids: probe.t3_quota.provider_instance_ids.clone(),
            runtimes: probe.runtimes.clone(),
        }
    }
}

struct CatalogCacheEntry {
    snapshot: Option<Value>,
    cached_at: Option<Instant>,
    in_flight: bool,
    version: u64,
}

struct CatalogInFlightGuard {
    entries: Arc<Mutex<HashMap<CatalogCacheKey, CatalogCacheEntry>>>,
    key: CatalogCacheKey,
}

impl Drop for CatalogInFlightGuard {
    fn drop(&mut self) {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = guard.get_mut(&self.key) {
            entry.in_flight = false;
        }
    }
}

static MODEL_CATALOG_CACHE: OnceLock<ModelCatalogCache> = OnceLock::new();

pub(crate) struct ModelCatalogCache {
    entries: Arc<Mutex<HashMap<CatalogCacheKey, CatalogCacheEntry>>>,
    ttl: Duration,
}

impl ModelCatalogCache {
    pub(crate) fn new(ttl: Duration) -> Self {
        Self {
            entries: Arc::new(Mutex::new(HashMap::new())),
            ttl,
        }
    }

    pub(crate) fn global() -> &'static Self {
        MODEL_CATALOG_CACHE
            .get_or_init(|| Self::new(Duration::from_secs(MODEL_CATALOG_CACHE_TTL_SECS)))
    }

    fn store_fresh(&self, key: &CatalogCacheKey, payload: Value) {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.len() >= MAX_CATALOG_CACHE_ENTRIES && !guard.contains_key(key) {
            guard.retain(|_, entry| entry.in_flight);
        }
        let entry = guard.entry(key.clone()).or_insert(CatalogCacheEntry {
            snapshot: None,
            cached_at: None,
            in_flight: false,
            version: 0,
        });
        entry.snapshot = Some(payload);
        entry.cached_at = Some(Instant::now());
        entry.version = entry.version.wrapping_add(1);
    }

    fn spawn_refresh<P>(
        &self,
        key: CatalogCacheKey,
        expected_version: u64,
        probe: P,
        models: Option<crate::model_registry::ModelRegistry>,
        drift: Option<crate::model_drift::ModelDriftStore>,
        events: Option<crate::sse::EventBus>,
    ) where
        P: ModelCatalogProbe + Send + 'static,
    {
        let entries = Arc::clone(&self.entries);
        let in_flight_guard = CatalogInFlightGuard {
            entries: Arc::clone(&entries),
            key: key.clone(),
        };
        let _ = std::thread::Builder::new()
            .name("fw-model-catalog-refresh".into())
            .spawn(move || {
                let _guard = in_flight_guard;
                let response = discover_with_drift(
                    &probe,
                    false,
                    b"",
                    models.as_ref(),
                    drift.as_ref(),
                    events.as_ref(),
                    Utc::now(),
                );
                if response.status == 200
                    && let Ok(payload) = serde_json::from_slice::<Value>(&response.body)
                {
                    let mut guard = entries
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(entry) = guard.get_mut(&key)
                        && entry.version == expected_version
                    {
                        entry.snapshot = Some(payload);
                        entry.cached_at = Some(Instant::now());
                        entry.version = entry.version.wrapping_add(1);
                    }
                }
            });
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn respond_with_probes<P>(
        &self,
        key: CatalogCacheKey,
        cold_probe: &P,
        refresh_probe: P,
        refresh: bool,
        body: &[u8],
        models: Option<&crate::model_registry::ModelRegistry>,
        drift: Option<&crate::model_drift::ModelDriftStore>,
        events: Option<&crate::sse::EventBus>,
        now: DateTime<Utc>,
    ) -> Response
    where
        P: ModelCatalogProbe + Send + 'static,
    {
        if refresh {
            let response =
                discover_with_drift(&refresh_probe, true, body, models, drift, events, now);
            if response.status == 200
                && let Ok(payload) = serde_json::from_slice::<Value>(&response.body)
            {
                self.store_fresh(&key, payload);
            }
            return response;
        }

        let (cached_payload, spawn_version) = {
            let mut guard = self
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match guard.get_mut(&key) {
                Some(entry) if entry.snapshot.is_some() => {
                    let fresh = entry.cached_at.is_some_and(|at| at.elapsed() < self.ttl);
                    let spawn_version = if !fresh && !entry.in_flight {
                        entry.in_flight = true;
                        Some(entry.version)
                    } else {
                        None
                    };
                    (entry.snapshot.clone(), spawn_version)
                }
                _ => (None, None),
            }
        };

        if let Some(payload) = cached_payload {
            if let Some(version) = spawn_version {
                self.spawn_refresh(
                    key,
                    version,
                    refresh_probe,
                    models.cloned(),
                    drift.cloned(),
                    events.cloned(),
                );
            }
            return json_response(200, &payload);
        }

        // Cold miss: serve disk-only catalog snapshot with zero synchronous local runtime probes
        // and zero synchronous registry/drift writes, then trigger single-flight background refresh.
        let response = discover_with_drift(cold_probe, false, body, None, None, None, now);
        let spawn_version = {
            let mut guard = self
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.len() >= MAX_CATALOG_CACHE_ENTRIES && !guard.contains_key(&key) {
                guard.retain(|_, entry| entry.in_flight);
            }
            let entry = guard.entry(key.clone()).or_insert(CatalogCacheEntry {
                snapshot: None,
                cached_at: None,
                in_flight: false,
                version: 0,
            });
            if entry.snapshot.is_none()
                && response.status == 200
                && let Ok(payload) = serde_json::from_slice::<Value>(&response.body)
            {
                entry.snapshot = Some(payload);
            }
            if !entry.in_flight {
                entry.in_flight = true;
                Some(entry.version)
            } else {
                None
            }
        };
        if let Some(version) = spawn_version {
            self.spawn_refresh(
                key,
                version,
                refresh_probe,
                models.cloned(),
                drift.cloned(),
                events.cloned(),
            );
        }
        response
    }
}

#[cfg(test)]
mod cache_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[derive(Clone)]
    struct CountingCatalogProbe {
        runtime_probes: Arc<AtomicUsize>,
        total_discovers: Arc<AtomicUsize>,
        allow_runtimes: bool,
        model_id: String,
        panic_on_discover: Arc<AtomicBool>,
    }

    impl ModelCatalogProbe for CountingCatalogProbe {
        fn providers(&self) -> Vec<String> {
            vec![
                "codex".into(),
                "ollama".into(),
                "bonsai".into(),
                "qwen4".into(),
                "llama.cpp".into(),
            ]
        }

        fn discover(&self, provider: &str, refresh: bool) -> Option<ProviderDiscovery> {
            if self.panic_on_discover.load(Ordering::SeqCst) {
                panic!("simulated catalog probe panic");
            }
            self.total_discovers.fetch_add(1, Ordering::SeqCst);
            if matches!(provider, "ollama" | "bonsai" | "qwen4" | "llama.cpp") {
                if !self.allow_runtimes {
                    return None;
                }
                self.runtime_probes.fetch_add(1, Ordering::SeqCst);
                return Some(ProviderDiscovery {
                    models: vec![DiscoveredModel {
                        sundowned: false,
                        superseded_by: None,
                        id: format!("{provider}-live"),
                        label: format!("{provider}-live"),
                        supported_effort_levels: vec![],
                        tier: None,
                        capabilities: Default::default(),
                        option_keys: vec![],
                        raw_observed_efforts: None,
                    }],
                    fetched_at: Utc::now(),
                    live: true,
                });
            }
            if provider != "codex" {
                return None;
            }
            Some(ProviderDiscovery {
                models: vec![DiscoveredModel {
                    sundowned: false,
                    superseded_by: None,
                    id: self.model_id.clone(),
                    label: self.model_id.clone(),
                    supported_effort_levels: vec!["medium".into()],
                    tier: Some("standard".into()),
                    capabilities: Default::default(),
                    option_keys: vec!["reasoningEffort".into()],
                    raw_observed_efforts: Some(vec!["medium".into()]),
                }],
                fetched_at: Utc::now(),
                live: refresh,
            })
        }
    }

    fn test_key(tag: &str) -> CatalogCacheKey {
        CatalogCacheKey {
            t3_home: PathBuf::from(format!("test-t3-{tag}")),
            codex_home: PathBuf::from(format!("test-codex-{tag}")),
            provider_instance_ids: Default::default(),
            runtimes: [
                ("ollama".into(), "http://127.0.0.1:11434/api/tags".into()),
                ("bonsai".into(), "http://127.0.0.1:8089/v1/models".into()),
                ("qwen4".into(), "http://127.0.0.1:8096/v1/models".into()),
                ("llama.cpp".into(), "http://127.0.0.1:8080/v1/models".into()),
            ]
            .into_iter()
            .collect(),
        }
    }

    #[test]
    fn warm_get_performs_zero_runtime_probes_and_zero_registry_writes_while_refresh_updates() {
        let root = crate::storage::tests::temp_root("catalog-cache-warm");
        let registry = crate::model_registry::ModelRegistry::new(&root);
        let drift = crate::model_drift::ModelDriftStore::new(&root);
        let cache = ModelCatalogCache::new(Duration::from_secs(60));
        let key = test_key("warm");

        let sync_runtime_probes = Arc::new(AtomicUsize::new(0));
        let bg_runtime_probes = Arc::new(AtomicUsize::new(0));
        let sync_discovers = Arc::new(AtomicUsize::new(0));
        let bg_discovers = Arc::new(AtomicUsize::new(0));

        let cold_probe = CountingCatalogProbe {
            runtime_probes: Arc::clone(&sync_runtime_probes),
            total_discovers: Arc::clone(&sync_discovers),
            allow_runtimes: false,
            model_id: "gpt-6.3-astra".into(),
            panic_on_discover: Arc::new(AtomicBool::new(false)),
        };
        let bg_probe = CountingCatalogProbe {
            runtime_probes: Arc::clone(&bg_runtime_probes),
            total_discovers: Arc::clone(&bg_discovers),
            allow_runtimes: true,
            model_id: "gpt-6.3-astra".into(),
            panic_on_discover: Arc::new(AtomicBool::new(false)),
        };

        // Cold GET returns immediately with zero synchronous runtime probes.
        let cold = cache.respond_with_probes(
            key.clone(),
            &cold_probe,
            bg_probe.clone(),
            false,
            b"",
            Some(&registry),
            Some(&drift),
            None,
            Utc::now(),
        );
        assert_eq!(cold.status, 200);
        assert_eq!(sync_runtime_probes.load(Ordering::SeqCst), 0);

        // Wait for single-flight background refresh to populate cache and ingest registry.
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            let done = {
                let guard = cache.entries.lock().unwrap();
                guard
                    .get(&key)
                    .is_some_and(|e| e.cached_at.is_some() && !e.in_flight)
            };
            if done {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(bg_runtime_probes.load(Ordering::SeqCst), 4);
        assert!(!registry.list().unwrap().is_empty());

        let reg_path = root.join("model_registry.json");
        let reg_mtime_before = std::fs::metadata(&reg_path).unwrap().modified().unwrap();
        let sync_before = sync_discovers.load(Ordering::SeqCst);
        let bg_before = bg_discovers.load(Ordering::SeqCst);

        // Warm GET must perform 0 probes, 0 discovers, and 0 registry writes.
        let warm = cache.respond_with_probes(
            key.clone(),
            &cold_probe,
            bg_probe,
            false,
            b"",
            Some(&registry),
            Some(&drift),
            None,
            Utc::now(),
        );
        assert_eq!(warm.status, 200);
        assert_eq!(sync_runtime_probes.load(Ordering::SeqCst), 0);
        assert_eq!(sync_discovers.load(Ordering::SeqCst), sync_before);
        assert_eq!(bg_discovers.load(Ordering::SeqCst), bg_before);
        assert_eq!(
            std::fs::metadata(&reg_path).unwrap().modified().unwrap(),
            reg_mtime_before
        );
        let warm_body: Value = serde_json::from_slice(&warm.body).unwrap();
        assert!(
            warm_body["providers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["provider"] == "ollama" && p["available"] == true)
        );

        // POST /v1/models/refresh runs synchronously and updates the cached snapshot.
        let refreshed_probe = CountingCatalogProbe {
            runtime_probes: Arc::clone(&bg_runtime_probes),
            total_discovers: Arc::clone(&bg_discovers),
            allow_runtimes: true,
            model_id: "gpt-6.3-astra-refreshed".into(),
            panic_on_discover: Arc::new(AtomicBool::new(false)),
        };
        let refreshed = cache.respond_with_probes(
            key.clone(),
            &cold_probe,
            refreshed_probe.clone(),
            true,
            b"{}",
            Some(&registry),
            Some(&drift),
            None,
            Utc::now(),
        );
        assert_eq!(refreshed.status, 200);
        assert_eq!(bg_runtime_probes.load(Ordering::SeqCst), 8);
        let refreshed_body: Value = serde_json::from_slice(&refreshed.body).unwrap();
        let codex = refreshed_body["providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["provider"] == "codex")
            .unwrap();
        assert_eq!(codex["models"][0]["id"], "gpt-6.3-astra-refreshed");

        // Next warm GET serves the refreshed snapshot with zero probes.
        let post_refresh_warm = cache.respond_with_probes(
            key,
            &cold_probe,
            refreshed_probe,
            false,
            b"",
            Some(&registry),
            Some(&drift),
            None,
            Utc::now(),
        );
        assert_eq!(post_refresh_warm.status, 200);
        assert_eq!(bg_runtime_probes.load(Ordering::SeqCst), 8);
        let post_body: Value = serde_json::from_slice(&post_refresh_warm.body).unwrap();
        let codex = post_body["providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["provider"] == "codex")
            .unwrap();
        assert_eq!(codex["models"][0]["id"], "gpt-6.3-astra-refreshed");

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn background_refresh_panic_resets_in_flight_guard_cleanly() {
        let cache = ModelCatalogCache::new(Duration::ZERO);
        let key = test_key("panic-recovery");
        let cold_probe = CountingCatalogProbe {
            runtime_probes: Arc::new(AtomicUsize::new(0)),
            total_discovers: Arc::new(AtomicUsize::new(0)),
            allow_runtimes: false,
            model_id: "gpt-6.3-astra".into(),
            panic_on_discover: Arc::new(AtomicBool::new(false)),
        };
        let panicking_probe = CountingCatalogProbe {
            runtime_probes: Arc::new(AtomicUsize::new(0)),
            total_discovers: Arc::new(AtomicUsize::new(0)),
            allow_runtimes: true,
            model_id: "gpt-6.3-astra".into(),
            panic_on_discover: Arc::new(AtomicBool::new(true)),
        };

        let resp = cache.respond_with_probes(
            key.clone(),
            &cold_probe,
            panicking_probe,
            false,
            b"",
            None,
            None,
            None,
            Utc::now(),
        );
        assert_eq!(resp.status, 200);

        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            let cleared = {
                let guard = cache.entries.lock().unwrap();
                guard.get(&key).is_some_and(|e| !e.in_flight)
            };
            if cleared {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!cache.entries.lock().unwrap().get(&key).unwrap().in_flight);

        // Subsequent stale GET spawns a fresh worker and succeeds after the prior panic.
        let healthy_probes = Arc::new(AtomicUsize::new(0));
        let recovery_probe = CountingCatalogProbe {
            runtime_probes: Arc::clone(&healthy_probes),
            total_discovers: Arc::new(AtomicUsize::new(0)),
            allow_runtimes: true,
            model_id: "gpt-recovered".into(),
            panic_on_discover: Arc::new(AtomicBool::new(false)),
        };
        let resp2 = cache.respond_with_probes(
            key.clone(),
            &cold_probe,
            recovery_probe,
            false,
            b"",
            None,
            None,
            None,
            Utc::now(),
        );
        assert_eq!(resp2.status, 200);

        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            let done = {
                let guard = cache.entries.lock().unwrap();
                guard
                    .get(&key)
                    .is_some_and(|e| e.cached_at.is_some() && !e.in_flight)
            };
            if done {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(healthy_probes.load(Ordering::SeqCst), 4);
    }
}
