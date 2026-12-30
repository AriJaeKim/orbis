//! Enterprise managed-policy parsing and validation.
//!
//! Portions derived from pingdotgg/t3code (MIT License, Copyright (c) 2026 T3 Tools Inc.)
//!
//! An administrator deploys one machine-wide JSON policy file to a location an unprivileged user
//! cannot write. This module parses it strictly: every object rejects unknown keys, because a key
//! this build does not know may be a restriction it cannot enforce, and starting anyway would make
//! the machine look managed without being managed (fail closed).
#![forbid(unsafe_code)]

use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

/// The only policy schema version this build understands.
pub const MANAGED_POLICY_SCHEMA_VERSION: u32 = 1;
/// Largest policy file read; anything bigger is refused rather than truncated.
pub const MANAGED_POLICY_MAX_BYTES: u64 = 1 << 20;
/// Longest accepted provider identifier.
pub const PROVIDER_ID_MAX_CHARS: usize = 64;

/// Policy location on macOS (root-owned `/Library`).
pub const MACOS_POLICY_PATH: &str = "/Library/Application Support/Orbis/policy.json";
/// Policy location on Windows. Not ProgramData, where a user can create the folder first and own
/// it; and not `%ProgramFiles%` expanded from the environment, which a user can point somewhere
/// they write. The literal system path is used.
pub const WINDOWS_POLICY_PATH: &str = "C:\\Program Files\\Orbis\\policy.json";
/// Policy location on Linux and every other Unix (root-owned `/etc`).
pub const UNIX_POLICY_PATH: &str = "/etc/orbis/policy.json";

const UTF8_BOM: &str = "\u{feff}";
const HTTPS_PREFIX: &str = "https://";

/// A platform family with its own secure system policy location.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PolicyPlatform {
    MacOs,
    Windows,
    Unix,
}

impl PolicyPlatform {
    /// The platform this binary was compiled for.
    pub const fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::Unix
        }
    }
}

/// The fixed system path an administrator deploys the policy to on `platform`.
///
/// There is deliberately no user-writable or environment-derived fallback.
pub fn managed_policy_path(platform: PolicyPlatform) -> PathBuf {
    PathBuf::from(match platform {
        PolicyPlatform::MacOs => MACOS_POLICY_PATH,
        PolicyPlatform::Windows => WINDOWS_POLICY_PATH,
        PolicyPlatform::Unix => UNIX_POLICY_PATH,
    })
}

/// Why a policy cannot be used. Callers must refuse to start (fail closed) on any of these.
#[derive(Debug)]
pub enum ManagedPolicyError {
    /// The file exists but cannot be read.
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    /// The file is larger than [`MANAGED_POLICY_MAX_BYTES`].
    TooLarge { path: PathBuf },
    /// Invalid JSON, an unknown key, a wrong type or an invalid enum value.
    Parse(String),
    /// Well-formed but semantically unacceptable.
    Invalid(String),
}

impl fmt::Display for ManagedPolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => {
                write!(
                    f,
                    "managed policy at {} cannot be read: {source}",
                    path.display()
                )
            }
            Self::TooLarge { path } => write!(
                f,
                "managed policy at {} exceeds {MANAGED_POLICY_MAX_BYTES} bytes",
                path.display()
            ),
            Self::Parse(detail) => {
                write!(
                    f,
                    "managed policy is not valid JSON or does not match the schema: {detail}"
                )
            }
            Self::Invalid(detail) => write!(f, "managed policy is invalid: {detail}"),
        }
    }
}

impl std::error::Error for ManagedPolicyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

fn invalid(detail: impl Into<String>) -> ManagedPolicyError {
    ManagedPolicyError::Invalid(detail.into())
}

/// How much an agent may do without asking; ordered narrowest to broadest.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub enum RuntimeMode {
    #[serde(rename = "approval-required")]
    ApprovalRequired,
    #[serde(rename = "auto-accept-edits")]
    AutoAcceptEdits,
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "full-access")]
    FullAccess,
}

