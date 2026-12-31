//! One metadata-only bootstrap page. Never retry against the full thread list.
use super::{
    exchange_with_stage_deadline, parse_object_exchange_bounded, valid_resource_id, DaemonClientError, DaemonErrorCode,
    ExchangeError, LocalApi, IO_DEADLINE, THREADS_ROUTE,
};
use serde_json::Value;

const MAX_BODY_BYTES: usize = 512 * 1024;
const MAX_HEAD_BYTES: usize = 8 * 1024;
const MAX_ROWS: usize = 250;
const MAX_CURSOR_BYTES: usize = 4096;
const MAX_T3_ID_BYTES: usize = 256;

fn valid_cursor(cursor: &str) -> bool {
    (1..=MAX_CURSOR_BYTES).contains(&cursor.len())
        && cursor
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn summary_path(cursor: Option<&str>, include_children: bool) -> Result<String, DaemonClientError> {
    let mut path = format!("{THREADS_ROUTE}?view=summary");
    if include_children {
        path.push_str("&include_children=1");
    }
    if let Some(cursor) = cursor {
        if !valid_cursor(cursor) {
            return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
        }
        path.push_str("&cursor=");
        path.push_str(cursor);
    }
    Ok(path)
}

pub fn list_thread_summaries(api: &LocalApi, cursor: Option<&str>) -> Result<Value, DaemonClientError> {
    fetch_page(cursor, |path| {
        exchange_with_stage_deadline(api, "GET", path, None, IO_DEADLINE, MAX_BODY_BYTES + MAX_HEAD_BYTES)
    })
}

fn fetch_page(
    cursor: Option<&str>,
    mut request: impl FnMut(&str) -> Result<Vec<u8>, ExchangeError>,
) -> Result<Value, DaemonClientError> {
    let reply = request(&summary_path(cursor, true)?);
    if reply.as_deref().is_ok_and(rejected_children_option) {
        return parse_page(request(&summary_path(cursor, false)?), cursor);
    }
    parse_page(reply, cursor)
}

// The shared IPC error allowlist discards unknown codes. Inspect the bounded
// daemon rejection here, without exposing raw error data to the renderer.
fn rejected_children_option(reply: &[u8]) -> bool {
    let Ok((400, _, body)) = super::parse_reply(reply) else {
        return false;
    };
    body.len() <= MAX_BODY_BYTES
        && serde_json::from_slice::<Value>(body).is_ok_and(|v| v["error"]["code"] == "unknown_query_parameter")
}

fn parse_page(exchange: Result<Vec<u8>, ExchangeError>, cursor: Option<&str>) -> Result<Value, DaemonClientError> {
    let page = parse_object_exchange_bounded(exchange, "GET", true, MAX_BODY_BYTES)?;
    let malformed = || DaemonClientError::new(DaemonErrorCode::MalformedResponse);
    let rows = page.get("threads").and_then(Value::as_array).ok_or_else(malformed)?;
    if rows.len() > MAX_ROWS {
        return Err(malformed());
    }
    let mut ids = std::collections::HashSet::with_capacity(rows.len());
    for row in rows {
        let id = row["id"].as_str().ok_or_else(malformed)?;
        if !ids.insert(id) || !is_summary(row, id) {
            return Err(malformed());
        }
    }
    match (page.get("next_cursor"), page.get("has_more")) {
        (Some(Value::Null), Some(Value::Bool(false))) => {}
        (Some(Value::String(next)), Some(Value::Bool(true)))
            if !rows.is_empty() && valid_cursor(next) && Some(next.as_str()) != cursor => {}
        _ => return Err(malformed()),
    }
    Ok(Value::Object(page))
}

// Reject legacy records before IPC. The shared JS decoder normalizes optional flags.
fn is_summary(row: &Value, id: &str) -> bool {
    if row.get("messages").is_some() || row.get("clear_events").is_some() {
        return false;
    }
    // These namespaces are read-only links. Never widen valid_resource_id for native actions.
    if id.starts_with("t3:") || id.starts_with("delegate:") {
        return is_child_link(row, id);
    }
    valid_resource_id(id)
        && row.get("message_count").is_some_and(|v| v.is_null() || v.is_u64())
        && ["title", "provider", "model", "created_at", "updated_at"]
            .iter()
            .all(|key| row[*key].is_string())
        && ["pinned", "starred", "archived"]
            .iter()
            .all(|key| row.get(*key).map_or(true, Value::is_boolean))
}

fn is_child_link(row: &Value, id: &str) -> bool {
    let Some(parent) = row["parent_thread_id"].as_str() else {
        return false;
    };
    if parent == id
        || !(row["updated_at"].is_string() || row["updated_at"].as_f64().is_some_and(f64::is_finite))
        || ["title", "provider", "model", "status"]
            .iter()
            .any(|key| !row[*key].is_null() && !row[*key].is_string())
    {
        return false;
    }
    match row["source"].as_str() {
        Some("t3") => valid_t3_link(id) && valid_t3_link(parent),
        Some("delegate") => id.strip_prefix("delegate:").is_some_and(|run| {
            row["delegate_id"].as_str() == Some(run) && valid_resource_id(run) && valid_resource_id(parent)
        }),
        _ => false,
    }
}

// Match t3_chat::valid. Count the original bytes and preserve literal %3A in the returned ID.
fn valid_t3_link(id: &str) -> bool {
    let Some(raw) = id.strip_prefix("t3:") else {
        return false;
    };
    raw.len() <= MAX_T3_ID_BYTES
        && raw.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && !raw.contains("..")
        && raw
            .replace("%3A", ":")
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b":_-.".contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn page() -> Value {
        json!({
            "schema_version": 1, "has_more": false, "next_cursor": null,
            "threads": [{
                "id": "t1", "title": "test", "model": "m", "provider": "p",
                "created_at": "now", "updated_at": "now", "message_count": null,
                "role": null, "project_id": null
            }]
        })
    }

    fn reply(body: &[u8]) -> Vec<u8> {
        let mut bytes = b"HTTP/1.1 200 OK\r\n\r\n".to_vec();
        bytes.extend_from_slice(body);
        bytes
    }

    fn parse(p: &Value) -> Result<Value, DaemonClientError> {
        parse_page(Ok(reply(&serde_json::to_vec(p).unwrap())), None)
    }

    fn t3() -> Value {
        json!({
            "id": "t3:thread:delegated-task:x%3A1.2", "source": "t3", "parent_thread_id": "t3:main",
            "title": null, "model": null, "provider": null, "updated_at": 1
        })
    }

    fn delegate() -> Value {
        json!({
            "id": "delegate:run1", "source": "delegate", "delegate_id": "run1", "parent_thread_id": "t1",
            "title": "Check", "provider": "p", "model": "m", "status": "working", "updated_at": "now"
        })
    }

    #[test]
    fn summary_preserves_read_only_children_on_mixed_and_child_only_pages() {
        let mut p = page();
        for child in [t3(), delegate()] {
            assert!(!valid_resource_id(child["id"].as_str().unwrap()));
            p["threads"].as_array_mut().unwrap().push(child);
        }
        p["has_more"] = json!(true);
        p["next_cursor"] = json!("next_1");
        assert_eq!(parse(&p).unwrap(), p);
        p["threads"] = json!([{"id": "t3:a", "source": "t3", "parent_thread_id": "t3:b", "updated_at": 0}]);
        assert_eq!(parse(&p).unwrap(), p);
        assert_eq!(
            parse_page(Ok(reply(&serde_json::to_vec(&p).unwrap())), Some("next_1"))
                .unwrap_err()
                .code,
            DaemonErrorCode::MalformedResponse
        );
    }

    #[test]
    fn summary_rejects_invalid_child_links_and_duplicate_ids() {
        for (mut child, key, value) in [
            (t3(), "source", json!("delegate")),
            (t3(), "id", json!("t3:")),
            (t3(), "id", json!("t3:_bad")),
            (t3(), "id", json!("t3:a%2Fb")),
            (t3(), "id", json!("t3:a%3ab")),
            (t3(), "parent_thread_id", json!("t3:a..b")),
            (t3(), "parent_thread_id", json!("t1")),
            (t3(), "parent_thread_id", t3()["id"].clone()),
            (delegate(), "source", json!("t3")),
            (delegate(), "delegate_id", json!("other")),
            (delegate(), "delegate_id", Value::Null),
            (delegate(), "parent_thread_id", json!("t3:a")),
            (delegate(), "parent_thread_id", json!("CON")),
            (delegate(), "parent_thread_id", Value::Null),
            (delegate(), "status", json!(false)),
            (delegate(), "updated_at", Value::Null),
            (t3(), "title", json!([])),
            (t3(), "provider", json!(1)),
            (t3(), "model", json!({})),
            (t3(), "messages", Value::Null),
            (delegate(), "clear_events", json!([])),
        ] {
            child[key] = value;
            let mut p = page();
            p["threads"].as_array_mut().unwrap().push(child);
            assert_eq!(parse(&p).unwrap_err().code, DaemonErrorCode::MalformedResponse, "{p}");
        }
        let mut p = page();
        p["threads"] = json!([t3(), delegate(), t3()]);
        assert_eq!(parse(&p).unwrap_err().code, DaemonErrorCode::MalformedResponse);
    }

    #[test]
    fn summary_bounds_child_ids_before_decoding_and_counts_all_rows() {
        let mut p = page();
        let raw = format!("{}%3A", "a".repeat(MAX_T3_ID_BYTES - 3));
        let run = "x".repeat(super::super::MAX_ID_LEN);
        p["threads"] = json!([t3(), delegate()]);
        p["threads"][0]["id"] = json!(format!("t3:{raw}"));
        p["threads"][1]["id"] = json!(format!("delegate:{run}"));
        p["threads"][1]["delegate_id"] = json!(run);
        assert_eq!(parse(&p).unwrap(), p);
        for key in ["id", "parent_thread_id"] {
            let mut bad = p.clone();
            bad["threads"][0][key] = json!(format!("t3:{raw}x"));
            assert_eq!(parse(&bad).unwrap_err().code, DaemonErrorCode::MalformedResponse);
        }
        for bad_run in ["NUL".to_owned(), format!("{run}x")] {
            let mut bad = p.clone();
            bad["threads"][1]["id"] = json!(format!("delegate:{bad_run}"));
            bad["threads"][1]["delegate_id"] = json!(bad_run);
            assert_eq!(parse(&bad).unwrap_err().code, DaemonErrorCode::MalformedResponse);
        }
        let mut p = page();
        for n in 1..MAX_ROWS {
            let mut child = t3();
            child["id"] = json!(format!("t3:child{n}"));
            p["threads"].as_array_mut().unwrap().push(child);
        }
        assert_eq!(parse(&p).unwrap(), p);
        p["threads"].as_array_mut().unwrap().push(delegate());
        assert_eq!(parse(&p).unwrap_err().code, DaemonErrorCode::MalformedResponse);
    }

    #[test]
    fn summary_targets_only_accept_opaque_safe_cursors() {
        let first = format!("{THREADS_ROUTE}?view=summary&include_children=1");
        assert_eq!(summary_path(None, true).unwrap(), first);
        let token = "A_0-".repeat(MAX_CURSOR_BYTES / 4);
        assert_eq!(summary_path(Some(&token), true).unwrap(), format!("{first}&cursor={token}"));
        for bad in [
            "",
            "x\n",
            "a=b",
            "x&view=full",
            "/",
            "文",
            &"x".repeat(MAX_CURSOR_BYTES + 1),
        ] {
            assert_eq!(summary_path(Some(bad), true).unwrap_err().code, DaemonErrorCode::InvalidInput);
        }
    }

    #[test]
    fn older_daemon_retries_only_the_option_with_the_same_cursor() {
        let base = format!("{THREADS_ROUTE}?view=summary");
        for (cursor, suffix) in [(None, ""), (Some("A_2-z"), "&cursor=A_2-z")] {
            let mut paths = Vec::new();
            let result = fetch_page(cursor, |path| {
                paths.push(path.to_owned());
                if paths.len() == 1 {
                    Ok(UNSUPPORTED.to_vec())
                } else {
                    Ok(reply(&serde_json::to_vec(&page()).unwrap()))
                }
            });
            assert_eq!(result.unwrap(), page());
            assert_eq!(
                paths,
                [format!("{base}&include_children=1{suffix}"), format!("{base}{suffix}")]
            );
        }
    }

    const UNSUPPORTED: &[u8] =
        b"HTTP/1.1 400 Bad Request\r\n\r\n{\"schema_version\":1,\"error\":{\"code\":\"unknown_query_parameter\"}}";

    #[test]
    fn summary_retry_is_bounded_and_propagates_cursor_expiry() {
        let expired = b"HTTP/1.1 409 Conflict\r\n\r\n{\"error\":{\"code\":\"cursor_expired\"}}";
        for (last, expected) in [(UNSUPPORTED, None), (expired.as_slice(), Some("cursor_expired"))] {
            let mut calls = 0;
            let err = fetch_page(Some("old"), |_| {
                calls += 1;
                let response = if calls == 1 { UNSUPPORTED } else { last };
                Ok(response.to_vec())
            })
            .unwrap_err();
            assert_eq!(calls, 2);
            assert_eq!(err.code, DaemonErrorCode::HttpError);
            assert_eq!(err.daemon_code, expected);
        }
    }

    #[test]
    fn only_a_structured_bad_request_can_disable_children() {
        for (status, body) in [
            ("400 Bad Request", r#"{"error":{"code":"invalid_thread_list_cursor"}}"#),
            ("400 Bad Request", r#"{"code":"unknown_query_parameter"}"#),
            ("400 Bad Request", "unknown_query_parameter"),
            ("503 Unavailable", r#"{"error":{"code":"unknown_query_parameter"}}"#),
            ("200 OK", r#"{"schema_version":1,"error":{"code":"unknown_query_parameter"}}"#),
            ("409 Conflict", r#"{"error":{"code":"cursor_expired"}}"#),
        ] {
            let mut calls = 0;
            let result = fetch_page(Some("old"), |_| {
                calls += 1;
                Ok(format!("HTTP/1.1 {status}\r\n\r\n{body}").into_bytes())
            });
            assert!(result.is_err());
            assert_eq!(calls, 1, "{status} {body}");
        }
        let mut oversized = UNSUPPORTED.to_vec();
        oversized.resize(MAX_BODY_BYTES + MAX_HEAD_BYTES, b' ');
        assert!(!rejected_children_option(&oversized));
    }

    #[test]
    fn summary_body_limit_excludes_headers_but_includes_whitespace() {
        let mut bytes = serde_json::to_vec(&page()).unwrap();
        bytes.resize(MAX_BODY_BYTES, b' ');
        assert_eq!(parse_page(Ok(reply(&bytes)), None).unwrap(), page());
        bytes.push(b' ');
        assert_eq!(
            parse_page(Ok(reply(&bytes)), None).unwrap_err().code,
            DaemonErrorCode::ResponseTooLarge
        );
    }

    #[test]
    fn summary_rejects_transcripts_invalid_counts_and_excess_rows() {
        for (key, value) in [
            ("messages", json!([])),
            ("clear_events", json!([])),
            ("message_count", json!(-1)),
        ] {
            let mut p = page();
            p["threads"][0][key] = value;
            assert_eq!(parse(&p).unwrap_err().code, DaemonErrorCode::MalformedResponse);
        }
        let mut p = page();
        let rows = p["threads"].as_array_mut().unwrap();
        for n in 2..=MAX_ROWS + 1 {
            let mut row = rows[0].clone();
            row["id"] = json!(format!("t{n}"));
            rows.push(row);
        }
        assert_eq!(parse(&p).unwrap_err().code, DaemonErrorCode::MalformedResponse);
        p["threads"].as_array_mut().unwrap().pop();
        assert!(parse(&p).is_ok());
    }

    #[test]
    fn summary_requires_progress_and_preserves_expired_cursor_error() {
        let mut p = page();
        p["has_more"] = json!(true);
        p["next_cursor"] = json!("next_1");
        let bytes = reply(&serde_json::to_vec(&p).unwrap());
        assert_eq!(parse_page(Ok(bytes.clone()), None).unwrap(), p);
        assert_eq!(
            parse_page(Ok(bytes), Some("next_1")).unwrap_err().code,
            DaemonErrorCode::MalformedResponse
        );
        let expired = b"HTTP/1.1 409 Conflict\r\n\r\n{\"error\":{\"code\":\"cursor_expired\"}}";
        assert_eq!(
            parse_page(Ok(expired.to_vec()), Some("old")).unwrap_err().daemon_code,
            Some("cursor_expired")
        );
    }
}
