use super::*;
use crate::model_catalog_routes::is_denied_model;
use fw_core::json::{Limits, parse_strict};
use serde_json::Value;
use std::collections::BTreeSet;

#[derive(Debug, Clone, Default)]
pub(super) struct ModelDiscoveryHint {
    pub(super) id: String,
    pub(super) max_output_tokens: Option<u64>,
    pub(super) supports_prompt_cache: Option<bool>,
    pub(super) supports_reasoning_effort: Option<bool>,
    pub(super) context_window: Option<u64>,
    pub(super) supports_tools: Option<bool>,
    pub(super) supports_json_mode: Option<bool>,
    pub(super) supports_vision: Option<bool>,
    pub(super) supports_thinking: Option<bool>,
    pub(super) effort_levels: Option<Vec<String>>,
}

fn normalize_effort_token(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "low" | "minimal" | "min" | "fast" => Some("low"),
        "medium" | "med" | "normal" | "balanced" => Some("medium"),
        "high" => Some("high"),
        "xhigh" | "extra_high" | "extra-high" | "very_high" => Some("xhigh"),
        "max" | "maximum" | "extreme" => Some("max"),
        "ultra" => Some("ultra"),
        "persistent" => Some("persistent"),
        "ultrathink" => Some("ultrathink"),
        _ => None,
    }
}

fn canonicalize_effort_levels(raw: &[String]) -> Option<Vec<String>> {
    let mut found = Vec::new();
    for canonical in CANONICAL_EFFORT_LEVELS {
        if raw
            .iter()
            .filter_map(|s| normalize_effort_token(s))
            .any(|norm| norm == canonical)
        {
            found.push(canonical.to_owned());
        }
    }
    (!found.is_empty()).then_some(found)
}

pub(super) fn extract_models_from_response(
    body: &[u8],
) -> Result<(Vec<ModelDiscoveryHint>, usize), ProviderIngestError> {
    let limits = Limits {
        max_bytes: MAX_TRANSPORT_RESPONSE_BYTES,
        ..Limits::default()
    };
    let parsed = parse_strict(body, limits)
        .map_err(|_| ProviderIngestError::UpstreamFailed("invalid_models_json".to_owned()))?;

    let items = parsed
        .get("data")
        .and_then(Value::as_array)
        .or_else(|| parsed.get("models").and_then(Value::as_array))
        .or_else(|| parsed.as_array())
        .ok_or_else(|| ProviderIngestError::UpstreamFailed("missing_models_array".to_owned()))?;

    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut skipped_denied = 0usize;

    for item in items {
        let Some(raw_id) = item
            .get("id")
            .and_then(Value::as_str)
            .or_else(|| item.get("name").and_then(Value::as_str))
            .or_else(|| item.as_str())
        else {
            continue;
        };
        let id = raw_id.trim();
        if id.is_empty() {
            continue;
        }
        if is_denied_model(id) {
            skipped_denied += 1;
            continue;
        }
        if validate_model_id(id).is_err() || !seen.insert(id.to_owned()) {
            continue;
        }
        out.push(extract_model_hint(id, item));
    }
    Ok((out, skipped_denied))
}

pub(crate) fn catalog_capabilities(item: &Value) -> crate::model_registry::Capabilities {
    let hint = extract_model_hint("", item);
    let caps = &item["capabilities"];
    let positive = |v: &Value| v.as_u64().filter(|&n| n > 0);
    crate::model_registry::Capabilities {
        context_window_tokens: hint.context_window.or_else(|| positive(&caps["contextWindow"])),
        max_output_tokens: hint.max_output_tokens.or_else(|| positive(&caps["maxOutputTokens"])),
        supports_tools: hint.supports_tools.or_else(|| caps["supportsTools"].as_bool()),
        supports_vision: hint.supports_vision.or_else(|| caps["supportsVision"].as_bool()),
        supports_reasoning_effort: hint
            .supports_reasoning_effort
            .or_else(|| (hint.supports_thinking == Some(false)).then_some(false)),
        supports_prompt_cache: hint.supports_prompt_cache.or_else(|| caps["supportsPromptCache"].as_bool()),
        supported_effort_levels: hint.effort_levels,
    }
}

fn merge_explicit_bool(values: impl IntoIterator<Item = Option<bool>>) -> Option<bool> {
    let mut saw_true = false;
    for flag in values.into_iter().flatten() {
        if !flag {
            return Some(false);
        }
        saw_true = true;
    }
    saw_true.then_some(true)
}

