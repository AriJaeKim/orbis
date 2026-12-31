use serde_json::Value;

pub(super) const EVENTS: &str = "/v1/turns/events";
pub(super) const SETTLEMENT: &str = "/v1/turns/settlement";
pub(super) const WATCH: &str = "/v1/x-watch";

fn thread(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b':' | b'.'))
}

// The daemon parses raw ASCII identifiers, including literal colons in MCP thread IDs.
pub(super) fn turn_route(pattern: &str, route: &str) -> bool {
    let Some(query) = route
        .strip_prefix(pattern)
        .and_then(|s| s.strip_prefix('?'))
    else {
        return pattern == EVENTS && route == EVENTS;
    };
    if pattern == SETTLEMENT {
        return query.strip_prefix("thread_id=").is_some_and(thread);
    }
    let Some((seq, tail)) = query
        .strip_prefix("after_seq=")
        .and_then(|s| s.split_once("&limit=100"))
    else {
        return false;
    };
    seq.bytes().all(|b| b.is_ascii_digit())
        && seq.parse::<i64>().is_ok()
        && (tail.is_empty() || tail.strip_prefix("&thread_id=").is_some_and(thread))
}

fn feed(key: &str, value: &Value) -> bool {
    if value.is_null() {
        return true;
    }
    let Some(raw) = value.as_str() else {
        return false;
    };
    if raw.len() > 2048 || raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let Ok(url) = tauri::Url::parse(raw) else {
        return false;
    };
    let Some(host) = url.domain() else {
        return false;
    };
    let host = host.trim_end_matches('.');
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || !host.contains('.')
    {
        return false;
    }
    // The daemon additionally validates DNS and pins public addresses before fetching.
    match key {
        "github_atom_url" => host == "github.com" && url.path().ends_with(".atom"),
        "github_starred_url" => {
            host == "api.github.com"
                && url.path().starts_with("/users/")
                && url.path().ends_with("/starred")
        }
        _ => !["x.com", "twitter.com", "localhost", "local", "internal"]
            .iter()
            .any(|name| host == *name || host.ends_with(&format!(".{name}"))),
    }
}

pub(super) fn watch_patch(value: &Value) -> bool {
    let Some(body) = value.as_object() else {
        return false;
    };
    let Some(handle) = value["handle"].as_str() else {
        return false;
    };
    let id = handle.strip_prefix('@').unwrap_or(handle);
    if !(1..=15).contains(&id.len()) || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return false;
    }
    body.len() == 1
        || (body.len() == 6
            && value["enabled"].is_boolean()
            && value["interval_seconds"]
                .as_u64()
                .is_some_and(|n| (900..=86400).contains(&n))
            && ["rss_atom_url", "github_atom_url", "github_starred_url"]
                .iter()
                .all(|key| body.get(*key).is_some_and(|v| feed(key, v))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn scoped_queries_and_closed_patch_shape() {
        assert!(turn_route(
            EVENTS,
            "/v1/turns/events?after_seq=7&limit=100&thread_id=mcp:a"
        ));
        assert!(turn_route(
            SETTLEMENT,
            "/v1/turns/settlement?thread_id=mcp:a"
        ));
        assert!(!turn_route(
            SETTLEMENT,
            "/v1/turns/settlement?thread_id=a&thread_id=b"
        ));
        assert!(!turn_route(
            EVENTS,
            "/v1/turns/events?after_seq=0&limit=1000"
        ));
        let mut body = json!({"handle":"@sample","enabled":true,"interval_seconds":900,
            "rss_atom_url":"https://example.org/feed","github_atom_url":null,"github_starred_url":null});
        assert!(watch_patch(&body));
        body["rss_atom_url"] = json!("https://x.com/sample");
        assert!(!watch_patch(&body));
        assert!(!watch_patch(&json!({"handle":"sample","token":"invalid"})));
    }
}
