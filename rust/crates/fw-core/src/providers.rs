//! Version 1 provider registry. The environment callback reports presence only.
pub use crate::provider_capabilities::{
    ProviderCapabilities, QuotaLimitError, classify_usage_limit, known_reset_at,
};
use crate::{
    json::{Limits, parse_strict},
    pacing::{BurnModelPolicy, round_decimal},
    redact::secret,
    storage::VerifiedDir,
};
use regex::Regex;
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashSet},
    io,
    net::IpAddr,
    path::Path,
    sync::LazyLock,
};

#[derive(Debug, Serialize)]
pub struct RegistryV1 {
    pub schema_version: u8,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<&'static str>,
    pub providers: BTreeMap<String, Provider>,
    pub errors: Vec<ValidationError>,
}
impl RegistryV1 {
    fn empty() -> Self {
        Self {
            schema_version: 1,
            ok: true,
            source: None,
            providers: BTreeMap::new(),
            errors: Vec::new(),
        }
    }
    fn error(&mut self, code: &'static str, path: &str, message: impl Into<String>) {
        self.ok = false;
        self.errors.push(ValidationError {
            code,
            path: path.into(),
            message: message.into(),
        })
    }
}
#[derive(Debug, Serialize)]
pub struct ValidationError {
    pub code: &'static str,
    pub path: String,
    pub message: String,
}
#[derive(Debug, Serialize)]
pub struct Provider {
    pub id: String,
    pub schema_version: u8,
    pub enabled: bool,
    pub display_name: Option<String>,
    pub auth_mode: String,
    pub protocol: String,
    pub base_url: Option<String>,
    pub api_key_env: Option<String>,
    pub api_key_present: bool,
    pub unmetered: bool,
    pub models: Vec<String>,
    pub burn_mode: bool,
    pub burn_model_policy: BurnModelPolicy,
    pub caps: Caps,
}
impl Provider {
    /// Capabilities declared by this provider's validated auth mode and protocol.
    pub fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities::declared(&self.auth_mode, &self.protocol)
    }
}
#[derive(Debug, Default, Serialize)]
pub struct Caps {
    pub weekly_pct: Option<f64>,
    pub five_hour_pct: Option<f64>,
    pub monthly_usd: Option<f64>,
}