fn extract_model_hint(id: &str, item: &Value) -> ModelDiscoveryHint {
    let context_window = item
        .get("context_window")
        .or_else(|| item.get("context_length"))
        .or_else(|| item.get("max_context_length"))
        .or_else(|| item.get("max_model_len"))
        .or_else(|| item.get("input_token_limit"))
        .and_then(Value::as_u64)
        .filter(|&v| v > 0);

    let caps = item.get("capabilities");
    let supported_params = item.get("supported_parameters").and_then(Value::as_array);
    let has_param = |needle: &str| {
        supported_params.is_some_and(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .any(|p| p.eq_ignore_ascii_case(needle))
        })
    };

    let supports_tools = caps
        .and_then(|c| c.get("tools").or_else(|| c.get("function_calling")))
        .and_then(Value::as_bool)
        .or_else(|| has_param("tools").then_some(true));

    let supports_json_mode = caps
        .and_then(|c| c.get("json_mode").or_else(|| c.get("structured_outputs")))
        .and_then(Value::as_bool)
        .or_else(|| {
            (has_param("response_format") || has_param("structured_outputs")).then_some(true)
        });

    let supports_vision = caps
        .and_then(|c| c.get("vision").or_else(|| c.get("image_input")))
        .and_then(Value::as_bool)
        .or_else(|| {
            item.pointer("/architecture/input_modalities")
                .or_else(|| item.get("input_modalities"))
                .or_else(|| item.get("modalities"))
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter().filter_map(Value::as_str).any(|m| {
                        m.eq_ignore_ascii_case("image") || m.eq_ignore_ascii_case("vision")
                    })
                })
        });

    let explicit_thinking = merge_explicit_bool([
        caps.and_then(|c| c.get("thinking")).and_then(Value::as_bool),
        caps.and_then(|c| c.get("reasoning"))
            .and_then(Value::as_bool),
    ]);
    let explicit_reasoning_effort = merge_explicit_bool([
        caps.and_then(|c| c.get("reasoning_effort"))
            .and_then(Value::as_bool),
        caps.and_then(|c| c.get("supports_reasoning_effort"))
            .and_then(Value::as_bool),
        caps.and_then(|c| c.get("supportsReasoningEffort"))
            .and_then(Value::as_bool),
        item.get("supports_reasoning_effort")
            .and_then(Value::as_bool),
        item.get("supportsReasoningEffort")
            .and_then(Value::as_bool),
    ]);

    let supports_thinking = explicit_thinking.or_else(|| {
        if explicit_reasoning_effort == Some(false) {
            None
        } else {
            (has_param("reasoning")
                || has_param("reasoning_effort")
                || has_param("include_reasoning"))
            .then_some(true)
        }
    });

    let raw_efforts: Vec<String> = item
        .get("effort_levels")
        .or_else(|| item.get("supported_effort_levels"))
        .or_else(|| item.get("supported_reasoning_levels"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|v| {
            v.as_str()
                .or_else(|| v.get("effort").and_then(Value::as_str))
                .or_else(|| v.get("id").and_then(Value::as_str))
                .map(str::to_owned)
        })
        .collect();
    let canonical_efforts = canonicalize_effort_levels(&raw_efforts);
    let supports_reasoning_effort =
        if explicit_reasoning_effort == Some(false) || explicit_thinking == Some(false) {
            Some(false)
        } else {
            explicit_reasoning_effort.or_else(|| {
                (has_param("reasoning_effort") || canonical_efforts.is_some()).then_some(true)
            })
        };
    let effort_levels = if supports_reasoning_effort == Some(false) {
        None
    } else {
        canonical_efforts
    };

    ModelDiscoveryHint {
        id: id.to_owned(),
        max_output_tokens: item
            .get("max_output_tokens")
            .or_else(|| item.get("output_token_limit"))
            .and_then(Value::as_u64)
            .filter(|&v| v > 0),
        supports_prompt_cache: caps
            .and_then(|c| c.get("prompt_cache"))
            .and_then(Value::as_bool),
        supports_reasoning_effort,
        context_window,
        supports_tools,
        supports_json_mode,
        supports_vision,
        supports_thinking,
        effort_levels,
    }
}

