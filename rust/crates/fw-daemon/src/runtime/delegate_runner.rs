use super::config::CONFIG_FILE;
use crate::{
    runner::AgentRunner,
    storage::{invalid, read, verify_dir_no_reparse},
    subprocess_runner::{
        DEFAULT_ALLOWED_PROGRAMS, SubprocessAgentRunner, SubprocessRunnerConfig,
        canonicalize_allowed_executable, is_forbidden_shell_script,
    },
};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

/// Key in the skill's `config.json` that holds the opt-in live delegate runner switch.
pub const DELEGATE_RUNNER_CONFIG_KEY: &str = "delegate_runner";
const MAX_CONFIGURED_TIMEOUT_MS: u64 = 24 * 60 * 60 * 1000;
const MAX_CONFIGURED_CONCURRENT_RUNS: usize = 64;
const MAX_CONFIGURED_CAPTURE_BYTES: usize = 16 * 1024 * 1024;
const MAX_CONFIGURED_RETAINED_RUNS: usize = 1024;

/// Opt-in live configuration for the daemon's [`SubprocessAgentRunner`]
/// (`delegate_runner` in `config.json`, e.g. `{"enabled": true}`).
///
/// Disabled by default so `POST /v1/delegates` fails closed with
/// `501 runner_unconfigured` unless explicitly enabled. When enabled, invalid limits,
/// unknown provider programs, or non-absolute / batch executable paths fail closed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DelegateRunnerConfig {
    /// Disabled by default. Only JSON `true` wires a live [`SubprocessAgentRunner`].
    pub enabled: bool,
    /// Subprocess runner limits, allowlisted provider names, and explicit executable paths.
    pub runner: SubprocessRunnerConfig,
}

