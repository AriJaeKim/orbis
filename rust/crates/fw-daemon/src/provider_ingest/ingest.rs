use super::discovery::*;
use super::*;
use chrono::{DateTime, Utc};
use fw_core::json::{Limits, parse_strict};
use fw_core::secrets::{REDACTED, redact_string};
use fw_http_proto::SCHEMA_VERSION;
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub(super) const ANTHROPIC_API_VERSION: &str = "2023-06-01";

pub(super) fn build_models_url(base_url: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    if trimmed.ends_with("/models") {
        trimmed.to_owned()
    } else if trimmed.ends_with("/v1")
        || trimmed.ends_with("/v1beta")
        || trimmed.ends_with("/openai/v1")
    {
        format!("{trimmed}/models")
    } else {
        format!("{trimmed}/v1/models")
    }
}

pub(super) fn build_completion_url(kind: CustomProviderKind, base_url: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    match kind {
        CustomProviderKind::AnthropicCompatible => {
            if trimmed.ends_with("/messages") {
                trimmed.to_owned()
            } else if trimmed.ends_with("/v1") {
                format!("{trimmed}/messages")
            } else {
                format!("{trimmed}/v1/messages")
            }
        }
        _ => {
            if trimmed.ends_with("/chat/completions") {
                trimmed.to_owned()
            } else if trimmed.ends_with("/v1")
                || trimmed.ends_with("/v1beta")
                || trimmed.ends_with("/openai/v1")
            {
                format!("{trimmed}/chat/completions")
            } else {
                format!("{trimmed}/v1/chat/completions")
            }
        }
    }
}

pub(super) fn build_auth_headers(
    kind: CustomProviderKind,
    secret: Option<&str>,
) -> Vec<(String, String)> {
    let mut headers = Vec::new();
    match kind {
        CustomProviderKind::AnthropicCompatible => {
            headers.push((
                "anthropic-version".to_owned(),
                ANTHROPIC_API_VERSION.to_owned(),
            ));
            if let Some(key) = secret {
                headers.push(("x-api-key".to_owned(), key.to_owned()));
            }
        }
        _ => {
            if let Some(key) = secret {
                headers.push(("Authorization".to_owned(), format!("Bearer {key}")));
            }
        }
    }
    headers
}

fn scrub_error(raw: &str, active_secret: Option<&str>) -> String {
    let mut cleaned = raw.replace(['\r', '\n'], " ");
    if let Some(secret) = active_secret
        && !secret.is_empty()
    {
        cleaned = cleaned.replace(secret, REDACTED);
    }
    let redacted = redact_string(&cleaned);
    if redacted.len() > MAX_PROBE_ERROR_LEN {
        let mut end = MAX_PROBE_ERROR_LEN;
        while !redacted.is_char_boundary(end) && end > 0 {
            end -= 1;
        }
        redacted[..end].to_owned()
    } else {
        redacted
    }
}

fn build_speed_probe_body(kind: CustomProviderKind, model_id: &str) -> Vec<u8> {
    match kind {
        CustomProviderKind::AnthropicCompatible => serde_json::to_vec(&json!({
            "model": model_id,
            "max_tokens": 16,
            "messages": [{"role": "user", "content": "Reply with OK"}]
        }))
        .expect("static JSON"),
        _ => serde_json::to_vec(&json!({
            "model": model_id,
            "max_tokens": 16,
            "temperature": 0,
            "stream": false,
            "messages": [{"role": "user", "content": "Reply with OK"}]
        }))
        .expect("static JSON"),
    }
}

fn build_tools_probe_body(kind: CustomProviderKind, model_id: &str) -> Vec<u8> {
    match kind {
        CustomProviderKind::AnthropicCompatible => serde_json::to_vec(&json!({
            "model": model_id,
            "max_tokens": 8,
            "tools": [{
                "name": "ping",
                "description": "No-op probe tool",
                "input_schema": {"type": "object", "properties": {}}
            }],
            "messages": [{"role": "user", "content": "Reply OK"}]
        }))
        .expect("static JSON"),
        _ => serde_json::to_vec(&json!({
            "model": model_id,
            "max_tokens": 8,
            "temperature": 0,
            "stream": false,
            "tools": [{
                "type": "function",
                "function": {
                    "name": "ping",
                    "description": "No-op probe tool",
                    "parameters": {"type": "object", "properties": {}}
                }
            }],
            "tool_choice": "auto",
            "messages": [{"role": "user", "content": "Reply OK"}]
        }))
        .expect("static JSON"),
    }
}