pub(super) fn infer_supports_vision(model_id: &str) -> bool {
    let lower = model_id.to_ascii_lowercase();
    [
        "gpt-4o",
        "gpt-4.1",
        "gpt-5",
        "claude-3",
        "claude-4",
        "claude-sonnet",
        "claude-opus",
        "claude-haiku-4",
        "gemini-",
        "-vl",
        "_vl",
        "vision",
        "llava",
        "pixtral",
        "llama-4",
        "llama-3.2-11b",
        "llama-3.2-90b",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

pub(super) fn infer_supports_thinking(model_id: &str) -> bool {
    let lower = model_id.to_ascii_lowercase();
    let tail = lower.rsplit('/').next().unwrap_or(&lower);
    [
        "o1",
        "o3",
        "o4",
        "deepseek-r1",
        "reasoner",
        "thinking",
        "qwq",
        "gpt-5",
        "claude-3-7",
        "claude-3.7",
        "claude-4",
        "claude-opus-4",
        "claude-sonnet-4",
        "claude-opus-5",
        "claude-sonnet-5",
        "claude-fable-5",
        "gemini-2.5",
        "gemini-3",
        "gemini-4",
        "qwen3",
        "qwen4",
    ]
    .iter()
    .any(|marker| tail.contains(marker))
}

pub(super) fn infer_supports_tools(kind: CustomProviderKind, model_id: &str) -> bool {
    let lower = model_id.to_ascii_lowercase();
    if lower.contains("embed") || lower.contains("whisper") || lower.contains("tts") {
        return false;
    }
    matches!(
        kind,
        CustomProviderKind::OpenaiCompatible
            | CustomProviderKind::AnthropicCompatible
            | CustomProviderKind::Openrouter
            | CustomProviderKind::Groq
            | CustomProviderKind::Deepseek
            | CustomProviderKind::Ollama
            | CustomProviderKind::Llamacpp
            | CustomProviderKind::CustomCli
    )
}

pub(super) fn infer_supports_json_mode(kind: CustomProviderKind, model_id: &str) -> bool {
    let lower = model_id.to_ascii_lowercase();
    if lower.contains("embed") || lower.contains("whisper") || lower.contains("tts") {
        return false;
    }
    !matches!(kind, CustomProviderKind::AnthropicCompatible)
}

pub(super) fn infer_context_window(model_id: &str) -> Option<u64> {
    let lower = model_id.to_ascii_lowercase();
    let tail = lower.rsplit('/').next().unwrap_or(&lower);
    if tail.contains("gemini-") {
        Some(1_000_000)
    } else if tail.contains("gpt-4.1") {
        Some(1_047_576)
    } else if tail.contains("gpt-5") {
        Some(400_000)
    } else if tail.contains("claude-") {
        Some(200_000)
    } else if tail.contains("gpt-4o")
        || tail.contains("o1")
        || tail.contains("o3")
        || tail.contains("o4")
        || tail.contains("deepseek")
        || tail.contains("llama-3.1")
        || tail.contains("llama-3.2")
        || tail.contains("llama-3.3")
        || tail.contains("llama-4")
    {
        Some(128_000)
    } else if tail.contains("qwen") || tail.contains("mistral") || tail.contains("bonsai") {
        Some(32_768)
    } else {
        None
    }
}

pub(super) fn map_effort_levels(
    model_id: &str,
    supports_thinking: bool,
    supports_reasoning_effort: Option<bool>,
    is_claude_provider: bool,
    hinted: Option<Vec<String>>,
) -> Vec<String> {
    if supports_reasoning_effort == Some(false) {
        return Vec::new();
    }
    if fw_core::direct_cli_runner::is_carbon(model_id) {
        return fw_core::direct_cli_runner::CARBON_EFFORTS.map(str::to_owned).to_vec();
    }
    if let Some(levels) = hinted
        && !levels.is_empty()
    {
        return levels;
    }
    if supports_thinking {
        let trimmed_id = model_id.trim();
        if is_claude_provider
            && (trimmed_id.eq_ignore_ascii_case("claude-opus-5-6")
                || trimmed_id.eq_ignore_ascii_case("claude-sonnet-5-6"))
        {
            return fw_core::direct_cli_runner::CLAUDE_56_EFFORTS
                .map(str::to_owned)
                .to_vec();
        }
        let lower = model_id.to_ascii_lowercase();
        let is_full_scale = [
            "opus",
            "sonnet-4",
            "sonnet-5",
            "fable-5",
            "claude-4",
            "gpt-5",
            "o3",
            "o4",
            "gemini-3",
            "gemini-4",
            "deepseek-r1",
            "reasoner",
            "thinking",
            "qwen4",
        ]
        .iter()
        .any(|marker| lower.contains(marker));
        if is_full_scale {
            ["low", "medium", "high", "xhigh", "max"]
                .iter()
                .map(|s| (*s).to_owned())
                .collect()
        } else {
            ["low", "medium", "high", "xhigh"]
                .iter()
                .map(|s| (*s).to_owned())
                .collect()
        }
    } else {
        ["low", "medium", "high"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        canonicalize_effort_levels, catalog_capabilities, extract_models_from_response,
        infer_supports_thinking, map_effort_levels, normalize_effort_token,
    };
    use serde_json::json;

    #[test]
    fn explicit_negative_flags_beat_advertised_efforts_and_params() {
        let cases = [
            json!({
                "id": "claude-opus-5-6",
                "capabilities": { "thinking": false },
                "supported_effort_levels": ["low", "medium", "high", "ultrathink"],
                "supported_parameters": ["reasoning_effort"]
            }),
            json!({
                "id": "claude-sonnet-5-6",
                "capabilities": { "supports_reasoning_effort": false },
                "effort_levels": ["low", "high"],
                "supported_parameters": ["reasoning_effort"]
            }),
            json!({
                "id": "claude-opus-5-6",
                "supports_reasoning_effort": false,
                "supported_reasoning_levels": [{"effort": "high"}]
            }),
            json!({
                "id": "claude-sonnet-5-6",
                "capabilities": { "reasoning": false, "reasoning_effort": true },
                "supported_effort_levels": ["low", "high"]
            }),
            json!({
                "id": "claude-opus-5-6",
                "capabilities": { "thinking": true, "reasoning": false },
                "supported_effort_levels": ["low", "medium", "high", "ultrathink"],
                "supported_parameters": ["reasoning_effort"]
            }),
            json!({
                "id": "claude-sonnet-5-6",
                "capabilities": { "thinking": null, "reasoning": false },
                "supported_effort_levels": ["low", "high"]
            }),
            json!({
                "id": "claude-opus-5-6",
                "capabilities": { "thinking": {"enabled": true}, "reasoning": false },
                "supported_effort_levels": ["low", "high"]
            }),
            json!({
                "id": "claude-sonnet-5-6",
                "capabilities": { "reasoning_effort": null, "supports_reasoning_effort": false },
                "supported_effort_levels": ["low", "high"]
            }),
            json!({
                "id": "claude-opus-5-6",
                "capabilities": { "reasoning_effort": true },
                "supports_reasoning_effort": false,
                "supported_effort_levels": ["low", "high"]
            }),
            json!({
                "id": "gemini-4-carbon",
                "capabilities": { "supports_reasoning_effort": false },
                "supported_effort_levels": ["low", "medium", "high"]
            }),
        ];
        for item in cases {
            let body = serde_json::to_vec(&json!({ "data": [&item] })).unwrap();
            let (hints, _) = extract_models_from_response(&body).unwrap();
            let hint = &hints[0];
            assert_eq!(hint.supports_reasoning_effort, Some(false), "{item}");
            assert_eq!(hint.effort_levels, None, "{item}");
            let caps = catalog_capabilities(&item);
            assert_eq!(caps.supports_reasoning_effort, Some(false), "{item}");
            assert_eq!(caps.supported_effort_levels, None, "{item}");
            assert_eq!(
                map_effort_levels(
                    &hint.id,
                    hint.supports_thinking
                        .unwrap_or_else(|| infer_supports_thinking(&hint.id)),
                    hint.supports_reasoning_effort,
                    true,
                    hint.effort_levels.clone(),
                ),
                Vec::<String>::new(),
                "{item}"
            );
        }
    }

    #[test]
    fn claude_56_effort_levels_respect_thinking_capability_flag() {
        let expected_thinking: Vec<String> = fw_core::direct_cli_runner::CLAUDE_56_EFFORTS
            .into_iter()
            .map(str::to_owned)
            .collect();
        let expected_disabled: Vec<String> = Vec::new();

        let expected_non_claude_full: Vec<String> = ["low", "medium", "high", "xhigh", "max"]
            .into_iter()
            .map(str::to_owned)
            .collect();

        for model_id in ["claude-opus-5-6", "claude-sonnet-5-6"] {
            // Explicit thinking: false without hinted effort list must not synthesize CLAUDE_56_EFFORTS.
            let body_false = serde_json::to_vec(&json!({
                "data": [{ "id": model_id, "capabilities": { "thinking": false } }]
            }))
            .unwrap();
            let (hints_false, _) = extract_models_from_response(&body_false).unwrap();
            let hint_false = &hints_false[0];
            assert_eq!(hint_false.supports_thinking, Some(false));
            assert_eq!(hint_false.supports_reasoning_effort, Some(false));
            assert_eq!(hint_false.effort_levels, None);
            let supports_false = hint_false
                .supports_thinking
                .unwrap_or_else(|| infer_supports_thinking(&hint_false.id));
            assert!(!supports_false);
            assert_eq!(
                map_effort_levels(
                    &hint_false.id,
                    supports_false,
                    hint_false.supports_reasoning_effort,
                    true,
                    hint_false.effort_levels.clone(),
                ),
                expected_disabled
            );

            // Explicit reasoning_effort: false must also suppress CLAUDE_56_EFFORTS even on Claude providers.
            let body_no_reasoning = serde_json::to_vec(&json!({
                "data": [{ "id": model_id, "capabilities": { "reasoning_effort": false } }]
            }))
            .unwrap();
            let (hints_no_reasoning, _) =
                extract_models_from_response(&body_no_reasoning).unwrap();
            let hint_no_reasoning = &hints_no_reasoning[0];
            assert_eq!(hint_no_reasoning.supports_reasoning_effort, Some(false));
            let supports_inferred = hint_no_reasoning
                .supports_thinking
                .unwrap_or_else(|| infer_supports_thinking(&hint_no_reasoning.id));
            assert!(supports_inferred);
            assert_eq!(
                map_effort_levels(
                    &hint_no_reasoning.id,
                    supports_inferred,
                    hint_no_reasoning.supports_reasoning_effort,
                    true,
                    hint_no_reasoning.effort_levels.clone(),
                ),
                expected_disabled
            );

            // Explicit thinking: true without hinted effort list synthesizes CLAUDE_56_EFFORTS for Claude providers only.
            let body_true = serde_json::to_vec(&json!({
                "data": [{ "id": model_id, "capabilities": { "thinking": true } }]
            }))
            .unwrap();
            let (hints_true, _) = extract_models_from_response(&body_true).unwrap();
            let hint_true = &hints_true[0];
            assert_eq!(hint_true.supports_thinking, Some(true));
            let supports_true = hint_true
                .supports_thinking
                .unwrap_or_else(|| infer_supports_thinking(&hint_true.id));
            assert!(supports_true);
            assert_eq!(
                map_effort_levels(
                    &hint_true.id,
                    supports_true,
                    hint_true.supports_reasoning_effort,
                    true,
                    hint_true.effort_levels.clone(),
                ),
                expected_thinking
            );
            assert_eq!(
                map_effort_levels(
                    &hint_true.id,
                    supports_true,
                    hint_true.supports_reasoning_effort,
                    false,
                    hint_true.effort_levels.clone(),
                ),
                expected_non_claude_full
            );

            // Omitted thinking infers supports_thinking = true and synthesizes CLAUDE_56_EFFORTS for Claude providers.
            let body_omitted = serde_json::to_vec(&json!({
                "data": [{ "id": model_id }]
            }))
            .unwrap();
            let (hints_omitted, _) = extract_models_from_response(&body_omitted).unwrap();
            let hint_omitted = &hints_omitted[0];
            assert_eq!(hint_omitted.supports_thinking, None);
            let supports_omitted = hint_omitted
                .supports_thinking
                .unwrap_or_else(|| infer_supports_thinking(&hint_omitted.id));
            assert!(supports_omitted);
            assert_eq!(
                map_effort_levels(
                    &hint_omitted.id,
                    supports_omitted,
                    hint_omitted.supports_reasoning_effort,
                    true,
                    hint_omitted.effort_levels.clone(),
                ),
                expected_thinking
            );
        }
    }

    #[test]
    fn normalize_effort_token_preserves_extended_tiers() {
        assert_eq!(normalize_effort_token("ultra"), Some("ultra"));
        assert_eq!(normalize_effort_token("  ULTRA "), Some("ultra"));
        assert_eq!(normalize_effort_token("persistent"), Some("persistent"));
        assert_eq!(normalize_effort_token("Persistent"), Some("persistent"));
        assert_eq!(normalize_effort_token("ultrathink"), Some("ultrathink"));
        assert_eq!(normalize_effort_token("ULTRATHINK"), Some("ultrathink"));
        assert_eq!(normalize_effort_token("unknown_tier"), None);

        let raw: Vec<String> = [
            "ultrathink",
            "persistent",
            "ultra",
            "high",
            "low",
            "ignored",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        assert_eq!(
            canonicalize_effort_levels(&raw),
            Some(vec![
                "low".to_owned(),
                "high".to_owned(),
                "ultra".to_owned(),
                "persistent".to_owned(),
                "ultrathink".to_owned(),
            ])
        );
    }
}