impl DelegateRunnerConfig {
    /// Read the delegate runner switch from a parsed `config.json`. Disabled unless
    /// `delegate_runner.enabled` is JSON `true`. When enabled, invalid bounds, unlisted
    /// programs, or unsafe executable paths fail closed with an error.
    pub fn from_config(config: &Value) -> io::Result<Self> {
        let section = &config[DELEGATE_RUNNER_CONFIG_KEY];
        if section["enabled"] != Value::Bool(true) {
            return Ok(Self::default());
        }
        let mut runner = SubprocessRunnerConfig {
            t3_quota: crate::t3_quota::T3QuotaConfig::from_config(config).ok(),
            ..Default::default()
        };

        if !section["timeout_ms"].is_null() {
            let timeout_ms = section["timeout_ms"]
                .as_u64()
                .filter(|&n| n <= MAX_CONFIGURED_TIMEOUT_MS)
                .ok_or_else(|| {
                    invalid(
                        "delegate_runner.timeout_ms must be an integer in 0..=86400000 (0 = unlimited)",
                    )
                })?;
            runner.timeout_ms = timeout_ms;
        }
        if !section["max_concurrent_runs"].is_null() {
            let cap = section["max_concurrent_runs"]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|&n| (1..=MAX_CONFIGURED_CONCURRENT_RUNS).contains(&n))
                .ok_or_else(|| {
                    invalid("delegate_runner.max_concurrent_runs must be an integer in 1..=64")
                })?;
            runner.max_concurrent_runs = cap;
        }
        if !section["max_capture_bytes"].is_null() {
            let cap = section["max_capture_bytes"]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|&n| (1..=MAX_CONFIGURED_CAPTURE_BYTES).contains(&n))
                .ok_or_else(|| {
                    invalid("delegate_runner.max_capture_bytes must be an integer in 1..=16777216")
                })?;
            runner.max_capture_bytes = cap;
        }
        if !section["max_retained_finished_runs"].is_null() {
            let cap = section["max_retained_finished_runs"]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|&n| n <= MAX_CONFIGURED_RETAINED_RUNS)
                .ok_or_else(|| {
                    invalid(
                        "delegate_runner.max_retained_finished_runs must be an integer in 0..=1024",
                    )
                })?;
            runner.max_retained_finished_runs = cap;
        }
        if !section["child_checkpoint_tokens"].is_null() {
            let tokens = section["child_checkpoint_tokens"]
                .as_u64()
                .filter(|&n| n == 0 || fw_core::child_checkpoint::valid_threshold(n))
                .ok_or_else(|| {
                    invalid(
                        "delegate_runner.child_checkpoint_tokens must be 0 (off) or an integer in 10000..=1000000",
                    )
                })?;
            runner.child_checkpoint_tokens = (tokens > 0).then_some(tokens);
        }
        if !section["allowed_programs"].is_null() {
            let items = section["allowed_programs"].as_array().ok_or_else(|| {
                invalid("delegate_runner.allowed_programs must be an array of provider names")
            })?;
            if items.is_empty() {
                return Err(invalid(
                    "delegate_runner.allowed_programs must not be empty",
                ));
            }
            let mut allowed = Vec::with_capacity(items.len());
            for item in items {
                let name = item.as_str().ok_or_else(|| {
                    invalid("delegate_runner.allowed_programs entries must be strings")
                })?;
                if !DEFAULT_ALLOWED_PROGRAMS.contains(&name) {
                    return Err(invalid(format!(
                        "delegate_runner.allowed_programs contains unsupported provider '{name}'"
                    )));
                }
                if !allowed.iter().any(|existing| existing == name) {
                    allowed.push(name.to_owned());
                }
            }
            runner.allowed_programs = allowed;
        }
        if !section["program_paths"].is_null() {
            let obj = section["program_paths"].as_object().ok_or_else(|| {
                invalid("delegate_runner.program_paths must be an object mapping provider names to absolute paths")
            })?;
            let mut program_paths = BTreeMap::new();
            for (name, val) in obj {
                if !DEFAULT_ALLOWED_PROGRAMS.contains(&name.as_str()) {
                    return Err(invalid(format!(
                        "delegate_runner.program_paths contains unsupported provider '{name}'"
                    )));
                }
                let raw = val.as_str().ok_or_else(|| {
                    invalid(format!(
                        "delegate_runner.program_paths.{name} must be an absolute path string"
                    ))
                })?;
                if raw.trim().is_empty() || raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
                    return Err(invalid(format!(
                        "delegate_runner.program_paths.{name} must be non-empty and free of control characters"
                    )));
                }
                let path = PathBuf::from(raw);
                if !path.is_absolute() {
                    return Err(invalid(format!(
                        "delegate_runner.program_paths.{name} must be an absolute path"
                    )));
                }
                if is_forbidden_shell_script(&path) {
                    return Err(invalid(format!(
                        "delegate_runner.program_paths.{name} must not reference a .cmd/.bat shell script"
                    )));
                }
                program_paths.insert(name.clone(), path);
            }
            runner.program_paths = program_paths;
        }

        Ok(Self {
            enabled: true,
            runner,
        })
    }

    /// Load from `<skill_dir>/config.json`. A missing or unreadable file leaves the
    /// live delegate runner disabled. When `delegate_runner.child_checkpoint_tokens`
    /// is omitted, daemon checkpoint tracking follows the opt-in `child_checkpoint`
    /// module in `<skill_dir>/hooks-config.json`.
    pub fn load(skill_dir: &Path) -> io::Result<Self> {
        let limits = fw_core::json::Limits::default();
        let parsed = verify_dir_no_reparse(skill_dir)
            .and_then(|()| read(&skill_dir.join(CONFIG_FILE), limits.max_bytes))
            .ok()
            .and_then(|b| fw_core::json::parse_strict(&b, limits).ok());
        match parsed {
            Some(config) => {
                let mut loaded = Self::from_config(&config)?;
                if loaded.enabled && config[DELEGATE_RUNNER_CONFIG_KEY]["child_checkpoint_tokens"].is_null() {
                    loaded.runner.child_checkpoint_tokens =
                        enabled_hook_checkpoint_tokens(skill_dir, limits);
                }
                Ok(loaded)
            }
            None => Ok(Self::default()),
        }
    }

    /// Construct a live [`SubprocessAgentRunner`] when `enabled` is `true`, or return
    /// `Ok(None)` when disabled. A zero timeout_ms means unlimited. Fails closed if
    /// max_concurrent_runs is zero or any configured
    /// `program_paths` target cannot be canonicalized to a safe regular executable.
    pub fn build_runner(&self) -> io::Result<Option<Arc<dyn AgentRunner>>> {
        if !self.enabled {
            return Ok(None);
        }
        if self.runner.max_concurrent_runs == 0 {
            return Err(invalid(
                "delegate_runner.max_concurrent_runs must be greater than 0",
            ));
        }
        let mut validated = self.runner.clone();
        let mut canonical_paths = BTreeMap::new();
        for (name, path) in &self.runner.program_paths {
            let canonical = canonicalize_allowed_executable(path)
                .map_err(|e| invalid(format!("delegate_runner.program_paths.{name}: {e}")))?;
            canonical_paths.insert(name.clone(), canonical);
        }
        validated.program_paths = canonical_paths;
        let mut runner = SubprocessAgentRunner::with_config(validated);
        runner.bridge_db = crate::t3_integration::state_path();
        Ok(Some(Arc::new(runner)))
    }
}

/// Returns the checkpoint threshold when `<skill_dir>/hooks-config.json` enables
/// `modules.child_checkpoint` (defaulting to `DEFAULT_CHILD_CHECKPOINT_TOKENS`).
fn enabled_hook_checkpoint_tokens(skill_dir: &Path, limits: fw_core::json::Limits) -> Option<u64> {
    let bytes = verify_dir_no_reparse(skill_dir)
        .and_then(|()| read(&skill_dir.join("hooks-config.json"), limits.max_bytes))
        .ok()?;
    let config = fw_core::json::parse_strict(&bytes, limits).ok()?;
    let module = &config["modules"]["child_checkpoint"];
    if config["enabled"] != Value::Bool(true) || module["enabled"] != Value::Bool(true) {
        return None;
    }
    match module.get("threshold_tokens") {
        None | Some(Value::Null) => {
            Some(fw_core::child_checkpoint::DEFAULT_CHILD_CHECKPOINT_TOKENS)
        }
        Some(raw) => raw
            .as_u64()
            .filter(|&n| fw_core::child_checkpoint::valid_threshold(n)),
    }
}