fn build_json_mode_probe_body(kind: CustomProviderKind, model_id: &str) -> Option<Vec<u8>> {
    match kind {
        CustomProviderKind::AnthropicCompatible => None,
        _ => Some(
            serde_json::to_vec(&json!({
                "model": model_id,
                "max_tokens": 16,
                "temperature": 0,
                "stream": false,
                "response_format": {"type": "json_object"},
                "messages": [{"role": "user", "content": "Return {\"ok\":true}"}]
            }))
            .expect("static JSON"),
        ),
    }
}

#[path = "profiling.rs"]
mod profiling;
use profiling::probe_single_model;

/// Run bounded model capability ingestion for a configured custom provider and persist
/// the resulting profiles back into `<state_dir>/custom-providers.json`.
pub fn ingest_provider_models(
    store: &CustomProviderStore,
    req: ProviderIngestRequest,
    transport: &dyn ProviderIngestTransport,
    secrets: &dyn SecretLookup,
    now: DateTime<Utc>,
) -> Result<ProviderIngestReport, ProviderIngestError> {
    let default_drift = crate::model_drift::ModelDriftStore::new(store.state_dir());
    ingest_provider_models_with_drift(
        store,
        req,
        transport,
        secrets,
        Some(&default_drift),
        None,
        now,
    )
}

