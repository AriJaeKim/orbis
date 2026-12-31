use crate::{storage::invalid, worktrees::WorktreeConfig};
use serde_json::Value;
use std::{
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
};

/// Key in the skill's `config.json` that holds the loopback HTTP API switch.
pub const HTTP_CONFIG_KEY: &str = "daemon_http";
/// Key in the skill's `config.json` that holds the opt-in `/v1/worktrees` service
/// (see [`WorktreeConfig::from_json`]); it is only read when `daemon_http` is enabled.
pub const WORKTREES_CONFIG_KEY: &str = "daemon_worktrees";

const TOKEN_ECONOMICS_CONFIG_KEY: &str = "token_economics";
pub(super) const TOKEN_ECONOMICS_SUMMARY_ENV: &str = "FW_TOKEN_ECONOMICS_SUMMARY";
pub(super) use crate::storage::load_skill_config;

/// Load the `daemon_worktrees` section; disabled when absent. An enabled section with bad
/// types fails closed instead of guessing.
pub(super) fn load_worktree_config(config: &Value) -> io::Result<WorktreeConfig> {
    if config.is_null() {
        return Ok(WorktreeConfig::default());
    }
    WorktreeConfig::from_json(&config[WORKTREES_CONFIG_KEY])
        .map_err(|e| invalid(format!("{WORKTREES_CONFIG_KEY}: {e}")))
}

pub(super) fn token_economics_path(
    config: &Value,
    skill_dir: &Path,
    key: &str,
    env_override: Option<PathBuf>,
) -> Option<PathBuf> {
    let section = &config[TOKEN_ECONOMICS_CONFIG_KEY];
    if section["enabled"] != Value::Bool(true) {
        return None;
    }
    let path = env_override
        .filter(|path| !path.as_os_str().is_empty())
        .or_else(|| {
            section[key]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        })?;
    if path.is_absolute() {
        Some(path)
    } else if !path.has_root()
        && !matches!(
            path.components().next(),
            Some(std::path::Component::Prefix(_))
        )
    {
        Some(skill_dir.join(path))
    } else {
        // Windows drive-relative and root-relative paths depend on process state.
        None
    }
}

/// Ephemeral loopback port used when no explicit HTTP port is configured in production.
pub const DEFAULT_HTTP_PORT: u16 = 0;
/// Isolated default loopback HTTP port for `--staging` mode.
pub const STAGING_DEFAULT_HTTP_PORT: u16 = 39280;
/// Subdirectory under the default state directory used for `--staging` mode.
pub const STAGING_STATE_SUBDIR: &str = "staging";

/// Resolve the installed skill directory for a daemon state directory.
///
/// Production state directories live at `<skill_dir>/daemon`, while staging
/// state directories live at `<skill_dir>/daemon/staging`. Strip a trailing
/// [`STAGING_STATE_SUBDIR`] component before taking `.parent()` so staging
/// resolves to `<skill_dir>` rather than `<skill_dir>/daemon`.
pub fn resolve_skill_dir_for_state_dir(dir: &Path) -> Option<PathBuf> {
    let base_daemon_dir = if dir.file_name() == Some(OsStr::new(STAGING_STATE_SUBDIR)) {
        dir.parent().filter(|p| !p.as_os_str().is_empty())?
    } else {
        dir
    };
    base_daemon_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
}

/// Opt-in switch for the loopback HTTP v1 API (`daemon_http` in config.json):
/// `{"enabled": true, "port": 0}`. Off by default. Only the JSON value `true` turns
/// it on; a missing key, `false`, `null` or any other value leaves it off. When on,
/// the API always requires the private `local-api.json` token as a bearer token.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HttpConfig {
    pub enabled: bool,
    /// Loopback port; 0 (the default) picks an ephemeral port published in local-api.json.
    pub port: u16,
}
impl HttpConfig {
    /// Read the switch from a parsed config.json. Enabled with a port that is not an
    /// integer in 0..=65535 fails closed with an error instead of guessing.
    pub fn from_config(config: &Value) -> io::Result<Self> {
        let section = &config[HTTP_CONFIG_KEY];
        if section["enabled"] != Value::Bool(true) {
            return Ok(Self::default());
        }
        let port = match &section["port"] {
            Value::Null => DEFAULT_HTTP_PORT,
            v => v
                .as_u64()
                .and_then(|n| u16::try_from(n).ok())
                .ok_or_else(|| invalid("daemon_http.port must be an integer in 0..=65535"))?,
        };
        Ok(Self {
            enabled: true,
            port,
        })
    }
    /// Load from `<skill_dir>/config.json`. A missing or unreadable file leaves the API
    /// off, matching how every other config.json key falls back to its default.
    pub fn load(skill_dir: &Path) -> io::Result<Self> {
        Self::from_config(&load_skill_config(skill_dir))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{read_skill_config, tests::TempDir};
    use fw_core::json::Limits;
    use std::fs;

    #[test]
    fn skill_config_distinguishes_absence_from_read_and_parse_failures() {
        let dir = TempDir::new("skill-config");
        let file = dir.path().join("config.json");
        let read_config = || read_skill_config(dir.path(), Limits::default());
        assert_eq!(read_config(), Ok(None));
        assert_eq!(load_skill_config(dir.path()), Value::Null);

        for invalid in ["{\"sensitive-key\":", "[]", "{\"x\":1,\"x\":2}"] {
            fs::write(&file, invalid).unwrap();
            let reason = read_config().unwrap_err();
            assert!(reason.starts_with("parse kind="));
            assert!(!reason.contains("sensitive-key"));
            assert_eq!(HttpConfig::load(dir.path()).unwrap(), HttpConfig::default());
        }
        fs::write(&file, "{}").unwrap();
        let tiny = Limits {
            max_bytes: 1,
            ..Limits::default()
        };
        assert!(
            read_skill_config(dir.path(), tiny)
                .unwrap_err()
                .starts_with("read kind=")
        );
        assert_eq!(read_config(), Ok(Some(serde_json::json!({}))));
    }

    #[test]
    fn http_uses_the_bom_prefixed_settings() {
        let dir = TempDir::new("http-config-bom");
        fs::write(
            dir.path().join("config.json"),
            "\u{feff}{\"daemon_http\":{\"enabled\":true,\"port\":8417}}",
        )
        .unwrap();
        let config = HttpConfig::load(dir.path()).unwrap();
        assert!(config.enabled);
        assert_eq!(config.port, 8417);
    }
}
