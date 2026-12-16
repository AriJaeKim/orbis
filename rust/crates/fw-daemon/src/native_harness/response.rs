use super::error::NativeHarnessError;
use super::{MAX_RESPONSE_BYTES, MAX_RESPONSE_JSON_DEPTH};
use fw_core::json::{JsonError, Limits, parse_strict};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::fmt;

/// Normalized token usage extracted from an OpenAI-compatible response.
///
/// Missing fields stay `None` — unknown usage is never coerced to `0`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NormalizedTokenUsage {
    pub prompt_tokens: Option<u64>,
    pub completion_tokens: Option<u64>,
    pub total_tokens: Option<u64>,
}

/// Parsed, normalized response from [`NativeHarnessRunner::complete`].
///
/// Its [`fmt::Debug`] implementation is metadata-only: provider-controlled `model`,
/// `content`, and `finish_reason` strings are reported by length, never echoed.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct NativeChatResponse {
    /// Display model, with the request alias as a compatibility fallback.
    pub model: String,
    #[serde(default)]
    pub requested_model: String,
    #[serde(default)]
    pub observed_model: Option<String>,
    pub content: String,
    pub finish_reason: Option<String>,
    pub usage: NormalizedTokenUsage,
    #[serde(default)]
    pub provider_reported_cost_usd: Option<f64>,
    /// OpenRouter account charge reported by its `usage.cost` field, when present and valid.
    /// This is separate from upstream inference charges and rate-card estimates.
    #[serde(default)]
    pub openrouter_account_charge_usd: Option<f64>,
}

#[derive(Clone, Copy, PartialEq)]
pub struct ByokUsageAttribution<'a> {
    pub requested_model: &'a str,
    pub observed_model: Option<&'a str>,
    pub usage: NormalizedTokenUsage,
    pub provider_reported_cost_usd: Option<f64>,
    /// The total charge to the OpenRouter account, distinct from provider inference cost.
    pub openrouter_account_charge_usd: Option<f64>,
    pub estimated_cost_usd: Option<f64>,
    pub unpriced: bool,
    pub unpriced_tokens: Option<u64>,
}

/// Attribute a BYOK response using the caller's approved rates for this provider.
/// The lookup takes an exact model ID and returns input and output USD per million tokens.
pub fn attribute_byok_usage(
    response: &NativeChatResponse,
    rate: impl FnOnce(&str) -> Option<[f64; 2]>,
) -> ByokUsageAttribution<'_> {
    let observed_model = response
        .observed_model
        .as_deref()
        .filter(|model| !model.trim().is_empty());
    let usage = response.usage;
    let provider_reported_cost_usd = response.provider_reported_cost_usd;
    let openrouter_account_charge_usd = response.openrouter_account_charge_usd;
    let estimate = || {
        let [input_rate, output_rate] = rate(observed_model?)?;
        if [input_rate, output_rate]
            .iter()
            .any(|rate| !rate.is_finite() || *rate < 0.0)
        {
            return None;
        }
        let cost = usage.prompt_tokens? as f64 / 1_000_000.0 * input_rate
            + usage.completion_tokens? as f64 / 1_000_000.0 * output_rate;
        cost.is_finite().then_some(cost)
    };
    let estimated_cost_usd = if provider_reported_cost_usd.is_none() {
        estimate()
    } else {
        None
    };
    let unpriced = provider_reported_cost_usd.is_none() && estimated_cost_usd.is_none();
    ByokUsageAttribution {
        requested_model: &response.requested_model,
        observed_model,
        usage,
        provider_reported_cost_usd,
        openrouter_account_charge_usd,
        estimated_cost_usd,
        unpriced,
        unpriced_tokens: if unpriced {
            usage.total_tokens
        } else {
            Some(0)
        },
    }
}

impl fmt::Debug for NativeChatResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeChatResponse")
            .field("model_len", &self.model.len())
            .field("content_len", &self.content.len())
            .field(
                "finish_reason_len",
                &self.finish_reason.as_deref().map(str::len),
            )
            .field("usage", &self.usage)
            .finish()
    }
}

pub(super) fn parse_chat_completions_response(
    body: &[u8],
    requested_model: &str,
    is_openrouter: bool,
) -> Result<NativeChatResponse, NativeHarnessError> {
    parse_response(body, requested_model, is_openrouter, false)
}

