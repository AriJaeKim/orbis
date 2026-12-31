use super::error::NativeHarnessError;
use fw_core::secrets::{REDACTED, looks_like_raw_secret};
use std::{collections::BTreeMap, fmt};
use zeroize::Zeroizing;

/// Opaque credential wrapper that never implements [`Serialize`] and always formats
/// as [`REDACTED`] in both [`fmt::Debug`] and [`fmt::Display`].
#[derive(Clone, PartialEq, Eq)]
pub struct SecretValue(Zeroizing<String>);

impl SecretValue {
    /// Construct a new secret value. Rejects empty/whitespace-only secrets and
    /// values containing CR, LF, or NUL bytes (HTTP header injection defense).
    pub fn new(raw: impl Into<String>) -> Result<Self, NativeHarnessError> {
        let s = Zeroizing::new(raw.into());
        if s.trim().is_empty() {
            return Err(NativeHarnessError::InvalidConfig(
                "secret value must not be empty".into(),
            ));
        }
        if s.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
            return Err(NativeHarnessError::InvalidConfig(
                "secret value must not contain CR, LF, or NUL bytes".into(),
            ));
        }
        Ok(Self(s))
    }

    /// Explicitly expose the raw credential only at the wire-header boundary.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

impl fmt::Display for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

/// Explicit secret-lookup boundary for BYOK API keys.
pub trait SecretProvider: Send + Sync {
    /// Look up the secret value for a validated environment variable name.
    fn get_secret(&self, env_name: &str) -> Result<Option<SecretValue>, NativeHarnessError>;
}

/// Default [`SecretProvider`] reading from process environment variables.
#[derive(Debug, Default, Clone, Copy)]
pub struct EnvSecretProvider;

impl SecretProvider for EnvSecretProvider {
    fn get_secret(&self, env_name: &str) -> Result<Option<SecretValue>, NativeHarnessError> {
        validate_env_var_name(env_name)?;
        match std::env::var(env_name) {
            Ok(val) if !val.trim().is_empty() => Ok(Some(SecretValue::new(val)?)),
            Ok(_) | Err(std::env::VarError::NotPresent) => Ok(None),
            Err(std::env::VarError::NotUnicode(_)) => Err(NativeHarnessError::InvalidConfig(
                format!("environment variable {env_name} is not valid UTF-8"),
            )),
        }
    }
}

/// In-memory [`SecretProvider`] useful for dependency injection and deterministic tests.
/// Its [`fmt::Debug`] implementation prints only env-var names, never secret values.
#[derive(Default, Clone)]
pub struct MapSecretProvider {
    entries: BTreeMap<String, SecretValue>,
}

impl MapSecretProvider {
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert a secret under a validated environment variable name.
    pub fn insert(
        &mut self,
        env_name: impl Into<String>,
        secret: SecretValue,
    ) -> Result<(), NativeHarnessError> {
        let name = env_name.into();
        validate_env_var_name(&name)?;
        self.entries.insert(name, secret);
        Ok(())
    }

    /// Builder-style helper to register a secret value.
    pub fn with_secret(
        mut self,
        env_name: impl Into<String>,
        raw_secret: impl Into<String>,
    ) -> Result<Self, NativeHarnessError> {
        let secret = SecretValue::new(raw_secret)?;
        self.insert(env_name, secret)?;
        Ok(self)
    }
}

impl fmt::Debug for MapSecretProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let keys: Vec<&str> = self.entries.keys().map(String::as_str).collect();
        f.debug_struct("MapSecretProvider")
            .field("env_vars", &keys)
            .finish()
    }
}

impl SecretProvider for MapSecretProvider {
    fn get_secret(&self, env_name: &str) -> Result<Option<SecretValue>, NativeHarnessError> {
        validate_env_var_name(env_name)?;
        Ok(self.entries.get(env_name).cloned())
    }
}

pub(crate) fn validate_env_var_name(env_name: &str) -> Result<(), NativeHarnessError> {
    if looks_like_raw_secret(env_name, true) {
        return Err(NativeHarnessError::InvalidConfig(
            "api_key_env must name an environment variable, not contain a raw secret".into(),
        ));
    }
    let bytes = env_name.as_bytes();
    if bytes.len() < 2 || bytes.len() > 128 {
        return Err(NativeHarnessError::InvalidConfig(
            "api_key_env must be 2..=128 ASCII characters ([A-Z][A-Z0-9_]*)".into(),
        ));
    }
    if !bytes[0].is_ascii_uppercase()
        || !bytes[1..]
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
    {
        return Err(NativeHarnessError::InvalidConfig(
            "api_key_env must match [A-Z][A-Z0-9_]{1,127}".into(),
        ));
    }
    Ok(())
}
