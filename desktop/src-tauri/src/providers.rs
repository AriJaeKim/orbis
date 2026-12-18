//! Provider registry `schema_version: 1` (docs/PROVIDERS_SCHEMA.md, `usage-ledger/scripts/provider_registry.py`)
//! and per-provider pacing controls.
//!
//! `validate_providers` applies the registry's fail-closed rules to config.json's `providers` block natively, so
//! the window needs no Python round trip and never sees anything but the normalized, redacted envelope: key
//! *values* are never read into it, only `api_key_env` names and a presence flag. Any invalid entry blocks the
//! whole registry (`ok: false`, `providers: {}`), exactly like the Python reference.
//!
//! The daemon persists pacing overrides separately from the registry defaults.

use std::collections::BTreeMap;

use serde::de::{self, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::contract::{ShellError, ShellErrorCode, KNOWN_PROVIDERS};

pub const PROVIDERS_SCHEMA_VERSION: u32 = 1;
pub const CONFIG_KEY: &str = "providers";
pub const SCHEMA_VERSION_KEY: &str = "providers_schema_version";
/// Envelope `source` when config.json was read (`inspect_providers_file`).
pub const SOURCE_PRESENT: &str = "present";
/// Envelope `source` when the skill folder has no config.json (a valid, empty registry).
pub const SOURCE_MISSING: &str = "missing";

/// `provider_registry.LIMITS`.
pub const MAX_PROVIDERS: usize = 64;
pub const MAX_MODELS: usize = 64;
const MAX_ID_CHARS: usize = 64;
const MAX_MODEL_CHARS: usize = 128;
const MAX_LABEL_CHARS: usize = 80;
const MAX_URL_CHARS: usize = 512;
const MAX_ENV_NAME_CHARS: usize = 128;
const MAX_MONTHLY_USD: f64 = 1_000_000.0;
const MAX_CAP_PCT: f64 = 100.0;
/// Decimal places a cap is rounded to (`round(val, 4)`).
const CAP_DECIMALS: i32 = 4;
/// Longest unknown key echoed into an error path; longer or secret-looking keys become `<redacted>`.
const MAX_SAFE_KEY_CHARS: usize = 40;
const MAX_DNS_HOST_CHARS: usize = 253;
const MAX_DNS_LABEL_CHARS: usize = 63;
const MAX_PORT: u32 = 65_535;
const REDACTED_KEY: &str = "<redacted>";
const LOCAL_HOSTS: &[&str] = &["127.0.0.1", "localhost", "::1"];
const CAP_KEYS: &[&str] = &["weekly_pct", "five_hour_pct", "monthly_usd"];

const ALLOWED_PROVIDER_FIELDS: &[&str] = &[
    "schema_version",
    "enabled",
    "display_name",
    "auth_mode",
    "protocol",
    "base_url",
    "api_key_env",
    "models",
    "burn_mode",
    "burn_model_policy",
    "caps",
];

/// Field names that mean raw credentials were pasted into config.json (`FORBIDDEN_SECRET_FIELDS`).
const FORBIDDEN_SECRET_FIELDS: &[&str] = &[
    "api_key", "apikey", "api-key", "key", "secret", "secret_key", "secretkey", "secret-key", "token",
    "access_token", "accesstoken", "access-token", "auth_token", "authtoken", "auth-token", "bearer_token",
    "bearertoken", "bearer-token", "password", "passwd", "private_key", "privatekey", "private-key", "credentials",
    "authorization", "headers",
];

// ---------------------------------------------------------------------------------------------- v1 types

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMode {
    Subscription,
    ApiKey,
    Local,
}

impl AuthMode {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "subscription" => Some(Self::Subscription),
            "api_key" => Some(Self::ApiKey),
            "local" => Some(Self::Local),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    Anthropic,
    Openai,
    Gemini,
    Cli,
    Custom,
}

impl Protocol {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "anthropic" => Some(Self::Anthropic),
            "openai" => Some(Self::Openai),
            "gemini" => Some(Self::Gemini),
            "cli" => Some(Self::Cli),
            "custom" => Some(Self::Custom),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BurnModelPolicy {
    TaskAligned,
    HigherEffort,
    Highest,
}

impl BurnModelPolicy {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "task_aligned" => Some(Self::TaskAligned),
            "higher_effort" => Some(Self::HigherEffort),
            "highest" => Some(Self::Highest),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderCapsV1 {
    pub weekly_pct: Option<f64>,
    pub five_hour_pct: Option<f64>,
    pub monthly_usd: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NormalizedProviderV1 {
    pub id: String,
    pub schema_version: u32,
    pub enabled: bool,
    pub display_name: Option<String>,
    pub auth_mode: AuthMode,
    pub protocol: Protocol,
    pub base_url: Option<String>,
    pub api_key_env: Option<String>,
    pub api_key_present: bool,
    pub unmetered: bool,
    pub models: Vec<String>,
    pub burn_mode: bool,
    pub burn_model_policy: BurnModelPolicy,
    pub caps: ProviderCapsV1,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidationErrorV1 {
    pub code: String,
    pub path: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderRegistryEnvelopeV1 {
    pub schema_version: u32,
    pub ok: bool,
    pub source: Option<String>,
    pub providers: BTreeMap<String, NormalizedProviderV1>,
    pub errors: Vec<ValidationErrorV1>,
}

impl ProviderRegistryEnvelopeV1 {
    fn ok(providers: BTreeMap<String, NormalizedProviderV1>, source: Option<&str>) -> Self {
        Self { schema_version: PROVIDERS_SCHEMA_VERSION, ok: true, source: source.map(str::to_string), providers, errors: Vec::new() }
    }

    fn failed(errors: Vec<ValidationErrorV1>, source: Option<&str>) -> Self {
        Self {
            schema_version: PROVIDERS_SCHEMA_VERSION,
            ok: false,
            source: source.map(str::to_string),
            providers: BTreeMap::new(),
            errors,
        }
    }

    /// The valid, empty registry of a skill folder without config.json.
    pub fn missing() -> Self {
        Self::ok(BTreeMap::new(), Some(SOURCE_MISSING))
    }
}

struct Errors(Vec<ValidationErrorV1>);

impl Errors {
    fn push(&mut self, code: &str, path: impl Into<String>, message: impl Into<String>) {
        self.0.push(ValidationErrorV1 { code: code.to_string(), path: path.into(), message: message.into() });
    }
}

// ---------------------------------------------------------------------------------------------- secret patterns

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}
fn is_key_tail(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}
fn is_alnum(b: u8) -> bool {
    b.is_ascii_alphanumeric()
}
fn is_upper_digit(b: u8) -> bool {
    b.is_ascii_uppercase() || b.is_ascii_digit()
}
fn is_upper_word(b: u8) -> bool {
    b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'
}
fn is_slack_tail(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-'
}
fn is_pem_run(b: u8) -> bool {
    b.is_ascii_uppercase() || b.is_ascii_digit() || b == b' '
}

fn run_len(s: &[u8], start: usize, pred: fn(u8) -> bool) -> usize {
    s.get(start..).map_or(0, |rest| rest.iter().take_while(|&&b| pred(b)).count())
}

/// Start offsets where the previous byte is not `[A-Za-z0-9_]` (the registry's `(?<![A-Za-z0-9_])`).
fn word_starts(s: &[u8]) -> impl Iterator<Item = usize> + '_ {
    (0..s.len()).filter(move |&i| i == 0 || !is_word(s[i - 1]))
}

/// One of `prefixes` at a word start, followed by at least `min` bytes of `tail`.
fn prefixed_run(s: &[u8], prefixes: &[&str], tail: fn(u8) -> bool, min: usize) -> bool {
    word_starts(s).any(|i| {
        prefixes.iter().any(|p| s[i..].starts_with(p.as_bytes()) && run_len(s, i + p.len(), tail) >= min)
    })
}

fn has_aws_key(s: &[u8]) -> bool {
    const AWS_BODY: usize = 16;
    word_starts(s).any(|i| {
        let rest = &s[i..];
        (rest.starts_with(b"AKIA") || rest.starts_with(b"ASIA"))
            && rest.len() >= 4 + AWS_BODY
            && rest[4..4 + AWS_BODY].iter().all(|&b| is_upper_digit(b))
            && rest.get(4 + AWS_BODY).map_or(true, |&b| !is_word(b))
    })
}

fn has_jwt(s: &[u8]) -> bool {
    const JWT_MIN: usize = 8;
    word_starts(s).any(|i| {
        if !s[i..].starts_with(b"eyJ") {
            return false;
        }
        let head = run_len(s, i + 3, is_key_tail);
        let dot = i + 3 + head;
        head >= JWT_MIN && s.get(dot) == Some(&b'.') && s[dot + 1..].starts_with(b"eyJ") && run_len(s, dot + 4, is_key_tail) >= JWT_MIN
    })
}

fn has_pem(s: &[u8]) -> bool {
    const BEGIN: &[u8] = b"-----BEGIN ";
    const END: &[u8] = b"PRIVATE KEY";
    (0..s.len()).any(|i| {
        if !s[i..].starts_with(BEGIN) {
            return false;
        }
        let start = i + BEGIN.len();
        let run = &s[start..start + run_len(s, start, is_pem_run)];
        run.ends_with(END) && s[start + run.len()..].starts_with(b"-----")
    })
}

fn has_auth_scheme(value: &str) -> bool {
    let t = value.trim_start().as_bytes();
    [b"bearer".as_slice(), b"basic".as_slice()].iter().any(|w| {
        t.len() > w.len() && t[..w.len()].eq_ignore_ascii_case(w) && {
            let ws = run_len(t, w.len(), |b| b.is_ascii_whitespace());
            ws > 0 && t.get(w.len() + ws).is_some_and(|b| !b.is_ascii_whitespace())
        }
    })
}

/// `NAME=value` where NAME looks like an environment variable.
fn has_env_assignment(s: &[u8]) -> bool {
    word_starts(s).any(|i| {
        if !s[i].is_ascii_uppercase() {
            return false;
        }
        let tail = run_len(s, i + 1, is_upper_word);
        let eq = i + 1 + tail;
        (1..MAX_ENV_NAME_CHARS).contains(&tail)
            && s.get(eq) == Some(&b'=')
            && s.get(eq + 1).is_some_and(|b| !b.is_ascii_whitespace())
    })
}

/// `key = value` style assignments of credential-named keys, case-insensitive.
fn has_named_assignment(s: &[u8]) -> bool {
    const NAMES: &[&str] = &[
        "api_key", "api-key", "apikey", "key", "secret_key", "secret-key", "secretkey", "secret", "token", "password",
        "passwd", "private_key", "private-key", "privatekey", "authorization",
    ];
    let lower = s.to_ascii_lowercase();
    let blank = |b: u8| b == b' ' || b == b'\t';
    (0..lower.len()).filter(|&i| i == 0 || !is_alnum(lower[i - 1])).any(|i| {
        NAMES.iter().any(|n| {
            if !lower[i..].starts_with(n.as_bytes()) {
                return false;
            }
            let mut j = i + n.len();
            j += run_len(&lower, j, blank);
            if lower.get(j) != Some(&b'=') {
                return false;
            }
            j += 1;
            j += run_len(&lower, j, blank);
            lower.get(j).is_some_and(|b| !b.is_ascii_whitespace())
        })
    })
}

/// `_RAW_SECRET_PATTERNS`, plus `_ENV_FIELD_SECRET_PATTERNS` and any `=` when `strict_env_field`.
pub fn looks_like_raw_secret(value: &str, strict_env_field: bool) -> bool {
    let s = value.as_bytes();
    let raw = prefixed_run(s, &["sk-"], is_key_tail, 12)
        || prefixed_run(s, &["AIza"], is_key_tail, 16)
        || prefixed_run(s, &["GOCSPX-"], is_key_tail, 16)
        || has_aws_key(s)
        || prefixed_run(s, &["ghp_", "gho_", "ghu_", "ghs_", "ghr_"], is_alnum, 20)
        || prefixed_run(s, &["github_pat_"], is_word, 20)
        || prefixed_run(s, &["xoxa-", "xoxb-", "xoxp-", "xoxr-", "xoxs-"], is_slack_tail, 10)
        || prefixed_run(s, &["sk_live_", "sk_test_", "rk_live_", "rk_test_"], is_alnum, 12)
        || prefixed_run(s, &["whsec_"], is_alnum, 16)
        || prefixed_run(s, &["hf_", "gsk_", "pplx-", "xai-", "r8_", "csk-"], is_alnum, 16)
        || has_jwt(s)
        || has_pem(s)
        || has_auth_scheme(value)
        || has_env_assignment(s)
        || has_named_assignment(s);
    if raw || !strict_env_field {
        return raw;
    }
    let t = value.trim();
    if t.contains('=') {
        return true;
    }
    let tb = t.as_bytes();
    let at_start = |prefixes: &[&str], tail: fn(u8) -> bool, min: usize| {
        prefixes.iter().any(|p| tb.starts_with(p.as_bytes()) && run_len(tb, p.len(), tail) >= min)
    };
    let jwt_like = tb.starts_with(b"eyJ") && {
        let head = run_len(tb, 3, is_key_tail);
        head > 0 && tb.get(3 + head) == Some(&b'.') && run_len(tb, 4 + head, is_key_tail) > 0
    };
    at_start(&["sk-", "sk_", "rk-", "rk_"], is_key_tail, 3)
        || at_start(&["AIza"], is_key_tail, 4)
        || at_start(&["GOCSPX-"], is_key_tail, 4)
        || at_start(&["ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_"], is_word, 4)
        || at_start(&["xoxa-", "xoxb-", "xoxp-", "xoxr-", "xoxs-"], is_slack_tail, 4)
        || at_start(&["hf_", "gsk_", "r8_", "whsec_", "pplx-", "xai-", "csk-"], is_key_tail, 4)
        || jwt_like
}

fn has_control_chars(value: &str) -> bool {
    value.chars().any(|c| (c as u32) < 32 || c as u32 == 127)
}

fn safe_key(key: &str) -> &str {
    if key.chars().count() <= MAX_SAFE_KEY_CHARS && !has_control_chars(key) && !looks_like_raw_secret(key, true) {
        key
    } else {
        REDACTED_KEY
    }
}

// ---------------------------------------------------------------------------------------------- field rules

pub(crate) fn is_provider_id(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= MAX_ID_CHARS
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b[1..].iter().all(|&c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_' || c == b'-')
}

fn is_env_var_name(s: &str) -> bool {
    let b = s.as_bytes();
    (2..=MAX_ENV_NAME_CHARS).contains(&b.len()) && b[0].is_ascii_uppercase() && b[1..].iter().all(|&c| is_upper_word(c))
}

fn is_model_id(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= MAX_MODEL_CHARS
        && b[0].is_ascii_alphanumeric()
        && b[1..].iter().all(|&c| c.is_ascii_alphanumeric() || b"._:/@-".contains(&c))
}

fn is_dns_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= MAX_DNS_HOST_CHARS
        && host.split('.').all(|label| {
            let b = label.as_bytes();
            !b.is_empty()
                && b.len() <= MAX_DNS_LABEL_CHARS
                && b.iter().all(|&c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
                && b[0] != b'-'
                && b[b.len() - 1] != b'-'
        })
}

fn validate_schema_version(value: &Value, path: &str, errors: &mut Errors) -> u32 {
    if value.as_u64() != Some(u64::from(PROVIDERS_SCHEMA_VERSION)) {
        let field = path.rsplit('.').next().unwrap_or(path);
        errors.push("unsupported_schema_version", path, format!("{field} must be integer {PROVIDERS_SCHEMA_VERSION}"));
    }
    PROVIDERS_SCHEMA_VERSION
}

/// `urlsplit`-equivalent pieces of an absolute URL: (scheme, netloc, path).
fn split_url(raw: &str) -> (String, &str, &str) {
    let Some((scheme, rest)) = raw.split_once("://") else {
        return (String::new(), "", raw);
    };
    let valid_scheme = scheme.bytes().next().is_some_and(|b| b.is_ascii_alphabetic())
        && scheme.bytes().all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b));
    if !valid_scheme {
        return (String::new(), "", raw);
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let path_end = rest.find(['?', '#']).unwrap_or(rest.len()).max(end);
    (scheme.to_ascii_lowercase(), &rest[..end], &rest[end..path_end])
}

/// Host and port of a netloc without userinfo; Err(message) for a bad port.
fn split_host_port(netloc: &str) -> Result<(String, Option<u32>), &'static str> {
    let (host, port) = if let Some(inner) = netloc.strip_prefix('[') {
        match inner.split_once(']') {
            Some((h, "")) => (h, None),
            Some((h, after)) => match after.strip_prefix(':') {
                Some(p) => (h, Some(p)),
                None => return Err("base_url contains an invalid port"),
            },
            None => return Err("base_url contains an invalid host"),
        }
    } else {
        match netloc.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (netloc, None),
        }
    };
    let port = match port {
        None | Some("") => None,
        Some(p) if p.bytes().all(|b| b.is_ascii_digit()) && p.len() <= 5 => Some(p.parse::<u32>().unwrap_or(u32::MAX)),
        Some(_) => return Err("base_url contains an invalid port"),
    };
    if port.is_some_and(|p| p > MAX_PORT) {
        return Err("base_url contains an invalid port");
    }
    Ok((host.to_ascii_lowercase(), port))
}

fn validate_base_url(raw: Option<&Value>, auth: Option<AuthMode>, path: &str, errors: &mut Errors) -> Option<String> {
    let raw = match raw {
        None | Some(Value::Null) => {
            if auth == Some(AuthMode::Local) {
                errors.push("missing_base_url", path, "local providers require a loopback base_url");
            }
            return None;
        }
        Some(Value::String(s)) => s.as_str(),
        Some(_) => {
            errors.push("invalid_base_url", path, "base_url must be a string or null");
            return None;
        }
    };
    let mut fail = |code: &str, message: &str| {
        errors.push(code, path, message);
        None
    };
    if looks_like_raw_secret(raw, false) {
        return fail("embedded_secret", "raw secret or credential material is forbidden in base_url");
    }
    if raw.is_empty()
        || raw.chars().count() > MAX_URL_CHARS
        || has_control_chars(raw)
        || raw.chars().any(char::is_whitespace)
        || raw.contains('\\')
    {
        return fail(
            "invalid_base_url",
            "base_url must be a non-empty URL without whitespace, backslashes, or control chars",
        );
    }
    let (scheme, netloc, url_path) = split_url(raw);
    if netloc.contains('@') {
        return fail("embedded_secret", "credentials are forbidden in base_url");
    }
    if raw.contains('?') || raw.contains('#') {
        return fail("invalid_base_url", "base_url must not include a query string or fragment");
    }
    let (host, port) = match split_host_port(netloc) {
        Ok(hp) => hp,
        Err(message) => return fail("invalid_base_url", message),
    };
    if port == Some(0) {
        return fail("invalid_base_url", "base_url port must be between 1 and 65535");
    }
    if host.is_empty() {
        return fail("invalid_base_url", "base_url must include a valid host");
    }
    let ip = host.parse::<std::net::IpAddr>().ok();
    match ip {
        Some(addr) if addr.is_unspecified() => {
            return fail("invalid_base_url", "base_url must not use an unspecified bind address");
        }
        Some(_) => {}
        None if !is_dns_host(&host) => return fail("invalid_base_url", "base_url contains an invalid host"),
        None => {}
    }
    match auth {
        Some(AuthMode::Local) => {
            if !(scheme == "http" || scheme == "https") || !LOCAL_HOSTS.contains(&host.as_str()) {
                return fail(
                    "invalid_base_url",
                    "local base_url must use http:// or https:// on 127.0.0.1, localhost, or [::1]",
                );
            }
        }
        Some(_) => {
            if scheme != "https" {
                return fail("invalid_base_url", "remote provider base_url must use https://");
            }
        }
        None => {
            if !(scheme == "http" || scheme == "https") {
                return fail("invalid_base_url", "base_url must use https:// (or http:// on loopback for local)");
            }
        }
    }
    let formatted_host = if ip.is_some() && host.contains(':') { format!("[{host}]") } else { host };
    let netloc = match port {
        Some(p) => format!("{formatted_host}:{p}"),
        None => formatted_host,
    };
    Some(format!("{scheme}://{netloc}{}", url_path.trim_end_matches('/')))
}

fn validate_api_key_env(raw: Option<&Value>, auth: Option<AuthMode>, path: &str, errors: &mut Errors) -> Option<String> {
    let raw = match raw {
        None | Some(Value::Null) => {
            if auth == Some(AuthMode::ApiKey) {
                errors.push(
                    "missing_api_key_env",
                    path,
                    "auth_mode 'api_key' requires api_key_env referencing an environment variable name",
                );
            }
            return None;
        }
        Some(Value::String(s)) => s.as_str(),
        Some(_) => {
            errors.push("invalid_api_key_env", path, "api_key_env must be an environment variable name string");
            return None;
        }
    };
    if looks_like_raw_secret(raw, true) {
        errors.push(
            "embedded_secret",
            path,
            "raw API key or secret value is forbidden in config.json; reference an environment variable name instead",
        );
        return None;
    }
    if auth == Some(AuthMode::Subscription) {
        errors.push("unexpected_api_key_env", path, "api_key_env is not allowed when auth_mode is 'subscription'");
        return None;
    }
    if !is_env_var_name(raw) {
        errors.push(
            "invalid_api_key_env",
            path,
            "api_key_env must be an uppercase environment variable name like PROVIDER_API_KEY",
        );
        return None;
    }
    Some(raw.to_string())
}

fn validate_models(raw: Option<&Value>, path: &str, errors: &mut Errors) -> Vec<String> {
    let items = match raw {
        None | Some(Value::Null) => return Vec::new(),
        Some(Value::Array(items)) => items,
        Some(_) => {
            errors.push("invalid_models", path, "models must be a list of model identifier strings");
            return Vec::new();
        }
    };
    if items.len() > MAX_MODELS {
        errors.push("too_many_models", path, format!("models may contain at most {MAX_MODELS} entries"));
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for (idx, item) in items.iter().enumerate() {
        let item_path = format!("{path}[{idx}]");
        let Some(model) = item.as_str() else {
            errors.push("invalid_model", item_path, "model entry must be a string");
            continue;
        };
        if looks_like_raw_secret(model, false) {
            errors.push("embedded_secret", item_path, "raw secret value is forbidden in models");
        } else if !is_model_id(model) {
            errors.push("invalid_model", item_path, "model identifier contains invalid characters or length");
        } else if !seen.insert(model.to_lowercase()) {
            errors.push("duplicate_model", item_path, "duplicate model identifier in models tier list");
        } else {
            out.push(model.to_string());
        }
    }
    out
}

fn round_cap(value: f64) -> f64 {
    let scale = 10f64.powi(CAP_DECIMALS);
    let rounded = (value * scale).round() / scale;
    if rounded == 0.0 {
        0.0
    } else {
        rounded
    }
}

fn validate_caps(raw: Option<&Value>, path: &str, errors: &mut Errors) -> ProviderCapsV1 {
    let mut caps = ProviderCapsV1::default();
    let obj = match raw {
        None | Some(Value::Null) => return caps,
        Some(Value::Object(obj)) => obj,
        Some(_) => {
            errors.push("invalid_caps", path, "caps must be a JSON object or null");
            return caps;
        }
    };
    for key in obj.keys().filter(|k| !CAP_KEYS.contains(&k.as_str())) {
        let safe = safe_key(key);
        errors.push("unknown_cap_field", format!("{path}.{safe}"), format!("unsupported cap key '{safe}'"));
    }
    let number = |key: &str| obj.get(key).filter(|v| !v.is_null()).map(|v| v.as_f64().filter(|n| n.is_finite()));
    for (key, slot) in [("weekly_pct", &mut caps.weekly_pct), ("five_hour_pct", &mut caps.five_hour_pct)] {
        match number(key) {
            None => {}
            Some(Some(v)) if v > 0.0 && v <= MAX_CAP_PCT && round_cap(v) > 0.0 => *slot = Some(round_cap(v)),
            Some(Some(v)) if v > 0.0 && v <= MAX_CAP_PCT => errors.push(
                "invalid_cap_value",
                format!("{path}.{key}"),
                format!("{key} must be a finite number in (0, 100] that rounds above 0"),
            ),
            Some(_) => {
                errors.push("invalid_cap_value", format!("{path}.{key}"), format!("{key} must be a finite number in (0, 100]"))
            }
        }
    }
    match number("monthly_usd") {
        None => {}
        Some(Some(v)) if (0.0..=MAX_MONTHLY_USD).contains(&v) => caps.monthly_usd = Some(round_cap(v)),
        Some(_) => errors.push(
            "invalid_cap_value",
            format!("{path}.monthly_usd"),
            format!("monthly_usd must be a finite number between 0 and {}", MAX_MONTHLY_USD as u64),
        ),
    }
    caps
}

fn validate_display_name(raw: Option<&Value>, path: &str, errors: &mut Errors) -> Option<String> {
    let label_rule = format!("display_name must be a single-line string up to {MAX_LABEL_CHARS} characters");
    let raw = match raw {
        None | Some(Value::Null) => return None,
        Some(Value::String(s)) => s.as_str(),
        Some(_) => {
            errors.push("invalid_display_name", path, "display_name must be a string or null");
            return None;
        }
    };
    if looks_like_raw_secret(raw, false) {
        errors.push("embedded_secret", path, "raw secret value is forbidden in display_name");
        return None;
    }
    let cleaned = raw.trim();
    if has_control_chars(raw) || cleaned.is_empty() || cleaned.chars().count() > MAX_LABEL_CHARS {
        errors.push("invalid_display_name", path, label_rule);
        return None;
    }
    Some(cleaned.to_string())
}

fn legacy_burn_default(config: &Map<String, Value>, id: &str) -> bool {
    config.get("burn_mode").and_then(Value::as_object).and_then(|m| m.get(id)).and_then(Value::as_bool).unwrap_or(false)
}

fn validate_provider(
    id: &str,
    raw: &Value,
    config: &Map<String, Value>,
    env_is_set: &dyn Fn(&str) -> bool,
    errors: &mut Errors,
) -> Option<NormalizedProviderV1> {
    let base = format!("{CONFIG_KEY}.{id}");
    let Some(entry) = raw.as_object() else {
        errors.push("invalid_provider_entry", base, "provider entry must be a JSON object");
        return None;
    };
    for key in entry.keys() {
        if FORBIDDEN_SECRET_FIELDS.contains(&key.to_lowercase().as_str()) {
            errors.push(
                "forbidden_secret_field",
                format!("{base}.{key}"),
                "storing raw credentials or auth headers in config.json is forbidden; use api_key_env",
            );
        } else if !ALLOWED_PROVIDER_FIELDS.contains(&key.as_str()) {
            let safe = safe_key(key);
            errors.push("unknown_field", format!("{base}.{safe}"), format!("unsupported provider field '{safe}'"));
        }
    }
    let field = |name: &str| format!("{base}.{name}");
    let schema_version = match entry.get("schema_version") {
        Some(v) => validate_schema_version(v, &field("schema_version"), errors),
        None => PROVIDERS_SCHEMA_VERSION,
    };
    let enabled = match entry.get("enabled") {
        None => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            errors.push("invalid_enabled", field("enabled"), "enabled must be a boolean");
            true
        }
    };
    let display_name = validate_display_name(entry.get("display_name"), &field("display_name"), errors);
    let auth_mode = entry.get("auth_mode").and_then(Value::as_str).and_then(AuthMode::parse);
    if auth_mode.is_none() {
        errors.push("invalid_auth_mode", field("auth_mode"), "auth_mode must be one of: subscription, api_key, local");
    }
    let protocol = entry.get("protocol").and_then(Value::as_str).and_then(Protocol::parse);
    if protocol.is_none() {
        errors.push(
            "invalid_protocol",
            field("protocol"),
            "protocol must be one of: anthropic, openai, gemini, cli, custom",
        );
    }
    let base_url = validate_base_url(entry.get("base_url"), auth_mode, &field("base_url"), errors);
    let api_key_env = validate_api_key_env(entry.get("api_key_env"), auth_mode, &field("api_key_env"), errors);
    let models = validate_models(entry.get("models"), &field("models"), errors);
    let burn_mode = match entry.get("burn_mode") {
        None => legacy_burn_default(config, id),
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            errors.push("invalid_burn_mode", field("burn_mode"), "burn_mode must be a boolean");
            false
        }
    };
    let burn_model_policy = match entry.get("burn_model_policy") {
        None => BurnModelPolicy::TaskAligned,
        Some(v) => v.as_str().and_then(BurnModelPolicy::parse).unwrap_or_else(|| {
            errors.push(
                "invalid_burn_model_policy",
                field("burn_model_policy"),
                "burn_model_policy must be one of: task_aligned, higher_effort, highest",
            );
            BurnModelPolicy::TaskAligned
        }),
    };
    let caps = validate_caps(entry.get("caps"), &field("caps"), errors);
    let api_key_present = api_key_env.as_deref().is_some_and(env_is_set);
    Some(NormalizedProviderV1 {
        id: id.to_string(),
        schema_version,
        enabled,
        display_name,
        // Placeholders only on a path that already recorded an error, which empties the whole registry.
        auth_mode: auth_mode.unwrap_or(AuthMode::Subscription),
        protocol: protocol.unwrap_or(Protocol::Custom),
        base_url,
        api_key_env,
        api_key_present,
        unmetered: auth_mode == Some(AuthMode::Local),
        models,
        burn_mode,
        burn_model_policy,
        caps,
    })
}

/// `validate_providers(config)`: the normalized, redacted envelope. `env_is_set` answers whether a variable holds a
/// non-blank value; the value itself never enters this module.
pub fn validate_providers(config: &Value, env_is_set: &dyn Fn(&str) -> bool, source: Option<&str>) -> ProviderRegistryEnvelopeV1 {
    let mut errors = Errors(Vec::new());
    let Some(config) = config.as_object() else {
        errors.push("invalid_config", "$", "config must be a JSON object");
        return ProviderRegistryEnvelopeV1::failed(errors.0, source);
    };
    if let Some(v) = config.get(SCHEMA_VERSION_KEY) {
        validate_schema_version(v, SCHEMA_VERSION_KEY, &mut errors);
    }
    let raw = match config.get(CONFIG_KEY) {
        None | Some(Value::Null) => {
            return if errors.0.is_empty() {
                ProviderRegistryEnvelopeV1::ok(BTreeMap::new(), source)
            } else {
                ProviderRegistryEnvelopeV1::failed(errors.0, source)
            };
        }
        Some(Value::Object(raw)) => raw,
        Some(_) => {
            errors.push("invalid_providers_block", CONFIG_KEY, "providers must be a JSON object or null");
            return ProviderRegistryEnvelopeV1::failed(errors.0, source);
        }
    };
    if raw.len() > MAX_PROVIDERS {
        errors.push("too_many_providers", CONFIG_KEY, format!("providers may contain at most {MAX_PROVIDERS} entries"));
        return ProviderRegistryEnvelopeV1::failed(errors.0, source);
    }
    let bad_id = "provider ID must match ^[a-z0-9][a-z0-9_-]{0,63}$";
    let mut providers = BTreeMap::new();
    for (id, entry) in raw {
        if looks_like_raw_secret(id, true) {
            errors.push(
                "embedded_secret",
                format!("{CONFIG_KEY}.{REDACTED_KEY}"),
                "raw secret or credential material is forbidden as a provider ID",
            );
        } else if id == "schema_version" {
            errors.push(
                "invalid_provider_id",
                format!("{CONFIG_KEY}.schema_version"),
                "use top-level providers_schema_version or per-provider schema_version, not as a provider ID",
            );
        } else if !is_provider_id(id) {
            errors.push("invalid_provider_id", format!("{CONFIG_KEY}.?"), bad_id);
        } else if let Some(p) = validate_provider(id, entry, config, env_is_set, &mut errors) {
            providers.insert(id.clone(), p);
        }
    }
    if errors.0.is_empty() {
        ProviderRegistryEnvelopeV1::ok(providers, source)
    } else {
        ProviderRegistryEnvelopeV1::failed(errors.0, source)
    }
}

// ---------------------------------------------------------------------------------------------- strict JSON

/// Walks a JSON document and fails on a duplicate object key: the registry's strict loader rejects them, while
/// `serde_json::Value` would silently keep the last one.
struct NoDuplicateKeys;

impl<'de> Deserialize<'de> for NoDuplicateKeys {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(NoDuplicateKeysVisitor)
    }
}

