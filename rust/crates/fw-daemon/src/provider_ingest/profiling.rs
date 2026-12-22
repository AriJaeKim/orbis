use super::*;

fn inspect_speed_response(body: &[u8]) -> (u64, bool, Option<crate::model_registry::Observation>) {
    let limits = Limits {
        max_bytes: MAX_TRANSPORT_RESPONSE_BYTES,
        ..Limits::default()
    };
    let Ok(val) = parse_strict(body, limits) else {
        return (0, false, None);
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

    // Only actual counters qualify. The speed estimate above and HTTP time to
    // first byte are not token measurements.
    let observation = val
        .pointer("/usage/prompt_tokens")
        .and_then(Value::as_u64)
        .filter(|&n| n > 0)
        .zip(usage_tokens)
        .map(|(input, output)| crate::model_registry::Observation {
            input_tokens: Some(input),
            output_tokens: Some(output),
            cached_tokens: val
                .pointer("/usage/prompt_tokens_details/cached_tokens")
                .and_then(Value::as_u64)
                .filter(|&n| n <= input),
            ..Default::default()
        });
    (completion_tokens, thinking_detected, observation)
}

pub(super) fn probe_single_model(
    registry: &crate::model_registry::ModelRegistry,
    record: &CustomProviderRecord,
    hint: &ModelDiscoveryHint,
    run_speed_probe: bool,
    secret: Option<&str>,
    transport: &dyn ProviderIngestTransport,
    now_str: &str,
) -> Result<IngestedModelProfile, ProviderIngestError> {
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
                let (tokens, saw_thinking, observation) = inspect_speed_response(&resp.body);
                if let Some(obs) = observation.filter(|_| crate::model_registry::valid_id(&hint.id)) {
                    registry
                        .record(&hint.id, Some(&record.id), obs)
                        .map_err(|_| ProviderIngestError::StoreUnavailable)?;
                }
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

    let supports_reasoning_effort = hint
        .supports_reasoning_effort
        .or_else(|| (hint.supports_thinking == Some(false)).then_some(false));
    let is_claude = is_official_anthropic_provider(record);
    let effort_levels = map_effort_levels(
        &hint.id,
        supports_thinking,
        supports_reasoning_effort,
        is_claude,
        hint.effort_levels.clone(),
    );

    Ok(IngestedModelProfile {
        id: hint.id.clone(),
        ttft_ms,
        tokens_per_sec,
        supports_tools,
        supports_json_mode,
        supports_vision,
        supports_thinking,
        supports_reasoning_effort,
        context_window,
        effort_levels,
        speed_probed,
        probe_error,
        ingested_at: now_str.to_owned(),
    })
}

fn is_official_anthropic_provider(record: &CustomProviderRecord) -> bool {
    record.kind == CustomProviderKind::AnthropicCompatible
        && crate::provider_ingest::validation::parse_validated_url(&record.base_url).is_ok_and(
            |url| {
                url.scheme == crate::provider_ingest::validation::UrlScheme::Https
                    && url.host == "api.anthropic.com"
                    && url.port == 443
                    && matches!(url.path.trim_end_matches('/'), "" | "/v1")
            },
        )
}
