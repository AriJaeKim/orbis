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

/// Variables that change what a linker, interpreter or shell loads. No script or timer
/// may set or inherit them.
pub const FORBIDDEN_ENV_KEYS: [&str; 21] = [
    "PATH",
    "PATHEXT",
    "COMSPEC",
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "LD_AUDIT",
    "DYLD_INSERT_LIBRARIES",
    "DYLD_LIBRARY_PATH",
    "NODE_OPTIONS",
    "NODE_PATH",
    "PYTHONSTARTUP",
    "PYTHONPATH",
    "PYTHONHOME",
    "RUBYOPT",
    "RUBYLIB",
    "PERL5OPT",
    "JAVA_TOOL_OPTIONS",
    "BASH_ENV",
    "ENV",
    "IFS",
    "SHELL",
];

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

/// Shorter values are switches or counts, and would match ordinary text.
const MIN_HELD_SECRET_BYTES: usize = 16;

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
        // Extra request headers usually carry the login, as in `ANTHROPIC_CUSTOM_HEADERS`.
        || segments.ends_with(&["CUSTOM", "HEADERS"])
}

fn is_daemon_name(name: &str) -> bool {
    DAEMON_PREFIXES.iter().any(|p| starts_with(name, p))
}

fn is_proxy_name(name: &str) -> bool {
    name.to_ascii_uppercase().ends_with("_PROXY")
}

/// A proxy URL may hold a login, but the child cannot reach the network without it.
fn is_secret_value(name: &str, value: &OsStr) -> bool {
    if contains(BASELINE_ENV_VARS, name)
        || contains(RUNTIME_ENV_VARS, name)
        || (is_proxy_name(name) && !is_daemon_name(name))
    {
        return false;
    }
    env_value_has_secret(&value.to_string_lossy())
}

/// The value of `name` in this process when a user-named passthrough list may copy it into
/// a child that starts from `env_clear()`.
///
/// Refuses every daemon-owned name whatever its value, credential names, values that look
/// like credentials (a proxy login too), and [`FORBIDDEN_ENV_KEYS`]. No setting overrides this, including
/// [`PASSTHROUGH_ENV`]: the program receiving the value is user content, not a provider CLI.
pub fn passthrough_value(name: &str) -> Option<OsString> {
    passthrough_from(name, |key| std::env::var_os(key))
}

fn passthrough_from(name: &str, lookup: impl Fn(&str) -> Option<OsString>) -> Option<OsString> {
    if is_daemon_name(name) || is_secret_name(name) || contains(&FORBIDDEN_ENV_KEYS, name) {
        return None;
    }
    lookup(name).filter(|value| {
        let value = value.to_string_lossy();
        // Proxy settings also accept `user:password@host` without a scheme.
        !env_value_has_secret(&value) && !(is_proxy_name(name) && value.contains('@'))
    })
}

/// Values of this process's credential variables, for checking that text about to leave
/// the daemon carries none of them. Never log or return them to a caller.
pub fn held_secrets() -> Vec<String> {
    held_secrets_from(std::env::vars_os())
}

fn held_secrets_from(env: impl Iterator<Item = (OsString, OsString)>) -> Vec<String> {
    env.filter_map(|(name, value)| {
        let name = name.to_string_lossy();
        let value = value.into_string().ok()?;
        let trimmed = value.trim();
        (is_secret_name(&name) && trimmed.len() >= MIN_HELD_SECRET_BYTES)
            .then(|| trimmed.to_owned())
    })
    .collect()
}

