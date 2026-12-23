//! Environment policy for child processes.
//!
//! A child inherits the parent environment unless told otherwise, which hands daemon
//! tokens and every provider key to each CLI, hook and tool. Two policies prevent that:
//!
//! - Delegated runs and timers call `env_clear()` and copy [`BASELINE_ENV_VARS`].
//! - Every other spawner uses [`command`] or [`scrub`], which removes credentials and
//!   keeps the rest, so proxies, SDK paths and locale settings still work.
//!
//! [`Child`] lists the credentials each program needs. An operator can pass more by name
//! through [`PASSTHROUGH_ENV`], but never a daemon credential.
#![forbid(unsafe_code)]

use crate::secrets::{env_value_has_secret, is_forbidden_secret_field};
use std::{
    ffi::{OsStr, OsString},
    process::Command,
};

/// Comma-separated names of credentials the operator lets provider CLIs and
/// operator-configured commands inherit. Every other child ignores it.
pub const PASSTHROUGH_ENV: &str = "FW_CHILD_ENV_PASSTHROUGH";

/// OS variables copied into a child that starts from `env_clear()`.
#[cfg(windows)]
pub const BASELINE_ENV_VARS: &[&str] = &[
    "PATH",
    "SYSTEMROOT",
    "WINDIR",
    "SYSTEMDRIVE",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "APPDATA",
    "LOCALAPPDATA",
    "PROGRAMDATA",
    "TEMP",
    "TMP",
    "HOME",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TZ",
    "TERM",
    "NO_COLOR",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NUMBER_OF_PROCESSORS",
    "PROCESSOR_ARCHITECTURE",
];

/// OS variables copied into a child that starts from `env_clear()`.
#[cfg(not(windows))]
pub const BASELINE_ENV_VARS: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "TMPDIR",
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TZ",
    "TERM",
    "NO_COLOR",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
];

/// Inherited even when a value resembles a credential: a child cannot start without them.
const RUNTIME_ENV_VARS: &[&str] = &["COMSPEC", "PATHEXT", "SHELL", "TEMP", "TMP"];

/// Prefixes of variables owned by this product.
const DAEMON_PREFIXES: &[&str] = &["FW_", "ORBIS_", "FLEET_WATCH_"];

/// Name segments that mark a credential anywhere in a variable name. The plural `TOKENS`
/// is absent because it names limits such as `CLAUDE_CODE_MAX_OUTPUT_TOKENS`.
const SECRET_SEGMENTS: &[&str] = &[
    "TOKEN",
    "SECRET",
    "SECRETS",
    "PASSWORD",
    "PASSWD",
    "PASSPHRASE",
    "PASS",
    "PWD",
    "PAT",
    "APIKEY",
    "AUTHKEY",
    "CREDENTIAL",
    "CREDENTIALS",
    "WEBHOOK",
    "BEARER",
    "COOKIE",
    "COOKIES",
];

/// Trailing segments that say how a key is encoded, as in `SIGNING_KEY_HEX`.
const ENCODING_SEGMENTS: &[&str] = &["BASE64", "BASE64URL", "B64", "BASE32", "HEX", "PEM", "DER", "JWK"];

/// Who is being started, and therefore which credentials it may inherit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Child {
    Claude,
    Codex,
    /// Antigravity and Gemini CLIs.
    Agy,
    /// The GitHub CLI.
    Github,
    LlamaServer,
    /// Managed Colab and local-model Python runtimes.
    ModelRuntime,
    /// A command the operator configured, such as a custom harness.
    Operator,
    /// A command line the user typed: keeps their environment, minus daemon credentials.
    UserCommand,
    /// Any other program. Inherits no credentials.
    Tool,
}

impl Child {
    /// The policy for a provider CLI name or path. Unknown programs count as operator
    /// commands.
    pub fn for_program(program: &str) -> Self {
        let file = program.rsplit(['/', '\\']).next().unwrap_or_default();
        let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
        match stem.to_ascii_lowercase().as_str() {
            "claude" => Self::Claude,
            "codex" => Self::Codex,
            "agy" | "gemini" | "antigravity" => Self::Agy,
            _ => Self::Operator,
        }
    }

    fn credentials(self) -> &'static [&'static str] {
        match self {
            Self::Claude => &[
                "ANTHROPIC_API_KEY",
                "ANTHROPIC_AUTH_TOKEN",
                "ANTHROPIC_CUSTOM_HEADERS",
                "CLAUDE_CODE_OAUTH_TOKEN",
                "CLAUDE_CODE_API_KEY_HELPER_TTL_MS",
            ],
            Self::Codex => &["OPENAI_API_KEY", "CODEX_API_KEY", "AZURE_OPENAI_API_KEY"],
            Self::Agy => &[
                "GEMINI_API_KEY",
                "GOOGLE_API_KEY",
                "GOOGLE_APPLICATION_CREDENTIALS",
            ],
            Self::Github => &[
                "GH_TOKEN",
                "GITHUB_TOKEN",
                "GH_ENTERPRISE_TOKEN",
                "GITHUB_ENTERPRISE_TOKEN",
            ],
            // Dropping LLAMA_API_KEY would start a server that needs no key.
            Self::LlamaServer => &["LLAMA_API_KEY", "HF_TOKEN", "HUGGING_FACE_HUB_TOKEN"],
            Self::ModelRuntime => &[
                "GOOGLE_APPLICATION_CREDENTIALS",
                "HF_TOKEN",
                "HUGGING_FACE_HUB_TOKEN",
            ],
            Self::Operator | Self::UserCommand | Self::Tool => &[],
        }
    }

    /// Cloud credentials Claude needs only when that backend is switched on.
    fn backend_credentials(self, name: &str, enabled: impl Fn(&str) -> bool) -> bool {
        self == Self::Claude
            && ((starts_with(name, "AWS_") && enabled("CLAUDE_CODE_USE_BEDROCK"))
                || (name.eq_ignore_ascii_case("GOOGLE_APPLICATION_CREDENTIALS")
                    && enabled("CLAUDE_CODE_USE_VERTEX"))
                || (name.eq_ignore_ascii_case("ANTHROPIC_FOUNDRY_API_KEY")
                    && enabled("CLAUDE_CODE_USE_FOUNDRY")))
    }

    fn accepts_passthrough(self) -> bool {
        matches!(self, Self::Claude | Self::Codex | Self::Agy | Self::Operator)
    }
}