pub(super) fn parse_response(
    body: &[u8],
    requested_model: &str,
    is_openrouter: bool,
    text_only: bool,
) -> Result<NativeChatResponse, NativeHarnessError> {
    let limits = Limits {
        max_bytes: MAX_RESPONSE_BYTES,
        max_depth: MAX_RESPONSE_JSON_DEPTH,
    };
    let parsed = match parse_strict(body, limits) {
        Ok(parsed) => parsed,
        Err(JsonError::NonFinite) if is_openrouter => {
            let normalized = normalize_non_finite_openrouter_cost(body).ok_or_else(|| {
                NativeHarnessError::InvalidResponse(
                    "failed to parse JSON: invalid JSON (NonFinite)".into(),
                )
            })?;
            parse_strict(&normalized, limits).map_err(|e| {
                NativeHarnessError::InvalidResponse(format!("failed to parse JSON: {e}"))
            })?
        }
        Err(e) => {
            return Err(NativeHarnessError::InvalidResponse(format!(
                "failed to parse JSON: {e}"
            )));
        }
    };

    let root = parsed.as_object().ok_or_else(|| {
        NativeHarnessError::InvalidResponse("response root must be an object".into())
    })?;

    let choices = root
        .get("choices")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            NativeHarnessError::InvalidResponse("response missing 'choices' array".into())
        })?;
    let first_choice = choices.first().and_then(Value::as_object).ok_or_else(|| {
        NativeHarnessError::InvalidResponse("response 'choices' array is empty".into())
    })?;
    let message = first_choice
        .get("message")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            NativeHarnessError::InvalidResponse("choices[0] missing 'message' object".into())
        })?;
    if text_only && (choices.len() != 1
        || root.get("error").is_some_and(|v| !v.is_null())
        || message.get("role").is_some_and(|v| v != "assistant")
        || message.get("tool_calls").is_some_and(|v| !v.is_null() && !v.as_array().is_some_and(Vec::is_empty))
        || message.get("function_call").is_some_and(|v| !v.is_null())
        || message.get("refusal").is_some_and(|v| !v.is_null()))
    {
        return Err(NativeHarnessError::InvalidResponse("invalid text completion".into()));
    }
    let content = message
        .get("content")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            NativeHarnessError::InvalidResponse(
                "choices[0].message.content must be a string".into(),
            )
        })?
        .to_owned();

    let finish_reason = match first_choice.get("finish_reason") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => {
            return Err(NativeHarnessError::InvalidResponse(
                "choices[0].finish_reason must be a string or null".into(),
            ));
        }
    };

    let observed_model = root
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned);
    let model = observed_model
        .as_deref()
        .unwrap_or(requested_model)
        .to_owned();

    let usage = parse_normalized_usage(root.get("usage"))?;
    let provider_reported_cost_usd = root
        .get("usage")
        .and_then(|usage| usage.get("provider_reported_cost_usd"))
        .and_then(Value::as_f64)
        .filter(|cost| cost.is_finite() && *cost >= 0.0);
    let openrouter_account_charge_usd = is_openrouter
        .then(|| {
            root.get("usage")
                .and_then(|usage| usage.get("cost"))
                .and_then(Value::as_f64)
                .filter(|cost| cost.is_finite() && *cost >= 0.0)
        })
        .flatten();

    Ok(NativeChatResponse {
        model,
        requested_model: requested_model.to_owned(),
        observed_model,
        content,
        finish_reason,
        usage,
        provider_reported_cost_usd,
        openrouter_account_charge_usd,
    })
}

fn normalize_non_finite_openrouter_cost(body: &[u8]) -> Option<Vec<u8>> {
    let usage = json_object_field_span(body, b"usage")?;
    let usage_value = body.get(usage.clone())?;
    let cost = json_object_field_span(usage_value, b"cost")?;
    let cost_start = usage.start.checked_add(cost.start)?;
    let cost_end = usage.start.checked_add(cost.end)?;
    let raw_cost = body.get(cost_start..cost_end)?;
    if !matches!(
        parse_strict(raw_cost, Limits::default()),
        Err(JsonError::NonFinite)
    ) {
        return None;
    }
    let mut normalized = Vec::with_capacity(body.len());
    normalized.extend_from_slice(&body[..cost_start]);
    normalized.extend_from_slice(b"null");
    normalized.extend_from_slice(&body[cost_end..]);
    Some(normalized)
}

