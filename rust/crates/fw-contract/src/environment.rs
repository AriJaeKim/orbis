use serde::{Deserialize, Serialize};
/// Execution environment name reported by `/v1/health` and `/v1/status` in production mode.
pub const ENVIRONMENT_PRODUCTION: &str = "production";
/// Execution environment name reported by `/v1/health` and `/v1/status` in `--staging` mode.
pub const ENVIRONMENT_STAGING: &str = "staging";

/// Runtime environment reported by `/v1/health` and `/v1/status` so UI and CLI
/// clients can distinguish staging from production daemons.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuntimeEnvironment {
    #[default]
    Production,
    Staging,
}

const PRODUCTION_SESSION_COOKIE: &str = "fw_session";
const STAGING_SESSION_COOKIE: &str = "fw_session_staging";

impl RuntimeEnvironment {
    // Browsers scope cookies to the host, regardless of the daemon port.
    pub const fn session_cookie(self) -> &'static str {
        match self {
            Self::Production => PRODUCTION_SESSION_COOKIE,
            Self::Staging => STAGING_SESSION_COOKIE,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Production => ENVIRONMENT_PRODUCTION,
            Self::Staging => ENVIRONMENT_STAGING,
        }
    }
}
/// Shortest accepted bearer secret (the daemon issues 32 hex characters, 128 bits).
pub const MIN_TOKEN_LEN: usize = 32;
/// Longest accepted bearer secret; anything longer is malformed, not compared.
pub const MAX_TOKEN_LEN: usize = 256;