impl RuntimeMode {
    /// Every mode, narrowest first.
    pub const ALL: [RuntimeMode; 4] = [
        Self::ApprovalRequired,
        Self::AutoAcceptEdits,
        Self::Auto,
        Self::FullAccess,
    ];

    /// Whether `self` grants more than `ceiling`; no ceiling allows every mode.
    pub fn is_above(self, ceiling: Option<RuntimeMode>) -> bool {
        ceiling.is_some_and(|c| self > c)
    }

    /// Human label shown in denial messages.
    pub const fn label(self) -> &'static str {
        match self {
            Self::ApprovalRequired => "Supervised",
            Self::AutoAcceptEdits => "Auto-accept edits",
            Self::Auto => "Auto",
            Self::FullAccess => "Full access",
        }
    }
}

/// How the product updates itself. `Auto` checks and installs only when a user asks; `Off` never
/// checks, for machines that receive the product through MDM.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum UpdatesMode {
    Auto,
    Off,
}

/// One managed setting keyed by its dot path. `locked: false` replaces the default; `locked: true`
/// also stops users from changing it.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ManagedSetting {
    pub value: Value,
    pub locked: bool,
}

/// Update policy.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct UpdatesPolicy {
    pub mode: UpdatesMode,
    /// An https feed to update from instead of the default one.
    #[serde(default)]
    pub feed_url: Option<String>,
    /// `false` makes the nightly channel unavailable.
    #[serde(default)]
    pub allow_nightly: Option<bool>,
}

/// Restrictions users cannot opt out of.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ManagedLimits {
    /// The broadest runtime mode any thread may use.
    #[serde(default)]
    pub max_runtime_mode: Option<RuntimeMode>,
    /// Only these providers run; absent means every provider not denied.
    #[serde(default)]
    pub allowed_providers: Option<Vec<String>>,
    /// These providers never run; denial wins over allowance.
    #[serde(default)]
    pub denied_providers: Option<Vec<String>>,
    #[serde(default)]
    pub updates: Option<UpdatesPolicy>,
}

/// The machine-wide policy document.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ManagedPolicy {
    pub schema_version: u32,
    /// Shown to users as "Managed by <organization>".
    pub organization: String,
    #[serde(default)]
    pub support_url: Option<String>,
    #[serde(default)]
    pub settings: BTreeMap<String, ManagedSetting>,
    #[serde(default)]
    pub limits: ManagedLimits,
}

fn is_provider_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= PROVIDER_ID_MAX_CHARS
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn is_https_url(url: &str) -> bool {
    let Some((scheme, rest)) = url.trim().split_at_checked(HTTPS_PREFIX.len()) else {
        return false;
    };
    scheme.eq_ignore_ascii_case(HTTPS_PREFIX)
        && rest
            .chars()
            .next()
            .is_some_and(|c| !c.is_whitespace() && c != '/')
}

fn validate_provider_list(name: &str, list: &[String]) -> Result<(), ManagedPolicyError> {
    for id in list {
        if !is_provider_id(id) {
            return Err(invalid(format!(
                "{name} contains invalid provider id {id:?}"
            )));
        }
    }
    Ok(())
}

impl ManagedPolicy {
    /// Parse and validate policy JSON text. Unknown keys at any level are refused.
    pub fn parse(text: &str) -> Result<Self, ManagedPolicyError> {
        let text = text.strip_prefix(UTF8_BOM).unwrap_or(text);
        let policy: Self =
            serde_json::from_str(text).map_err(|e| ManagedPolicyError::Parse(e.to_string()))?;
        policy.validate()?;
        Ok(policy)
    }