fn json_object_field_span(bytes: &[u8], wanted: &[u8]) -> Option<std::ops::Range<usize>> {
    let mut cursor = skip_json_whitespace(bytes, 0);
    if bytes.get(cursor) != Some(&b'{') {
        return None;
    }
    cursor += 1;
    loop {
        cursor = skip_json_whitespace(bytes, cursor);
        if bytes.get(cursor) == Some(&b'}') {
            return None;
        }
        let mut key =
            serde_json::Deserializer::from_slice(bytes.get(cursor..)?).into_iter::<String>();
        let decoded = key.next()?.ok()?;
        cursor = cursor.checked_add(key.byte_offset())?;
        cursor = skip_json_whitespace(bytes, cursor);
        if bytes.get(cursor) != Some(&b':') {
            return None;
        }
        let value_start = skip_json_whitespace(bytes, cursor + 1);
        let value_end = json_value_end(bytes, value_start)?;
        if decoded.as_bytes() == wanted {
            return Some(value_start..value_end);
        }
        cursor = skip_json_whitespace(bytes, value_end);
        if bytes.get(cursor) != Some(&b',') {
            return None;
        }
        cursor += 1;
    }
}

fn skip_json_whitespace(bytes: &[u8], mut cursor: usize) -> usize {
    while matches!(bytes.get(cursor), Some(b' ' | b'\t' | b'\r' | b'\n')) {
        cursor += 1;
    }
    cursor
}

fn json_value_end(bytes: &[u8], start: usize) -> Option<usize> {
    let first = *bytes.get(start)?;
    if first == b'"' {
        let mut cursor = start + 1;
        while let Some(byte) = bytes.get(cursor).copied() {
            match byte {
                b'\\' => cursor = cursor.checked_add(2)?,
                b'"' => return Some(cursor + 1),
                _ => cursor += 1,
            }
        }
        return None;
    }
    if matches!(first, b'{' | b'[') {
        let mut stack = vec![if first == b'{' { b'}' } else { b']' }];
        let mut cursor = start + 1;
        let mut in_string = false;
        while let Some(byte) = bytes.get(cursor).copied() {
            if in_string {
                match byte {
                    b'\\' => cursor = cursor.checked_add(2)?,
                    b'"' => {
                        in_string = false;
                        cursor += 1;
                    }
                    _ => cursor += 1,
                }
                continue;
            }
            match byte {
                b'"' => in_string = true,
                b'{' => stack.push(b'}'),
                b'[' => stack.push(b']'),
                b'}' | b']' if stack.pop()? == byte => {
                    if stack.is_empty() {
                        return Some(cursor + 1);
                    }
                }
                b'}' | b']' => return None,
                _ => {}
            }
            cursor += 1;
        }
        return None;
    }
    let mut cursor = start;
    while let Some(byte) = bytes.get(cursor) {
        if matches!(byte, b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n') {
            break;
        }
        cursor += 1;
    }
    (cursor > start).then_some(cursor)
}

fn parse_optional_u64_field(
    obj: &Map<String, Value>,
    key: &str,
) -> Result<Option<u64>, NativeHarnessError> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n.as_u64().map(Some).ok_or_else(|| {
            NativeHarnessError::InvalidResponse(format!(
                "usage.{key} must be a non-negative integer"
            ))
        }),
        Some(_) => Err(NativeHarnessError::InvalidResponse(format!(
            "usage.{key} must be a non-negative integer"
        ))),
    }
}

fn parse_normalized_usage(
    raw_usage: Option<&Value>,
) -> Result<NormalizedTokenUsage, NativeHarnessError> {
    let Some(val) = raw_usage else {
        return Ok(NormalizedTokenUsage::default());
    };
    if val.is_null() {
        return Ok(NormalizedTokenUsage::default());
    }
    let obj = val.as_object().ok_or_else(|| {
        NativeHarnessError::InvalidResponse("usage field must be an object or null".into())
    })?;

    let prompt_tokens = parse_optional_u64_field(obj, "prompt_tokens")?;
    let completion_tokens = parse_optional_u64_field(obj, "completion_tokens")?;
    let reported_total = parse_optional_u64_field(obj, "total_tokens")?;

    let derived_sum = match (prompt_tokens, completion_tokens) {
        (Some(p), Some(c)) => p.checked_add(c),
        _ => None,
    };

    let total_tokens = reported_total.or(derived_sum);

    Ok(NormalizedTokenUsage {
        prompt_tokens,
        completion_tokens,
        total_tokens,
    })
}
