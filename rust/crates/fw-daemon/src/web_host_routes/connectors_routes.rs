//! Connector metadata only. Tests inspect local configuration and never transmit credentials.
use super::{desktop_settings::*, *};

const MAX_CONNECTORS: usize = 32;
const MAX_CONNECTOR_EVENTS: usize = 32;
const MAX_EVENT_NAME_BYTES: usize = 64;
const MAX_LABEL_CHARS: usize = 80;
const MAX_TARGET_CHARS: usize = 120;
const MAX_ENDPOINT_BYTES: usize = 240;
const ENV_LENGTH: std::ops::RangeInclusive<usize> = 2..=128;
const PROVIDERS: &[(&str, &str)] = &[
    ("slack", "notification_sink"),
    ("discord", "notification_sink"),
    ("telegram", "notification_sink"),
    ("generic_webhook", "notification_sink"),
    ("jira", "work_tracker"),
    ("linear", "work_tracker"),
    ("github_issues", "work_tracker"),
];

pub(super) const LIST: SettingsList = SettingsList {
    key: "connectors",
    file: "connectors.json",
    max_count: MAX_CONNECTORS,
    route: DesktopRoute::Connectors,
    validate: valid,
};

fn connector_id(id: &str) -> bool {
    id.len() <= MAX_ID_BYTES
        && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn env_name(name: &str) -> bool {
    ENV_LENGTH.contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_uppercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

fn endpoint_url(url: &str) -> bool {
    if url.is_empty() {
        return true;
    }
    if url.len() > MAX_ENDPOINT_BYTES
        || url.contains(['?', '#', '@', '\\'])
        || url.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return false;
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    let host = rest.split('/').next().unwrap_or_default();
    match scheme {
        "https" => crate::http::parse_authority(host).is_some_and(|a| {
            crate::browser_url_policy::EgressPolicy::Endpoint.check_host_text(&a.name).is_ok()
        }),
        "http" => crate::http::is_strict_loopback_host(Some(host)),
        _ => false,
    }
}

// The credential is supplied by environment variable. Webhook tokens can also
// be path components with no recognizable API-key prefix.
pub(crate) fn safe_metadata(value: &str) -> bool {
    use fw_core::secrets::{has_url_credentials, looks_like_raw_secret};
    const MIN_OPAQUE_LEN: usize = 20;
    let sensitive = |text: &str| {
        if looks_like_raw_secret(text, false) || has_url_credentials(text) {
            return true;
        }
        let lower = text.replace('\\', "/").to_ascii_lowercase();
        if lower.contains("/services/") || lower.contains("/webhooks/") {
            return true;
        }
        lower.split('/').skip(1).any(|part| {
            part.strip_prefix("bot")
                .and_then(|s| s.split_once(':'))
                .is_some_and(|(id, token)| {
                    !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) && !token.is_empty()
                })
        }) || text.split_whitespace().any(|word| {
            let path = word.split_once("://").map_or(word, |(_, rest)| rest);
            path.split(['/', '\\']).skip(1).any(|part| {
                part.len() >= MIN_OPAQUE_LEN
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
            })
        })
    };
    if sensitive(value) {
        return false;
    }
    !value.contains('%')
        || crate::workspace_routes::percent_decode(value)
            .is_ok_and(|decoded| !decoded.contains('%') && !sensitive(&decoded))
}

fn valid_event_name(name: &str) -> bool {
    (1..=MAX_EVENT_NAME_BYTES).contains(&name.len())
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        && !name.contains("..")
        && !fw_core::secrets::looks_like_raw_secret(name, true)
        && safe_metadata(name)
}

fn valid_events(obj: &serde_json::Map<String, Value>) -> bool {
    let Some(raw) = obj.get("events") else {
        return true;
    };
    let Some(items) = raw.as_array() else {
        return false;
    };
    if items.len() > MAX_CONNECTOR_EVENTS {
        return false;
    }
    let mut seen = std::collections::HashSet::with_capacity(items.len());
    items.iter().all(|entry| {
        entry
            .as_str()
            .is_some_and(|name| valid_event_name(name) && seen.insert(name))
    })
}

fn valid(item: &Value) -> bool {
    const REQUIRED_FIELD_COUNT: usize = 11;
    let Some(obj) = item.as_object() else {
        return false;
    };
    let expected_fields = REQUIRED_FIELD_COUNT + usize::from(obj.contains_key("events"));
    let Some(id) = item["id"].as_str() else {
        return false;
    };
    obj.len() == expected_fields
        && connector_id(id)
        && PROVIDERS.iter().any(|&(provider, kind)| {
            item["providerId"] == provider
                && item["kind"] == kind
                && (item["builtin"] == false
                    || (item["builtin"] == true && id.strip_prefix("builtin-") == Some(provider)))
        })
        && text(&item["label"], MAX_LABEL_CHARS, true)
        && item["enabled"].is_boolean()
        && item["requireHumanApproval"].is_boolean()
        && item["redactPayloads"] == true
        && item["credentialEnv"]
            .as_str()
            .is_some_and(|name| env_name(name) || (name.is_empty() && item["enabled"] == false))
        && text(&item["target"], MAX_TARGET_CHARS, false)
        && item["endpointUrl"].as_str().is_some_and(endpoint_url)
        && ["endpointUrl", "target", "label"]
            .iter()
            .all(|k| item[*k].as_str().is_some_and(safe_metadata))
        && valid_events(obj)
}

pub(super) fn test(dir: &Path, id: &str) -> Response {
    if !connector_id(id) {
        return bad_request();
    }
    let Ok(doc) = LIST.load(dir) else {
        return unavailable();
    };
    let entry = doc[LIST.key]
        .as_array()
        .and_then(|items| items.iter().find(|c| c["id"] == id));
    let builtin = PROVIDERS
        .iter()
        .any(|&(provider, _)| id.strip_prefix("builtin-") == Some(provider));
    if entry.is_none() && !builtin {
        return error(404, "connector_not_found");
    }
    // LIST.load has revalidated the endpoint and environment variable name.
    // Unconfigured built-ins have an empty credentialEnv in the desktop catalog.
    let configured = entry
        .and_then(|c| c["credentialEnv"].as_str())
        .filter(|name| !name.is_empty())
        .and_then(std::env::var_os)
        .is_some_and(|secret| !secret.is_empty());
    let detail = if configured {
        "Credential present and endpoint configuration valid."
    } else {
        "Credential unavailable or not configured."
    };
    json_response(
        200,
        &json!({"schema_version":SCHEMA_VERSION,"id":id,"ok":configured,"detail":detail}),
    )
}

#[cfg(test)]
mod endpoint_tests {
    use super::endpoint_url;

    #[test]
    fn endpoints_follow_the_shared_egress_policy() {
        for host in [
            "169.254.169.254",
            "2852039166",
            "metadata.google.internal",
            "[fd20:ce::254]",
            "[::ffff:169.254.169.254]",
            "0.0.0.0",
            "hooks.example.com:0443",
            "metadata.google.internal..",
            "localhost..",
            "...",
        ] {
            assert!(!endpoint_url(&format!("https://{host}/hook")), "{host}");
        }
        for host in ["hooks.example.com", "192.168.1.10:8443", "box.tail1234.ts.net"] {
            assert!(endpoint_url(&format!("https://{host}/hook")), "{host}");
        }
    }
}
