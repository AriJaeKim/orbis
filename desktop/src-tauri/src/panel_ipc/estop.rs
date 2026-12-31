use super::{DaemonClientError, DaemonErrorCode, Value};

// The daemon accepts no DELETE body. Encode only the two fields the operator saw,
// keeping the route and HTTP method under the bridge's existing allowlist.
pub(super) fn resume_query(payload: Option<Value>) -> Result<String, DaemonClientError> {
    let invalid = || DaemonClientError::new(DaemonErrorCode::InvalidInput);
    let fields = payload
        .as_ref()
        .and_then(Value::as_object)
        .filter(|o| o.len() == 2)
        .ok_or_else(invalid)?;
    let mut url = tauri::Url::parse("http://127.0.0.1/").map_err(|_| invalid())?;
    for key in ["activated_at", "activated_by"] {
        let value = fields
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty() && s.len() <= 512)
            .ok_or_else(invalid)?;
        url.query_pairs_mut().append_pair(key, value);
    }
    Ok(url.query().ok_or_else(invalid)?.replace('+', "%20"))
}
