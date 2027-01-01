//! Fail-safe webhook validation and bounded outbound notification dispatch for
//! catalog drift alerts.
#![forbid(unsafe_code)]

use super::{CatalogDriftEntry, DriftError};
use crate::{
    logging::LogThrottle,
    provider_ingest::{
        HttpMethod, ProviderIngestTransport, TransportRequest,
        validation::{UrlScheme, parse_validated_url},
    },
    storage::{read, regular_exists_no_follow, verify_dir_no_reparse},
    web_host_routes::connectors_routes::safe_metadata,
};
use fw_core::{
    catalog_drift_state::{
        ConnectorEventOptIn, connector_config_fingerprint, is_valid_webhook_url_syntax,
    },
    connectors::{
        ConnectorConfig, ConnectorKind, OutboundNotification, prepare_outbound_notification,
        validate_connector_config,
    },
    json::{Limits, parse_strict},
    redact::scrub_for_export,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::LazyLock,
    time::{Duration, Instant},
};

/// Maximum webhook URL length accepted for catalog drift notifications.
const MAX_WEBHOOK_URL_BYTES: usize = 256;
/// Maximum unique webhook endpoints notified for a single drift alert.
pub(crate) const MAX_WEBHOOK_TARGETS_PER_NOTIFICATION: usize = 8;
/// Per-request outbound webhook timeout so hook delivery never stalls discovery.
const WEBHOOK_NOTIFY_TIMEOUT: Duration = Duration::from_millis(750);
/// Aggregate wall-clock budget across all webhook deliveries in one
/// `observe_catalog_models` call.
pub(crate) const MAX_OBSERVE_WEBHOOK_DEADLINE: Duration = Duration::from_millis(2000);
/// Maximum response bytes read back from a webhook notification target (4 KiB).
const WEBHOOK_NOTIFY_MAX_RESPONSE_BYTES: usize = 4 * 1024;
/// Maximum size of `<state_dir>/connectors.json` inspected by the default webhook hook (256 KiB).
const MAX_CONNECTORS_FILE_BYTES: usize = 256 * 1024;
/// Canonical connector event name for catalog drift notifications.
const CATALOG_DRIFT_EVENT: &str = "model_catalog_drift";

struct WebhookTarget {
    url: String,
    notification: OutboundNotification,
}

fn direct_webhook_config(url: String) -> ConnectorConfig {
    ConnectorConfig {
        id: "catalog_drift_webhook".to_owned(),
        kind: ConnectorKind::Messaging,
        adapter: "generic_webhook".to_owned(),
        enabled: true,
        require_human_approval: false,
        endpoint_url: Some(url),
        secret_env_var: None,
        events: vec![CATALOG_DRIFT_EVENT.to_owned()],
        redact_payloads: true,
    }
}

/// Validate an optional `catalog_drift_webhook_url` or connector endpoint for
/// catalog drift delivery.
///
/// Reuses [`parse_validated_url`], [`safe_metadata`], and
/// [`validate_connector_config`], restricting targets to canonical `http://`
/// loopback endpoints (`127.0.0.1`, `localhost`, `[::1]`) until a validated TLS
/// transport is wired so accepted URLs are never silently dropped by outbound
/// dispatch and SSRF/path-secret targets fail closed.
pub(crate) fn validate_webhook_url(raw: &str) -> Result<String, DriftError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_WEBHOOK_URL_BYTES {
        return Err(DriftError::InvalidInput("invalid_catalog_drift_webhook_url"));
    }
    let parsed = parse_validated_url(trimmed)
        .map_err(|_| DriftError::InvalidInput("invalid_catalog_drift_webhook_url"))?;
    if parsed.scheme != UrlScheme::Http || !parsed.is_loopback {
        return Err(DriftError::InvalidInput("invalid_catalog_drift_webhook_url"));
    }
    let canonical = parsed.canonical_url();
    if canonical.len() > MAX_WEBHOOK_URL_BYTES
        || !is_valid_webhook_url_syntax(&canonical)
        || !safe_metadata(trimmed)
        || !safe_metadata(&canonical)
    {
        return Err(DriftError::InvalidInput("invalid_catalog_drift_webhook_url"));
    }
    let cfg = direct_webhook_config(canonical.clone());
    validate_connector_config(&cfg)
        .map_err(|_| DriftError::InvalidInput("invalid_catalog_drift_webhook_url"))?;
    Ok(canonical)
}