struct NoDuplicateKeysVisitor;

impl<'de> Visitor<'de> for NoDuplicateKeysVisitor {
    type Value = NoDuplicateKeys;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("JSON")
    }
    fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
        Ok(NoDuplicateKeys)
    }
    fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
        Ok(NoDuplicateKeys)
    }
    fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
        Ok(NoDuplicateKeys)
    }
    fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
        Ok(NoDuplicateKeys)
    }
    fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
        Ok(NoDuplicateKeys)
    }
    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(NoDuplicateKeys)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        while seq.next_element::<NoDuplicateKeys>()?.is_some() {}
        Ok(NoDuplicateKeys)
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut seen = std::collections::BTreeSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if !seen.insert(key) {
                return Err(de::Error::custom("duplicate key"));
            }
            map.next_value::<NoDuplicateKeys>()?;
        }
        Ok(NoDuplicateKeys)
    }
}

/// Parse config.json bytes the way the registry's strict loader does: an object, no duplicate keys
/// (non-finite numbers are already invalid JSON for serde_json).
pub fn parse_strict_config(bytes: &[u8]) -> Result<Value, ShellError> {
    let unreadable = || ShellError::new(ShellErrorCode::ConfigUnreadable);
    serde_json::from_slice::<NoDuplicateKeys>(bytes).map_err(|_| unreadable())?;
    let value: Value = serde_json::from_slice(bytes).map_err(|_| unreadable())?;
    if value.is_object() {
        Ok(value)
    } else {
        Err(unreadable())
    }
}

