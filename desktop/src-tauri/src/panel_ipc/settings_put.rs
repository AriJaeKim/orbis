//! Body checks for settings `PUT`s a desktop panel may send: connector metadata (`PUT /v1/connectors`)
//! skills and pre-tool rules (`PUT /v1/hooks/pretool-rules`). Each item must carry exactly the panel's fields with the
//! panel's own limits, so nothing else (a raw secret field, a remote URL with credentials, an unknown flag)
//! reaches the daemon.

use serde_json::{Map, Value};

pub const MAX_CONNECTORS: usize = 32;
pub const MAX_PRETOOL_RULES: usize = 64;
const MAX_LIST_ITEMS: usize = 50;
const MAX_PATTERN_CHARS: usize = 200;

pub(super) fn skill(value: &Value) -> bool {
    let Some(item) = value.as_object() else { return false };
    let Some(name) = value["name"].as_str() else { return false };
    exact_keys(item, &["id", "name", "path", "triggerDescription", "enabled"])
        && value["id"].as_str().is_some_and(super::item_id)
        && super::item_id(name)
        && value["path"] == format!(".agents/skills/{name}/SKILL.md")
        && text(&value["triggerDescription"], 1024, false)
        && value["enabled"].is_boolean()
}

const PROVIDERS: &[(&str, &str)] = &[
    ("slack", "notification_sink"),
    ("discord", "notification_sink"),
    ("telegram", "notification_sink"),
    ("generic_webhook", "notification_sink"),
    ("jira", "work_tracker"),
    ("linear", "work_tracker"),
    ("github_issues", "work_tracker"),
];
const BUILTIN_HOOKS: &[&str] = &[
    "secret-guard",
    "destructive-cmd-guard",
    "protected-paths-guard",
    "branch-push-guard",
    "auto-refill-advisory",
    "pacing-gate",
];
const ACTIONS: &[&str] = &["block", "warn", "advisory", "off"];

fn exact_keys(item: &Map<String, Value>, keys: &[&str]) -> bool {
    item.len() == keys.len() && keys.iter().all(|key| item.contains_key(*key))
}

/// A string of at most `max` characters with no control characters; `required` also refuses blank text.
fn text(value: &Value, max: usize, required: bool) -> bool {
    value.as_str().is_some_and(|s| {
        s.chars().count() <= max && !s.chars().any(char::is_control) && (!required || !s.trim().is_empty())
    })
}

fn flag(item: &Map<String, Value>, key: &str) -> bool {
    item.get(key).is_some_and(Value::is_boolean)
}