fn starts_with(name: &str, prefix: &str) -> bool {
    name.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn contains(names: &[&str], name: &str) -> bool {
    names.iter().any(|n| n.eq_ignore_ascii_case(name))
}

/// True when a variable name alone marks its value as a credential.
fn is_secret_name(name: &str) -> bool {
    // The shell's working directory, not a password.
    if contains(&["PWD", "OLDPWD"], name) {
        return false;
    }
    let upper = name.to_ascii_uppercase();
    // `KEY_HEX`, `KEY1` and `KEY_1` all name a key.
    let mut segments: Vec<&str> = upper.split(|c: char| !c.is_ascii_alphanumeric()).collect();
    while segments
        .last()
        .is_some_and(|s| ENCODING_SEGMENTS.contains(s) || s.bytes().all(|b| b.is_ascii_digit()))
    {
        segments.pop();
    }
    for segment in &mut segments {
        *segment = segment.trim_end_matches(|c: char| c.is_ascii_digit());
    }
    is_forbidden_secret_field(name)
        || is_forbidden_secret_field(&segments.join("_"))
        || segments.iter().any(|s| SECRET_SEGMENTS.contains(s))
        || segments.last().is_some_and(|s| matches!(*s, "KEY" | "AUTH"))
        || segments
            .windows(2)
            .any(|w| matches!(w, ["API" | "ACCESS" | "PRIVATE", "KEY"]))
}

fn is_daemon_name(name: &str) -> bool {
    DAEMON_PREFIXES.iter().any(|p| starts_with(name, p))
}

/// A proxy URL may hold a login, but the child cannot reach the network without it.
fn is_secret_value(name: &str, value: &OsStr) -> bool {
    if contains(BASELINE_ENV_VARS, name)
        || contains(RUNTIME_ENV_VARS, name)
        || (name.to_ascii_uppercase().ends_with("_PROXY") && !is_daemon_name(name))
    {
        return false;
    }
    env_value_has_secret(&value.to_string_lossy())
}

/// The names in `env` that `child` must not inherit.
pub fn withheld(child: Child, env: &[(OsString, OsString)]) -> Vec<OsString> {
    let value_of = |key: &str| {
        env.iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(key))
            .map(|(_, value)| value.to_string_lossy())
    };
    let enabled = |key: &str| {
        value_of(key).is_some_and(|v| {
            let v = v.trim();
            !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("false")
        })
    };
    let passthrough = value_of(PASSTHROUGH_ENV).filter(|_| child.accepts_passthrough());
    let opted_in = |name: &str| {
        passthrough
            .as_deref()
            .is_some_and(|list| list.split(',').any(|n| n.trim().eq_ignore_ascii_case(name)))
    };
    env.iter()
        .filter(|(name, value)| {
            let name = name.to_string_lossy();
            if !is_secret_name(&name) && !is_secret_value(&name, value) {
                return false;
            }
            is_daemon_name(&name)
                || child != Child::UserCommand
                && !contains(child.credentials(), &name)
                && !child.backend_credentials(&name, enabled)
                && !opted_in(&name)
        })
        .map(|(name, _)| name.clone())
        .collect()
}

/// Remove inherited credentials from `cmd`. Variables already set on `cmd` are deliberate
/// and stay, so this may run before or after the caller's own `env` calls.
pub fn scrub(cmd: &mut Command, child: Child) {
    let inherited: Vec<_> = std::env::vars_os().collect();
    scrub_from(cmd, child, &inherited);
}

fn scrub_from(cmd: &mut Command, child: Child, inherited: &[(OsString, OsString)]) {
    let explicit: Vec<OsString> = cmd.get_envs().map(|(name, _)| name.to_owned()).collect();
    for name in withheld(child, inherited) {
        let set = explicit.iter().any(|e| {
            if cfg!(windows) {
                e.eq_ignore_ascii_case(&name)
            } else {
                *e == name
            }
        });
        if !set {
            cmd.env_remove(name);
        }
    }
}

/// [`Command::new`] with the inherited environment already scrubbed for `child`.
pub fn command(program: impl AsRef<OsStr>, child: Child) -> Command {
    let mut cmd = Command::new(program);
    scrub(&mut cmd, child);
    cmd
}

#[cfg(test)]
mod tests;
