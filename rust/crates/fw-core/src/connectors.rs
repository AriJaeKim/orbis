//! Provider-independent connector configuration and export boundaries.
#![forbid(unsafe_code)]

use crate::redact::scrub_for_export;
use crate::secrets::{REDACTED, looks_like_raw_secret};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::LazyLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorKind {
    Messaging,
    WorkTracker,
    ThreadSource,
}

/// Public routing metadata and an optional secret reference.
#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorConfig {
    pub id: String,
    pub kind: ConnectorKind,
    pub adapter: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub require_human_approval: bool,
    pub endpoint_url: Option<String>,
    pub secret_env_var: Option<String>,
    #[serde(default)]
    pub events: Vec<String>,
    #[serde(default = "default_true")]
    pub redact_payloads: bool,
}

fn default_true() -> bool {
    true
}

/// Errors carry no untrusted configuration or payload text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectorError {
    InvalidId,
    InvalidAdapter,
    InvalidEndpoint,
    InvalidSecretEnvironmentVariable,
    InvalidEvent,
    RedactionRequired,
    Disabled,
    WrongKind,
    EventNotAllowed,
    ApprovalRequired,
}

impl fmt::Display for ConnectorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidId => "invalid connector id",
            Self::InvalidAdapter => "invalid connector adapter id",
            Self::InvalidEndpoint => "invalid connector endpoint URL",
            Self::InvalidSecretEnvironmentVariable => {
                "invalid connector secret environment variable"
            }
            Self::InvalidEvent => "invalid connector event name",
            Self::RedactionRequired => "connector payload redaction is required",
            Self::Disabled => "connector is disabled",
            Self::WrongKind => "connector does not support outbound notifications",
            Self::EventNotAllowed => "event is outside the connector allowlist",
            Self::ApprovalRequired => "outbound notification requires human approval",
        })
    }
}

impl std::error::Error for ConnectorError {}

static LABEL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A[a-zA-Z0-9][a-zA-Z0-9_.-]{0,63}\z").unwrap());
static ENV_NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\A[A-Z_][A-Z0-9_]*\z").unwrap());
// Restrict endpoints to a URL subset that transports can interpret consistently.
static ENDPOINT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\A(?i:(https?))://(\[[0-9a-fA-F:.]+\]|[a-zA-Z0-9.-]+)(?::([0-9]+))?(/[a-zA-Z0-9/_.~-]*)?\z",
    )
    .unwrap()
});
static PATH_TEXT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[/\\]|\b[A-Za-z]:[^[:space:]]").unwrap());
static BOT_TOKEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b[0-9]{5,}:[A-Za-z0-9_-]{20,}\b").unwrap());

fn valid_label(value: &str) -> bool {
    LABEL.is_match(value) && !value.contains("..") && !looks_like_raw_secret(value, true)
}

fn valid_endpoint(value: &str) -> bool {
    let Some(parts) = ENDPOINT.captures(value) else {
        return false;
    };
    if looks_like_raw_secret(value, false)
        || parts
            .get(3)
            .is_some_and(|port| !matches!(port.as_str().parse::<u16>(), Ok(1..=u16::MAX)))
        || parts.get(4).is_some_and(|path| {
            path.as_str()
                .split('/')
                .any(|segment| matches!(segment, "." | ".."))
        })
    {
        return false;
    }

    let host = &parts[2];
    let loopback = if host.starts_with('[') {
        let Ok(ip) = host[1..host.len() - 1].parse::<Ipv6Addr>() else {
            return false;
        };
        ip.is_loopback()
    } else if let Ok(ip) = host.parse::<Ipv4Addr>() {
        ip.is_loopback()
    } else {
        let valid_dns = host.len() <= 253
            && host.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && !label.starts_with('-')
                    && !label.ends_with('-')
            });
        // Reject alternate numeric IPv4 spellings that clients can interpret differently.
        let last_label = host.rsplit('.').next().unwrap_or_default();
        let numeric_host = last_label.bytes().all(|byte| byte.is_ascii_digit())
            || last_label.to_ascii_lowercase().starts_with("0x");
        if !valid_dns || numeric_host {
            return false;
        }
        host.eq_ignore_ascii_case("localhost")
    };
    parts[1].eq_ignore_ascii_case("https") || loopback
}

