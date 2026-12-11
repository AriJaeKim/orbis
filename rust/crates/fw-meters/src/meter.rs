use std::fs::File;
use std::path::Path;
use std::time::Duration;

use chrono::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use crate::byok::ApiHeaders;
use crate::io::{MAX_QUOTA_RESPONSE_BYTES, read_quota_response};
use crate::process;

const FIVE_HOUR: u32 = 300;
const WEEKLY: u32 = 10_080;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    Claude,
    Codex,
    Gemini,
    AntigravityClaude,
    OpenAiCompatible,
    AnthropicCompatible,
    Local,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeterError {
    Unavailable,
    InvalidData,
    InvalidClock,
    NotSlashCommand,
    Stale,
    Timeout,
}

impl std::fmt::Display for MeterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Unavailable => "meter unavailable",
            Self::InvalidData => "invalid meter data",
            Self::InvalidClock => "invalid meter clock",
            Self::NotSlashCommand => "missing slash-command proof",
            Self::Stale => "stale meter observation",
            Self::Timeout => "meter poll timed out",
        })
    }
}

impl std::error::Error for MeterError {}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Window {
    pub usage_percent: f64,
    /// Unix seconds. A fractional value preserves precision from provider timestamps.
    pub reset_at: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MeterLimits {
    Subscription {
        #[serde(skip_serializing_if = "Option::is_none")]
        five_hour: Option<Window>,
        #[serde(skip_serializing_if = "Option::is_none")]
        weekly: Option<Window>,
    },
    Api {
        #[serde(skip_serializing_if = "Option::is_none")]
        requests: Option<Window>,
        #[serde(skip_serializing_if = "Option::is_none")]
        tokens: Option<Window>,
        #[serde(skip_serializing_if = "Option::is_none")]
        input_tokens: Option<Window>,
        #[serde(skip_serializing_if = "Option::is_none")]
        output_tokens: Option<Window>,
    },
    Unmetered,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Meter {
    pub provider: Provider,
    pub observed_at: f64,
    pub limits: MeterLimits,
}

/// Explicit sources for a single poll. CLI sources require a caller-selected
/// executable; callers also own account selection and freshness policy.
pub enum MeterSource<'a> {
    ClaudeStatusline(&'a Path),
    CodexAppServer {
        executable: &'a Path,
        timeout: Duration,
    },
    /// Saved Codex entry from the daemon's meters object.
    SavedCodex(&'a [u8]),
    AntigravityCli {
        executable: &'a Path,
        timeout: Duration,
        claude: bool,
    },
    /// Saved Antigravity bucket response with a caller-verified observation time.
    AntigravityBuckets {
        json: &'a [u8],
        observed_at: f64,
        claude: bool,
    },
    /// Caller captures rate-limit headers from an existing request or probe.
    Api(ApiHeaders<'a>),
    Local,
}

/// Polls or normalizes one source at the supplied Unix clock. Invalid, stale,
/// and unreadable observations remain errors so callers can fail closed.
pub fn poll(source: MeterSource<'_>, now: f64, max_age: Duration) -> Result<Meter, MeterError> {
    if !valid_epoch(now) {
        return Err(MeterError::InvalidClock);
    }
    match source {
        MeterSource::ClaudeStatusline(path) => {
            let file = File::open(path).map_err(|_| MeterError::Unavailable)?;
            let bytes = read_quota_response(file)?;
            claude(&bytes, now, max_age)
        }
        MeterSource::CodexAppServer {
            executable,
            timeout,
        } => {
            let (bytes, elapsed) = process::codex(executable, timeout)?;
            codex(&bytes, now + elapsed.as_secs_f64())
        }
        MeterSource::SavedCodex(bytes) => saved_codex(bytes, now, max_age),
        MeterSource::AntigravityCli {
            executable,
            timeout,
            claude,
        } => {
            let (bytes, elapsed) = process::antigravity(executable, timeout, false)?;
            antigravity_usage(&bytes, now + elapsed.as_secs_f64(), claude).map_err(|error| {
                if error == MeterError::NotSlashCommand {
                    MeterError::InvalidData
                } else {
                    error
                }
            })
        }
        MeterSource::AntigravityBuckets {
            json,
            observed_at,
            claude,
        } => {
            freshness(observed_at, now, max_age)?;
            antigravity(document(json)?, observed_at, now, claude)
        }
        MeterSource::Api(headers) => {
            freshness(headers.observed_at(), now, max_age)?;
            headers.normalize(now)
        }
        MeterSource::Local => Ok(Meter {
            provider: Provider::Local,
            observed_at: now,
            limits: MeterLimits::Unmetered,
        }),
    }
}

fn document<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> Result<T, MeterError> {
    if bytes.len() > MAX_QUOTA_RESPONSE_BYTES {
        return Err(MeterError::InvalidData);
    }
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    serde_json::from_slice(bytes).map_err(|_| MeterError::InvalidData)
}

pub(crate) fn valid_epoch(seconds: f64) -> bool {
    (1.0..=253_402_300_799.0).contains(&seconds)
}

pub(crate) fn iso_time(value: &str) -> Option<f64> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|date| date.timestamp() as f64 + f64::from(date.timestamp_subsec_nanos()) / 1e9)
        .filter(|&seconds| valid_epoch(seconds))
}

enum Epoch {
    Seconds(f64),
    Text(String),
}

impl<'de> Deserialize<'de> for Epoch {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = Box::<RawValue>::deserialize(deserializer)?;
        let value = raw.get();
        if value.starts_with('"') {
            serde_json::from_str(value).map(Self::Text)
        } else {
            serde_json::from_str(value).map(Self::Seconds)
        }
        .map_err(serde::de::Error::custom)
    }
}

impl Epoch {
    fn seconds(&self) -> Result<f64, MeterError> {
        let seconds = match self {
            Self::Seconds(n) => Some(*n),
            Self::Text(s) => s.trim().parse().ok().or_else(|| iso_time(s.trim())),
        }
        .map(|n| if n > 1e11 { n / 1000.0 } else { n });
        seconds
            .filter(|&n| valid_epoch(n))
            .ok_or(MeterError::InvalidData)
    }
}

fn freshness(observed: f64, now: f64, max_age: Duration) -> Result<(), MeterError> {
    if !valid_epoch(observed) || observed > now {
        return Err(MeterError::InvalidData);
    }
    if now - observed > max_age.as_secs_f64() {
        return Err(MeterError::Stale);
    }
    Ok(())
}

#[derive(Deserialize)]
struct RawWindow {
    #[serde(alias = "used_percentage", alias = "usedPercent")]
    pct: Option<f64>,
    #[serde(alias = "resetsAt")]
    resets_at: Option<Epoch>,
    resets_at_epoch: Option<Epoch>,
    #[serde(default)]
    reset_passed: bool,
    active: Option<bool>,
}

impl RawWindow {
    fn normalize(self, now: f64) -> Result<Option<Window>, MeterError> {
        if self.reset_passed || self.active == Some(false) {
            return Ok(None);
        }
        let usage_percent = self
            .pct
            .filter(|n| (0.0..=100.0).contains(n))
            .ok_or(MeterError::InvalidData)?;
        let reset_at = self
            .resets_at_epoch
            .or(self.resets_at)
            .ok_or(MeterError::InvalidData)?
            .seconds()?;
        if reset_at <= now {
            return Ok(None);
        }
        Ok(Some(Window {
            usage_percent: usage_percent + 0.0,
            reset_at,
        }))
    }
}

#[derive(Deserialize)]
struct ClaudeRecord {
    observed_at: Option<Epoch>,
    written_at: Option<Epoch>,
    rate_limits: ClaudeWindows,
}

#[derive(Deserialize)]
struct ClaudeWindows {
    five_hour: Option<RawWindow>,
    seven_day: Option<RawWindow>,
}

fn claude(bytes: &[u8], now: f64, max_age: Duration) -> Result<Meter, MeterError> {
    let record: ClaudeRecord = document(bytes)?;
    let observed_at = record
        .observed_at
        .or(record.written_at)
        .ok_or(MeterError::InvalidData)?
        .seconds()?;
    freshness(observed_at, now, max_age)?;
    if record.rate_limits.five_hour.is_none() && record.rate_limits.seven_day.is_none() {
        return Err(MeterError::Unavailable);
    }
    let five_hour = record
        .rate_limits
        .five_hour
        // Claude also emits an inactive five-hour window as zero with no reset.
        .filter(|w| {
            !(w.active.is_none()
                && w.pct == Some(0.0)
                && w.resets_at.is_none()
                && w.resets_at_epoch.is_none())
        })
        .map(|w| w.normalize(now))
        .transpose()?
        .flatten();
    let weekly = record
        .rate_limits
        .seven_day
        .map(|w| w.normalize(now))
        .transpose()?
        .flatten();
    Ok(subscription(
        Provider::Claude,
        observed_at,
        five_hour,
        weekly,
    ))
}

#[derive(Deserialize)]
struct DurationWindow {
    #[serde(alias = "windowDurationMins", alias = "window_minutes")]
    window_min: u32,
    #[serde(alias = "used_percentage", alias = "usedPercent")]
    pct: Option<f64>,
    #[serde(alias = "resetsAt")]
    resets_at: Option<Epoch>,
    resets_at_epoch: Option<Epoch>,
    #[serde(default)]
    reset_passed: bool,
    active: Option<bool>,
}

#[derive(Default, Deserialize)]
struct Slots {
    primary: Option<DurationWindow>,
    secondary: Option<DurationWindow>,
}

impl Slots {
    fn normalize(self, now: f64, observed_at: f64) -> Result<Meter, MeterError> {
        let mut five_hour = None;
        let mut weekly = None;
        let mut seen_five = false;
        let mut seen_week = false;
        for slot in [self.primary, self.secondary].into_iter().flatten() {
            let (window, seen) = match slot.window_min {
                FIVE_HOUR => (&mut five_hour, &mut seen_five),
                WEEKLY => (&mut weekly, &mut seen_week),
                _ => return Err(MeterError::InvalidData),
            };
            if *seen {
                return Err(MeterError::InvalidData);
            }
            *seen = true;
            *window = RawWindow {
                pct: slot.pct,
                resets_at: slot.resets_at,
                resets_at_epoch: slot.resets_at_epoch,
                reset_passed: slot.reset_passed,
                active: slot.active,
            }
            .normalize(now)?;
        }
        if !seen_five && !seen_week {
            return Err(MeterError::Unavailable);
        }
        Ok(subscription(
            Provider::Codex,
            observed_at,
            five_hour,
            weekly,
        ))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodexResponse {
    rate_limits: Option<Slots>,
    rate_limits_by_limit_id: Option<CodexBuckets>,
}

#[derive(Deserialize)]
struct CodexBuckets {
    codex: Option<Slots>,
}

fn codex(bytes: &[u8], now: f64) -> Result<Meter, MeterError> {
    if !valid_epoch(now) {
        return Err(MeterError::InvalidClock);
    }
    let reply: CodexResponse = document(bytes)?;
    reply
        .rate_limits_by_limit_id
        .and_then(|map| map.codex)
        .or(reply.rate_limits)
        .ok_or(MeterError::Unavailable)?
        .normalize(now, now)
}

#[derive(Deserialize)]
struct SavedCodex {
    ok: bool,
    stale: bool,
    as_of: Epoch,
    checked_at: Option<Epoch>,
    primary: Option<DurationWindow>,
    secondary: Option<DurationWindow>,
}

fn saved_codex(bytes: &[u8], now: f64, max_age: Duration) -> Result<Meter, MeterError> {
    let record: SavedCodex = document(bytes)?;
    if !record.ok || record.stale {
        return Err(MeterError::Unavailable);
    }
    let observed_at = record.as_of.seconds()?;
    freshness(observed_at, now, max_age)?;
    if let Some(checked_at) = record.checked_at {
        let checked_at = checked_at.seconds()?;
        if !(observed_at..=now).contains(&checked_at) {
            return Err(MeterError::InvalidData);
        }
    }
    Slots {
        primary: record.primary,
        secondary: record.secondary,
    }
    .normalize(now, observed_at)
}

/// Read the Codex app-server rate-limit reply with its original slots and metadata.
pub fn read_codex_rate_limits(executable: &Path, timeout: Duration) -> Result<serde_json::Value, MeterError> {
    let (bytes, _) = process::codex(executable, timeout)?;
    document(&bytes)
}

/// Run the dedicated, non-prompt Antigravity usage command.
pub fn poll_antigravity_usage(executable: &Path, timeout: Duration, now: f64) -> Result<Meter, MeterError> {
    if !valid_epoch(now) {
        return Err(MeterError::InvalidClock);
    }
    let (bytes, elapsed) = process::antigravity(executable, timeout, true)?;
    antigravity_usage(&bytes, now + elapsed.as_secs_f64(), false)
}

fn antigravity_usage(bytes: &[u8], observed_at: f64, claude: bool) -> Result<Meter, MeterError> {
    if !valid_epoch(observed_at) {
        return Err(MeterError::InvalidClock);
    }
    let usage: AntigravityUsage = document(bytes)?;
    match usage.finished_reason.as_deref() {
        Some("print_timeout") => return Err(MeterError::Timeout),
        Some("interrupted" | "error") => return Err(MeterError::InvalidData),
        _ => {}
    }
    if usage.status.as_deref() != Some("SUCCESS") {
        return Err(MeterError::InvalidData);
    }
    if !usage.is_usage_command() {
        return Err(MeterError::NotSlashCommand);
    }
    let quota = AntigravityQuota {
        response: usage.response,
        command: usage.command,
    };
    antigravity(quota, observed_at, observed_at, claude)
}

#[derive(Deserialize)]
struct AntigravityUsage {
    status: Option<String>,
    finished_reason: Option<String>,
    num_turns: Option<u64>,
    conversation_id: Option<String>,
    usage: Option<ZeroUsage>,
    response: Option<QuotaResponse>,
    command: Option<QuotaCommand>,
}

impl AntigravityUsage {
    fn is_usage_command(&self) -> bool {
        self.num_turns == Some(0)
            && self
                .conversation_id
                .as_deref()
                .unwrap_or_default()
                .is_empty()
            && self.usage.as_ref().is_some_and(ZeroUsage::is_zero)
            && self.command.as_ref().and_then(|cmd| cmd.name.as_deref()) == Some("usage")
    }
}

#[derive(Deserialize)]
struct ZeroUsage {
    total_tokens: Option<u64>,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    thinking_tokens: Option<u64>,
    cache_read_tokens: Option<u64>,
}

impl ZeroUsage {
    fn is_zero(&self) -> bool {
        self.total_tokens == Some(0)
            && [
                self.input_tokens,
                self.output_tokens,
                self.thinking_tokens,
                self.cache_read_tokens,
            ]
            .into_iter()
            .flatten()
            .all(|n| n == 0)
    }
}

#[derive(Deserialize)]
struct AntigravityQuota {
    response: Option<QuotaResponse>,
    command: Option<QuotaCommand>,
}

enum QuotaResponse {
    Groups(BucketGroups),
    Text,
}

impl<'de> Deserialize<'de> for QuotaResponse {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = Box::<RawValue>::deserialize(deserializer)?;
        let value = raw.get();
        if value.starts_with('"') {
            return Ok(Self::Text);
        }
        serde_json::from_str(value)
            .map(Self::Groups)
            .map_err(serde::de::Error::custom)
    }
}

#[derive(Deserialize)]
struct QuotaCommand {
    name: Option<String>,
    data: Option<BucketGroups>,
}

#[derive(Deserialize)]
struct BucketGroups {
    groups: Vec<BucketGroup>,
}

#[derive(Deserialize)]
struct BucketGroup {
    #[serde(alias = "displayName", alias = "display_name", alias = "name")]
    name_label: Option<String>,
    buckets: Vec<Bucket>,
}

#[derive(Deserialize)]
struct Bucket {
    #[serde(alias = "bucketId", alias = "bucket_id", alias = "id")]
    identifier: Option<String>,
    window: String,
    #[serde(alias = "remainingFraction")]
    remaining_fraction: Option<f64>,
    #[serde(alias = "resetTime")]
    reset_time: Option<String>,
    #[serde(default)]
    reset_passed: bool,
    active: Option<bool>,
}

fn antigravity(
    quota: AntigravityQuota,
    observed_at: f64,
    now: f64,
    claude: bool,
) -> Result<Meter, MeterError> {
    if !valid_epoch(now) {
        return Err(MeterError::InvalidClock);
    }
    let groups = match quota.response {
        Some(QuotaResponse::Groups(rows)) => Some(rows),
        Some(QuotaResponse::Text) | None => quota.command.and_then(|cmd| cmd.data),
    }
    .ok_or(MeterError::Unavailable)?;
    let mut five_hour = None;
    let mut weekly = None;
    for group in groups.groups {
        let name = group.name_label.unwrap_or_default().to_ascii_lowercase();
        for bucket in group.buckets {
            let id = bucket.identifier.unwrap_or_default().to_ascii_lowercase();
            let names = || name.split(|c: char| !c.is_ascii_alphanumeric());
            let is_gemini = id.starts_with("gemini-") || names().any(|s| s == "gemini");
            let is_claude = id.starts_with("claude-")
                || id.starts_with("3p-")
                || names().any(|s| s == "claude");
            if if claude {
                is_gemini || !is_claude
            } else {
                !is_gemini
            } {
                continue;
            }
            let (slot, minutes) = match bucket.window.as_str() {
                "5h" => (&mut five_hour, FIVE_HOUR),
                "weekly" => (&mut weekly, WEEKLY),
                _ => continue,
            };
            let window = if bucket.reset_passed || bucket.active == Some(false) {
                None
            } else {
                let fraction = bucket
                    .remaining_fraction
                    .filter(|n| (0.0..=1.0).contains(n))
                    .ok_or(MeterError::InvalidData)?;
                let reset_at = bucket
                    .reset_time
                    .as_deref()
                    .and_then(iso_time)
                    .ok_or(MeterError::InvalidData)?;
                if reset_at <= now {
                    None
                } else {
                    if reset_at - observed_at > f64::from(minutes * 60 + 60) {
                        return Err(MeterError::InvalidData);
                    }
                    Some(Window {
                        usage_percent: (100.0 * (1.0 - fraction) * 100.0).round() / 100.0,
                        reset_at,
                    })
                }
            };
            if slot.replace(window).is_some() {
                return Err(MeterError::InvalidData);
            }
        }
    }
    if five_hour.is_none() && weekly.is_none() {
        return Err(MeterError::Unavailable);
    }
    let provider = if claude {
        Provider::AntigravityClaude
    } else {
        Provider::Gemini
    };
    Ok(subscription(
        provider,
        observed_at,
        five_hour.flatten(),
        weekly.flatten(),
    ))
}

fn subscription(
    provider: Provider,
    observed_at: f64,
    five_hour: Option<Window>,
    weekly: Option<Window>,
) -> Meter {
    Meter {
        provider,
        observed_at,
        limits: MeterLimits::Subscription { five_hour, weekly },
    }
}

#[cfg(test)]
#[path = "meter_tests.rs"]
mod tests;
