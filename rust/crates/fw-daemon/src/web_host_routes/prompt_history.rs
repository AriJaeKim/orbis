//! Redacted, bounded prompt history file behind `/v1/prompt/history`.

use super::*;

/// One redacted, bounded entry in `prompt-history.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PromptHistoryItem {
    pub ts: String,
    pub prompt: String,
    pub reply: String,
    pub provider: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rag_trace: Option<RagTracePayload>,
}

pub(super) fn prompt_history_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

pub(super) fn bound_redacted_text(raw: &str, max_chars: usize) -> String {
    let redacted = secrets::redact_string(raw);
    let mut out = String::new();
    for ch in redacted.chars().take(max_chars) {
        out.push(ch);
    }
    out
}

pub(super) fn redact_history_value(val: Value) -> Value {
    match val {
        Value::Object(mut map) => {
            for field in ["prompt", "reply", "text", "error"] {
                if let Some(Value::String(s)) = map.get(field) {
                    let clean = bound_redacted_text(s, MAX_PROMPT_HISTORY_TEXT_CHARS);
                    map.insert(field.to_owned(), Value::String(clean));
                }
            }
            if let Some(raw_trace) = map.remove("rag_trace")
                && let Ok(parsed_trace) = serde_json::from_value::<RagTracePayload>(raw_trace)
                && let Ok(clean_val) = serde_json::to_value(sanitize_rag_trace_payload(parsed_trace))
            {
                map.insert("rag_trace".to_owned(), clean_val);
            }
            Value::Object(map)
        }
        other => other,
    }
}

pub(super) fn parse_prompt_history_query(query: Option<&str>) -> Result<usize, &'static str> {
    let query = query.unwrap_or_default();
    if query.is_empty() {
        return Ok(MAX_PROMPT_HISTORY_ITEMS);
    }
    let mut limit: Option<usize> = None;
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            return Err("invalid_query");
        };
        if key != "limit" {
            return Err("unknown_query_parameter");
        }
        let parsed = value.parse::<usize>().map_err(|_| "invalid_limit")?;
        if parsed == 0 || parsed > MAX_PROMPT_HISTORY_ITEMS {
            return Err("invalid_limit");
        }
        if limit.replace(parsed).is_some() {
            return Err("duplicate_query_parameter");
        }
    }
    Ok(limit.unwrap_or(MAX_PROMPT_HISTORY_ITEMS))
}

pub(super) fn read_prompt_history_values(path: &Path) -> io::Result<Option<Vec<Value>>> {
    verify_parent_no_reparse(path)?;
    if !regular_exists_no_follow(path)? {
        return Ok(None);
    }
    let bytes = storage_read(path, MAX_PROMPT_HISTORY_BYTES)?;
    let limits = Limits {
        max_bytes: MAX_PROMPT_HISTORY_BYTES,
        max_depth: 16,
    };
    let parsed = parse_strict(&bytes, limits)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid prompt history json"))?;
    let Value::Array(items) = parsed else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "prompt history root must be an array",
        ));
    };
    if !items.iter().all(Value::is_object) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "prompt history entries must be objects",
        ));
    }
    Ok(Some(items))
}

pub(super) fn append_prompt_history(path: &Path, entry: PromptHistoryItem) -> io::Result<()> {
    let _guard = prompt_history_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut items = read_prompt_history_values(path)?.unwrap_or_default();
    let val = serde_json::to_value(entry)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    items.push(val);
    if items.len() > MAX_PROMPT_HISTORY_ITEMS {
        let drop_count = items.len() - MAX_PROMPT_HISTORY_ITEMS;
        items.drain(0..drop_count);
    }
    let mut encoded = serde_json::to_vec_pretty(&items)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    encoded.push(b'\n');
    atomic(path, &encoded, None)
}

/// Handle `GET` or `HEAD` `/v1/prompt/history`.
pub(crate) fn respond_prompt_history(
    query: Option<&str>,
    config: Option<&WebHostConfig>,
) -> Response {
    let limit = match parse_prompt_history_query(query) {
        Ok(limit) => limit,
        Err(code) => return error(400, code),
    };
    let Some(path) = config.and_then(|cfg| cfg.prompt_history_path.as_deref()) else {
        return error(503, "prompt_history_unavailable");
    };
    let _guard = prompt_history_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match read_prompt_history_values(path) {
        Ok(None) => json_response(
            200,
            &json!({
                "ok": true,
                "schema_version": SCHEMA_VERSION,
                "available": false,
                "items": [],
            }),
        ),
        Ok(Some(items)) => {
            let start = items.len().saturating_sub(limit);
            let redacted: Vec<Value> = items
                .into_iter()
                .skip(start)
                .map(redact_history_value)
                .collect();
    json_response(
        200,
        &json!({
            "ok": true,
            "schema_version": SCHEMA_VERSION,
            "available": true,
            "items": redacted,
        }),
    )
        }
        Err(_) => error(503, "prompt_history_corrupt"),
    }
}