/// Validate configuration without DNS, environment lookups, or I/O.
///
/// An omitted endpoint supports local adapters and adapter-supplied defaults.
pub fn validate_connector_config(config: &ConnectorConfig) -> Result<(), ConnectorError> {
    if !valid_label(&config.id) {
        return Err(ConnectorError::InvalidId);
    }
    if !valid_label(&config.adapter) {
        return Err(ConnectorError::InvalidAdapter);
    }
    if config
        .endpoint_url
        .as_deref()
        .is_some_and(|url| !valid_endpoint(url))
    {
        return Err(ConnectorError::InvalidEndpoint);
    }
    if config
        .secret_env_var
        .as_deref()
        .is_some_and(|name| !ENV_NAME.is_match(name) || looks_like_raw_secret(name, true))
    {
        return Err(ConnectorError::InvalidSecretEnvironmentVariable);
    }
    if config.events.iter().any(|event| !valid_label(event)) {
        return Err(ConnectorError::InvalidEvent);
    }
    if !config.redact_payloads {
        return Err(ConnectorError::RedactionRequired);
    }
    Ok(())
}

fn scrub_payload(text: &str, home: Option<&str>) -> String {
    let scrubbed = scrub_for_export(text, home);
    // Suppress residual path and URL lines to remove file names, paths with
    // spaces, and URL secrets left after home-directory anonymization.
    scrubbed
        .split('\n')
        .map(|line| {
            if PATH_TEXT.is_match(line)
                || BOT_TOKEN.is_match(line)
                || looks_like_raw_secret(line, false)
            {
                REDACTED
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Redacted work-item fields produced by a read-only tracker adapter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NormalizedWorkItem {
    id: String,
    title: String,
    status: String,
    description: String,
}

impl NormalizedWorkItem {
    pub fn new(id: &str, title: &str, status: &str, description: &str, home: Option<&str>) -> Self {
        Self {
            id: scrub_payload(id, home),
            title: scrub_payload(title, home),
            status: scrub_payload(status, home),
            description: scrub_payload(description, home),
        }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn status(&self) -> &str {
        &self.status
    }

    pub fn description(&self) -> &str {
        &self.description
    }
}

/// A policy-checked notification constructed through prepare_outbound_notification.
#[derive(Debug, Serialize)]
pub struct OutboundNotification {
    connector_id: String,
    event: String,
    title: String,
    body: String,
}

impl OutboundNotification {
    pub fn connector_id(&self) -> &str {
        &self.connector_id
    }

    pub fn event(&self) -> &str {
        &self.event
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn body(&self) -> &str {
        &self.body
    }
}

/// Validate policy and scrub a notification before passing it to a sink.
///
/// The caller must verify human approval for this specific destination and message.
pub fn prepare_outbound_notification(
    config: &ConnectorConfig,
    event: &str,
    title: &str,
    body: &str,
    human_approved: bool,
    home: Option<&str>,
) -> Result<OutboundNotification, ConnectorError> {
    validate_connector_config(config)?;
    if !config.enabled {
        return Err(ConnectorError::Disabled);
    }
    if config.kind != ConnectorKind::Messaging {
        return Err(ConnectorError::WrongKind);
    }
    if !config.events.iter().any(|allowed| allowed == event) {
        return Err(ConnectorError::EventNotAllowed);
    }
    if config.require_human_approval && !human_approved {
        return Err(ConnectorError::ApprovalRequired);
    }

    Ok(OutboundNotification {
        connector_id: config.id.clone(),
        event: event.to_owned(),
        title: scrub_payload(title, home),
        body: scrub_payload(body, home),
    })
}

/// Adapter for one configured messaging destination.
///
/// The adapter must reject messages prepared for a different connector id.
pub trait NotificationSink {
    type Error;

    fn send(&self, notification: &OutboundNotification) -> Result<(), Self::Error>;
}

/// Adapter for one configured read-only work tracker.
///
/// The caller validates its config and checks that it is enabled and of kind WorkTracker.
pub trait WorkTrackerSource {
    type Error;

    fn list_work_items(&self) -> Result<Vec<NormalizedWorkItem>, Self::Error>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, to_value};

    fn config() -> ConnectorConfig {
        serde_json::from_value(json!({
            "id": "alerts",
            "kind": "messaging",
            "adapter": "custom_adapter",
            "endpoint_url": "https://example.com/notify",
            "secret_env_var": "CONNECTOR_AUTH_TOKEN",
            "events": ["gate.failed"]
        }))
        .unwrap()
    }

    fn prepare(
        config: &ConnectorConfig,
        event: &str,
        approved: bool,
    ) -> Result<OutboundNotification, ConnectorError> {
        prepare_outbound_notification(
            config,
            event,
            "Gate failed",
            "Try again later",
            approved,
            None,
        )
    }

    #[test]
    fn omitted_policy_fields_default_closed() {
        let mut config = config();
        assert!(!config.enabled);
        assert!(config.require_human_approval);
        assert!(config.redact_payloads);
        assert_eq!(
            prepare(&config, "gate.failed", true).unwrap_err(),
            ConnectorError::Disabled
        );
        config.enabled = true;
        assert_eq!(
            prepare(&config, "gate.failed", false).unwrap_err(),
            ConnectorError::ApprovalRequired
        );
        let message = prepare(&config, "gate.failed", true).unwrap();
        assert_eq!(message.connector_id(), "alerts");
        assert_eq!(message.event(), "gate.failed");
        assert_eq!(message.title(), "Gate failed");
        assert_eq!(message.body(), "Try again later");
    }

    #[test]
    fn approval_opt_out_keeps_other_policies() {
        let mut config = config();
        config.enabled = true;
        config.require_human_approval = false;
        assert!(prepare(&config, "gate.failed", false).is_ok());
        assert_eq!(
            prepare(&config, "Gate.Failed", true).unwrap_err(),
            ConnectorError::EventNotAllowed
        );
        config.events.clear();
        assert_eq!(
            prepare(&config, "gate.failed", true).unwrap_err(),
            ConnectorError::EventNotAllowed
        );
        config.kind = ConnectorKind::WorkTracker;
        assert_eq!(
            prepare(&config, "gate.failed", true).unwrap_err(),
            ConnectorError::WrongKind
        );
    }

    #[test]
    fn transport_accepts_remote_tls_and_loopback_http() {
        let mut config = config();
        for endpoint in [
            "https://example.com",
            "HTTPS://api.example.com:8443/api/v1/issues",
            "https://[2001:db8::1]/notify",
            "https://192.0.2.12/notify",
            "http://localhost:8080/notify",
            "http://127.0.0.1",
            "http://127.1.2.3",
            "http://[::1]:8080/",
        ] {
            config.endpoint_url = Some(endpoint.into());
            assert_eq!(validate_connector_config(&config), Ok(()), "{endpoint}");
        }
        config.endpoint_url = None;
        config.kind = ConnectorKind::WorkTracker;
        config.adapter = "local_markdown".into();
        assert_eq!(validate_connector_config(&config), Ok(()));
    }

    #[test]
    fn invalid_endpoints_block_even_an_approved_event() {
        let mut config = config();
        config.enabled = true;
        for endpoint in [
            "http://example.com",
            "http://localhost.example.com",
            "http://[2001:db8::1]",
            "http://127.1",
            "http://2130706433",
            "http://0x7f000001",
            "https://name:password@example.com",
            "https://name@example.com",
            "https://@example.com",
            "https://example.com:66000",
            "https://example.com:0",
            "https://example.com:/notify",
            "https://example.com/../notify",
            "https://example.com/%2e%2e/notify",
            "https://example.com?token=opaque",
            "https://example.com/#fragment",
            "https://example.com\nevil",
            "https://127.0.0.1\\@example.com",
            "https://-example.com",
            "https://[::::]",
            "https:///notify",
            "https://",
            "file:///notify",
        ] {
            config.endpoint_url = Some(endpoint.into());
            assert_eq!(
                prepare(&config, "gate.failed", true).unwrap_err(),
                ConnectorError::InvalidEndpoint,
                "{endpoint:?}"
            );
        }
    }

    #[test]
    fn secret_reference_rejects_values_and_known_token_shapes() {
        let mut config = config();
        config.enabled = true;
        for value in [
            "",
            "mixed_case",
            "4TOKEN",
            "TOKEN\n",
            "$TOKEN",
            "TOKEN=VALUE",
            "Bearer credential",
            "xoxb-exampletoken",
            concat!("AKIA", "1234567890ABCDEF"),
        ] {
            config.secret_env_var = Some(value.into());
            let error = prepare(&config, "gate.failed", true).unwrap_err();
            assert_eq!(error, ConnectorError::InvalidSecretEnvironmentVariable);
            if !value.is_empty() {
                assert!(!error.to_string().contains(value));
            }
        }
    }

    #[test]
    fn identifiers_and_redaction_policy_are_validated() {
        let mut config = config();
        config.enabled = true;
        config.redact_payloads = false;
        assert_eq!(
            prepare(&config, "gate.failed", true).unwrap_err(),
            ConnectorError::RedactionRequired
        );
        config.redact_payloads = true;
        config.events.push("gate.*".into());
        assert_eq!(
            validate_connector_config(&config),
            Err(ConnectorError::InvalidEvent)
        );
        config.adapter = "plugin/adapter".into();
        assert_eq!(
            validate_connector_config(&config),
            Err(ConnectorError::InvalidAdapter)
        );
        config.id = "../alerts".into();
        assert_eq!(
            validate_connector_config(&config),
            Err(ConnectorError::InvalidId)
        );
    }

    #[test]
    fn unknown_config_fields_do_not_accept_inline_secrets_or_policy_typos() {
        let mut raw = to_value(config()).unwrap();
        raw["password"] = json!("opaque");
        assert!(serde_json::from_value::<ConnectorConfig>(raw).is_err());
    }

    #[test]
    fn exported_notification_only_contains_scrubbed_content() {
        let mut config = config();
        config.enabled = true;
        let message = prepare_outbound_notification(
            &config,
            "gate.failed",
            "Owner example@example.com",
            "See /var/private/build log.txt\nSee Q:\\local folder\\notes.txt\n\
             Authorization: Bearer opaque\nhttps://name:password@example.com/hook\n\
             Bot 123456789:abcdefghijklmnopqrstuv\nStatus is actionable",
            true,
            None,
        )
        .unwrap();
        assert_eq!(
            to_value(&message).unwrap(),
            json!({
                "connector_id": "alerts",
                "event": "gate.failed",
                "title": "Owner <email>",
                "body": "<redacted>\n<redacted>\nAuthorization: <redacted>\n<redacted>\n<redacted>\nStatus is actionable"
            })
        );
    }

    #[test]
    fn normalized_work_items_scrub_each_field() {
        let item = NormalizedWorkItem::new(
            "FW-123",
            "Ask example@example.com",
            "password: opaque",
            "Build under /opt/example-user/results",
            Some("/opt/example-user"),
        );
        assert_eq!(item.id(), "FW-123");
        assert_eq!(item.title(), "Ask <email>");
        assert_eq!(item.status(), "password: <redacted>");
        assert_eq!(item.description(), "<redacted>");
        assert!(!serde_json::to_string(&item).unwrap().contains("opaque"));
    }
}