/// The connector id the host can address: an ASCII alphanumeric, then alphanumerics, `_` or `-`.
fn connector_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// An environment variable NAME (`^[A-Z][A-Z0-9_]{1,127}$`), or empty when none is configured.
fn env_name(name: &str) -> bool {
    name.is_empty()
        || ((2..=128).contains(&name.len())
            && name.starts_with(|c: char| c.is_ascii_uppercase())
            && name.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'))
}

/// Empty, or an HTTPS URL, or plain HTTP to the loopback host, with no userinfo, query, fragment or whitespace.
fn endpoint_url(url: &str) -> bool {
    if url.is_empty() {
        return true;
    }
    let rest = url.strip_prefix("https://").or_else(|| {
        ["localhost", "127.0.0.1", "[::1]"].iter().find_map(|host| {
            url.strip_prefix("http://")?
                .strip_prefix(host)
                .filter(|tail| tail.is_empty() || tail.starts_with([':', '/']))
                .map(|_| &url[7..])
        })
    });
    url.len() <= 240
        && rest.is_some_and(|r| !r.is_empty() && !r.starts_with(['/', ':']))
        && !url.bytes().any(|b| b.is_ascii_whitespace() || b.is_ascii_control() || matches!(b, b'?' | b'#' | b'@' | b'\\'))
}

/// One sanitized connector entry, as the panel persists it.
pub fn connector(value: &Value) -> bool {
    let Some(item) = value.as_object() else { return false };
    let keys = [
        "id", "providerId", "kind", "builtin", "label", "enabled", "requireHumanApproval", "redactPayloads",
        "credentialEnv", "target", "endpointUrl",
    ];
    let id = item.get("id").and_then(Value::as_str).unwrap_or_default();
    let provider = item.get("providerId").and_then(Value::as_str).unwrap_or_default();
    let env = item.get("credentialEnv").and_then(Value::as_str);
    exact_keys(item, &keys)
        && connector_id(id)
        && PROVIDERS.iter().any(|(p, kind)| *p == provider && item["kind"] == *kind)
        && flag(item, "builtin")
        && (item["builtin"] == false || id.strip_prefix("builtin-") == Some(provider))
        && text(&item["label"], 80, true)
        && flag(item, "enabled")
        && flag(item, "requireHumanApproval")
        && item["redactPayloads"] == true
        && env.is_some_and(env_name)
        && (item["enabled"] == false || env.is_some_and(|e| !e.is_empty()))
        && text(&item["target"], 120, false)
        && item["endpointUrl"].as_str().is_some_and(endpoint_url)
}

fn rule_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn patterns(value: &Value) -> bool {
    value
        .as_array()
        .is_some_and(|items| items.len() <= MAX_LIST_ITEMS && items.iter().all(|p| text(p, MAX_PATTERN_CHARS, true)))
}

/// One pre-tool rule, as the panel edits it. A built-in rule must keep a built-in hook id.
pub fn pretool_rule(value: &Value) -> bool {
    let Some(item) = value.as_object() else { return false };
    let keys = [
        "id", "builtin", "label", "description", "enabled", "action", "failClosed", "timeoutMs", "matchTools",
        "patterns", "protectedPaths",
    ];
    let id = item.get("id").and_then(Value::as_str).unwrap_or_default();
    exact_keys(item, &keys)
        && rule_id(id)
        && flag(item, "builtin")
        && (item["builtin"] == false || BUILTIN_HOOKS.contains(&id))
        && text(&item["label"], 120, true)
        && text(&item["description"], 400, false)
        && flag(item, "enabled")
        && item["action"].as_str().is_some_and(|a| ACTIONS.contains(&a))
        && flag(item, "failClosed")
        && item["timeoutMs"].as_u64().is_some_and(|ms| (100..=60_000).contains(&ms))
        && patterns(&item["matchTools"])
        && patterns(&item["patterns"])
        && patterns(&item["protectedPaths"])
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use serde_json::json;

    pub fn connector_entry() -> Value {
        json!({"id":"builtin-slack","providerId":"slack","kind":"notification_sink","builtin":true,"label":"Slack",
            "enabled":true,"requireHumanApproval":true,"redactPayloads":true,"credentialEnv":"FW_SLACK_ENV",
            "target":"#ops","endpointUrl":"https://hooks.example.test/notify"})
    }

    pub fn rule_entry() -> Value {
        json!({"id":"secret-guard","builtin":true,"label":"Secret guard","description":"Blocks secrets.","enabled":true,
            "action":"block","failClosed":true,"timeoutMs":1500,"matchTools":["*"],"patterns":["re:sk-[a-z]+"],
            "protectedPaths":[]})
    }

    #[test]
    fn accepts_panel_entries_and_refuses_each_unsafe_field() {
        assert!(connector(&connector_entry()));
        for url in ["", "http://localhost:8787/hook", "http://127.0.0.1/x", "http://[::1]:9/x"] {
            let mut entry = connector_entry();
            entry["endpointUrl"] = json!(url);
            assert!(connector(&entry), "{url}");
        }
        for (key, value) in [
            ("id", json!("../x")),
            ("id", json!("builtin-discord")),
            ("providerId", json!("smtp")),
            ("kind", json!("work_tracker")),
            ("redactPayloads", json!(false)),
            ("credentialEnv", json!("xoxb-raw-secret")),
            ("credentialEnv", json!("")),
            ("label", json!(" ")),
            ("target", json!("a\nb")),
            ("endpointUrl", json!("http://example.test/hook")),
            ("endpointUrl", json!("https://user:pw@example.test/x")),
            ("endpointUrl", json!("https://example.test/x?token=1")),
            ("endpointUrl", json!("http://localhost.evil.test/x")),
            ("endpointUrl", json!("https://")),
            ("secret", json!("x")),
        ] {
            let mut entry = connector_entry();
            entry[key] = value;
            assert!(!connector(&entry), "{key}");
        }
        assert!(pretool_rule(&rule_entry()));
        let mut custom = rule_entry();
        custom["id"] = json!("custom-no-curl-2");
        custom["builtin"] = json!(false);
        assert!(pretool_rule(&custom));
        for (key, value) in [
            ("id", json!("custom-x")),
            ("id", json!("Secret")),
            ("action", json!("allow")),
            ("timeoutMs", json!(99)),
            ("timeoutMs", json!(60_001)),
            ("timeoutMs", json!(1.5)),
            ("patterns", json!([""])),
            ("patterns", json!(["x".repeat(201)])),
            ("matchTools", json!(vec!["Bash"; 51])),
            ("protectedPaths", json!("/etc")),
            ("label", json!("")),
            ("command", json!("rm -rf /")),
        ] {
            let mut entry = rule_entry();
            entry[key] = value;
            assert!(!pretool_rule(&entry), "{key}");
        }
    }
}