fn notification_texts(entry: &CatalogDriftEntry) -> (String, String) {
    let title = format!("Model catalog drift: {} {}", entry.provider, entry.model_id);
    let summary = format!(
        "kind={} missing_efforts={} new_options={}",
        entry.kind.as_str(),
        entry.missing_efforts.join(","),
        entry.new_options.join(",")
    );
    (title, summary)
}

/// Read `<state_dir>/connectors.json` for enabled `notification_sink` entries
/// with `requireHumanApproval == false`, explicit `redactPayloads == true`,
/// and an explicit `events` allowlist in `catalog_drift_state.json` opting into
/// `model_catalog_drift`, returning scrubbed [`OutboundNotification`] payloads.
fn load_auto_connector_targets(
    state_dir: &Path,
    connector_events: &BTreeMap<String, ConnectorEventOptIn>,
    entry: &CatalogDriftEntry,
    home: Option<&str>,
) -> Vec<WebhookTarget> {
    if connector_events.is_empty() {
        return Vec::new();
    }
    if verify_dir_no_reparse(state_dir).is_err() {
        return Vec::new();
    }
    let path = state_dir.join("connectors.json");
    if !regular_exists_no_follow(&path).unwrap_or(false) {
        return Vec::new();
    }
    let Ok(bytes) = read(&path, MAX_CONNECTORS_FILE_BYTES) else {
        return Vec::new();
    };
    let limits = Limits {
        max_bytes: MAX_CONNECTORS_FILE_BYTES,
        ..Limits::default()
    };
    let Ok(doc) = parse_strict(&bytes, limits) else {
        return Vec::new();
    };
    let Some(items) = doc.get("connectors").and_then(Value::as_array) else {
        return Vec::new();
    };

    let (title, summary) = notification_texts(entry);
    let mut targets = Vec::new();
    for item in items {
        if item["kind"].as_str() != Some("notification_sink")
            || item["enabled"].as_bool() != Some(true)
            || item["requireHumanApproval"].as_bool() != Some(false)
            || item["redactPayloads"].as_bool() != Some(true)
        {
            continue;
        }
        let Some(raw_url) = item["endpointUrl"].as_str().filter(|u| !u.is_empty()) else {
            continue;
        };
        let Ok(url) = validate_webhook_url(raw_url) else {
            continue;
        };
        let Some(id) = item["id"].as_str() else {
            continue;
        };
        let Some(adapter) = item["providerId"].as_str() else {
            continue;
        };
        let Some(opt_in) = connector_events.get(id) else {
            continue;
        };
        // Reject stale or mismatched connector snapshots whose persisted
        // configuration identity no longer matches the opted-in fingerprint.
        let Some(actual_fingerprint) = connector_config_fingerprint(item) else {
            continue;
        };
        if opt_in.config_fingerprint != actual_fingerprint {
            continue;
        }
        let cfg = ConnectorConfig {
            id: id.to_owned(),
            kind: ConnectorKind::Messaging,
            adapter: adapter.to_owned(),
            enabled: true,
            require_human_approval: false,
            endpoint_url: Some(url.clone()),
            secret_env_var: item["credentialEnv"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            events: opt_in.events.clone(),
            redact_payloads: true,
        };
        if let Ok(notification) = prepare_outbound_notification(
            &cfg,
            CATALOG_DRIFT_EVENT,
            &title,
            &summary,
            false,
            home,
        ) {
            targets.push(WebhookTarget { url, notification });
        }
    }
    targets
}

fn direct_webhook_target(
    raw_url: &str,
    entry: &CatalogDriftEntry,
    home: Option<&str>,
) -> Option<WebhookTarget> {
    let url = validate_webhook_url(raw_url).ok()?;
    let (title, summary) = notification_texts(entry);
    let cfg = direct_webhook_config(url.clone());
    let notification =
        prepare_outbound_notification(&cfg, CATALOG_DRIFT_EVENT, &title, &summary, false, home)
            .ok()?;
    Some(WebhookTarget { url, notification })
}

fn build_scrubbed_webhook_body(
    target: &WebhookTarget,
    entry: &CatalogDriftEntry,
    home: Option<&str>,
) -> Option<Vec<u8>> {
    let scrub = |s: &str| scrub_for_export(s, home);
    let missing_efforts: Vec<String> = entry.missing_efforts.iter().map(|s| scrub(s)).collect();
    let new_options: Vec<String> = entry.new_options.iter().map(|s| scrub(s)).collect();
    let payload = json!({
        "connector_id": target.notification.connector_id(),
        "event": target.notification.event(),
        "title": target.notification.title(),
        "body": target.notification.body(),
        "id": entry.id,
        "provider": scrub(&entry.provider),
        "model_id": scrub(&entry.model_id),
        "option_signature": entry.option_signature,
        "kind": entry.kind,
        "missing_efforts": missing_efforts,
        "new_options": new_options,
        "detected_at": entry.detected_at,
    });
    serde_json::to_vec(&payload).ok()
}

fn report_signing_key(log: &LogThrottle, available: bool) {
    log.report(
        "catalog drift webhook signing",
        (!available).then_some("ORBIS_CATALOG_WEBHOOK_SECRET missing or invalid, delivery skipped"),
    );
}

#[test]
fn unavailable_signing_key_warns_once_until_recovery() {
    let log = LogThrottle::default();
    report_signing_key(&log, false);
    assert_eq!(log.suppressed(), 0);
    report_signing_key(&log, false);
    assert_eq!(log.suppressed(), 1);
    report_signing_key(&log, true);
    report_signing_key(&log, false);
    assert_eq!(log.suppressed(), 0);
}

/// Fail-safe, deadline- and target-bounded delivery of a catalog drift alert to
/// configured webhook endpoints (`catalog_drift_webhook_url` and enabled,
/// non-approval-gated, redacting notification connectors in
/// `<state_dir>/connectors.json` whose `catalog_drift_state.json` allowlist
/// opts into `model_catalog_drift`).
pub(super) fn dispatch_configured_webhooks(
    state_dir: &Path,
    configured_url: Option<&str>,
    connector_events: &BTreeMap<String, ConnectorEventOptIn>,
    entry: &CatalogDriftEntry,
    transport: &dyn ProviderIngestTransport,
    deadline: Instant,
    signing_key: fn() -> Option<crate::webhooks::Key>,
) {
    if deadline.saturating_duration_since(Instant::now()).is_zero() {
        return;
    }
    let home_dir = std::env::home_dir();
    let home = home_dir.as_deref().and_then(|p| p.to_str());

    let mut targets: Vec<WebhookTarget> = Vec::new();
    if let Some(url) = configured_url.filter(|u| !u.is_empty())
        && let Some(target) = direct_webhook_target(url, entry, home)
    {
        targets.push(target);
    }
    targets.extend(load_auto_connector_targets(
        state_dir,
        connector_events,
        entry,
        home,
    ));
    if targets.is_empty() {
        return;
    }

    static KEY_LOG: LazyLock<LogThrottle> = LazyLock::new(LogThrottle::default);
    let key = signing_key();
    report_signing_key(&KEY_LOG, key.is_some());
    let Some(key) = key else { return };
    let mut seen = BTreeSet::new();
    let mut delivered = 0usize;
    for target in targets {
        if delivered >= MAX_WEBHOOK_TARGETS_PER_NOTIFICATION {
            break;
        }
        if !seen.insert(target.url.clone()) {
            continue;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let Some(body) = build_scrubbed_webhook_body(&target, entry, home) else {
            continue;
        };
        let Some(headers) = key.sign(&body) else { continue };
        let req = TransportRequest {
            method: HttpMethod::Post,
            url: target.url,
            // LoopbackIngestTransport sets Content-Type: application/json for POSTs.
            headers,
            body,
            timeout: WEBHOOK_NOTIFY_TIMEOUT.min(remaining),
            max_response_bytes: WEBHOOK_NOTIFY_MAX_RESPONSE_BYTES,
        };
        delivered += 1;
        // Fail-safe: webhook transport errors or non-2xx statuses must never break discovery.
        let _ = transport.execute(&req);
    }
}