pub(crate) static PROVIDER_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A[a-z0-9][a-z0-9_-]{0,63}\z").unwrap());
static ENV: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\A[A-Z][A-Z0-9_]{1,127}\z").unwrap());
static MODEL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A[A-Za-z0-9][A-Za-z0-9._:/@-]{0,127}\z").unwrap());
fn safe_field(k: &str) -> &str {
    if k.chars().count() > 40 || k.chars().any(|c| c.is_ascii_control()) || secret(k, true) {
        "<redacted>"
    } else {
        k
    }
}
fn schema(v: Option<&Value>, path: &str, out: &mut RegistryV1) {
    if v.is_some_and(|v| v.as_u64() != Some(1)) {
        out.error(
            "unsupported_schema_version",
            path,
            format!("{} must be integer 1", path.rsplit('.').next().unwrap()),
        )
    }
}
type Issue = (&'static str, &'static str);
fn url(raw: &Value, auth: &str) -> Result<Option<String>, Issue> {
    let invalid = |m| ("invalid_base_url", m);
    if raw.is_null() {
        return if auth == "local" {
            Err((
                "missing_base_url",
                "local providers require a loopback base_url",
            ))
        } else {
            Ok(None)
        };
    }
    let s = raw
        .as_str()
        .ok_or(invalid("base_url must be a string or null"))?;
    if secret(s, false) {
        return Err((
            "embedded_secret",
            "raw secret or credential material is forbidden in base_url",
        ));
    }
    if s.is_empty()
        || s.chars().count() > 512
        || s.contains('\\')
        || s.chars().any(|c| c.is_ascii_control() || c.is_whitespace())
    {
        return Err(invalid(
            "base_url must be a non-empty URL without whitespace, backslashes, or control chars",
        ));
    }
    if s.contains(['?', '#']) {
        return Err(invalid(
            "base_url must not include a query string or fragment",
        ));
    }
    let missing = invalid("base_url must include a valid host");
    let (scheme, rest) = s.split_once("://").ok_or(missing)?;
    let scheme = scheme.to_ascii_lowercase();
    let (authority, path) = rest.find('/').map_or((rest, ""), |i| rest.split_at(i));
    if authority.contains('@') {
        return Err(("embedded_secret", "credentials are forbidden in base_url"));
    }
    let bad_host = invalid("base_url contains an invalid host");
    let (host, port, bracketed) = if let Some(br) = authority.strip_prefix('[') {
        let (host, after) = br.split_once(']').ok_or(bad_host)?;
        if host.parse::<std::net::Ipv6Addr>().is_err() {
            return Err(bad_host);
        }
        (
            host,
            if after.is_empty() {
                None
            } else {
                Some(after.strip_prefix(':').ok_or(bad_host)?)
            },
            true,
        )
    } else {
        let (h, p) = authority
            .split_once(':')
            .map_or((authority, None), |(h, p)| (h, Some(p)));
        (h, p, false)
    };
    let host = host.to_ascii_lowercase();
    if host.is_empty() {
        return Err(missing);
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        if ip.is_unspecified() {
            return Err(invalid("base_url must not use an unspecified bind address"));
        }
    } else if host.len() > 253
        || !host.split('.').all(|s| {
            !s.is_empty()
                && s.len() <= 63
                && !s.starts_with('-')
                && !s.ends_with('-')
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    {
        return Err(bad_host);
    }
    let port = match port.filter(|p| !p.is_empty()) {
        None => String::new(),
        Some(p) if p.bytes().all(|c| c.is_ascii_digit()) => {
            let p = p
                .parse::<u16>()
                .map_err(|_| invalid("base_url contains an invalid port"))?;
            if p == 0 {
                return Err(invalid("base_url port must be between 1 and 65535"));
            }
            format!(":{p}")
        }
        _ => return Err(invalid("base_url contains an invalid port")),
    };
    if auth == "local" {
        if !matches!(scheme.as_str(), "http" | "https")
            || !matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1")
        {
            return Err(invalid(
                "local base_url must use http:// or https:// on 127.0.0.1, localhost, or [::1]",
            ));
        }
    } else if scheme != "https" {
        return Err(invalid("remote provider base_url must use https://"));
    }
    let host = if bracketed { format!("[{host}]") } else { host };
    Ok(Some(format!(
        "{scheme}://{host}{port}{}",
        path.trim_end_matches('/')
    )))
}
fn env_name(raw: &Value, auth: &str) -> Result<Option<String>, Issue> {
    if raw.is_null() {
        return if auth == "api_key" {
            Err((
                "missing_api_key_env",
                "auth_mode 'api_key' requires api_key_env referencing an environment variable name",
            ))
        } else {
            Ok(None)
        };
    }
    let s = raw.as_str().ok_or((
        "invalid_api_key_env",
        "api_key_env must be an environment variable name string",
    ))?;
    if secret(s, true) {
        return Err((
            "embedded_secret",
            "raw API key or secret value is forbidden in config.json; reference an environment variable name instead",
        ));
    }
    if auth == "subscription" {
        return Err((
            "unexpected_api_key_env",
            "api_key_env is not allowed when auth_mode is 'subscription'",
        ));
    }
    if !ENV.is_match(s) {
        return Err((
            "invalid_api_key_env",
            "api_key_env must be an uppercase environment variable name like PROVIDER_API_KEY",
        ));
    }
    Ok(Some(s.into()))
}
fn display(raw: &Value) -> Result<Option<String>, Issue> {
    if raw.is_null() {
        return Ok(None);
    }
    let s = raw.as_str().ok_or((
        "invalid_display_name",
        "display_name must be a string or null",
    ))?;
    if secret(s, false) {
        return Err((
            "embedded_secret",
            "raw secret value is forbidden in display_name",
        ));
    }
    if s.chars().any(|c| c.is_ascii_control())
        || s.trim().is_empty()
        || s.trim().chars().count() > 80
    {
        return Err((
            "invalid_display_name",
            "display_name must be a single-line string up to 80 characters",
        ));
    }
    Ok(Some(s.trim().into()))
}
fn optional(
    result: Result<Option<String>, Issue>,
    path: String,
    out: &mut RegistryV1,
) -> Option<String> {
    result.unwrap_or_else(|(code, msg)| {
        out.error(code, &path, msg);
        None
    })
}
fn models(raw: &Value, path: &str, out: &mut RegistryV1) -> Vec<String> {
    let mut models = Vec::new();
    if raw.is_null() {
        return models;
    }
    let Some(list) = raw.as_array() else {
        out.error(
            "invalid_models",
            path,
            "models must be a list of model identifier strings",
        );
        return models;
    };
    if list.len() > 64 {
        out.error(
            "too_many_models",
            path,
            "models may contain at most 64 entries",
        );
        return models;
    }
    let mut seen = HashSet::new();
    for (i, v) in list.iter().enumerate() {
        let p = format!("{path}[{i}]");
        match v.as_str() {
            None => out.error("invalid_model", &p, "model entry must be a string"),
            Some(s) if secret(s, false) => out.error(
                "embedded_secret",
                &p,
                "raw secret value is forbidden in models",
            ),
            Some(s) if !MODEL.is_match(s) => out.error(
                "invalid_model",
                &p,
                "model identifier contains invalid characters or length",
            ),
            Some(s) if !seen.insert(s.to_ascii_lowercase()) => out.error(
                "duplicate_model",
                &p,
                "duplicate model identifier in models tier list",
            ),
            Some(s) => models.push(s.to_owned()),
        }
    }
    models
}
fn caps(raw: &Value, path: &str, out: &mut RegistryV1) -> Caps {
    let mut caps = Caps::default();
    if raw.is_null() {
        return caps;
    }
    let Some(fields) = raw.as_object() else {
        out.error("invalid_caps", path, "caps must be a JSON object or null");
        return caps;
    };
    let mut keys: Vec<_> = fields.keys().collect();
    keys.sort_unstable();
    for k in keys {
        if !matches!(k.as_str(), "weekly_pct" | "five_hour_pct" | "monthly_usd") {
            let k = safe_field(k);
            out.error(
                "unknown_cap_field",
                &format!("{path}.{k}"),
                format!("unsupported cap key '{k}'"),
            )
        }
    }
    for (k, dest) in [
        ("weekly_pct", &mut caps.weekly_pct),
        ("five_hour_pct", &mut caps.five_hour_pct),
        ("monthly_usd", &mut caps.monthly_usd),
    ] {
        if raw[k].is_null() {
            continue;
        }
        let val = raw[k].as_f64();
        if let Some(v) = val
            && if k == "monthly_usd" {
                (0.0..=1_000_000.).contains(&v)
            } else {
                v > 0. && v <= 100.
            }
        {
            let rounded = round_decimal(v, 4);
            if k != "monthly_usd" && rounded == 0. {
                out.error(
                    "invalid_cap_value",
                    &format!("{path}.{k}"),
                    format!("{k} must be a finite number in (0, 100] that rounds above 0"),
                )
            } else {
                *dest = Some(if rounded == 0.0 { 0.0 } else { rounded })
            }
        } else {
            let msg = if k == "monthly_usd" {
                "monthly_usd must be a finite number between 0 and 1000000".into()
            } else {
                format!("{k} must be a finite number in (0, 100]")
            };
            out.error("invalid_cap_value", &format!("{path}.{k}"), msg)
        }
    }
    caps
}
fn entry(
    id: &str,
    raw: &Value,
    config: &Value,
    env: &impl Fn(&str) -> bool,
    out: &mut RegistryV1,
) -> Option<Provider> {
    let base = format!("providers.{id}");
    let path = |k: &str| format!("{base}.{k}");
    let Some(fields) = raw.as_object() else {
        out.error(
            "invalid_provider_entry",
            &base,
            "provider entry must be a JSON object",
        );
        return None;
    };
    let mut keys: Vec<_> = fields.keys().collect();
    keys.sort_unstable();
    for k in keys {
        if matches!(
            k.as_str(),
            "schema_version"
                | "enabled"
                | "display_name"
                | "auth_mode"
                | "protocol"
                | "base_url"
                | "api_key_env"
                | "models"
                | "burn_mode"
                | "burn_model_policy"
                | "caps"
        ) {
            continue;
        }
        let folded = k.to_ascii_lowercase().replace(['-', '_'], "");
        if matches!(
            folded.as_str(),
            "apikey"
                | "key"
                | "secret"
                | "secretkey"
                | "token"
                | "accesstoken"
                | "authtoken"
                | "bearertoken"
                | "password"
                | "passwd"
                | "privatekey"
                | "credentials"
                | "authorization"
                | "headers"
        ) {
            out.error("forbidden_secret_field",&path(safe_field(k)),"storing raw credentials or auth headers in config.json is forbidden; use api_key_env")
        } else {
            let k = safe_field(k);
            out.error(
                "unknown_field",
                &path(k),
                format!("unsupported provider field '{k}'"),
            )
        }
    }
    schema(raw.get("schema_version"), &path("schema_version"), out);
    let mut boolean = |k: &str, default: bool| {
        fields.get(k).map_or(default, |v| {
            v.as_bool().unwrap_or_else(|| {
                out.error(
                    if k == "enabled" {
                        "invalid_enabled"
                    } else {
                        "invalid_burn_mode"
                    },
                    &path(k),
                    format!("{k} must be a boolean"),
                );
                default
            })
        })
    };
    let enabled = boolean("enabled", true);
    let burn_mode = boolean(
        "burn_mode",
        config["burn_mode"]
            .get(id)
            .and_then(Value::as_bool)
            .unwrap_or(false),
    );
    let display_name = optional(display(&raw["display_name"]), path("display_name"), out);
    let auth = raw["auth_mode"].as_str().unwrap_or("");
    if !matches!(auth, "subscription" | "api_key" | "local") {
        out.error(
            "invalid_auth_mode",
            &path("auth_mode"),
            "auth_mode must be one of: subscription, api_key, local",
        )
    }
    let protocol = raw["protocol"].as_str().unwrap_or("");
    if !matches!(
        protocol,
        "anthropic" | "openai" | "gemini" | "cli" | "custom"
    ) {
        out.error(
            "invalid_protocol",
            &path("protocol"),
            "protocol must be one of: anthropic, openai, gemini, cli, custom",
        )
    }
    let base_url = optional(url(&raw["base_url"], auth), path("base_url"), out);
    let api_key_env = optional(
        env_name(&raw["api_key_env"], auth),
        path("api_key_env"),
        out,
    );
    let models = models(&raw["models"], &path("models"), out);
    let burn_model_policy = raw
        .get("burn_model_policy")
        .map_or(BurnModelPolicy::default(), |v| {
            serde_json::from_value(v.clone()).unwrap_or_else(|_| {
                out.error(
                    "invalid_burn_model_policy",
                    &path("burn_model_policy"),
                    "burn_model_policy must be one of: task_aligned, higher_effort, highest",
                );
                BurnModelPolicy::default()
            })
        });
    let caps = caps(&raw["caps"], &path("caps"), out);
    Some(Provider {
        id: id.into(),
        schema_version: 1,
        enabled,
        display_name,
        auth_mode: auth.into(),
        protocol: protocol.into(),
        base_url,
        api_key_present: api_key_env.as_deref().is_some_and(env),
        api_key_env,
        unmetered: auth == "local",
        models,
        burn_mode,
        burn_model_policy,
        caps,
    })
}

/// Normalize the entire map or return redacted diagnostics and an empty map.
pub fn validate(config: &Value, env_present: impl Fn(&str) -> bool) -> RegistryV1 {
    let mut out = RegistryV1::empty();
    if !config.is_object() {
        out.error("invalid_config", "$", "config must be a JSON object");
        return out;
    }
    schema(
        config.get("providers_schema_version"),
        "providers_schema_version",
        &mut out,
    );
    if config["providers"].is_null() {
        return out;
    }
    let Some(providers) = config["providers"].as_object() else {
        out.error(
            "invalid_providers_block",
            "providers",
            "providers must be a JSON object or null",
        );
        return out;
    };
    if providers.len() > 64 {
        out.error(
            "too_many_providers",
            "providers",
            "providers may contain at most 64 entries",
        );
        return out;
    }
    let mut ids: Vec<_> = providers.keys().collect();
    ids.sort_unstable();
    for id in ids {
        if secret(id, true) {
            out.error(
                "embedded_secret",
                "providers.<redacted>",
                "raw secret or credential material is forbidden as a provider ID",
            )
        } else if id == "schema_version" {
            out.error("invalid_provider_id","providers.schema_version","use top-level providers_schema_version or per-provider schema_version, not as a provider ID")
        } else if !PROVIDER_ID.is_match(id) {
            out.error(
                "invalid_provider_id",
                "providers.?",
                "provider ID must match ^[a-z0-9][a-z0-9_-]{0,63}$",
            )
        } else if let Some(row) = entry(id, &providers[id], config, &env_present, &mut out) {
            out.providers.insert(id.clone(), row);
        }
    }
    if !out.ok {
        out.providers.clear()
    }
    out
}
/// Explicit API billing is never an alias for subscription Codex.
pub const CODEX_API: &str = "codex_api";
pub const CODEX_API_T3: &str = "codex_2";
pub const CODEX_API_URL: &str = "https://api.openai.com/v1";

pub fn codex_api_id(id: &str) -> Option<&str> {
    match id {
        CODEX_API | "codex api key" => Some(CODEX_API),
        _ if id.starts_with("codex_api_") && id != "codex_api_" && PROVIDER_ID.is_match(id) => {
            Some(id)
        }
        _ => None,
    }
}

/// Supply an opt-in catalog entry even on installations predating API profiles.
/// Preserve explicit config.json references and keep the validation-only API unchanged.
pub fn codex_api_default() -> Provider {
    Provider {
        id: CODEX_API.into(),
        schema_version: 1,
        enabled: false,
        display_name: Some("Codex API Key".into()),
        auth_mode: "api_key".into(),
        protocol: "cli".into(),
        base_url: Some(CODEX_API_URL.into()),
        api_key_env: Some("CODEX_API_KEY".into()),
        api_key_present: false,
        unmetered: false,
        models: Vec::new(),
        burn_mode: false,
        burn_model_policy: BurnModelPolicy::default(),
        caps: Caps::default(),
    }
}

#[test]
fn codex_api_is_opt_in_and_distinct_from_subscription() {
    let api = codex_api_default();
    assert_eq!(api.display_name.as_deref(), Some("Codex API Key"));
    assert_eq!(api.auth_mode, "api_key");
    assert!(!api.enabled && !api.api_key_present);
    assert_eq!(codex_api_id("codex_2"), None);
    assert_eq!(codex_api_id("codex"), None);
    assert_eq!(codex_api_id("codex_api_team"), Some("codex_api_team"));
}

pub enum Source<'a> {
    File(&'a Path),
    SkillDir(&'a Path),
}
impl<'a> From<&'a Path> for Source<'a> {
    fn from(p: &'a Path) -> Self {
        Self::File(p)
    }
}
pub fn inspect<'a>(
    source: impl Into<Source<'a>>,
    env_present: impl Fn(&str) -> bool,
) -> RegistryV1 {
    let (path, optional) = match source.into() {
        Source::File(p) => (p.to_owned(), false),
        Source::SkillDir(p) => (p.join("config.json"), true),
    };
    let mut out = RegistryV1::empty();
    let limits = Limits::default();
    let read = (|| {
        let path = crate::storage::absolute_path(&path)?;
        let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let dir = VerifiedDir::strict(parent).map_err(|e| {
            if optional && e.kind() == io::ErrorKind::NotFound {
                io::Error::other("missing registry directory")
            } else {
                e
            }
        })?;
        dir.bounded_read(
            path.file_name()
                .and_then(|s| s.to_str())
                .ok_or(io::ErrorKind::InvalidInput)?,
            limits.max_bytes,
        )
    })();
    out.source = Some("error");
    match read {
        Ok(bytes) => match parse_strict(&bytes, limits) {
            Ok(v) if v.is_object() => {
                out = validate(&v, env_present);
                out.source = Some("present")
            }
            _ => out.error("config_unreadable:malformed", "$", "config is malformed"),
        },
        Err(e) => match e.kind() {
            io::ErrorKind::NotFound => {
                out.source = Some("missing");
                if !optional {
                    out.error("config_missing", "$", "config file does not exist")
                }
            }
            io::ErrorKind::Interrupted => out.error(
                "config_unreadable:changed_during_read",
                "$",
                "config is changed_during_read",
            ),
            io::ErrorKind::InvalidData => {
                out.error("config_unreadable:too_large", "$", "config is too_large")
            }
            io::ErrorKind::InvalidInput | io::ErrorKind::NotADirectory => out.error(
                "config_unreadable:unsafe_path",
                "$",
                "config is unsafe_path",
            ),
            _ => out.error("config_unreadable:unreadable", "$", "config is unreadable"),
        },
    }
    out
}