// ---------------------------------------------------------------------------------------------- pacing

/// Pacing modes accepted by the daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PacingMode {
    Auto,
    Normal,
    CatchUp,
    Slow,
    Burn,
    Hold,
    NeverHold,
    NeverHoldSlow,
}

/// The mode config.json implies under schema v1: a disabled provider holds, `burn_mode: true` burns, anything else
/// is normal. Persisted pacing overrides take precedence.
pub fn configured_mode(provider: &NormalizedProviderV1) -> PacingMode {
    if !provider.enabled {
        PacingMode::Hold
    } else if provider.burn_mode {
        PacingMode::Burn
    } else {
        PacingMode::Normal
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProviderPacing {
    pub provider_id: String,
    pub configured_mode: PacingMode,
    /// The mode in effect: the persisted daemon mode when there is one, else `configured_mode`.
    pub mode: PacingMode,
    /// True when the persisted mode differs from `configured_mode` (the config.json schema-v1 implication).
    pub session_override: bool,
    /// The live meter source this provider feeds (`KNOWN_PROVIDERS`), for usage-vs-cap readouts.
    pub meter_source: Option<String>,
    pub unmetered: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProvidersPacingView {
    pub registry: ProviderRegistryEnvelopeV1,
    /// One row per registry provider, in registry (id) order; empty when the registry is blocked.
    pub pacing: Vec<ProviderPacing>,
    /// Preserve daemon modes even for providers without a registry row.
    pub persisted_modes: BTreeMap<String, PacingMode>,
    /// Always true: modes are written through the daemon (`POST /v1/providers/pacing-mode`) and read back from it, so
    /// every surface (Web, Desktop, dispatch) sees the same value.
    pub overrides_persisted: bool,
    /// False when the daemon's effective modes could not be read and `mode` comes from `config.json` alone: a
    /// persisted `hold` toggle may still be enforced, so the window shows these as unverified.
    pub effective_verified: bool,
}

/// Parse a `provider_pacing_modes` object. IDs and modes that
/// are not valid are skipped.
pub fn modes_from_value(value: &Value) -> BTreeMap<String, PacingMode> {
    value
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(id, _)| is_provider_id(id))
        .filter_map(|(id, mode)| Some((id.clone(), serde_json::from_value::<PacingMode>(mode.clone()).ok()?)))
        .collect()
}

/// The modes persisted in `config.json` (`provider_pacing_modes`); the file fallback when the daemon is not running.
pub fn modes_from_config(config: &Value) -> BTreeMap<String, PacingMode> {
    config.get("provider_pacing_modes").map(modes_from_value).unwrap_or_default()
}

pub fn meter_for(provider_id: &str) -> Option<&'static str> {
    KNOWN_PROVIDERS.iter().find(|k| k.id == provider_id).and_then(|k| k.meter)
}

pub fn pacing_view(registry: ProviderRegistryEnvelopeV1, persisted: &BTreeMap<String, PacingMode>) -> ProvidersPacingView {
    let pacing = if registry.ok {
        registry
            .providers
            .values()
            .map(|p| {
                let configured = configured_mode(p);
                // The daemon checks every alias, including keys absent from the registry.
                let aliases: &[&str] = match p.id.as_str() {
                    "claude" | "anthropic" => &["claude", "anthropic"],
                    "codex" | "openai" => &["codex", "openai"],
                    "gemini" | "agy" | "antigravity" => &["gemini", "agy", "antigravity"],
                    _ => &[],
                };
                let mode = if aliases.iter().any(|&id| persisted.get(id) == Some(&PacingMode::Hold)) {
                    PacingMode::Hold
                } else {
                    persisted.get(&p.id).copied().unwrap_or(configured)
                };
                ProviderPacing {
                    provider_id: p.id.clone(),
                    configured_mode: configured,
                    mode,
                    session_override: mode != configured,
                    meter_source: meter_for(&p.id).map(str::to_string),
                    unmetered: p.unmetered,
                }
            })
            .collect()
    } else {
        Vec::new()
    };
    ProvidersPacingView { registry, pacing, persisted_modes: persisted.clone(), overrides_persisted: true, effective_verified: true }
}

// ---------------------------------------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn no_env(_: &str) -> bool {
        false
    }

    fn doc_example() -> Value {
        json!({
            "providers_schema_version": 1,
            "providers": {
                "anthropic": {
                    "schema_version": 1, "display_name": "Anthropic Subscription", "auth_mode": "subscription",
                    "protocol": "anthropic", "models": ["claude-opus-4-6", "claude-sonnet-4-6", "claude-haiku-4-5"],
                    "burn_mode": false, "burn_model_policy": "task_aligned",
                    "caps": {"weekly_pct": 99.0, "five_hour_pct": 95.0}
                },
                "openrouter": {
                    "schema_version": 1, "display_name": "OpenRouter", "auth_mode": "api_key", "protocol": "openai",
                    "base_url": "https://openrouter.ai/api/v1", "api_key_env": "OPENROUTER_API_KEY",
                    "models": ["anthropic/claude-sonnet-4", "openai/gpt-5-mini"], "burn_mode": true,
                    "burn_model_policy": "higher_effort", "caps": {"monthly_usd": 150.0}
                },
                "minimax": {
                    "schema_version": 1, "display_name": "MiniMax", "auth_mode": "api_key", "protocol": "anthropic",
                    "base_url": "https://api.minimax.io/anthropic", "api_key_env": "MINIMAX_API_KEY",
                    "models": ["MiniMax-M1"], "burn_mode": false, "burn_model_policy": "task_aligned",
                    "caps": {"monthly_usd": 50.0}
                },
                "local-lm": {
                    "schema_version": 1, "display_name": "Local Server", "auth_mode": "local", "protocol": "openai",
                    "base_url": "http://127.0.0.1:8443/v1", "models": ["local-coder-27b"], "burn_mode": false,
                    "burn_model_policy": "task_aligned"
                }
            }
        })
    }

    fn provider(entry: Value) -> ProviderRegistryEnvelopeV1 {
        validate_providers(&json!({ "providers": { "p1": entry } }), &no_env, None)
    }

    fn codes(env: &ProviderRegistryEnvelopeV1) -> Vec<&str> {
        env.errors.iter().map(|e| e.code.as_str()).collect()
    }

    #[test]
    fn documented_example_normalizes_exactly() {
        let env_set = |k: &str| k == "OPENROUTER_API_KEY";
        let env = validate_providers(&doc_example(), &env_set, Some(SOURCE_PRESENT));
        assert!(env.ok, "{:?}", env.errors);
        assert_eq!(env.source.as_deref(), Some(SOURCE_PRESENT));
        assert_eq!(env.providers.keys().collect::<Vec<_>>(), ["anthropic", "local-lm", "minimax", "openrouter"]);
        let or = &env.providers["openrouter"];
        let expected = json!({
            "id": "openrouter", "schema_version": 1, "enabled": true, "display_name": "OpenRouter",
            "auth_mode": "api_key", "protocol": "openai", "base_url": "https://openrouter.ai/api/v1",
            "api_key_env": "OPENROUTER_API_KEY", "api_key_present": true, "unmetered": false,
            "models": ["anthropic/claude-sonnet-4", "openai/gpt-5-mini"], "burn_mode": true,
            "burn_model_policy": "higher_effort",
            "caps": {"weekly_pct": null, "five_hour_pct": null, "monthly_usd": 150.0}
        });
        assert_eq!(serde_json::to_value(or).unwrap(), expected);
        assert!(!env.providers["minimax"].api_key_present);
        assert!(env.providers["local-lm"].unmetered);
        assert_eq!(env.providers["anthropic"].caps.weekly_pct, Some(99.0));
        // The envelope round-trips through the documented serde types (deny_unknown_fields on entries).
        let back: ProviderRegistryEnvelopeV1 = serde_json::from_value(serde_json::to_value(&env).unwrap()).unwrap();
        assert_eq!(back, env);
    }

    #[test]
    fn missing_or_empty_providers_is_valid() {
        for cfg in [json!({}), json!({"providers": null}), json!({"providers": {}})] {
            let env = validate_providers(&cfg, &no_env, None);
            assert!(env.ok && env.providers.is_empty() && env.errors.is_empty());
        }
        let missing = ProviderRegistryEnvelopeV1::missing();
        assert!(missing.ok);
        assert_eq!(missing.source.as_deref(), Some(SOURCE_MISSING));
    }

    #[test]
    fn schema_versions_fail_closed() {
        for bad in [json!(2), json!(1.0), json!("1"), json!(true), Value::Null] {
            let env = validate_providers(&json!({"providers_schema_version": bad, "providers": {}}), &no_env, None);
            assert!(!env.ok);
            assert_eq!(codes(&env), ["unsupported_schema_version"]);
            assert_eq!(env.errors[0].path, "providers_schema_version");
        }
        let env = provider(json!({"schema_version": 2, "auth_mode": "subscription", "protocol": "cli"}));
        assert_eq!(codes(&env), ["unsupported_schema_version"]);
        assert_eq!(env.errors[0].message, "schema_version must be integer 1");
    }

    #[test]
    fn all_or_nothing_on_any_invalid_entry() {
        let mut cfg = doc_example();
        cfg["providers"]["broken"] = json!({"auth_mode": "nope", "protocol": "openai"});
        let env = validate_providers(&cfg, &no_env, None);
        assert!(!env.ok);
        assert!(env.providers.is_empty(), "one bad entry blocks every provider");
        assert_eq!(codes(&env), ["invalid_auth_mode"]);
        assert_eq!(env.errors[0].path, "providers.broken.auth_mode");
    }

    #[test]
    fn provider_ids_are_slugs() {
        let entry = json!({"auth_mode": "subscription", "protocol": "cli"});
        for bad in ["Upper", "-lead", "has space", &"a".repeat(65)] {
            let env = validate_providers(&json!({"providers": { bad: entry.clone() }}), &no_env, None);
            assert_eq!(codes(&env), ["invalid_provider_id"], "{bad}");
            assert_eq!(env.errors[0].path, "providers.?");
        }
        let env = validate_providers(&json!({"providers": {"schema_version": entry.clone()}}), &no_env, None);
        assert_eq!(env.errors[0].path, "providers.schema_version");
        let env = validate_providers(&json!({"providers": {"sk-abcdefghijklmnop": entry.clone()}}), &no_env, None);
        assert_eq!(codes(&env), ["embedded_secret"]);
        assert_eq!(env.errors[0].path, "providers.<redacted>");
        assert!(validate_providers(&json!({"providers": {"a": entry.clone(), "0-x_y": entry}}), &no_env, None).ok);
    }

    #[test]
    fn too_many_providers_fails() {
        let mut map = Map::new();
        for i in 0..=MAX_PROVIDERS {
            map.insert(format!("p{i}"), json!({"auth_mode": "subscription", "protocol": "cli"}));
        }
        let env = validate_providers(&json!({ "providers": map }), &no_env, None);
        assert_eq!(codes(&env), ["too_many_providers"]);
        assert!(!validate_providers(&json!({"providers": []}), &no_env, None).ok);
        assert!(!validate_providers(&json!([]), &no_env, None).ok);
    }

    #[test]
    fn forbidden_and_unknown_fields() {
        let env = provider(json!({
            "auth_mode": "api_key", "protocol": "openai", "api_key_env": "OK_KEY",
            "API_KEY": "x", "Headers": {}, "colour": "blue", "sk-live-0123456789abcdef": 1
        }));
        assert!(!env.ok);
        let paths: Vec<&str> = env.errors.iter().map(|e| e.path.as_str()).collect();
        assert!(paths.contains(&"providers.p1.API_KEY"));
        assert!(paths.contains(&"providers.p1.Headers"));
        assert!(paths.contains(&"providers.p1.colour"));
        assert!(paths.contains(&"providers.p1.<redacted>"), "secret-looking unknown keys are never echoed: {paths:?}");
        assert_eq!(codes(&env).iter().filter(|c| **c == "forbidden_secret_field").count(), 2);
    }

    #[test]
    fn api_key_env_rules() {
        let ok = provider(json!({"auth_mode": "api_key", "protocol": "openai", "api_key_env": "OPENAI_API_KEY"}));
        assert!(ok.ok);
        assert_eq!(codes(&provider(json!({"auth_mode": "api_key", "protocol": "openai"}))), ["missing_api_key_env"]);
        let sub = provider(json!({"auth_mode": "subscription", "protocol": "cli", "api_key_env": "OPENAI_API_KEY"}));
        assert_eq!(codes(&sub), ["unexpected_api_key_env"]);
        for raw in ["sk-abc", concat!("sk-ant-", "api03-abcdefghijklmnopqrstuvwxyz"), "AIzaSyA1234", "KEY=value", "ghp_abcd", "eyJa.b"] {
            let env = provider(json!({"auth_mode": "api_key", "protocol": "openai", "api_key_env": raw}));
            assert_eq!(codes(&env), ["embedded_secret"], "{raw}");
            let text = serde_json::to_string(&env).unwrap();
            assert!(!text.contains(raw), "raw secrets are never echoed: {raw}");
        }
        for bad in ["lower_case", "A", "1ABC", "HAS-DASH", json!(5).to_string().as_str()] {
            let env = provider(json!({"auth_mode": "api_key", "protocol": "openai", "api_key_env": bad}));
            assert_eq!(codes(&env), ["invalid_api_key_env"], "{bad}");
        }
        let local = provider(json!({"auth_mode": "local", "protocol": "openai", "base_url": "http://localhost:1234"}));
        assert!(local.ok, "api_key_env is optional for local");
        let present = validate_providers(
            &json!({"providers": {"p1": {"auth_mode": "api_key", "protocol": "openai", "api_key_env": "SET_KEY"}}}),
            &|k| k == "SET_KEY",
            None,
        );
        assert!(present.providers["p1"].api_key_present);
    }

    #[test]
    fn base_url_rules() {
        let remote = |url: &str| provider(json!({"auth_mode": "api_key", "protocol": "openai", "api_key_env": "K_KEY", "base_url": url}));
        let local = |url: &str| provider(json!({"auth_mode": "local", "protocol": "openai", "base_url": url}));
        assert_eq!(remote("https://API.Example.com/v1/").providers["p1"].base_url.as_deref(), Some("https://api.example.com/v1"));
        assert_eq!(remote("https://example.com:8443").providers["p1"].base_url.as_deref(), Some("https://example.com:8443"));
        assert_eq!(local("http://[::1]:8080/v1").providers["p1"].base_url.as_deref(), Some("http://[::1]:8080/v1"));
        assert_eq!(local("http://127.0.0.1:1234/").providers["p1"].base_url.as_deref(), Some("http://127.0.0.1:1234"));
        assert_eq!(codes(&remote("http://example.com")), ["invalid_base_url"]);
        assert_eq!(codes(&remote("https://user:pw@example.com")), ["embedded_secret"]);
        assert_eq!(codes(&remote("https://example.com/v1?x=1")), ["invalid_base_url"]);
        assert_eq!(codes(&remote("https://example.com/#frag")), ["invalid_base_url"]);
        assert_eq!(codes(&remote("https://example.com:0")), ["invalid_base_url"]);
        assert_eq!(codes(&remote("https://example.com:70000")), ["invalid_base_url"]);
        assert_eq!(codes(&remote("https://example.com:abc")), ["invalid_base_url"]);
        assert_eq!(codes(&remote("https://0.0.0.0")), ["invalid_base_url"]);
        assert_eq!(codes(&remote("https://bad_host.com")), ["invalid_base_url"]);
        assert_eq!(codes(&remote("https://exa mple.com")), ["invalid_base_url"]);
        assert_eq!(codes(&remote("https:\\\\example.com")), ["invalid_base_url"]);
        assert_eq!(codes(&remote("example.com")), ["invalid_base_url"]);
        assert_eq!(codes(&remote("https://example.com/sk-abcdefghijklmnop")), ["embedded_secret"]);
        assert_eq!(codes(&local(concat!("http://", "192.168.1.5:8080"))), ["invalid_base_url"]);
        assert_eq!(codes(&local("ftp://localhost")), ["invalid_base_url"]);
        assert_eq!(codes(&provider(json!({"auth_mode": "local", "protocol": "openai"}))), ["missing_base_url"]);
        assert_eq!(codes(&remote(&format!("https://e.com/{}", "a".repeat(MAX_URL_CHARS)))), ["invalid_base_url"]);
        let not_string = provider(json!({"auth_mode": "subscription", "protocol": "cli", "base_url": 5}));
        assert_eq!(codes(&not_string), ["invalid_base_url"]);
    }

    #[test]
    fn models_rules() {
        let env = provider(json!({"auth_mode": "subscription", "protocol": "cli", "models": ["a-1", "org/model:v2@x"]}));
        assert_eq!(env.providers["p1"].models, ["a-1", "org/model:v2@x"]);
        let dup = provider(json!({"auth_mode": "subscription", "protocol": "cli", "models": ["Opus", "opus"]}));
        assert_eq!(codes(&dup), ["duplicate_model"]);
        assert_eq!(dup.errors[0].path, "providers.p1.models[1]");
        let bad = provider(json!({"auth_mode": "subscription", "protocol": "cli", "models": [1, "-x", "sk-abcdefghijklmnopq"]}));
        assert_eq!(codes(&bad), ["invalid_model", "invalid_model", "embedded_secret"]);
        let many: Vec<String> = (0..=MAX_MODELS).map(|i| format!("m{i}")).collect();
        assert_eq!(codes(&provider(json!({"auth_mode": "subscription", "protocol": "cli", "models": many}))), ["too_many_models"]);
        assert_eq!(codes(&provider(json!({"auth_mode": "subscription", "protocol": "cli", "models": "m"}))), ["invalid_models"]);
    }

    #[test]
    fn caps_rules() {
        let caps = |c: Value| provider(json!({"auth_mode": "subscription", "protocol": "cli", "caps": c}));
        let ok = caps(json!({"weekly_pct": 99.123456, "five_hour_pct": 100, "monthly_usd": 0}));
        assert_eq!(ok.providers["p1"].caps, ProviderCapsV1 { weekly_pct: Some(99.1235), five_hour_pct: Some(100.0), monthly_usd: Some(0.0) });
        assert_eq!(caps(Value::Null).providers["p1"].caps, ProviderCapsV1::default());
        assert_eq!(codes(&caps(json!({"weekly_pct": 0}))), ["invalid_cap_value"]);
        assert_eq!(codes(&caps(json!({"weekly_pct": 100.5}))), ["invalid_cap_value"]);
        assert_eq!(codes(&caps(json!({"weekly_pct": 0.00001}))), ["invalid_cap_value"]);
        assert_eq!(codes(&caps(json!({"five_hour_pct": true}))), ["invalid_cap_value"]);
        assert_eq!(codes(&caps(json!({"monthly_usd": -1}))), ["invalid_cap_value"]);
        assert_eq!(codes(&caps(json!({"monthly_usd": 1_000_001}))), ["invalid_cap_value"]);
        assert_eq!(codes(&caps(json!({"daily": 1}))), ["unknown_cap_field"]);
        assert_eq!(codes(&caps(json!([1]))), ["invalid_caps"]);
    }

    #[test]
    fn enums_labels_and_burn_inheritance() {
        let base = json!({"auth_mode": "subscription", "protocol": "cli"});
        assert_eq!(codes(&provider(json!({"auth_mode": "subscription", "protocol": "grpc"}))), ["invalid_protocol"]);
        assert_eq!(codes(&provider(json!({"auth_mode": "subscription", "protocol": "cli", "enabled": "yes"}))), ["invalid_enabled"]);
        assert_eq!(codes(&provider(json!({"auth_mode": "subscription", "protocol": "cli", "burn_mode": 1}))), ["invalid_burn_mode"]);
        assert_eq!(
            codes(&provider(json!({"auth_mode": "subscription", "protocol": "cli", "burn_model_policy": "max"}))),
            ["invalid_burn_model_policy"]
        );
        let label = provider(json!({"auth_mode": "subscription", "protocol": "cli", "display_name": "  Team A  "}));
        assert_eq!(label.providers["p1"].display_name.as_deref(), Some("Team A"));
        for bad in [json!("two\nlines"), json!(" "), json!("x".repeat(81)), json!(7)] {
            let env = provider(json!({"auth_mode": "subscription", "protocol": "cli", "display_name": bad}));
            assert_eq!(codes(&env), ["invalid_display_name"]);
        }
        let secret_label = provider(json!({"auth_mode": "subscription", "protocol": "cli", "display_name": "Bearer abc"}));
        assert_eq!(codes(&secret_label), ["embedded_secret"]);

        let legacy = json!({"burn_mode": {"p1": true, "p2": "yes"}, "providers": {"p1": base.clone(), "p2": base.clone()}});
        let env = validate_providers(&legacy, &no_env, None);
        assert!(env.providers["p1"].burn_mode, "legacy top-level burn_mode boolean is inherited");
        assert!(!env.providers["p2"].burn_mode, "only a literal boolean is inherited");
        let explicit = json!({"burn_mode": {"p1": true}, "providers": {"p1": {"auth_mode": "subscription", "protocol": "cli", "burn_mode": false}}});
        assert!(!validate_providers(&explicit, &no_env, None).providers["p1"].burn_mode, "entry burn_mode wins");
    }

    #[test]
    fn secret_detector_matches_reference_patterns() {
        for s in [
            "sk-abcdefghijkl", "x AIzaabcdefghijklmnop", "GOCSPX-abcdefghijklmnop", concat!("AKIA", "ABCDEFGHIJKLMNOP"),
            "ghp_abcdefghijklmnopqrst", "github_pat_abcdefghijklmnopqrst", "xoxb-1234567890", "sk_live_abcdefghijkl",
            "whsec_abcdefghijklmnop", "hf_abcdefghijklmnop", "eyJabcdefgh.eyJabcdefgh", "Bearer x", " basic  y",
            "-----BEGIN RSA PRIVATE KEY-----", "OPENAI_API_KEY=abc", "api_key = v", "password=x",
        ] {
            assert!(looks_like_raw_secret(s, false), "{s}");
        }
        for s in ["OpenRouter", "claude-opus-4-6", "https://api.example.com/v1", "MiniMax-M1", "Bearer", "AKIAABCDEFGHIJKLMNOPQ", "tasksk-abcdefghijkl1"] {
            assert!(!looks_like_raw_secret(s, false), "{s}");
        }
        assert!(looks_like_raw_secret("rk_abc", true));
        assert!(looks_like_raw_secret("A=B", true));
        assert!(!looks_like_raw_secret("OPENROUTER_API_KEY", true));
    }

    #[test]
    fn strict_config_rejects_duplicates_and_non_objects() {
        assert!(parse_strict_config(br#"{"providers": {}}"#).is_ok());
        let dup = parse_strict_config(br#"{"providers": {"a": {"auth_mode": "local", "auth_mode": "api_key"}}}"#);
        assert_eq!(dup.unwrap_err().code, ShellErrorCode::ConfigUnreadable);
        assert_eq!(parse_strict_config(b"[]").unwrap_err().code, ShellErrorCode::ConfigUnreadable);
        assert_eq!(parse_strict_config(b"{\"x\": NaN}").unwrap_err().code, ShellErrorCode::ConfigUnreadable);
        assert_eq!(parse_strict_config(b"{bad").unwrap_err().code, ShellErrorCode::ConfigUnreadable);
    }

    #[test]
    fn unregistered_alias_hold_wins_over_registered_auto() {
        let registry = validate_providers(&doc_example(), &no_env, Some(SOURCE_PRESENT));
        assert!(!registry.providers.contains_key("claude"));
        assert!(!registry.providers.contains_key("openai") && !registry.providers.contains_key("codex"));
        let orphan = pacing_view(registry.clone(), &BTreeMap::from([("openai".into(), PacingMode::Hold)]));
        assert_eq!(orphan.persisted_modes.get("openai"), Some(&PacingMode::Hold));
        let modes = modes_from_config(&json!({"provider_pacing_modes": {"claude": "hold", "anthropic": "auto"}}));
        let view = pacing_view(registry, &modes);
        let row = view.pacing.iter().find(|p| p.provider_id == "anthropic").unwrap();
        assert_eq!(row.mode, PacingMode::Hold);
    }

    #[test]
    fn configured_modes_and_persisted_modes() {
        let mut cfg = doc_example();
        cfg["providers"]["anthropic"]["enabled"] = json!(false);
        let registry = validate_providers(&cfg, &no_env, Some(SOURCE_PRESENT));
        let view = pacing_view(registry.clone(), &BTreeMap::new());
        let mode_of = |v: &ProvidersPacingView, id: &str| v.pacing.iter().find(|p| p.provider_id == id).cloned().unwrap();
        assert_eq!(mode_of(&view, "anthropic").mode, PacingMode::Hold);
        assert_eq!(mode_of(&view, "anthropic").meter_source.as_deref(), Some("claude"));
        assert_eq!(mode_of(&view, "openrouter").mode, PacingMode::Burn);
        assert_eq!(mode_of(&view, "minimax").mode, PacingMode::Normal);
        assert!(mode_of(&view, "local-lm").unmetered);
        assert!(view.overrides_persisted, "modes are written through the daemon, never window-local");
        assert_eq!(view.pacing.len(), 4);
        assert!(view.pacing.iter().all(|p| !p.session_override));

        // A persisted daemon mode wins over the config.json implication and is flagged as differing.
        let persisted = modes_from_config(&json!({"provider_pacing_modes": {"minimax": "catch_up", "gone": "burn"}}));
        let view = pacing_view(registry.clone(), &persisted);
        let mm = mode_of(&view, "minimax");
        assert_eq!((mm.mode, mm.configured_mode, mm.session_override), (PacingMode::CatchUp, PacingMode::Normal, true));
        assert!(view.pacing.iter().all(|p| p.provider_id != "gone"), "ids outside the registry get no row");

        // Persisting the configured mode again is not a difference.
        let same = modes_from_config(&json!({"provider_pacing_modes": {"minimax": "normal"}}));
        assert!(!mode_of(&pacing_view(registry, &same), "minimax").session_override);

        // A blocked registry has no pacing rows.
        let blocked = validate_providers(&json!({"providers": {"x": 1}}), &no_env, None);
        assert!(pacing_view(blocked, &persisted).pacing.is_empty());
    }

    #[test]
    fn modes_parse_skips_invalid_ids_and_values() {
        let v = json!({"anthropic": "hold", "codex": "turbo", "../x": "burn", "gemini": 3, "Bad": "hold"});
        let modes = modes_from_value(&v);
        assert_eq!(modes.into_iter().collect::<Vec<_>>(), [("anthropic".to_string(), PacingMode::Hold)]);
        assert!(modes_from_value(&json!([1])).is_empty());
        assert!(modes_from_config(&json!({})).is_empty());
    }

    #[test]
    fn pacing_modes_serialize_snake_case() {
        let modes = [PacingMode::Auto, PacingMode::Normal, PacingMode::CatchUp, PacingMode::Slow, PacingMode::Burn, PacingMode::Hold, PacingMode::NeverHold, PacingMode::NeverHoldSlow];
        assert_eq!(serde_json::to_value(modes).unwrap(), json!(["auto", "normal", "catch_up", "slow", "burn", "hold", "never_hold", "never_hold_slow"]));
        assert_eq!(serde_json::from_value::<[PacingMode; 8]>(json!(["auto", "normal", "catch_up", "slow", "burn", "hold", "never_hold", "never_hold_slow"])).unwrap(), modes);
        assert!(serde_json::from_value::<PacingMode>(json!("turbo")).is_err());
    }

    #[test]
    fn serialized_view_never_carries_key_values() {
        let secret_value = concat!("sk-proj-", "THIS_IS_NOT_A_REAL_KEY_123456");
        let env_set = |k: &str| k == "OPENROUTER_API_KEY";
        let view = pacing_view(validate_providers(&doc_example(), &env_set, Some(SOURCE_PRESENT)), &BTreeMap::new());
        let text = serde_json::to_string(&view).unwrap();
        assert!(!text.contains(secret_value));
        assert!(!text.contains("\"api_key\":"), "no raw key field, only api_key_env + api_key_present");
        assert!(text.contains("\"api_key_present\":true"));
    }
}
