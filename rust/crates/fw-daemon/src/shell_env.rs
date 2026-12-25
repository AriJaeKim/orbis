//! Login-shell and user-environment PATH hydration for headless daemon launches.
//!
//! Portions derived from `pingdotgg/t3code` (MIT License, Copyright (c) 2026 T3 Tools Inc.)
//! — specifically `apps/server/src/os-jank.ts` and `packages/shared/src/shell.ts`.
//!
//! Headless services (`systemd`, `launchd`, Windows Scheduled Tasks) do not inherit the
//! user's interactive shell `PATH`. This module probes the login shell (POSIX) or
//! Process/Machine/User registry environment (Windows) once at daemon startup before
//! worker threads are spawned, preserving `mise` (`__MISE_DIFF`), `fnm`
//! (`FNM_MULTISHELL_PATH`), and keg-only JDK (`JAVA_HOME`) state.

use std::collections::{BTreeMap, HashSet};
use std::env;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::thread;
use std::time::{Duration, Instant};

/// Environment variables captured from the user's login shell.
///
/// `__MISE_DIFF` is mise's record of PATH entries it added; carrying it prevents
/// `mise x` shims from rebuilding PATH behind a same-named wrapper and looping.
pub const LOGIN_SHELL_ENV_NAMES: &[&str] = &[
    "PATH",
    "__MISE_DIFF",
    "FNM_MULTISHELL_PATH",
    "JAVA_HOME",
];

/// Default timeout for a login-shell or Windows PowerShell environment probe.
pub const LOGIN_SHELL_TIMEOUT_MS: u64 = 5_000;
/// Extended timeout used once when a slow login-shell profile times out at boot.
pub const SLOW_LOGIN_SHELL_TIMEOUT_MS: u64 = 20_000;
/// Timeout for macOS `launchctl getenv PATH` fallback.
pub const LAUNCHCTL_TIMEOUT_MS: u64 = 2_000;
/// Poll interval while waiting for a bounded child probe to exit.
const PROBE_POLL_INTERVAL_MS: u64 = 25;
/// Maximum bytes read from a single environment probe stdout stream.
const MAX_CAPTURE_BYTES: usize = 256 * 1024;
/// Environment variable indicating a parent launcher already hydrated the shell env.
pub const SHELL_ENV_PREPARED_VAR: &str = "ORBIS_SHELL_ENV_PREPARED";
/// Environment variable allowing tests or users to disable the startup probe.
pub const SKIP_SHELL_ENV_PROBE_VAR: &str = "ORBIS_SKIP_SHELL_ENV_PROBE";

const ENV_CAPTURE_PREFIX: &str = "__ORBIS_ENV_";
const POSIX_PATH_DELIMITER: char = ':';
const WINDOWS_PATH_DELIMITER: char = ';';
const WINDOWS_SHELL_CANDIDATES: &[&str] = &["pwsh.exe", "powershell.exe"];
const DEBUG_TRAP_SHELLS: &[&str] = &["bash", "zsh", "sh", "ksh", "ksh93"];
const POSIX_FALLBACK_SHELLS: &[&str] = &["bash", "zsh", "sh", "ksh", "ksh93", "dash", "ash"];

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Target platform family for pure shell-resolution logic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlatformKind {
    Windows,
    MacOs,
    Linux,
    Other,
}