    /// Semantic checks the schema cannot express.
    pub fn validate(&self) -> Result<(), ManagedPolicyError> {
        if self.schema_version != MANAGED_POLICY_SCHEMA_VERSION {
            return Err(invalid(format!(
                "schema_version {} is not supported (expected {MANAGED_POLICY_SCHEMA_VERSION})",
                self.schema_version
            )));
        }
        if self.organization.trim().is_empty() {
            return Err(invalid("organization must not be blank"));
        }
        if self
            .support_url
            .as_deref()
            .is_some_and(|u| u.trim().is_empty())
        {
            return Err(invalid("support_url must not be blank"));
        }
        if let Some(key) = self
            .settings
            .keys()
            .find(|k| k.is_empty() || k.split('.').any(|segment| segment.trim().is_empty()))
        {
            return Err(invalid(format!("settings key {key:?} is not a dot path")));
        }
        let limits = &self.limits;
        if let Some(allowed) = &limits.allowed_providers {
            if allowed.is_empty() {
                return Err(invalid("allowed_providers must not be empty"));
            }
            validate_provider_list("allowed_providers", allowed)?;
        }
        if let Some(denied) = &limits.denied_providers {
            validate_provider_list("denied_providers", denied)?;
        }
        if let (Some(allowed), Some(denied)) = (&limits.allowed_providers, &limits.denied_providers)
            && let Some(both) = allowed.iter().find(|id| denied.contains(id))
        {
            return Err(invalid(format!(
                "provider {both:?} is both allowed and denied"
            )));
        }
        if let Some(updates) = &limits.updates
            && updates
                .feed_url
                .as_deref()
                .is_some_and(|u| !is_https_url(u))
        {
            return Err(invalid("updates.feed_url must be an https URL"));
        }
        Ok(())
    }

    /// Dot paths users cannot change.
    pub fn locked_settings(&self) -> Vec<&str> {
        self.settings
            .iter()
            .filter(|(_, s)| s.locked)
            .map(|(k, _)| k.as_str())
            .collect()
    }

    /// Whether `path` is locked itself, sits inside a locked setting, or contains one.
    pub fn is_setting_locked(&self, path: &str) -> bool {
        self.settings.iter().any(|(key, s)| {
            s.locked
                && (key == path
                    || path
                        .strip_prefix(key.as_str())
                        .is_some_and(|r| r.starts_with('.'))
                    || key.strip_prefix(path).is_some_and(|r| r.starts_with('.')))
        })
    }

    /// Whether the policy lets `provider` run. Denial wins; an allow-list excludes the rest.
    pub fn is_provider_allowed(&self, provider: &str) -> bool {
        if self
            .limits
            .denied_providers
            .as_ref()
            .is_some_and(|d| d.iter().any(|p| p == provider))
        {
            return false;
        }
        self.limits
            .allowed_providers
            .as_ref()
            .is_none_or(|a| a.iter().any(|p| p == provider))
    }

    /// Why `mode` is unavailable, or `None` when allowed.
    pub fn runtime_mode_denial(&self, mode: RuntimeMode) -> Option<String> {
        let ceiling = self.limits.max_runtime_mode?;
        mode.is_above(Some(ceiling)).then(|| {
            format!(
                "{} limits threads to {}.",
                self.organization,
                ceiling.label()
            )
        })
    }

    /// `mode` when allowed, else the broadest of `modes` (narrowest first) that is; `None` when
    /// none is allowed.
    pub fn clamp_runtime_mode(
        &self,
        mode: RuntimeMode,
        modes: &[RuntimeMode],
    ) -> Option<RuntimeMode> {
        let ceiling = self.limits.max_runtime_mode;
        if !mode.is_above(ceiling) {
            return Some(mode);
        }
        modes.iter().rev().copied().find(|m| !m.is_above(ceiling))
    }

    /// Why updates are unavailable, or `None` when allowed.
    pub fn updates_denial(&self) -> Option<String> {
        let off = self
            .limits
            .updates
            .as_ref()
            .is_some_and(|u| u.mode == UpdatesMode::Off);
        off.then(|| format!("{} manages updates.", self.organization))
    }

