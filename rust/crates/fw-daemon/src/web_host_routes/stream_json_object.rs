//! Structured stream-json object parsing for provider CLIs.

use super::*;

mod agy;
mod claude;
mod codex;
mod generic;

pub(super) fn parse_stream_json_object(
    obj: &Map<String, Value>,
    depth: u8,
) -> Vec<PromptTraceEvent> {
    let elapsed_ms = obj
        .get("duration_ms")
        .or_else(|| obj.get("elapsed_ms"))
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let tool_event = obj.get("event").and_then(Value::as_str)
        .filter(|kind| matches!(*kind, "tool_call" | "tool_use" | "tool_result"));
    if let Some(ty) = tool_event.or_else(|| obj.get("type").and_then(Value::as_str)) {
        let events = claude::parse(ty, obj, depth, elapsed_ms)
            .or_else(|| codex::parse(ty, obj, elapsed_ms))
            .or_else(|| generic::parse(ty, obj, elapsed_ms));
        if let Some(events) = events {
            return events;
        }
    }

    if let Some(ev_name) = obj.get("event").and_then(Value::as_str) {
        return agy::parse(ev_name, obj, elapsed_ms);
    }

    if let Some(status) = obj.get("status").and_then(Value::as_str) {
        let upper = status.to_ascii_uppercase();
        if matches!(upper.as_str(), "FAILED" | "ERROR") {
            let detail = extract_result_text_from_obj(obj);
            return vec![PromptTraceEvent::new(
                "error",
                "Error",
                if detail.is_empty() { status } else { &detail },
                "error",
                elapsed_ms,
            )];
        }
        if matches!(upper.as_str(), "SUCCESS" | "OK") {
            let detail = extract_result_text_from_obj(obj);
            return vec![PromptTraceEvent::new(
                "done",
                "Done",
                &detail,
                "ok",
                elapsed_ms,
            ).with_execution(turn_usage(obj))];
        }
    }

    let extracted = extract_result_text_from_obj(obj);
    let fallback = if extracted.is_empty() {
        serde_json::to_string(obj).unwrap_or_default()
    } else {
        extracted
    };
    vec![PromptTraceEvent::new(
        "delta",
        "Output",
        &fallback,
        "running",
        elapsed_ms,
    )]
}

// Only turn-scoped numeric counters. Never copy account limits or arbitrary result fields.
pub(super) fn turn_usage(obj: &Map<String, Value>) -> Value {
    let mut usage = json!({});
    let result = obj.get("result").and_then(Value::as_object);
    if let Some(source) = obj.get("usage").or_else(|| result?.get("usage")) {
        for key in ["input_tokens", "cached_input_tokens", "cache_read_input_tokens",
                    "cache_creation_input_tokens", "cache_read_tokens", "output_tokens", "total_tokens"] {
            if let Some(count) = source.get(key).and_then(Value::as_u64) {
                usage[key] = json!(count);
            }
        }
    }
    if let Some(cost) = obj.get("total_cost_usd").or_else(|| result?.get("total_cost_usd"))
        .and_then(Value::as_f64).filter(|n| n.is_finite() && *n >= 0.0)
    {
        usage["cost_usd"] = json!(cost);
    }
    if usage == json!({}) { json!({}) } else { json!({"usage": usage}) }
}
