use super::*;

const LOOPBACK_SCHEME: &str = "http://";

/// Kind of loopback inference server a configured target points at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessTargetKind {
    /// Bonsai `llama-server` (defaults to [`DEFAULT_BONSAI_BASE_URL`]).
    BonsaiLocal,
    /// Ollama, LM Studio or any other loopback OpenAI-compatible server.
    OpenAiCompatibleLocal,
}

/// One operator-configured loopback target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessTarget {
    pub kind: HarnessTargetKind,
    pub base_url: String,
    /// Operator-configured canonical model name (`targets.<name>.model`), checked with
    /// [`valid_harness_model`]. Bonsai targets fall back to [`DEFAULT_BONSAI_MODEL`].
    pub model: Option<String>,
}

impl HarnessTarget {
    /// The default Bonsai target.
    pub fn bonsai_default() -> Self {
        Self {
            kind: HarnessTargetKind::BonsaiLocal,
            base_url: DEFAULT_BONSAI_BASE_URL.to_owned(),
            model: None,
        }
    }

    /// The operator-side model name for this target, if one is known. Only this name
    /// (never a caller-supplied string) is published on the SSE stream.
    pub fn canonical_model(&self) -> Option<&str> {
        match (&self.model, self.kind) {
            (Some(model), _) => Some(model),
            (None, HarnessTargetKind::BonsaiLocal) => Some(DEFAULT_BONSAI_MODEL),
            (None, HarnessTargetKind::OpenAiCompatibleLocal) => None,
        }
    }

    /// SSE label for a prompt that asked for `requested`: the canonical model when the
    /// request matches it, otherwise the fixed [`MODEL_OVERRIDE_LABEL`].
    pub fn event_model(&self, requested: &str) -> String {
        match self.canonical_model() {
            Some(canonical) if canonical == requested => canonical.to_owned(),
            _ => MODEL_OVERRIDE_LABEL.to_owned(),
        }
    }

    /// Build the [`NativeProviderTarget`] for one request model.
    pub fn provider_target(&self, model: &str) -> NativeProviderTarget {
        match self.kind {
            HarnessTargetKind::BonsaiLocal => NativeProviderTarget::BonsaiLocal {
                base_url: self.base_url.clone(),
                model: model.to_owned(),
            },
            HarnessTargetKind::OpenAiCompatibleLocal => NativeProviderTarget::OllamaLocal {
                base_url: self.base_url.clone(),
                model: model.to_owned(),
            },
        }
    }
}

/// Opt-in switch and settings for `POST /v1/harness/prompt` (`native_harness` in config.json).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessConfig {
    /// Off by default. Only JSON `true` enables the route.
    pub enabled: bool,
    pub targets: BTreeMap<String, HarnessTarget>,
    /// End-to-end deadline for each prompt (connect, write and read).
    pub request_timeout: Duration,
    pub max_concurrent: usize,
}

impl Default for HarnessConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            targets: BTreeMap::from([(
                DEFAULT_HARNESS_TARGET.to_owned(),
                HarnessTarget::bonsai_default(),
            )]),
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            max_concurrent: DEFAULT_MAX_CONCURRENT_PROMPTS,
        }
    }
}

fn valid_target_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_TARGET_NAME_LEN
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Strict model-name allowlist, equivalent to `^[A-Za-z0-9._:/-]{1,64}$`, for both
/// caller overrides and configured canonical names.
pub use crate::ports::redaction::valid_harness_model;

