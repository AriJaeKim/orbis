use super::discovery::*;
use super::*;
use crate::http::SCHEMA_VERSION;
use chrono::{DateTime, Utc};
use fw_core::json::{Limits, parse_strict};
use fw_core::secrets::{REDACTED, redact_string};
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub(super) const ANTHROPIC_API_VERSION: &str = "2023-06-01";

fn build_models_url(base_url: &str) -> String {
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

fn build_completion_url(kind: CustomProviderKind, base_url: &str) -> String {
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

fn build_auth_headers(kind: CustomProviderKind, secret: Option<&str>) -> Vec<(String, String)> {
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

fn inspect_speed_response(body: &[u8]) -> (u64, bool) {
    let limits = Limits {
        max_bytes: MAX_TRANSPORT_RESPONSE_BYTES,
        ..Limits::default()
    };
    let Ok(val) = parse_strict(body, limits) else {
        return (0, false);
    };

    let usage_tokens = val
        .pointer("/usage/completion_tokens")
        .or_else(|| val.pointer("/usage/output_tokens"))
        .and_then(Value::as_u64);

    let thinking_detected = val
        .pointer("/choices/0/message/reasoning_content")
        .or_else(|| val.pointer("/choices/0/message/reasoning"))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
        || val
            .get("content")
            .and_then(Value::as_array)
            .is_some_and(|blocks| {
                blocks
                    .iter()
                    .any(|b| b.get("type").and_then(Value::as_str) == Some("thinking"))
            });

    let completion_tokens = usage_tokens.unwrap_or_else(|| {
        let text = val
            .pointer("/choices/0/message/content")
            .and_then(Value::as_str)
            .or_else(|| val.pointer("/content/0/text").and_then(Value::as_str))
            .unwrap_or("");
        if text.trim().is_empty() {
            0
        } else {
            ((text.len() as u64) / 4).max(1)
        }
    });

    (completion_tokens, thinking_detected)
}

fn probe_single_model(
    record: &CustomProviderRecord,
    hint: &ModelDiscoveryHint,
    run_speed_probe: bool,
    secret: Option<&str>,
    transport: &dyn ProviderIngestTransport,
    now_str: &str,
) -> IngestedModelProfile {
    let mut supports_tools = hint
        .supports_tools
        .unwrap_or_else(|| infer_supports_tools(record.kind, &hint.id));
    let mut supports_json_mode = hint
        .supports_json_mode
        .unwrap_or_else(|| infer_supports_json_mode(record.kind, &hint.id));
    let supports_vision = hint
        .supports_vision
        .unwrap_or_else(|| infer_supports_vision(&hint.id));
    let mut supports_thinking = hint
        .supports_thinking
        .unwrap_or_else(|| infer_supports_thinking(&hint.id));
    let context_window = hint
        .context_window
        .or_else(|| infer_context_window(&hint.id));

    let mut ttft_ms = None;
    let mut tokens_per_sec = None;
    let mut speed_probed = false;
    let mut probe_error = None;

    if run_speed_probe && !record.base_url.is_empty() {
        let completion_url = build_completion_url(record.kind, &record.base_url);
        let headers = build_auth_headers(record.kind, secret);

        // 1. Bounded speed + basic completion probe
        let speed_req = TransportRequest {
            method: HttpMethod::Post,
            url: completion_url.clone(),
            headers: headers.clone(),
            body: build_speed_probe_body(record.kind, &hint.id),
            timeout: DEFAULT_PROBE_TIMEOUT,
            max_response_bytes: MAX_TRANSPORT_RESPONSE_BYTES,
        };
        match transport.execute(&speed_req) {
            Ok(resp) if (200..=299).contains(&resp.status) => {
                speed_probed = true;
                let (tokens, saw_thinking) = inspect_speed_response(&resp.body);
                if saw_thinking {
                    supports_thinking = true;
                }
                if resp.ttft_ms.is_finite() && resp.ttft_ms >= 0.0 {
                    ttft_ms = Some(round_2(resp.ttft_ms));
                }
                if tokens > 0 && resp.total_ms.is_finite() && resp.total_ms > 0.0 {
                    tokens_per_sec = Some(round_2((tokens as f64) / (resp.total_ms / 1000.0)));
                }

                // 2. Bounded tools capability probe
                let tools_req = TransportRequest {
                    method: HttpMethod::Post,
                    url: completion_url.clone(),
                    headers: headers.clone(),
                    body: build_tools_probe_body(record.kind, &hint.id),
                    timeout: DEFAULT_PROBE_TIMEOUT,
                    max_response_bytes: MAX_TRANSPORT_RESPONSE_BYTES,
                };
                match transport.execute(&tools_req) {
                    Ok(r) if (200..=299).contains(&r.status) => supports_tools = true,
                    Ok(r) if matches!(r.status, 400 | 404 | 422 | 501) => {
                        supports_tools = false;
                    }
                    _ => {}
                }

                // 3. Bounded JSON-mode capability probe
                if let Some(json_body) = build_json_mode_probe_body(record.kind, &hint.id) {
                    let json_req = TransportRequest {
                        method: HttpMethod::Post,
                        url: completion_url,
                        headers,
                        body: json_body,
                        timeout: DEFAULT_PROBE_TIMEOUT,
                        max_response_bytes: MAX_TRANSPORT_RESPONSE_BYTES,
                    };
                    match transport.execute(&json_req) {
                        Ok(r) if (200..=299).contains(&r.status) => supports_json_mode = true,
                        Ok(r) if matches!(r.status, 400 | 404 | 422 | 501) => {
                            supports_json_mode = false;
                        }
                        _ => {}
                    }
                }
            }
            Ok(resp) => {
                probe_error = Some(scrub_error(&format!("http_{}", resp.status), secret));
            }
            Err(err) => {
                probe_error = Some(scrub_error(&err.to_string(), secret));
            }
        }
    }

    let effort_levels = map_effort_levels(&hint.id, supports_thinking, hint.effort_levels.clone());

    IngestedModelProfile {
        id: hint.id.clone(),
        ttft_ms,
        tokens_per_sec,
        supports_tools,
        supports_json_mode,
        supports_vision,
        supports_thinking,
        context_window,
        effort_levels,
        speed_probed,
        probe_error,
        ingested_at: now_str.to_owned(),
    }
}

/// Run bounded model capability ingestion for a configured custom provider and persist
/// the resulting profiles back into `<state_dir>/custom-providers.json`.
pub fn ingest_provider_models(
    store: &CustomProviderStore,
    req: ProviderIngestRequest,
    transport: &dyn ProviderIngestTransport,
    secrets: &dyn SecretLookup,
    now: DateTime<Utc>,
) -> Result<ProviderIngestReport, ProviderIngestError> {
    validate_custom_provider_id(&req.provider_id)?;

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
            hints.truncate(cap);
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
            let (mut discovered, skipped_denied) = extract_models_from_response(&resp.body)?;
            let total = discovered.len();
            discovered.truncate(cap);
            ("endpoint_models", discovered, total, skipped_denied)
        };

    if req.run_speed_probe && record.base_url.is_empty() {
        return Err(ProviderIngestError::InvalidInput(
            "provider_missing_base_url",
        ));
    }

    let now_str = now.to_rfc3339();
    let profiles: Vec<IngestedModelProfile> = hints
        .iter()
        .map(|hint| {
            probe_single_model(
                &record,
                hint,
                req.run_speed_probe,
                secret.as_deref(),
                transport,
                &now_str,
            )
        })
        .collect();

    let updated = store.record_ingested_models(&record.id, profiles.clone(), now)?;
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