    /// Whether the nightly channel may be installed.
    pub fn allows_nightly(&self) -> bool {
        self.limits.updates.as_ref().and_then(|u| u.allow_nightly) != Some(false)
    }
}

/// Read the policy at `path`; a missing file means no policy (`Ok(None)`), anything else wrong
/// is an error the caller must treat as fatal.
pub fn read_managed_policy_file(path: &Path) -> Result<Option<ManagedPolicy>, ManagedPolicyError> {
    let io_err = |source| ManagedPolicyError::Io {
        path: path.to_path_buf(),
        source,
    };
    let meta = match std::fs::metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io_err(e)),
    };
    if meta.len() > MANAGED_POLICY_MAX_BYTES {
        return Err(ManagedPolicyError::TooLarge {
            path: path.to_path_buf(),
        });
    }
    let text = std::fs::read_to_string(path).map_err(io_err)?;
    ManagedPolicy::parse(&text).map(Some)
}

/// Read the policy from this platform's system location.
pub fn read_system_managed_policy() -> Result<Option<ManagedPolicy>, ManagedPolicyError> {
    read_managed_policy_file(&managed_policy_path(PolicyPlatform::current()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINIMAL: &str = r#"{"schema_version":1,"organization":"Example Corp"}"#;

    fn parse_err(text: &str) -> String {
        ManagedPolicy::parse(text).unwrap_err().to_string()
    }

    const FULL: &str = r#"{
        "schema_version": 1,
        "organization": "Example Corp",
        "support_url": "https://help.example.com",
        "settings": {
            "storage.logs_after_days": {"value": 7, "locked": true},
            "ui.theme": {"value": "dark", "locked": false}
        },
        "limits": {
            "max_runtime_mode": "auto-accept-edits",
            "allowed_providers": ["claude", "codex"],
            "denied_providers": ["gemini"],
            "updates": {"mode": "off", "feed_url": "https://updates.example.com/feed", "allow_nightly": false}
        }
    }"#;

    #[test]
    fn parses_minimal_policy() {
        let p = ManagedPolicy::parse(MINIMAL).unwrap();
        assert_eq!(p.organization, "Example Corp");
        assert!(p.settings.is_empty());
        assert_eq!(p.limits, ManagedLimits::default());
        assert!(p.is_provider_allowed("anything"));
        assert!(p.updates_denial().is_none());
        assert!(p.allows_nightly());
    }

    #[test]
    fn parses_full_policy() {
        let p = ManagedPolicy::parse(FULL).unwrap();
        assert_eq!(
            p.limits.max_runtime_mode,
            Some(RuntimeMode::AutoAcceptEdits)
        );
        assert_eq!(p.locked_settings(), vec!["storage.logs_after_days"]);
        assert_eq!(p.settings["ui.theme"].value, Value::String("dark".into()));
        assert_eq!(
            p.updates_denial().as_deref(),
            Some("Example Corp manages updates.")
        );
        assert!(!p.allows_nightly());
    }

    #[test]
    fn strips_utf8_bom() {
        assert!(ManagedPolicy::parse(&format!("\u{feff}{MINIMAL}")).is_ok());
    }

    #[test]
    fn refuses_unknown_top_level_key() {
        let text = r#"{"schema_version":1,"organization":"X","future_restriction":true}"#;
        assert!(parse_err(text).contains("future_restriction"));
    }

    #[test]
    fn refuses_unknown_nested_keys() {
        let cases = [
            r#"{"schema_version":1,"organization":"X","limits":{"sandbox":"off"}}"#,
            r#"{"schema_version":1,"organization":"X","limits":{"updates":{"mode":"auto","channel":"x"}}}"#,
            r#"{"schema_version":1,"organization":"X","settings":{"a":{"value":1,"locked":true,"extra":1}}}"#,
        ];
        for case in cases {
            assert!(
                matches!(
                    ManagedPolicy::parse(case),
                    Err(ManagedPolicyError::Parse(_))
                ),
                "{case}"
            );
        }
    }

    #[test]
    fn refuses_duplicate_keys() {
        let text = r#"{"schema_version":1,"organization":"X","organization":"Y"}"#;
        assert!(matches!(
            ManagedPolicy::parse(text),
            Err(ManagedPolicyError::Parse(_))
        ));
    }

    #[test]
    fn refuses_invalid_enums_and_types() {
        let cases = [
            r#"{"schema_version":1,"organization":"X","limits":{"max_runtime_mode":"root"}}"#,
            r#"{"schema_version":1,"organization":"X","limits":{"max_runtime_mode":"Auto"}}"#,
            r#"{"schema_version":1,"organization":"X","limits":{"updates":{"mode":"weekly"}}}"#,
            r#"{"schema_version":1,"organization":5}"#,
            r#"{"schema_version":1,"organization":"X","settings":{"a":{"value":1}}}"#,
            r#"{"schema_version":1}"#,
            r#"not json"#,
            r#"[]"#,
        ];
        for case in cases {
            assert!(
                matches!(
                    ManagedPolicy::parse(case),
                    Err(ManagedPolicyError::Parse(_))
                ),
                "{case}"
            );
        }
    }

    #[test]
    fn refuses_bad_schema_version_and_blank_fields() {
        assert!(parse_err(r#"{"schema_version":2,"organization":"X"}"#).contains("schema_version"));
        assert!(parse_err(r#"{"schema_version":1,"organization":"  "}"#).contains("organization"));
        assert!(
            parse_err(r#"{"schema_version":1,"organization":"X","support_url":" "}"#)
                .contains("support_url")
        );
        assert!(parse_err(r#"{"schema_version":1,"organization":"X","settings":{"a..b":{"value":1,"locked":true}}}"#)
            .contains("dot path"));
    }

    #[test]
    fn refuses_bad_provider_lists() {
        let wrap = |limits: &str| {
            format!(r#"{{"schema_version":1,"organization":"X","limits":{limits}}}"#)
        };
        assert!(parse_err(&wrap(r#"{"allowed_providers":[]}"#)).contains("empty"));
        assert!(
            parse_err(&wrap(r#"{"allowed_providers":["Claude"]}"#)).contains("invalid provider")
        );
        assert!(parse_err(&wrap(r#"{"denied_providers":[""]}"#)).contains("invalid provider"));
        assert!(
            parse_err(&wrap(
                r#"{"allowed_providers":["a"],"denied_providers":["a"]}"#
            ))
            .contains("both allowed and denied")
        );
        let long = "a".repeat(PROVIDER_ID_MAX_CHARS + 1);
        assert!(
            parse_err(&wrap(&format!(r#"{{"denied_providers":["{long}"]}}"#)))
                .contains("invalid provider")
        );
    }

    #[test]
    fn refuses_non_https_feed_url() {
        for url in [
            "http://x.example",
            "https://",
            "ftp://x",
            "https:// x",
            "https:///x",
            "https:/é",
            "https:/界",
            "https:/🙂",
        ] {
            let text = format!(
                r#"{{"schema_version":1,"organization":"X","limits":{{"updates":{{"mode":"auto","feed_url":"{url}"}}}}}}"#
            );
            assert!(parse_err(&text).contains("feed_url"), "{url}");
        }
    }

    #[test]
    fn provider_enforcement() {
        let p = ManagedPolicy::parse(FULL).unwrap();
        assert!(p.is_provider_allowed("claude"));
        assert!(p.is_provider_allowed("codex"));
        assert!(!p.is_provider_allowed("gemini"));
        assert!(!p.is_provider_allowed("other"));

        let deny_only = ManagedPolicy::parse(
            r#"{"schema_version":1,"organization":"X","limits":{"denied_providers":["gemini"]}}"#,
        )
        .unwrap();
        assert!(deny_only.is_provider_allowed("claude"));
        assert!(!deny_only.is_provider_allowed("gemini"));
    }

    #[test]
    fn runtime_mode_enforcement() {
        let p = ManagedPolicy::parse(FULL).unwrap();
        assert!(
            p.runtime_mode_denial(RuntimeMode::AutoAcceptEdits)
                .is_none()
        );
        assert!(
            p.runtime_mode_denial(RuntimeMode::ApprovalRequired)
                .is_none()
        );
        assert_eq!(
            p.runtime_mode_denial(RuntimeMode::Auto).as_deref(),
            Some("Example Corp limits threads to Auto-accept edits.")
        );
        assert!(p.runtime_mode_denial(RuntimeMode::FullAccess).is_some());

        assert_eq!(
            p.clamp_runtime_mode(RuntimeMode::FullAccess, &RuntimeMode::ALL),
            Some(RuntimeMode::AutoAcceptEdits)
        );
        assert_eq!(
            p.clamp_runtime_mode(RuntimeMode::ApprovalRequired, &RuntimeMode::ALL),
            Some(RuntimeMode::ApprovalRequired)
        );
        assert_eq!(
            p.clamp_runtime_mode(RuntimeMode::Auto, &[RuntimeMode::FullAccess]),
            None
        );

        let open = ManagedPolicy::parse(MINIMAL).unwrap();
        assert!(open.runtime_mode_denial(RuntimeMode::FullAccess).is_none());
        assert_eq!(
            open.clamp_runtime_mode(RuntimeMode::FullAccess, &RuntimeMode::ALL),
            Some(RuntimeMode::FullAccess)
        );
    }

    #[test]
    fn runtime_mode_ordering() {
        assert!(RuntimeMode::FullAccess.is_above(Some(RuntimeMode::Auto)));
        assert!(!RuntimeMode::Auto.is_above(Some(RuntimeMode::Auto)));
        assert!(!RuntimeMode::FullAccess.is_above(None));
    }

    #[test]
    fn locked_setting_paths() {
        let p = ManagedPolicy::parse(FULL).unwrap();
        assert!(p.is_setting_locked("storage.logs_after_days"));
        assert!(p.is_setting_locked("storage"));
        assert!(p.is_setting_locked("storage.logs_after_days.sub"));
        assert!(!p.is_setting_locked("storage_other"));
        assert!(!p.is_setting_locked("ui.theme"));
        assert!(!p.is_setting_locked("ui"));
    }

    #[test]
    fn policy_paths_are_fixed_system_locations() {
        assert_eq!(
            managed_policy_path(PolicyPlatform::MacOs),
            PathBuf::from(MACOS_POLICY_PATH)
        );
        assert_eq!(
            managed_policy_path(PolicyPlatform::Windows),
            PathBuf::from(WINDOWS_POLICY_PATH)
        );
        assert_eq!(
            managed_policy_path(PolicyPlatform::Unix),
            PathBuf::from(UNIX_POLICY_PATH)
        );
        assert!(
            !WINDOWS_POLICY_PATH
                .to_ascii_lowercase()
                .contains("programdata")
        );
        assert!(!managed_policy_path(PolicyPlatform::Unix).starts_with("/tmp"));
        let _ = PolicyPlatform::current();
    }

    #[test]
    fn reads_files_fail_closed() {
        let dir = std::env::temp_dir().join(format!("orbis-managed-policy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let missing = dir.join("missing.json");
        assert!(read_managed_policy_file(&missing).unwrap().is_none());

        let good = dir.join("good.json");
        std::fs::write(&good, FULL).unwrap();
        assert!(read_managed_policy_file(&good).unwrap().is_some());

        let bad = dir.join("bad.json");
        std::fs::write(&bad, r#"{"schema_version":1,"organization":"X","zzz":1}"#).unwrap();
        assert!(matches!(
            read_managed_policy_file(&bad),
            Err(ManagedPolicyError::Parse(_))
        ));

        // A directory where the file should be is unreadable, not "no policy".
        assert!(matches!(
            read_managed_policy_file(&dir),
            Err(ManagedPolicyError::Io { .. })
        ));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