/// The names in `env` that `child` must not inherit.
pub fn withheld(child: Child, env: &[(OsString, OsString)]) -> Vec<OsString> {
    let value_of = |key: &str| {
        env.iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(key))
            .map(|(_, value)| value.to_string_lossy())
    };
    let enabled = |key: &str| {
        value_of(key).as_deref().and_then(crate::env_bool::parse) == Some(true)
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
            // Only the supervisor and daemon may notify the systemd unit.
            if contains(&["NOTIFY_SOCKET", "WATCHDOG_USEC", "WATCHDOG_PID"], &name) {
                return true;
            }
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

#[cfg(test)]
mod passthrough_tests {
    use super::*;

    /// Not a real credential: only its length and its variable's name matter.
    const CANARY: &str = "canary-value-0123456789";

    #[test]
    fn systemd_notifications_never_pass_to_children() {
        let names = ["NOTIFY_SOCKET", "WATCHDOG_USEC", "WATCHDOG_PID"];
        let mut env = names.map(|name| (OsString::from(name), OsString::from("1"))).to_vec();
        env.push((PASSTHROUGH_ENV.into(), names.join(",").into()));
        for child in [
            Child::Claude,
            Child::Codex,
            Child::Agy,
            Child::Github,
            Child::LlamaServer,
            Child::ModelRuntime,
            Child::Operator,
            Child::UserCommand,
            Child::Tool,
        ] {
            let denied = withheld(child, &env);
            for name in names {
                assert!(denied.contains(&OsString::from(name)), "{child:?} inherited {name}");
            }
        }
    }

    #[test]
    fn claude_backend_requires_an_explicit_opt_in() {
        let key = OsString::from("AWS_SECRET_ACCESS_KEY");
        for flag in ["0", "NO", " off ", "invalid", " On "] {
            let env = [
                (key.clone(), OsString::from("fixture")),
                (OsString::from("CLAUDE_CODE_USE_BEDROCK"), OsString::from(flag)),
            ];
            assert_eq!(withheld(Child::Claude, &env).contains(&key), flag != " On ");
        }
    }

    #[test]
    fn passthrough_denies_daemon_and_credential_names_whatever_the_value() {
        for name in [
            "FW_LOCAL_API_TOKEN",
            "fw_local_api_token",
            "FW_DAEMON_DIR",
            "FW_CHILD_ENV_PASSTHROUGH",
            "ORBIS_HOME",
            "FLEET_WATCH_STATE",
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
            "GH_TOKEN",
            "SIGNING_KEY_HEX",
            "SESSION_COOKIE",
            "ANTHROPIC_CUSTOM_HEADERS",
            "my_custom_headers",
            "PATH",
            "Node_Options",
            "LD_PRELOAD",
            "LD_AUDIT",
            "ld_audit",
            "NODE_PATH",
            "Node_Path",
        ] {
            assert_eq!(passthrough_from(name, |_| Some("1".into())), None, "{name}");
        }
    }

    #[test]
    fn passthrough_denies_a_credential_under_a_plain_name_and_keeps_the_rest() {
        let leaked = "postgres://user:hunter2@db.example/app";
        assert_eq!(passthrough_from("APP_DB", |_| Some(leaked.into())), None);
        let kept = passthrough_from("APP_MODE", |key| (key == "APP_MODE").then(|| "fast".into()));
        assert_eq!(kept, Some(OsString::from("fast")));
        assert_eq!(passthrough_from("APP_MODE", |_| None), None);
    }

    #[test]
    fn passthrough_denies_a_proxy_login_and_keeps_a_plain_proxy() {
        let key = format!("sk-{}", "a1B2".repeat(5));
        for name in ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "CORP_PROXY"] {
            for leaked in [
                "http://user:hunter2@proxy.example:8080",
                "http://user@proxy.example:8080",
                "socks5h://user:hunter2@proxy.example:1080",
                "user:hunter2@proxy.example:8080",
                key.as_str(),
            ] {
                assert_eq!(passthrough_from(name, |_| Some(leaked.into())), None, "{name}: {leaked}");
            }
            for plain in ["http://proxy.example:8080", "proxy.example:8080", "localhost,.example"] {
                assert_eq!(passthrough_from(name, |_| Some(plain.into())), Some(plain.into()), "{name}: {plain}");
            }
        }
    }

    #[test]
    fn custom_headers_reach_only_claude_and_programs_the_operator_names() {
        const NAME: &str = "ANTHROPIC_CUSTOM_HEADERS";
        let held = [(OsString::from(NAME), OsString::from("X-Team: demo"))];
        assert!(withheld(Child::Claude, &held).is_empty());
        for child in [Child::Codex, Child::Operator, Child::Tool] {
            assert_eq!(withheld(child, &held), [NAME], "{child:?}");
        }
        let opted_in = [held[0].clone(), (PASSTHROUGH_ENV.into(), NAME.into())];
        assert!(!withheld(Child::Operator, &opted_in).contains(&NAME.into()));
        assert!(withheld(Child::Tool, &opted_in).contains(&NAME.into()));
    }

    #[test]
    fn held_secrets_come_only_from_credential_names_with_real_values() {
        let env = [
            ("FW_LOCAL_API_TOKEN", CANARY),
            ("APP_MODE", CANARY),
            ("DEMO_TOKEN", "1"),
        ];
        let env = env.map(|(k, v)| (OsString::from(k), OsString::from(v)));
        assert_eq!(held_secrets_from(env.into_iter()), [CANARY]);
    }
}
