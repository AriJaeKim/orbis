//! Read and replace the waivers used by the write security scan hook.
use super::hooks_config::{lock_for_edit, read_object};
use super::*;
use fw_hooks::write_security_scan::{
    MAX_STORE_BYTES, MAX_WAIVERS, STORE_FILE_NAME, STORE_SCHEMA, Waiver, checked_waivers,
    parse_store, waivable_rules,
};

const UNAVAILABLE: &str = "write_scan_unavailable";
const MAX_DEPTH: usize = 8;
const LIMITS: Limits = Limits {
    max_bytes: MAX_STORE_BYTES,
    max_depth: MAX_DEPTH,
};

fn list(waivers: &[Waiver]) -> Response {
    let rules: Vec<_> = waivable_rules()
        .map(|rule| json!({"id": rule.id, "advice": rule.advice}))
        .collect();
    json_response(
        200,
        &json!({"schema_version": SCHEMA_VERSION, "ok": true, "waivers": waivers,
                "max_waivers": MAX_WAIVERS, "rules": rules}),
    )
}

/// `PUT` replaces the whole list. A corrupt store is never overwritten.
pub(crate) fn respond_hooks_write_scan(
    method: &str,
    query: Option<&str>,
    body: &[u8],
    daemon_dir: Option<&Path>,
) -> Response {
    if query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let Some(dir) = daemon_dir.filter(|dir| validate_dir_path(dir).is_ok()) else {
        return error(503, UNAVAILABLE);
    };
    let path = dir.join(STORE_FILE_NAME);
    let load = || match read_object(&path, LIMITS) {
        Ok(None) => Some(Vec::new()),
        Ok(Some(doc)) => parse_store(doc),
        Err(_) => None,
    };
    if matches!(method, "GET" | "HEAD") {
        return load().map_or_else(|| error(503, UNAVAILABLE), |waivers| list(&waivers));
    }
    let body: Value =
        match crate::http::parse_json_body_with_limit(body, MAX_HOOKS_WRITE_SCAN_BODY_BYTES) {
            Ok(body) => body,
            Err(response) => return response,
        };
    let entries = body
        .as_object()
        .filter(|fields| fields.len() == 1)
        .and_then(|fields| fields.get("waivers"))
        .and_then(Value::as_array);
    let Some(entries) = entries else {
        return error(400, "invalid_request");
    };
    if entries.len() > MAX_WAIVERS {
        return error(409, "waiver_limit_reached");
    }
    let waivers = entries
        .iter()
        .map(|entry| {
            // Serde also builds structs from arrays, so check the shape first.
            entry.is_object().then_some(())?;
            serde_json::from_value(entry.clone()).ok()
        })
        .collect::<Option<Vec<Waiver>>>()
        .and_then(checked_waivers);
    let Some(waivers) = waivers else {
        return error(400, "invalid_waivers");
    };
    let encoded = json!({"schema_version": STORE_SCHEMA, "waivers": waivers}).to_string();
    if encoded.len() > MAX_STORE_BYTES {
        return error(413, "payload_too_large");
    }
    let Ok(_lock) = lock_for_edit(&path) else {
        return error(503, UNAVAILABLE);
    };
    if load().is_none() {
        return error(503, UNAVAILABLE);
    }
    if atomic(&path, encoded.as_bytes(), None).is_err() {
        return error(500, "hooks_write_failed");
    }
    list(&waivers)
}
