impl ModelCatalogProbe for LocalProbe {
    fn providers(&self) -> Vec<String> {
        let mut ids: Vec<_> = PROVIDERS.iter().map(|id| (*id).to_owned()).collect();
        ids.extend(
            self.runtimes
                .keys()
                .filter(|id| !PROVIDERS.contains(&id.as_str()))
                .cloned(),
        );
        let mut extra = Vec::new();
        let caches = self.t3_home.join("caches");
        if crate::storage::verify_dir_no_reparse(&caches).is_err() {
            return ids;
        }
        for entry in std::fs::read_dir(caches).into_iter().flatten().flatten() {
            if !entry.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let path = entry.path();
            let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if path.extension().is_none_or(|ext| ext != "json")
                || ids.iter().any(|p| p == id)
                || id.is_empty()
                || id.contains(['/', '\\', ':'])
                || self.t3_quota.codex_api_instance_id() == Some(id)
            {
                continue;
            }
            if let Some(record) = read_json(&path)
                && record["instanceId"] == id
                && project_t3(&record).is_some()
            {
                extra.push(id.to_owned());
            }
        }
        extra.sort();
        ids.extend(extra);
        ids
    }

    fn discover(&self, provider: &str, refresh: bool) -> Option<ProviderDiscovery> {
        if let Some(url) = self.runtimes.get(provider) {
            if !self.probe_runtimes {
                return None;
            }
            return local_catalog(url);
        }
        let cache_id = match provider {
            fw_core::providers::CODEX_API => self.t3_quota.codex_api_instance_id()?,
            "codex" => self.t3_quota.provider_instance_id("codex"),
            "claudeAgent" => self.t3_quota.provider_instance_id("claude"),
            "antigravity" => self.t3_quota.provider_instance_id("gemini"),
            _ => provider,
        };
        // Instance IDs are configuration values, never paths or alternate streams.
        if !fw_core::t3_instances::is_valid_t3_cache_instance_id(cache_id) {
            return None;
        }
        let record_path = self.t3_home.join("caches").join(format!("{cache_id}.json"));
        // Codex keeps its own validated catalog. A T3 record that was never written
        // says nothing about it. A record that exists but fails validation still does.
        let missing = provider == "codex"
            && matches!(crate::storage::regular_exists_no_follow(&record_path), Ok(false));
        let cached = if missing {
            None
        } else {
            let record = read_json(&record_path)?;
            if !fw_core::t3_instances::t3_cache_record_matches_instance(&record, cache_id) {
                return None;
            }
            Some(project_t3(&record)?)
        };
        if provider != "codex" {
            return cached;
        }
        let path = self.codex_home.join("models_cache.json");
        let mut previous = codex_catalog(&path);
        if refresh
            && let Some(mut updated) = refresh_codex(&self.t3_quota, &path)
            && previous
                .as_ref()
                .is_none_or(|old| old.fetched_at < updated.fetched_at)
        {
            updated.live = true;
            previous = Some(updated);
        }
        match (previous, cached) {
            (Some(codex), Some(t3)) => {
                let (mut current, other) = if codex.live || codex.fetched_at > t3.fetched_at {
                    (codex, t3)
                } else {
                    (t3, codex)
                };
                // Keep current membership and metadata. The two clients can
                // advertise complementary reasoning levels for the same model.
                // Drift still tracks the raw observation from the current source.
                let offers: std::collections::BTreeMap<_, _> = other.models.into_iter()
                    .map(|m| (m.id.to_ascii_lowercase(), m.supported_effort_levels))
                    .collect();
                for model in &mut current.models {
                    if let Some(levels) = offers.get(&model.id.to_ascii_lowercase()) {
                        for level in levels {
                            if !model.supported_effort_levels.contains(level) {
                                model.supported_effort_levels.push(level.clone());
                            }
                        }
                    }
                }
                Some(current)
            }
            (codex, t3) => codex.or(t3),
        }
    }
}

/// Handle `GET /v1/models/catalog` (`refresh = false`) or
/// `POST /v1/models/refresh` (`refresh = true`) using an injectable probe.
pub fn handle_request(probe: &impl ModelCatalogProbe, refresh: bool, body: &[u8]) -> Response {
    discover(probe, refresh, body, None, Utc::now())
}

pub(crate) fn discover(
    probe: &impl ModelCatalogProbe,
    refresh: bool,
    body: &[u8],
    models: Option<&crate::model_registry::ModelRegistry>,
    now: DateTime<Utc>,
) -> Response {
    discover_with_drift(probe, refresh, body, models, None, None, now)
}

struct DiscoveryOutcome {
    payload: Value,
    discovered: Vec<(String, String, crate::model_registry::Capabilities)>,
    drift_observations: Vec<crate::model_drift::CatalogObservation>,
    invalid_provider: bool,
    selected: Option<String>,
}