fn parse_target(name: &str, value: &Value) -> io::Result<HarnessTarget> {
    let Value::Object(map) = value else {
        return Err(invalid(format!(
            "native_harness.targets.{name} must be an object"
        )));
    };
    if map
        .keys()
        .any(|k| !matches!(k.as_str(), "kind" | "base_url" | "model"))
    {
        return Err(invalid(format!(
            "native_harness.targets.{name} accepts only kind, base_url and model"
        )));
    }
    let model = match map.get("model") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if valid_harness_model(s) && validate_model(s).is_ok() => {
            Some(s.clone())
        }
        _ => {
            return Err(invalid(format!(
                "native_harness.targets.{name}.model must be 1..={MAX_HARNESS_MODEL_LEN} of \
                 [A-Za-z0-9._:/-]"
            )));
        }
    };
    let kind = match map.get("kind").and_then(Value::as_str) {
        Some("bonsai_local") => HarnessTargetKind::BonsaiLocal,
        Some("ollama_local" | "openai_compatible_local") => {
            HarnessTargetKind::OpenAiCompatibleLocal
        }
        Some("open_ai_api_key" | "gemini_vertex_byok") => {
            return Err(invalid(format!(
                "native_harness.targets.{name}: cloud BYOK targets need a TLS transport; \
                 only loopback targets are served"
            )));
        }
        _ => {
            return Err(invalid(format!(
                "native_harness.targets.{name}.kind must be bonsai_local, ollama_local or \
                 openai_compatible_local"
            )));
        }
    };
    let base_url = match (map.get("base_url"), kind) {
        (None, HarnessTargetKind::OpenAiCompatibleLocal) if name == "hermes" => {
            "http://127.0.0.1:8642/v1".to_owned()
        }
        (None | Some(Value::Null), HarnessTargetKind::BonsaiLocal) => {
            DEFAULT_BONSAI_BASE_URL.to_owned()
        }
        (Some(Value::String(s)), _) => s.clone(),
        _ => {
            return Err(invalid(format!(
                "native_harness.targets.{name}.base_url must be a string"
            )));
        }
    };
    let target = HarnessTarget {
        kind,
        base_url,
        model,
    };
    // The URL is never echoed: it may carry pasted credentials. Only plain http:// is
    // accepted because the zero-dependency transport has no TLS.
    let plain_http = target
        .base_url
        .get(..LOOPBACK_SCHEME.len())
        .is_some_and(|s| s.eq_ignore_ascii_case(LOOPBACK_SCHEME));
    if !plain_http
        || target
            .provider_target(DEFAULT_BONSAI_MODEL)
            .validate()
            .is_err()
    {
        return Err(invalid(format!(
            "native_harness.targets.{name}.base_url must be an http:// loopback URL"
        )));
    }
    if name == "hermes" && kind != HarnessTargetKind::OpenAiCompatibleLocal {
        return Err(invalid("Hermes requires an OpenAI-compatible local target"));
    }
    Ok(target)
}

impl HarnessConfig {
    /// Read the switch from a parsed config.json. Disabled unless `enabled` is JSON `true`;
    /// when enabled, every malformed field fails closed with an error.
    pub fn from_config(config: &Value) -> io::Result<Self> {
        let section = &config[HARNESS_CONFIG_KEY];
        if section["enabled"] != Value::Bool(true) {
            return Ok(Self::default());
        }
        let mut out = Self {
            enabled: true,
            ..Self::default()
        };
        match &section["request_timeout_s"] {
            Value::Null => {}
            v => {
                let secs = v
                    .as_u64()
                    .filter(|s| (1..=MAX_HARNESS_TIMEOUT_S).contains(s))
                    .ok_or_else(|| {
                        invalid(format!(
                            "native_harness.request_timeout_s must be an integer in 1..={MAX_HARNESS_TIMEOUT_S}"
                        ))
                    })?;
                out.request_timeout = Duration::from_secs(secs);
            }
        }
        match &section["max_concurrent"] {
            Value::Null => {}
            v => {
                out.max_concurrent = v
                    .as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .filter(|n| (1..=MAX_CONCURRENT_PROMPTS_LIMIT).contains(n))
                    .ok_or_else(|| {
                        invalid(format!(
                            "native_harness.max_concurrent must be an integer in 1..={MAX_CONCURRENT_PROMPTS_LIMIT}"
                        ))
                    })?;
            }
        }
        match &section["targets"] {
            Value::Null => {}
            Value::Object(map) => {
                if map.is_empty() || map.len() > MAX_HARNESS_TARGETS {
                    return Err(invalid(format!(
                        "native_harness.targets must list 1..={MAX_HARNESS_TARGETS} targets"
                    )));
                }
                let mut targets = BTreeMap::new();
                for (name, value) in map {
                    if !valid_target_name(name) {
                        return Err(invalid(
                            "native_harness.targets names must be 1..=64 of [a-z0-9_-]",
                        ));
                    }
                    targets.insert(name.clone(), parse_target(name, value)?);
                }
                out.targets = targets;
            }
            _ => return Err(invalid("native_harness.targets must be an object")),
        }
        Ok(out)
    }

    /// Load from `<skill_dir>/config.json`. A missing or unreadable file leaves it off.
    pub fn load(skill_dir: &Path) -> io::Result<Self> {
        Self::from_config(&crate::storage::load_skill_config(skill_dir))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::TempDir;
    use std::fs;

    #[test]
    fn harness_loads_bom_and_defaults_off_for_absent_or_invalid_config() {
        let dir = TempDir::new("harness-config");
        let path = dir.path().join("config.json");
        assert_eq!(
            HarnessConfig::load(dir.path()).unwrap(),
            HarnessConfig::default()
        );
        fs::write(&path, "\u{feff}{\"native_harness\":{\"enabled\":true}}").unwrap();
        assert!(HarnessConfig::load(dir.path()).unwrap().enabled);
        fs::write(&path, "\u{feff}{malformed").unwrap();
        assert_eq!(
            HarnessConfig::load(dir.path()).unwrap(),
            HarnessConfig::default()
        );
        fs::write(
            &path,
            r#"{"native_harness":{"enabled":true,"max_concurrent":0}}"#,
        )
        .unwrap();
        assert!(HarnessConfig::load(dir.path()).is_err());
    }
}