/// Same as [`ingest_provider_models`], wired to an explicit [`crate::model_drift::ModelDriftStore`]
/// and [`crate::sse::EventBus`] so live discovery emits deduplicated catalog drift notifications.
pub(crate) fn ingest_provider_models_with_drift(
    store: &CustomProviderStore,
    req: ProviderIngestRequest,
    transport: &dyn ProviderIngestTransport,
    secrets: &dyn SecretLookup,
    drift: Option<&crate::model_drift::ModelDriftStore>,
    events: Option<&crate::sse::EventBus>,
    now: DateTime<Utc>,
) -> Result<ProviderIngestReport, ProviderIngestError> {
    validate_custom_provider_id(&req.provider_id)?;
    if crate::estop::active(store.state_dir()) {
        return Err(ProviderIngestError::EstopActive);
    }

    let (cap, provided_models) = match (req.sample_models, req.model_ids) {
        (Some(SampleModelsSpec::Models(_)), Some(_)) => {
            return Err(ProviderIngestError::InvalidInput(
                "conflicting_model_selection",
            ));
        }
        (Some(SampleModelsSpec::Limit(n)), maybe_ids) => {
            if !(1..=MAX_INGEST_SAMPLE_MODELS).contains(&n) {
                return Err(ProviderIngestError::InvalidInput(
                    "sample_models_out_of_range",
                ));
            }
            if let Some(ref ids) = maybe_ids
                && (ids.is_empty() || ids.len() > MAX_INGEST_SAMPLE_MODELS)
            {
                return Err(ProviderIngestError::InvalidInput(
                    "sample_models_out_of_range",
                ));
            }
            (n, maybe_ids)
        }
        (Some(SampleModelsSpec::Models(ids)), None) => {
            if ids.is_empty() || ids.len() > MAX_INGEST_SAMPLE_MODELS {
                return Err(ProviderIngestError::InvalidInput(
                    "sample_models_out_of_range",
                ));
            }
            (ids.len(), Some(ids))
        }
        (None, Some(ids)) => {
            if ids.is_empty() || ids.len() > MAX_INGEST_SAMPLE_MODELS {
                return Err(ProviderIngestError::InvalidInput(
                    "sample_models_out_of_range",
                ));
            }
            (ids.len(), Some(ids))
        }
        (None, None) => (MAX_INGEST_SAMPLE_MODELS, None),
    };

    let record = store
        .get(&req.provider_id)?
        .ok_or(ProviderIngestError::NotFound)?;

    let secret = record
        .api_key_env
        .as_deref()
        .filter(|env_name| validate_api_key_env(env_name).is_ok())
        .and_then(|env_name| secrets.lookup(env_name));

    let (model_source, hints, discovered_count, skipped_denied_count) =
        if let Some(raw_ids) = provided_models {
            let mut seen = BTreeSet::new();
            let mut hints = Vec::new();
            for raw in raw_ids {
                let trimmed = raw.trim();
                validate_model_id(trimmed)?;
                if seen.insert(trimmed.to_owned()) {
                    hints.push(ModelDiscoveryHint {
                        id: trimmed.to_owned(),
                        ..ModelDiscoveryHint::default()
                    });
                }
            }
            let total = hints.len();
            ("provided_ids", hints, total, 0)
        } else {
            if record.base_url.is_empty() {
                return Err(ProviderIngestError::InvalidInput(
                    "provider_missing_base_url",
                ));
            }
            let models_url = build_models_url(&record.base_url);
            let models_req = TransportRequest {
                method: HttpMethod::Get,
                url: models_url,
                headers: build_auth_headers(record.kind, secret.as_deref()),
                body: Vec::new(),
                timeout: DEFAULT_PROBE_TIMEOUT,
                max_response_bytes: MAX_TRANSPORT_RESPONSE_BYTES,
            };
            let resp = transport.execute(&models_req).map_err(|e| {
                ProviderIngestError::UpstreamFailed(scrub_error(&e.to_string(), secret.as_deref()))
            })?;
            if !(200..=299).contains(&resp.status) {
                return Err(ProviderIngestError::UpstreamFailed(format!(
                    "models_http_{}",
                    resp.status
                )));
            }
            let (discovered, skipped_denied) = extract_models_from_response(&resp.body)?;
            let total = discovered.len();
            ("endpoint_models", discovered, total, skipped_denied)
        };

    if req.run_speed_probe && record.base_url.is_empty() {
        return Err(ProviderIngestError::InvalidInput(
            "provider_missing_base_url",
        ));
    }

    store
        .registry
        .ingest_discovered_models(
            &record.id,
            hints.iter().map(|h| {
                (
                    h.id.as_str(),
                    crate::model_registry::Capabilities {
                        context_window_tokens: h.context_window,
                        supports_tools: h.supports_tools,
                        supports_vision: h.supports_vision,
                        supports_reasoning_effort: h.supports_reasoning_effort,
                        max_output_tokens: h.max_output_tokens,
                        supports_prompt_cache: h.supports_prompt_cache,
                    },
                )
            }),
            now,
        )
        .map_err(|_| ProviderIngestError::StoreUnavailable)?;
    let now_str = now.to_rfc3339();
    let profiles: Vec<IngestedModelProfile> = hints
        .iter()
        .take(cap)
        .map(|hint| {
            probe_single_model(
                &store.registry,
                &record,
                hint,
                req.run_speed_probe,
                secret.as_deref(),
                transport,
                &now_str,
            )
        })
        .collect::<Result<_, _>>()?;

    let updated = store.record_ingested_models(&record.id, profiles.clone(), now)?;
    if let Some(drift_store) = drift {
        let observations: Vec<crate::model_drift::CatalogObservation> = hints
            .iter()
            .map(|h| crate::model_drift::CatalogObservation {
                provider: record.id.clone(),
                model_id: h.id.clone(),
                observed_efforts: h.raw_observed_efforts.clone(),
                observed_options: h.observed_options.clone(),
            })
            .collect();
        // Fail-safe: catalog drift persistence or hook delivery must never break ingestion.
        let _ = drift_store.observe_catalog_models(&observations, now, events);
    }
    let view = updated.to_view(secrets);

    Ok(ProviderIngestReport {
        schema_version: SCHEMA_VERSION,
        provider_id: view.id.clone(),
        kind: view.kind,
        base_url: view.base_url.clone(),
        api_key_env: view.api_key_env.clone(),
        api_key_present: view.api_key_present,
        api_key_status: view.api_key_status,
        model_source,
        sample_models_cap: cap,
        run_speed_probe: req.run_speed_probe,
        discovered_count,
        ingested_count: profiles.len(),
        skipped_denied_count,
        ingested_at: now_str,
        ingested_models: profiles,
        provider: view,
    })
}
