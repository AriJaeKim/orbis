// Portions derived from pingdotgg/t3code (MIT License, Copyright (c) 2026 T3 Tools Inc.).
//! Antigravity account quota as reported by the dedicated usage command.

#![forbid(unsafe_code)]

use chrono::DateTime;
use serde::Deserialize;

use crate::MeterError;
use crate::meter::{FIVE_HOUR, FULL_PERCENT, WEEKLY, document, iso_time};

const SUCCESS: &str = "SUCCESS";
const USAGE_COMMAND: &str = "usage";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthMethod {
    OAuthPersonal,
    OAuthBusiness,
    ApiKey,
    AgentPlatform,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pool {
    Gemini,
    ClaudeAndGpt,
    Shared,
    Other,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QuotaBucket {
    pub id: String,
    pub pool: Pool,
    pub label: String,
    pub duration_minutes: Option<u32>,
    pub usage_percent: Option<f64>,
    /// Unix seconds. An idle or unknown window has no reset time.
    pub reset_at: Option<f64>,
    pub idle: bool,
}

#[derive(Deserialize)]
struct UsageOutput {
    status: String,
    command: QuotaCommand,
}

#[derive(Deserialize)]
pub(crate) struct QuotaCommand {
    pub(crate) name: Option<String>,
    pub(crate) data: Option<BucketGroups>,
}

#[derive(Deserialize)]
pub(crate) struct BucketGroups {
    pub(crate) groups: Vec<BucketGroup>,
}

#[derive(Deserialize)]
pub(crate) struct BucketGroup {
    #[serde(alias = "displayName", alias = "display_name", alias = "name")]
    pub(crate) name_label: Option<String>,
    #[serde(default)]
    pub(crate) buckets: Vec<Bucket>,
}

#[derive(Deserialize)]
pub(crate) struct Bucket {
    #[serde(alias = "bucketId", alias = "bucket_id", alias = "id")]
    pub(crate) identifier: Option<String>,
    name: Option<String>,
    pub(crate) window: Option<String>,
    #[serde(alias = "remainingFraction")]
    pub(crate) remaining_fraction: Option<f64>,
    #[serde(alias = "resetTime")]
    pub(crate) reset_time: Option<String>,
    #[serde(default)]
    pub(crate) reset_passed: bool,
    pub(crate) active: Option<bool>,
}

impl Bucket {
    pub(crate) fn pool(&self, group_name: &str) -> Pool {
        let id = self
            .identifier
            .as_deref()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let group = group_name.to_ascii_lowercase();
        let tokens = || group.split(|c: char| !c.is_ascii_alphanumeric());
        if id == "shared" || id.starts_with("shared-") {
            Pool::Shared
        } else if id.starts_with("gemini-") {
            Pool::Gemini
        } else if id.starts_with("3p-") || id.starts_with("claude-") {
            Pool::ClaudeAndGpt
        } else if tokens().any(|word| word == "shared") {
            Pool::Shared
        } else if tokens().any(|word| word == "gemini") {
            Pool::Gemini
        } else if tokens().any(|word| matches!(word, "claude" | "gpt")) {
            Pool::ClaudeAndGpt
        } else {
            Pool::Other
        }
    }

    pub(crate) fn idle(&self) -> bool {
        self.active == Some(false)
            || self.reset_time.as_deref().is_some_and(|reset| {
                DateTime::parse_from_rfc3339(reset)
                    .is_ok_and(|dt| dt.timestamp() == 0 && dt.timestamp_subsec_nanos() == 0)
            })
    }

    fn normalize(self, group: &str, pool: Pool) -> Option<QuotaBucket> {
        let idle = self.idle();
        let (duration_minutes, label) = match self.window.as_deref() {
            Some("5h") => (Some(FIVE_HOUR), "5-hour"),
            Some("weekly") => (Some(WEEKLY), "Weekly"),
            _ => (None, label_or(self.name.as_deref(), "Quota")),
        };
        Some(QuotaBucket {
            id: self.identifier.filter(|id| !id.trim().is_empty())?,
            pool,
            label: format!("{group} · {label}"),
            duration_minutes,
            usage_percent: self
                .remaining_fraction
                .filter(|fraction| fraction.is_finite() && !self.reset_passed)
                .map(|fraction| (1.0 - fraction.clamp(0.0, 1.0)) * FULL_PERCENT),
            reset_at: self
                .reset_time
                .as_deref()
                .filter(|_| !idle && !self.reset_passed)
                .and_then(iso_time),
            idle,
        })
    }
}

fn label_or<'a>(name: Option<&'a str>, fallback: &'a str) -> &'a str {
    name.map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback)
}

/// Parse the stdout of a caller-selected dedicated usage command. API-key
/// and Agent Platform sign-ins have no account quota. Business quota uses
/// dedicated buckets and ignores shared-pool rows.
pub fn parse_usage_output(json: &[u8], auth: AuthMethod) -> Result<Vec<QuotaBucket>, MeterError> {
    if matches!(auth, AuthMethod::ApiKey | AuthMethod::AgentPlatform) {
        return Err(MeterError::Unavailable);
    }
    let output: UsageOutput = document(json)?;
    if output.status != SUCCESS || output.command.name.as_deref() != Some(USAGE_COMMAND) {
        return Err(MeterError::InvalidData);
    }
    let groups = output.command.data.ok_or(MeterError::InvalidData)?;
    let mut windows = Vec::new();
    for group in groups.groups {
        let name = label_or(group.name_label.as_deref(), "Antigravity");
        for bucket in group.buckets {
            let pool = bucket.pool(name);
            if auth == AuthMethod::OAuthBusiness && pool == Pool::Shared {
                continue;
            }
            windows.extend(bucket.normalize(name, pool));
        }
    }
    if !windows.iter().any(|bucket| bucket.usage_percent.is_some()) {
        return Err(MeterError::Unavailable);
    }
    windows.sort_by(|a, b| {
        a.duration_minutes
            .unwrap_or(u32::MAX)
            .cmp(&b.duration_minutes.unwrap_or(u32::MAX))
            .then(a.id.cmp(&b.id))
    });
    Ok(windows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MeterLimits, MeterSource, Provider, poll};
    use serde_json::{Value, json};
    use std::time::Duration;

    fn fixture() -> Value {
        json!({"status":"SUCCESS","response":"","command":{"name":"usage","data":{"groups":[
            {"name":"Gemini Models","buckets":[
                {"id":"gemini-weekly","window":"weekly","remaining_fraction":0.4327886402606964,"reset_time":"2026-12-08T06:54:52Z"},
                {"id":"gemini-5h","window":"5h","remaining_fraction":0,"reset_time":"2026-12-02T20:37:12Z"}
            ]},
            {"name":"Claude and GPT models","buckets":[
                {"id":"3p-5h","window":"5h","remaining_fraction":1,"reset_time":"1970-01-01T00:00:00Z"}
            ]}
        ]}}})
    }

    fn parse(input: &Value, auth: AuthMethod) -> Vec<QuotaBucket> {
        parse_usage_output(input.to_string().as_bytes(), auth).unwrap()
    }

    #[test]
    fn parses_dedicated_pools_and_epoch_idle() {
        let input = fixture();
        let windows = parse(&input, AuthMethod::OAuthPersonal);
        let [third_party, gemini, weekly] = windows.as_slice() else {
            panic!("unexpected windows: {windows:?}");
        };
        assert_eq!(
            (&*third_party.id, third_party.pool, &*third_party.label),
            (
                "3p-5h",
                Pool::ClaudeAndGpt,
                "Claude and GPT models · 5-hour"
            )
        );
        assert_eq!(third_party.usage_percent, Some(0.0));
        assert_eq!(third_party.duration_minutes, Some(FIVE_HOUR));
        assert!(third_party.idle);
        assert_eq!(third_party.reset_at, None);
        assert_eq!(gemini.pool, Pool::Gemini);
        assert_eq!(gemini.usage_percent, Some(FULL_PERCENT));
        assert_eq!(gemini.reset_at, Some(1_796_243_832.0));
        assert!(!gemini.idle);
        assert_eq!(weekly.duration_minutes, Some(WEEKLY));
        assert!((weekly.usage_percent.unwrap() - 56.72).abs() < 0.01);

        // The existing two-window projection also accepts an untouched bucket.
        let bytes = input.to_string();
        let now = 1_796_240_000.0;
        let meter = poll(
            MeterSource::AntigravityBuckets {
                json: bytes.as_bytes(),
                observed_at: now,
                claude: true,
            },
            now,
            Duration::ZERO,
        )
        .unwrap();
        assert_eq!(meter.provider, Provider::AntigravityClaude);
        assert_eq!(
            meter.limits,
            MeterLimits::Subscription {
                five_hour: None,
                weekly: None
            }
        );
    }

    #[test]
    fn enterprise_uses_dedicated_buckets_even_when_shared_is_empty() {
        let mut input = fixture();
        input["command"]["data"]["groups"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "name":"Shared pool","buckets":[
                    {"id":"shared-weekly","window":"weekly","remaining_fraction":0},
                    {"id":"gemini-enterprise","window":"weekly","remaining_fraction":0.75}
                ]
            }));
        assert!(
            parse(&input, AuthMethod::OAuthPersonal)
                .iter()
                .any(|bucket| bucket.pool == Pool::Shared)
        );
        let business = parse(&input, AuthMethod::OAuthBusiness);
        assert!(!business.iter().any(|bucket| bucket.pool == Pool::Shared));
        assert!(
            business
                .iter()
                .any(|bucket| bucket.id == "gemini-enterprise"
                    && bucket.pool == Pool::Gemini
                    && bucket.usage_percent == Some(25.0))
        );
    }

    #[test]
    fn preserves_unknowns_and_handles_other_windows() {
        let mut input = fixture();
        input["command"]["data"]["groups"].as_array_mut().unwrap().push(json!({
            "name":" ","buckets":[
                {"id":"extra","name":"Burst","reset_time":"not a time"},
                {"id":"observed","remaining_fraction":1},
                {"id":"offset-epoch","remaining_fraction":1,"reset_time":"1969-12-31T19:00:00-05:00"}
            ]
        }));
        let windows = parse(&input, AuthMethod::OAuthPersonal);
        let bucket = |id| windows.iter().find(|bucket| bucket.id == id).unwrap();
        let unknown = bucket("extra");
        assert_eq!(unknown.label, "Antigravity · Burst");
        assert_eq!(unknown.duration_minutes, None);
        assert_eq!(unknown.usage_percent, None);
        assert_eq!(unknown.reset_at, None);
        assert!(!bucket("observed").idle);
        assert!(bucket("offset-epoch").idle);
    }

    #[test]
    fn rejects_wrong_envelopes_and_reports_unmetered_sign_ins() {
        for auth in [AuthMethod::ApiKey, AuthMethod::AgentPlatform] {
            assert_eq!(
                parse_usage_output(fixture().to_string().as_bytes(), auth),
                Err(MeterError::Unavailable)
            );
        }
        for input in [
            br#"{"status":"FAILED","command":{"name":"usage","data":{"groups":[]}}}"#.as_slice(),
            br#"{"status":"SUCCESS","command":{"name":"other","data":{"groups":[]}}}"#.as_slice(),
            br#"{"status":"SUCCESS","command":{"name":"usage","data":{}}}"#.as_slice(),
            b"not JSON",
        ] {
            assert_eq!(
                parse_usage_output(input, AuthMethod::OAuthPersonal),
                Err(MeterError::InvalidData)
            );
        }
        assert_eq!(parse_usage_output(br#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{},{"buckets":[{"id":"gemini-5h"}]}]}}}"#, AuthMethod::OAuthPersonal), Err(MeterError::Unavailable));
    }
}