fn collect_discovery(
    probe: &impl ModelCatalogProbe,
    refresh: bool,
    body: &[u8],
    collect_models: bool,
    collect_drift: bool,
) -> Result<DiscoveryOutcome, Response> {
    let ids = probe.providers();
    let mut selected = None;
    if refresh && !body.is_empty() {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields, untagged)]
        enum Selection {
            One { provider: String },
            All {},
        }
        match serde_json::from_slice::<Selection>(body) {
            Ok(Selection::All {}) => (),
            Ok(Selection::One { provider }) if ids.contains(&provider) => {
                selected = Some(provider);
            }
            _ => return Err(error(400, "invalid_request")),
        }
    }
    let mut discovered = Vec::new();
    let mut drift_observations = Vec::new();
    let mut invalid_provider = false;
    let providers: Vec<Value> = ids
        .iter()
        .map(|provider| {
            let should_refresh = refresh && selected.as_ref().is_none_or(|id| id == provider);
            match probe.discover(provider, should_refresh) {
                Some(d) => {
                    let mut allowed_models: Vec<DiscoveredModel> = d
                        .models
                        .into_iter()
                        .filter(|m| !is_denied_model(&m.id))
                        .collect();
                    if collect_drift {
                        drift_observations.extend(allowed_models.iter().map(|m| {
                            crate::model_drift::CatalogObservation {
                                provider: provider.clone(),
                                model_id: m.id.clone(),
                                observed_efforts: m
                                    .raw_observed_efforts
                                    .clone()
                                    .unwrap_or_else(|| m.supported_effort_levels.clone()),
                                observed_options: m.option_keys.clone(),
                            }
                        }));
                    }
                    reconcile(&mut allowed_models);
                    if collect_models && !allowed_models.is_empty() {
                        if !crate::model_registry::valid_id(provider) {
                            invalid_provider = true;
                        } else {
                            discovered.extend(allowed_models.iter().map(|m| {
                                let mut caps = m.capabilities.clone();
                                if provider == "antigravity" && m.id == "gemini-helium" {
                                    caps.context_window_tokens.get_or_insert(1_000_000);
                                    caps.max_output_tokens.get_or_insert(65_536);
                                    caps.supports_vision.get_or_insert(true);
                                }
                                if !m.supported_effort_levels.is_empty() {
                                    caps.supports_reasoning_effort.get_or_insert(true);
                                }
                                (provider.clone(), m.id.clone(), caps)
                            }));
                        }
                    }
                    json!({
                        "provider": provider,
                        "available": true,
                        "source": if d.live { "live_probe" } else { "cached" },
                        "fetched_at": d.fetched_at,
                        "models": allowed_models.iter().map(|model| {
                            let mut row = json!(model);
                            crate::model_registry::apply_model_options(&model.id, &mut row);
                            row
                        }).collect::<Vec<_>>(),
                    })
                }
                None => json!({
                    "provider": provider,
                    "available": false,
                    "source": "unavailable",
                    "fetched_at": null,
                    "models": [],
                }),
            }
        })
        .collect();
    Ok(DiscoveryOutcome {
        payload: json!({
            "schema_version": SCHEMA_VERSION,
            "providers": providers,
        }),
        discovered,
        drift_observations,
        invalid_provider,
        selected,
    })
}

fn commit_discovery(
    outcome: DiscoveryOutcome,
    refresh: bool,
    models: Option<&crate::model_registry::ModelRegistry>,
    drift: Option<&crate::model_drift::ModelDriftStore>,
    events: Option<&crate::sse::EventBus>,
    now: DateTime<Utc>,
) -> Result<Value, Response> {
    // Commit valid discoveries even when a different provider was invalid.
    let failed = !outcome.discovered.is_empty()
        && models.is_some_and(|store| {
            store
                .ingest_catalog(
                    outcome
                        .discovered
                        .iter()
                        .map(|(provider, id, caps)| (provider.as_str(), id.as_str(), caps.clone())),
                    now,
                )
                .is_err()
        });
    if failed || outcome.invalid_provider {
        return Err(error(503, "model_registry_unavailable"));
    }
    // Fail-safe: catalog drift detection, SSE emission, and webhook triggers
    // never fail the catalog response.
    if let Some(drift_store) = drift
        && !outcome.drift_observations.is_empty()
    {
        let _ = drift_store.observe_catalog_models(&outcome.drift_observations, now, events);
    }
    // Refresh can spend at most one registry probe. Cached GETs never invoke
    // a runner. Probe failures leave evidence pending and the catalog usable.
    if refresh && let Some(store) = models {
        let _ = store.probe_pending(outcome.selected.as_deref(), now);
    }
    Ok(outcome.payload)
}

pub(crate) fn discover_with_drift(
    probe: &impl ModelCatalogProbe,
    refresh: bool,
    body: &[u8],
    models: Option<&crate::model_registry::ModelRegistry>,
    drift: Option<&crate::model_drift::ModelDriftStore>,
    events: Option<&crate::sse::EventBus>,
    now: DateTime<Utc>,
) -> Response {
    let outcome = match collect_discovery(probe, refresh, body, models.is_some(), drift.is_some()) {
        Ok(outcome) => outcome,
        Err(resp) => return resp,
    };
    match commit_discovery(outcome, refresh, models, drift, events, now) {
        Ok(payload) => json_response(200, &payload),
        Err(resp) => resp,
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "each argument is a separate optional store or request field"
)]
pub(crate) fn respond(
    refresh: bool,
    body: &[u8],
    t3_quota: &T3QuotaConfig,
    registry: &Value,
    models: Option<&crate::model_registry::ModelRegistry>,
    drift: Option<&crate::model_drift::ModelDriftStore>,
    events: Option<&crate::sse::EventBus>,
    now: DateTime<Utc>,
) -> Response {
    let Some(mut probe) = LocalProbe::from_env() else {
        return error(503, "home_unavailable");
    };
    probe.t3_quota = t3_quota.clone();
    probe.runtimes = runtime_urls(registry);
    let key = CatalogCacheKey::from_probe(&probe);
    let cold_probe = probe.without_runtime_probes();
    ModelCatalogCache::global().respond_with_probes(
        key,
        &cold_probe,
        probe,
        ProbeContext {
            refresh,
            body,
            models,
            drift,
            events,
            now,
        },
    )
}
