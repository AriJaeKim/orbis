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
    pub(super) raw_observed_efforts: Vec<String>,
    pub(super) observed_options: Vec<String>,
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

/// Preserve canonical efforts plus any novel lowercase effort slugs reported
/// by a live provider catalog (e.g. `ultracode`), while dropping invalid tokens.
/// Returns the full untruncated valid effort list so drift hashing never sees
/// pre-truncated effort sets.
fn collect_valid_catalog_efforts(raw: &[String]) -> Vec<String> {
    let mut found = canonicalize_effort_levels(raw).unwrap_or_default();
    for token in raw {
        let trimmed = token.trim().to_ascii_lowercase();
        let mapped = normalize_effort_token(&trimmed).unwrap_or(trimmed.as_str());
        if fw_core::direct_cli_runner::is_valid_effort_slug(mapped)
            && !found.iter().any(|existing| existing == mapped)
        {
            found.push(mapped.to_owned());
        }
    }
    found
}

fn admit_catalog_effort_levels(raw: &[String]) -> Option<Vec<String>> {
    let mut found = collect_valid_catalog_efforts(raw);
    found.truncate(fw_core::provider_capabilities::MAX_EFFORT_LEVELS);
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
        supports_reasoning_effort: hint.supports_reasoning_effort,
        supports_prompt_cache: hint.supports_prompt_cache.or_else(|| caps["supportsPromptCache"].as_bool()),
    }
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

    let supports_thinking = caps
        .and_then(|c| c.get("thinking").or_else(|| c.get("reasoning")))
        .and_then(Value::as_bool)
        .or_else(|| {
            (has_param("reasoning")
                || has_param("reasoning_effort")
                || has_param("include_reasoning"))
            .then_some(true)
        });

    let mut raw_efforts: Vec<String> = item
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
    let mut observed_options: Vec<String> = Vec::new();
    if let Some(descriptors) = item
        .pointer("/capabilities/optionDescriptors")
        .and_then(Value::as_array)
    {
        for desc in descriptors {
            if let Some(opt_id) = desc.get("id").and_then(Value::as_str).map(str::trim)
                && !opt_id.is_empty()
            {
                if !observed_options.iter().any(|existing| existing == opt_id) {
                    observed_options.push(opt_id.to_owned());
                }
                if matches!(opt_id, "effort" | "reasoningEffort" | "thought_level")
                    && let Some(opts) = desc.get("options").and_then(Value::as_array)
                {
                    for opt in opts {
                        if let Some(level) = opt.get("id").and_then(Value::as_str) {
                            raw_efforts.push(level.to_owned());
                        }
                    }
                }
            }
        }
    }
    for key in ["option_keys", "supported_options"] {
        if let Some(arr) = item.get(key).and_then(Value::as_array) {
            for val in arr {
                if let Some(opt_id) = val.as_str().map(str::trim)
                    && !opt_id.is_empty()
                    && !observed_options.iter().any(|existing| existing == opt_id)
                {
                    observed_options.push(opt_id.to_owned());
                }
            }
        }
    }
    let raw_observed_efforts = collect_valid_catalog_efforts(&raw_efforts);
    let effort_levels = admit_catalog_effort_levels(&raw_efforts);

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
        supports_reasoning_effort: caps
            .and_then(|c| c.get("reasoning_effort"))
            .and_then(Value::as_bool)
            .or_else(|| (has_param("reasoning_effort") || effort_levels.is_some()).then_some(true)),
        context_window,
        supports_tools,
        supports_json_mode,
        supports_vision,
        supports_thinking,
        effort_levels,
        raw_observed_efforts,
        observed_options,
    }
}

pub(super) fn infer_supports_vision(model_id: &str) -> bool {
    let lower = model_id.to_ascii_lowercase();
    [
        "gpt-4o",
        "gpt-4.1",
        "gpt-5",
        "gpt-6",
        "gpt-7",
        "claude-3",
        "claude-4",
        "claude-5",
        "claude-6",
        "claude-sonnet",
        "claude-opus",
        "claude-haiku-4",
        "claude-haiku-5",
        "claude-fable",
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
        "gpt-6",
        "gpt-7",
        "claude-3-7",
        "claude-3.7",
        "claude-4",
        "claude-5",
        "claude-6",
        "claude-opus-4",
        "claude-opus-5",
        "claude-opus-6",
        "claude-sonnet-4",
        "claude-sonnet-5",
        "claude-sonnet-6",
        "claude-haiku-5",
        "claude-fable",
        "gemini-2.5",
        "gemini-3",
        "gemini-4",
        "gemini-5",
        "gemini-helium",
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
    } else if tail.contains("gpt-5") || tail.contains("gpt-6") || tail.contains("gpt-7") {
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
    hinted: Option<Vec<String>>,
) -> Vec<String> {
    if fw_core::direct_cli_runner::is_carbon(model_id) {
        return fw_core::direct_cli_runner::CARBON_EFFORTS
            .map(str::to_owned)
            .to_vec();
    }
    if fw_core::direct_cli_runner::is_helium(model_id) {
        return fw_core::direct_cli_runner::HELIUM_EFFORTS
            .map(str::to_owned)
            .to_vec();
    }
    if let Some(levels) = hinted
        && !levels.is_empty()
    {
        let filtered: Vec<String> = levels
            .iter()
            .filter(|lvl| {
                fw_core::direct_cli_runner::effort_allowed_with_catalog(model_id, lvl, &levels)
            })
            .cloned()
            .collect();
        if !filtered.is_empty() {
            return filtered;
        }
    }
    if supports_thinking {
        let lower = model_id.to_ascii_lowercase();
        let tail = lower.rsplit('/').next().unwrap_or(&lower);
        let is_claude_5_plus = [
            "claude-opus-5",
            "claude-opus-6",
            "claude-sonnet-5",
            "claude-sonnet-6",
            "claude-haiku-5",
            "claude-haiku-6",
            "claude-fable-",
            "claude-5",
            "claude-6",
        ]
        .iter()
        .any(|marker| tail.contains(marker));
        if is_claude_5_plus {
            return ["low", "medium", "high", "xhigh", "max", "ultrathink"]
                .iter()
                .map(|s| (*s).to_owned())
                .collect();
        }
        let is_full_scale = [
            "opus",
            "sonnet-4",
            "claude-4",
            "gpt-5",
            "gpt-6",
            "gpt-7",
            "o3",
            "o4",
            "gemini-3",
            "gemini-4",
            "gemini-5",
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
    use super::{canonicalize_effort_levels, normalize_effort_token};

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