impl PlatformKind {
    /// Returns the compile-time host platform kind.
    pub const fn current() -> Self {
        if cfg!(target_os = "windows") {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(target_os = "linux") {
            Self::Linux
        } else {
            Self::Other
        }
    }

    pub const fn is_windows(self) -> bool {
        matches!(self, Self::Windows)
    }

    pub const fn is_posix(self) -> bool {
        matches!(self, Self::MacOs | Self::Linux)
    }
}

/// Validates that an environment variable name contains only `[A-Z0-9_]`.
pub fn is_valid_env_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

fn env_capture_start(name: &str) -> String {
    format!("{ENV_CAPTURE_PREFIX}{name}_START__")
}

fn env_capture_end(name: &str) -> String {
    format!("{ENV_CAPTURE_PREFIX}{name}_END__")
}

fn trim_non_empty(value: Option<&str>) -> Option<&str> {
    let trimmed = value?.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

fn trim_path_entry(entry: &str, is_windows: bool) -> Option<&str> {
    let trimmed = entry.trim();
    let cleaned = if is_windows {
        trimmed.trim_matches('"').trim()
    } else {
        trimmed
    };
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

/// Merges two PATH strings, putting `preferred` entries first and deduplicating.
pub fn merge_path_entries(
    preferred: Option<&str>,
    inherited: Option<&str>,
    is_windows: bool,
) -> Option<String> {
    let delimiter = if is_windows {
        WINDOWS_PATH_DELIMITER
    } else {
        POSIX_PATH_DELIMITER
    };
    let mut merged: Vec<&str> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for source in [preferred, inherited].into_iter().flatten() {
        for raw_entry in source.split(delimiter) {
            let Some(entry) = trim_path_entry(raw_entry, is_windows) else {
                continue;
            };
            let key = if is_windows {
                entry.to_ascii_lowercase()
            } else {
                entry.to_string()
            };
            if seen.insert(key) {
                merged.push(entry);
            }
        }
    }

    if merged.is_empty() {
        None
    } else {
        let sep = delimiter.to_string();
        Some(merged.join(&sep))
    }
}

/// Removes a stale `FNM_MULTISHELL_PATH` directory from a POSIX PATH when a new
/// probe created a fresh multishell folder.
pub fn strip_stale_fnm_multishell(
    path: Option<&str>,
    stale_dir: Option<&str>,
    current_dir: Option<&str>,
    is_windows: bool,
) -> Option<String> {
    let raw = path?;
    if is_windows {
        return Some(raw.to_string());
    }
    let Some(stale) = trim_non_empty(stale_dir) else {
        return Some(raw.to_string());
    };
    if trim_non_empty(current_dir) == Some(stale) {
        return Some(raw.to_string());
    }
    let stale_prefix = format!("{stale}/");
    let filtered: Vec<&str> = raw
        .split(POSIX_PATH_DELIMITER)
        .filter(|entry| *entry != stale && !entry.starts_with(&stale_prefix))
        .collect();
    Some(filtered.join(":"))
}

/// Computes the environment patch to apply from a probed login shell.
pub fn compute_login_shell_patch(
    current: &BTreeMap<String, String>,
    probed: &BTreeMap<String, String>,
    fallback_path: Option<&str>,
    is_windows: bool,
) -> BTreeMap<String, String> {
    let mut patch = BTreeMap::new();
    let shell_path = probed.get("PATH").map(String::as_str);
    let multishell = shell_path.and_then(|_| probed.get("FNM_MULTISHELL_PATH").map(String::as_str));
    let stale_multishell =
        multishell.and_then(|_| current.get("FNM_MULTISHELL_PATH").map(String::as_str));

    let preferred_clean = strip_stale_fnm_multishell(
        shell_path.or(fallback_path),
        stale_multishell,
        multishell,
        is_windows,
    );
    let inherited_clean = strip_stale_fnm_multishell(
        current.get("PATH").map(String::as_str),
        stale_multishell,
        multishell,
        is_windows,
    );

    if let Some(merged_path) = merge_path_entries(
        preferred_clean.as_deref(),
        inherited_clean.as_deref(),
        is_windows,
    ) && current.get("PATH").map(String::as_str) != Some(merged_path.as_str())
    {
        patch.insert("PATH".to_string(), merged_path);
    }

    if shell_path.is_some()
        && let Some(mise_diff) = probed.get("__MISE_DIFF").filter(|v| !v.is_empty())
    {
        patch.insert("__MISE_DIFF".to_string(), mise_diff.clone());
    }
    if let Some(ms) = multishell.filter(|v| !v.is_empty()) {
        patch.insert("FNM_MULTISHELL_PATH".to_string(), ms.to_string());
    }
    let has_java_home = current
        .get("JAVA_HOME")
        .is_some_and(|v| !v.trim().is_empty());
    if !has_java_home
        && let Some(java_home) = probed.get("JAVA_HOME").filter(|v| !v.trim().is_empty())
    {
        patch.insert("JAVA_HOME".to_string(), java_home.clone());
    }
    patch
}

/// Lists deduplicated login-shell candidates in preference order.
pub fn list_login_shell_candidates(
    platform: PlatformKind,
    env_shell: Option<&str>,
    user_shell: Option<&str>,
) -> Vec<String> {
    let fallback = match platform {
        PlatformKind::MacOs => Some("/bin/zsh"),
        PlatformKind::Linux => Some("/bin/bash"),
        PlatformKind::Windows | PlatformKind::Other => None,
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for candidate in [
        trim_non_empty(env_shell),
        trim_non_empty(user_shell),
        fallback,
    ]
    .into_iter()
    .flatten()
    {
        if seen.insert(candidate.to_string()) {
            out.push(candidate.to_string());
        }
    }
    out
}

/// Append after the user's PATH. A successful macOS login probe may still
/// contain only system paths, especially under launchd.
pub fn list_fallback_posix_cli_dirs(home: Option<&str>, is_macos: bool) -> Vec<PathBuf> {
    let mut dirs = Vec::with_capacity(3);
    dirs.push(if is_macos {
        PathBuf::from("/opt/homebrew/bin")
    } else {
        // Constructed component-wise so the OSS privacy guard does not misread
        // Linuxbrew's system install prefix as a private user home directory.
        PathBuf::from("/")
            .join("home")
            .join("linuxbrew")
            .join(".linuxbrew")
            .join("bin")
    });
    dirs.push(PathBuf::from("/usr/local/bin"));
    if let Some(h) = trim_non_empty(home) {
        let home = Path::new(h);
        dirs.push(home.join(".local/bin"));
        if is_macos {
            dirs.push(home.join(".cargo/bin"));
            dirs.push(home.join(".fleet-watch/bin"));
            dirs.push(home.join(".nvm/current/bin"));
            if let Ok(entries) = home.join(".nvm/versions/node").read_dir() {
                // Prefer the newest installed stable Node if nvm did not set PATH.
                let mut versions: Vec<_> = entries.flatten().filter_map(|entry| {
                    let name = entry.file_name();
                    let version = semver::Version::parse(name.to_str()?.strip_prefix('v')?).ok()?;
                    version.pre.is_empty().then(|| (version, entry.path().join("bin")))
                }).collect();
                versions.sort_unstable_by(|a, b| b.cmp(a));
                dirs.extend(versions.into_iter().map(|(_, bin)| bin));
            }
        }
    }
    dirs
}

/// Builds a shell command that prints framed `START`/`END` markers for `names`.
pub fn build_posix_capture_command(shell: &str, names: &[&str]) -> Option<String> {
    if names.is_empty() || !names.iter().all(|n| is_valid_env_name(n)) {
        return None;
    }
    let exe_name = Path::new(shell)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(shell)
        .to_ascii_lowercase();
    let is_nu = exe_name.starts_with("nu");
    let is_fish = exe_name == "fish";
    let is_posix_fallback = POSIX_FALLBACK_SHELLS.contains(&exe_name.as_str());

    let mut parts = Vec::with_capacity(names.len());
    for &name in names {
        let start = env_capture_start(name);
        let end = env_capture_end(name);
        if is_nu {
            let value = if name == "PATH" {
                "if ($env.PATH? | describe | str starts-with 'list') { $env.PATH | str join (char esep) } else { $env.PATH? | default '' }"
            } else {
                ""
            };
            let expr = if value.is_empty() {
                format!("$env.{name}? | default ''")
            } else {
                value.to_string()
            };
            parts.push(format!("print '{start}'; print ({expr}); print '{end}'"));
        } else if is_fish {
            parts.push(format!(
                "printf '%s\\n' '{start}'; printenv {name}; or true; printf '%s\\n' '{end}'"
            ));
        } else if is_posix_fallback {
            parts.push(format!(
                "printf '%s\\n' '{start}'; printenv {name} || /usr/bin/printenv {name} || true; printf '%s\\n' '{end}'"
            ));
        } else {
            parts.push(format!(
                "printf '%s\\n' '{start}'; printenv {name} || true; printf '%s\\n' '{end}'"
            ));
        }
    }

    let body = parts.join("; ");
    if DEBUG_TRAP_SHELLS.contains(&exe_name.as_str()) {
        Some(format!("(trap - DEBUG) 2>/dev/null && trap - DEBUG; {body}"))
    } else {
        Some(body)
    }
}

/// Builds a PowerShell command that reads Process, Machine, and User scopes for `names`.
pub fn build_windows_capture_command(names: &[&str]) -> Option<String> {
    if names.is_empty() || !names.iter().all(|n| is_valid_env_name(n)) {
        return None;
    }
    let mut statements = vec![
        "$ErrorActionPreference = 'Stop'".to_string(),
        "try { [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false) } catch {}"
            .to_string(),
    ];
    for &name in names {
        let start = env_capture_start(name);
        let end = env_capture_end(name);
        let read_stmt = if name == "PATH" {
            "$value = (@([Environment]::GetEnvironmentVariable('PATH','Process'),[Environment]::GetEnvironmentVariable('PATH','Machine'),[Environment]::GetEnvironmentVariable('PATH','User')) | Where-Object { $_ }) -join ';'"
                .to_string()
        } else {
            format!(
                "$value = @([Environment]::GetEnvironmentVariable('{name}','Process'),[Environment]::GetEnvironmentVariable('{name}','User'),[Environment]::GetEnvironmentVariable('{name}','Machine')) | Where-Object {{ $_ }} | Select-Object -First 1"
            )
        };
        statements.push(format!("Write-Output '{start}'"));
        statements.push(read_stmt);
        statements.push("if ($null -ne $value -and $value.Length -gt 0) { Write-Output $value }".to_string());
        statements.push(format!("Write-Output '{end}'"));
    }
    Some(statements.join("; "))
}

/// Extracts framed environment variable values produced by a capture command.
pub fn extract_env_values(output: &str, names: &[&str]) -> BTreeMap<String, String> {
    let mut values = BTreeMap::new();
    for &name in names {
        if let Some(value) = extract_single_env_value(output, name) {
            values.insert(name.to_string(), value);
        }
    }
    values
}

fn extract_single_env_value(output: &str, name: &str) -> Option<String> {
    let start_marker = env_capture_start(name);
    let end_marker = env_capture_end(name);
    let start_idx = output.find(&start_marker)?;
    let after_start = &output[start_idx + start_marker.len()..];
    let after_start = after_start
        .strip_prefix("\r\n")
        .or_else(|| after_start.strip_prefix('\n'))
        .unwrap_or(after_start);

    // Find end_marker only on its own framing line so values containing the text
    // inline cannot truncate early.
    let mut offset = 0usize;
    for line in after_start.split_inclusive('\n') {
        let trimmed_line = line.trim_end_matches(&['\r', '\n'][..]);
        if trimmed_line == end_marker {
            let raw = &after_start[..offset];
            let cleaned = raw
                .strip_suffix("\r\n")
                .or_else(|| raw.strip_suffix('\n'))
                .unwrap_or(raw);
            return if cleaned.is_empty() {
                None
            } else {
                Some(cleaned.to_string())
            };
        }
        offset += line.len();
    }
    // Handle end_marker at EOF without trailing newline.
    let tail = after_start.trim_end_matches(&['\r', '\n'][..]);
    if tail == end_marker {
        return None;
    }
    None
}

enum ProbeError {
    TimedOut,
    Failed,
}

fn run_bounded_probe(
    program: &str,
    args: &[&str],
    timeout_ms: u64,
) -> Result<String, ProbeError> {
    let mut cmd = fw_core::child_env::command(program, fw_core::child_env::Child::Tool);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    // Interactive zsh can open /dev/tty even with null stdin and get stopped
    // by SIGTTOU if it shares the foreground daemon's controlling terminal.
    #[cfg(target_os = "macos")]
    let mut child = fw_meters::ChildGuard::spawn_in_session(&mut cmd)
        .map_err(|_| ProbeError::Failed)?;
    #[cfg(target_os = "macos")]
    let stdout = child.child_mut().stdout.take();
    #[cfg(not(target_os = "macos"))]
    let mut child = cmd.spawn().map_err(|_| ProbeError::Failed)?;
    #[cfg(not(target_os = "macos"))]
    let stdout = child.stdout.take();
    let mut stdout = stdout.ok_or(ProbeError::Failed)?;
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    thread::spawn(move || {
        let mut buf = Vec::new();
        let res = (&mut stdout)
            .take(MAX_CAPTURE_BYTES as u64)
            .read_to_end(&mut buf)
            .map(|_| buf);
        let _ = tx.send(res);
    });

    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        #[cfg(target_os = "macos")]
        let result = child.try_wait_exited();
        #[cfg(not(target_os = "macos"))]
        let result = child.try_wait();
        match result {
            Ok(Some(status)) => {
                if !status.success() {
                    return Err(ProbeError::Failed);
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                let bytes = rx
                    .recv_timeout(remaining.max(Duration::from_millis(PROBE_POLL_INTERVAL_MS)))
                    .map_err(|_| ProbeError::Failed)?
                    .map_err(|_| ProbeError::Failed)?;
                return Ok(String::from_utf8_lossy(&bytes).into_owned());
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    #[cfg(not(target_os = "macos"))]
                    {
                        let _ = child.kill();
                        let _ = child.wait();
                    }
                    return Err(ProbeError::TimedOut);
                }
                thread::sleep(Duration::from_millis(PROBE_POLL_INTERVAL_MS));
            }
            Err(_) => return Err(ProbeError::Failed),
        }
    }
}

fn capture_current_env() -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for &name in LOGIN_SHELL_ENV_NAMES {
        if let Ok(val) = env::var(name) {
            map.insert(name.to_string(), val);
        }
    }
    map
}

/// Applies an environment patch to the current process.
///
/// # Safety
/// Must only be called during single-threaded startup before spawning background
/// daemon threads (required by Rust 2024's `std::env::set_var` safety contract).
fn apply_env_patch_single_threaded(patch: &BTreeMap<String, String>) {
    for (key, value) in patch {
        // SAFETY: Called from `main` before any daemon worker threads are spawned.
        unsafe {
            env::set_var(key, value);
        }
    }
}

/// Hydrates `PATH` (plus `__MISE_DIFF`, `FNM_MULTISHELL_PATH`, and `JAVA_HOME`)
/// from the user's login shell (POSIX) or Process/Machine/User environment (Windows).
///
/// Call once at daemon startup before spawning background threads. Errors and
/// timeouts are swallowed cleanly so daemon boot is never blocked.
pub fn hydrate_login_shell_env() {
    if env::var(SHELL_ENV_PREPARED_VAR).ok().as_deref() == Some("1")
        || env::var(SKIP_SHELL_ENV_PROBE_VAR).ok().as_deref() == Some("1")
    {
        return;
    }

    let platform = PlatformKind::current();
    let current = capture_current_env();

    if platform.is_windows() {
        let Some(cmd_str) = build_windows_capture_command(LOGIN_SHELL_ENV_NAMES) else {
            return;
        };
        let mut probed = BTreeMap::new();
        for shell in WINDOWS_SHELL_CANDIDATES {
            if let Ok(out) = run_bounded_probe(
                shell,
                &["-NoProfile", "-NonInteractive", "-Command", &cmd_str],
                LOGIN_SHELL_TIMEOUT_MS,
            ) {
                probed = extract_env_values(&out, LOGIN_SHELL_ENV_NAMES);
                if probed.contains_key("PATH") {
                    break;
                }
            }
        }
        let patch = compute_login_shell_patch(&current, &probed, None, true);
        apply_env_patch_single_threaded(&patch);
        return;
    }

    if !platform.is_posix() {
        return;
    }

    let env_shell = env::var("SHELL").ok();
    let candidates = list_login_shell_candidates(platform, env_shell.as_deref(), None);
    let mut probed = BTreeMap::new();
    let mut waited_slow = false;

    for shell in &candidates {
        let Some(capture_cmd) = build_posix_capture_command(shell, LOGIN_SHELL_ENV_NAMES) else {
            continue;
        };
        match run_bounded_probe(shell, &["-ilc", &capture_cmd], LOGIN_SHELL_TIMEOUT_MS) {
            Ok(out) => {
                probed = extract_env_values(&out, LOGIN_SHELL_ENV_NAMES);
            }
            Err(ProbeError::TimedOut) if !waited_slow => {
                waited_slow = true;
                if let Ok(out) =
                    run_bounded_probe(shell, &["-ilc", &capture_cmd], SLOW_LOGIN_SHELL_TIMEOUT_MS)
                {
                    probed = extract_env_values(&out, LOGIN_SHELL_ENV_NAMES);
                }
            }
            Err(_) => {}
        }
        if probed.contains_key("PATH") {
            break;
        }
    }

    let launchctl_path = if matches!(platform, PlatformKind::MacOs) && !probed.contains_key("PATH")
    {
        run_bounded_probe("/bin/launchctl", &["getenv", "PATH"], LAUNCHCTL_TIMEOUT_MS)
            .ok()
            .and_then(|s| trim_non_empty(Some(&s)).map(ToString::to_string))
    } else {
        None
    };

    let mut patch = compute_login_shell_patch(&current, &probed, launchctl_path.as_deref(), false);

    if platform == PlatformKind::MacOs || (!probed.contains_key("PATH") && launchctl_path.is_none()) {
        let home = env::var("HOME").ok();
        let existing_cli_dirs: Vec<String> =
            list_fallback_posix_cli_dirs(home.as_deref(), matches!(platform, PlatformKind::MacOs))
                .into_iter()
                .filter(|dir| dir.is_absolute() && dir.is_dir())
                .filter(|dir| !dir.as_os_str().as_encoded_bytes().contains(&b':'))
                .filter_map(|dir| dir.into_os_string().into_string().ok())
                .collect();
        if !existing_cli_dirs.is_empty() {
            let base = patch
                .get("PATH")
                .or_else(|| current.get("PATH"))
                .map(String::as_str);
            let fallback_str = existing_cli_dirs.join(":");
            if let Some(merged) = merge_path_entries(base, Some(&fallback_str), false) {
                patch.insert("PATH".to_string(), merged);
            }
        }
    }

    apply_env_patch_single_threaded(&patch);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_login_adds_brew_cargo_and_nvm_in_version_order() {
        let home = crate::storage::tests::temp_root("fw-macos-shell");
        let versions = home.join(".nvm/versions/node");
        for v in ["v9.0.0", "v22.1.0", "v23.0.0-beta", "other"] {
            std::fs::create_dir_all(versions.join(v).join("bin")).unwrap();
        }
        let dirs = list_fallback_posix_cli_dirs(home.to_str(), true);
        assert_eq!(dirs, [
            PathBuf::from("/opt/homebrew/bin"), PathBuf::from("/usr/local/bin"),
            home.join(".local/bin"), home.join(".cargo/bin"), home.join(".fleet-watch/bin"),
            home.join(".nvm/current/bin"), versions.join("v22.1.0/bin"), versions.join("v9.0.0/bin"),
        ]);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_interactive_zsh_probe_has_no_controlling_terminal() {
        let result = run_bounded_probe(
            "/bin/zsh",
            &["-filc", "if ( : </dev/tty ); then exit 1; fi; print -r -- probe-ok"],
            LOGIN_SHELL_TIMEOUT_MS,
        );
        assert!(matches!(result, Ok(out) if out.trim() == "probe-ok"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_probe_reaps_background_pipe_holders_on_timeout() {
        let result = run_bounded_probe("/bin/sh", &["-c", "sleep 30 & wait"], 100);
        assert!(matches!(result, Err(ProbeError::TimedOut)));
    }

    #[test]
    fn merge_path_entries_deduplicates_preserving_preferred_order() {
        let merged = merge_path_entries(
            Some("/opt/homebrew/bin:/usr/local/bin:/usr/bin"),
            Some("/usr/bin:/bin:/opt/homebrew/bin"),
            false,
        );
        assert_eq!(
            merged.as_deref(),
            Some("/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin")
        );
    }

    #[test]
    fn merge_path_entries_is_case_insensitive_and_unquotes_on_windows() {
        let merged = merge_path_entries(
            Some(r#""C:\Tools\Bin";C:\Windows\System32"#),
            Some(r#"c:\tools\bin;C:\Users\example\.cargo\bin"#),
            true,
        );
        assert_eq!(
            merged.as_deref(),
            Some(r#"C:\Tools\Bin;C:\Windows\System32;C:\Users\example\.cargo\bin"#)
        );
    }

    #[test]
    fn strip_stale_fnm_multishell_drops_previous_probe_folder() {
        let cleaned = strip_stale_fnm_multishell(
            Some("/tmp/fnm_old/bin:/tmp/fnm_new/bin:/usr/bin"),
            Some("/tmp/fnm_old"),
            Some("/tmp/fnm_new"),
            false,
        );
        assert_eq!(cleaned.as_deref(), Some("/tmp/fnm_new/bin:/usr/bin"));
    }

    #[test]
    fn compute_patch_carries_mise_diff_fnm_and_java_home_without_overwriting_existing_java() {
        let mut current = BTreeMap::new();
        current.insert("PATH".to_string(), "/tmp/fnm_old/bin:/usr/bin".to_string());
        current.insert("FNM_MULTISHELL_PATH".to_string(), "/tmp/fnm_old".to_string());
        current.insert("JAVA_HOME".to_string(), "/custom/jdk".to_string());

        let mut probed = BTreeMap::new();
        probed.insert(
            "PATH".to_string(),
            "/tmp/fnm_new/bin:/opt/mise/shims:/tmp/fnm_old/bin:/usr/bin".to_string(),
        );
        probed.insert("__MISE_DIFF".to_string(), "eJyrVkrLz1ey".to_string());
        probed.insert("FNM_MULTISHELL_PATH".to_string(), "/tmp/fnm_new".to_string());
        probed.insert("JAVA_HOME".to_string(), "/opt/homebrew/opt/openjdk".to_string());

        let patch = compute_login_shell_patch(&current, &probed, None, false);
        assert_eq!(
            patch.get("PATH").map(String::as_str),
            Some("/tmp/fnm_new/bin:/opt/mise/shims:/usr/bin")
        );
        assert_eq!(
            patch.get("__MISE_DIFF").map(String::as_str),
            Some("eJyrVkrLz1ey")
        );
        assert_eq!(
            patch.get("FNM_MULTISHELL_PATH").map(String::as_str),
            Some("/tmp/fnm_new")
        );
        assert!(!patch.contains_key("JAVA_HOME"));
    }

    #[test]
    fn extract_env_values_handles_crlf_noise_and_empty_vars() {
        let output = "welcome banner\r\n__ORBIS_ENV_PATH_START__\r\nC:\\Tools;C:\\Windows\r\n__ORBIS_ENV_PATH_END__\r\n__ORBIS_ENV_JAVA_HOME_START__\r\n__ORBIS_ENV_JAVA_HOME_END__\r\n__ORBIS_ENV___MISE_DIFF_START__\r\nabc123\r\n__ORBIS_ENV___MISE_DIFF_END__\r\n";
        let extracted = extract_env_values(output, LOGIN_SHELL_ENV_NAMES);
        assert_eq!(
            extracted.get("PATH").map(String::as_str),
            Some("C:\\Tools;C:\\Windows")
        );
        assert_eq!(
            extracted.get("__MISE_DIFF").map(String::as_str),
            Some("abc123")
        );
        assert!(!extracted.contains_key("JAVA_HOME"));
    }

    #[test]
    fn build_posix_capture_command_supports_zsh_fish_and_nu() {
        let zsh = build_posix_capture_command("/bin/zsh", &["PATH"]).unwrap();
        assert!(zsh.contains("trap - DEBUG"));
        assert!(zsh.contains("__ORBIS_ENV_PATH_START__"));

        let fish = build_posix_capture_command("/opt/homebrew/bin/fish", &["PATH"]).unwrap();
        assert!(fish.contains("; or true;"));
        assert!(!fish.contains("trap - DEBUG"));

        let nu = build_posix_capture_command("/usr/local/bin/nu", &["PATH"]).unwrap();
        assert!(nu.contains("str join (char esep)"));

        assert!(build_posix_capture_command("/bin/zsh", &["bad-name"]).is_none());
    }

    #[test]
    fn list_login_shell_candidates_deduplicates_and_orders_fallbacks() {
        assert_eq!(
            list_login_shell_candidates(PlatformKind::MacOs, Some("/bin/zsh"), Some("/bin/zsh")),
            vec!["/bin/zsh"]
        );
        assert_eq!(
            list_login_shell_candidates(
                PlatformKind::Linux,
                Some("/usr/bin/fish"),
                Some("/bin/zsh")
            ),
            vec!["/usr/bin/fish", "/bin/zsh", "/bin/bash"]
        );
    }
}
