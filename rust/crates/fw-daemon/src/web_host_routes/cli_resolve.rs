//! CLI executable, npm shim, workspace and `agy` command resolution for prompt runners.

use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ResolvedCliTarget {
    /// Direct native executable (e.g. `claude.exe` or Unix binary).
    Direct(PathBuf),
    /// Standard Windows npm `.cmd` shim resolved directly to `(node_exe, entry_js)`
    /// so `cmd.exe` is not needed.
    #[cfg(windows)]
    NodeScript { node_exe: PathBuf, script: PathBuf },
    /// Fallback Windows batch wrapper invoked via `cmd.exe` with prompt
    /// passed strictly via stdin.
    #[cfg(windows)]
    CmdShim(PathBuf),
}

pub(super) fn strip_windows_verbatim_prefix(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let s = path.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path
}

pub(super) fn canonical_regular_file(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let meta = fs::symlink_metadata(path).ok()?;
    if is_reparse_or_symlink(&meta) || !meta.is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return None;
        }
    }
    let canonical = fs::canonicalize(path).ok()?;
    let canon_meta = fs::metadata(&canonical).ok()?;
    if !canon_meta.is_file() {
        return None;
    }
    Some(strip_windows_verbatim_prefix(canonical))
}

#[cfg(windows)]
pub(super) fn resolve_exe_in_path(program: &str, path_var: Option<&OsStr>) -> Option<PathBuf> {
    let path_var = path_var?;
    let exe_name = if program
        .rsplit_once('.')
        .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("exe"))
    {
        program.to_owned()
    } else {
        format!("{program}.exe")
    };
    for dir in std::env::split_paths(path_var) {
        if dir.as_os_str().is_empty() || !dir.is_absolute() {
            continue;
        }
        if let Some(canonical) = canonical_regular_file(&dir.join(&exe_name)) {
            return Some(canonical);
        }
    }
    None
}

#[cfg(windows)]
pub(super) fn extract_npm_shim_rel_script(contents: &str) -> Option<&str> {
    let marker = "\"%dp0%\\";
    for line in contents.lines() {
        let lower = line.to_ascii_lowercase();
        if !lower.contains("\"%_prog%\"") {
            continue;
        }
        let Some(pos) = lower.find(marker) else {
            continue;
        };
        let rest = &line[pos + marker.len()..];
        let Some(end) = rest.find('"') else {
            continue;
        };
        let after_quote = rest[end + 1..].trim();
        if after_quote != "%*" {
            continue;
        }
        let rel = &rest[..end];
        if rel.is_empty()
            || rel.starts_with('\\')
            || rel.starts_with('/')
            || rel.contains(':')
            || rel.contains("..")
            || rel.bytes().any(|b| b < 0x20 || b"\"&|<>^%!".contains(&b))
        {
            continue;
        }
        let Some((_, ext)) = rel.rsplit_once('.') else {
            continue;
        };
        if matches!(ext.to_ascii_lowercase().as_str(), "js" | "mjs" | "cjs") {
            return Some(rel);
        }
    }
    None
}

#[cfg(windows)]
pub(super) fn resolve_npm_cmd_shim(cmd_path: &Path, path_var: &OsStr) -> Option<(PathBuf, PathBuf)> {
    let mut buf = Vec::new();
    let file = OpenOptions::new().read(true).open(cmd_path).ok()?;
    file.take(8193).read_to_end(&mut buf).ok()?;
    if buf.len() > 8192 {
        return None;
    }
    let text = std::str::from_utf8(&buf).ok()?;
    let rel_script = extract_npm_shim_rel_script(text)?;
    let cmd_dir = cmd_path.parent()?;
    let script_candidate = cmd_dir.join(rel_script);
    let script = canonical_regular_file(&script_candidate)?;
    let canon_dir = strip_windows_verbatim_prefix(fs::canonicalize(cmd_dir).ok()?);
    if !script.starts_with(&canon_dir) {
        return None;
    }
    let node_exe = canonical_regular_file(&cmd_dir.join("node.exe"))
        .or_else(|| resolve_exe_in_path("node", Some(path_var)))?;
    Some((node_exe, script))
}

#[cfg(windows)]
pub(super) fn cmd_shim_command(cmd_path: &Path, args: &[String]) -> Result<Command, PromptError> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    crate::windows_spawn::batch_command(cmd_path, &args).map_err(|err| {
        if err.kind() == std::io::ErrorKind::InvalidInput {
            PromptError::InvalidInput("invalid path or arguments for CLI shim".into())
        } else {
            PromptError::Unavailable("cli_shell_unavailable".into())
        }
    })
}

#[cfg(target_os = "macos")]
pub(super) fn macos_linked_cli(dir: &Path, program: &str) -> Option<PathBuf> {
    // Homebrew and global npm installs expose symlinks from prefix/bin.
    // Restrict targets to the same installation, never arbitrary redirects.
    if dir.file_name()? != "bin" {
        return None;
    }
    let link = dir.join(program);
    if !link.is_symlink() {
        return None;
    }
    let prefix = dir.canonicalize().ok()?.parent()?.to_path_buf();
    let target = link.canonicalize().ok()?;
    let relative = target.strip_prefix(&prefix).ok()?;
    let brew = matches!(prefix.to_str(), Some("/opt/homebrew" | "/usr/local"));
    if relative.starts_with("lib/node_modules")
        || (brew && (relative.starts_with("Cellar") || relative.starts_with("Caskroom")))
        || (program == "claude" && relative.starts_with("share/claude/versions"))
    {
        return canonical_regular_file(&target);
    }
    None
}

/// Resolve an allowlisted CLI binary across trusted absolute `PATH` entries.
/// On Windows, prefers `.exe` in each directory before `.cmd` or `.bat` shims.
pub(crate) fn resolve_cli_target(
    program: &str,
    path_var: Option<&OsStr>,
) -> Option<ResolvedCliTarget> {
    let path_var = path_var?;
    if program.is_empty()
        || program.contains('/')
        || program.contains('\\')
        || program.contains("..")
    {
        return None;
    }

    for dir in std::env::split_paths(path_var) {
        if dir.as_os_str().is_empty() || !dir.is_absolute() {
            continue;
        }
        #[cfg(windows)]
        {
            if let Some(exe) = canonical_regular_file(&dir.join(format!("{program}.exe"))) {
                return Some(ResolvedCliTarget::Direct(exe));
            }
            if let Some(cmd) = canonical_regular_file(&dir.join(format!("{program}.cmd"))) {
                if let Some((node_exe, script)) = resolve_npm_cmd_shim(&cmd, path_var) {
                    return Some(ResolvedCliTarget::NodeScript { node_exe, script });
                }
                return Some(ResolvedCliTarget::CmdShim(cmd));
            }
            if let Some(bat) = canonical_regular_file(&dir.join(format!("{program}.bat"))) {
                return Some(ResolvedCliTarget::CmdShim(bat));
            }
        }
        #[cfg(not(windows))]
        {
            if let Some(exe) = canonical_regular_file(&dir.join(program)) {
                return Some(ResolvedCliTarget::Direct(exe));
            }
            #[cfg(target_os = "macos")]
            if let Some(exe) = macos_linked_cli(&dir, program) {
                return Some(ResolvedCliTarget::Direct(exe));
            }
        }
    }
    None
}

pub(super) const AGY_DEFAULT_MODEL: &str = "gemini-4-neon";
pub(super) const AGY_PRINT_TIMEOUT_MARGIN_SECS: u64 = 8;
pub(super) const AGY_MIN_PRINT_TIMEOUT_SECS: u64 = 10;

pub(super) fn default_user_home_dir() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .or_else(|| std::env::var_os("HOME"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

pub(super) fn is_existing_dir(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path.is_absolute()
        && !has_parent_dir_component(path)
        && fs::metadata(path).is_ok_and(|meta| meta.is_dir())
}

/// Deterministic resolver backing [`resolve_cli_workspace_dir`]:
/// (a) `env_val` (`FW_WORKSPACE_DIR`) if set to an existing non-reparse absolute directory,
/// (b) `<user_home>/Documents` if it exists and is a directory,
/// (c) `<user_home>` if it exists and is a directory.
pub(crate) fn resolve_cli_workspace_dir_from(
    env_val: Option<&OsStr>,
    user_home: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(raw) = env_val.filter(|v| !v.is_empty()) {
        let lossy = raw.to_string_lossy();
        if !lossy.trim().is_empty() {
            let candidate = Path::new(raw);
            if candidate.is_absolute() && validate_dir_path(candidate).is_ok() {
                return Some(candidate.to_path_buf());
            }
        }
    }

    if let Some(home) = user_home.filter(|p| is_existing_dir(p)) {
        let docs = home.join("Documents");
        if is_existing_dir(&docs) {
            return Some(docs);
        }
        return Some(home.to_path_buf());
    }

    None
}

/// Resolve the working directory for spawned CLI prompt runners (`agy`, `claude`, `codex`,
/// `gemini`) so background service runs never inherit `System32`:
/// (a) `FW_WORKSPACE_DIR` if set to an existing non-reparse directory,
/// (b) `<user_home>/Documents` if it exists and is a directory,
/// (c) `<user_home>` if it exists and is a directory.
pub(crate) fn resolve_cli_workspace_dir() -> Option<PathBuf> {
    let env_dir = std::env::var_os(CLI_WORKSPACE_DIR_ENV);
    let user_home = default_user_home_dir();
    resolve_cli_workspace_dir_from(env_dir.as_deref(), user_home.as_deref())
}

pub(super) fn find_agy_executable(path_var: Option<&OsStr>, allow_default_location: bool) -> Option<PathBuf> {
    if let Some(ResolvedCliTarget::Direct(exe)) = resolve_cli_target("agy", path_var) {
        return Some(exe);
    }
    #[cfg(windows)]
    if allow_default_location {
        let local_app_data = std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                default_user_home_dir().map(|h| h.join("AppData").join("Local"))
            });
        if let Some(base) = local_app_data {
            let candidate = base.join("agy").join("bin").join("agy.exe");
            if let Some(canon) = canonical_regular_file(&candidate) {
                return Some(canon);
            }
        }
    }
    let _ = allow_default_location;
    None
}

/// Check whether `home_dir/.gemini/antigravity-cli/antigravity-oauth-token` is a non-empty regular
/// file (rejecting symlinks/reparse points) and return its modification timestamp.
pub(super) fn agy_home_token_mtime(home_dir: &Path) -> Option<std::time::SystemTime> {
    let token_path = home_dir
        .join(".gemini")
        .join("antigravity-cli")
        .join("antigravity-oauth-token");
    let meta = fs::symlink_metadata(&token_path).ok()?;
    if is_reparse_or_symlink(&meta) || !meta.is_file() || meta.len() == 0 {
        return None;
    }
    Some(meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH))
}

/// Locate an authenticated Antigravity OAuth token home:
/// 1. Standalone `~/.agy` home (`~/.agy/.gemini/antigravity-cli/antigravity-oauth-token`),
/// 2. Standalone user home (`~/.gemini/antigravity-cli/antigravity-oauth-token`),
/// 3. Fallback to newest T3 provider home (`~/.t3/userdata/providers/antigravity/*/usage-home`).
pub(crate) fn find_authenticated_agy_home(user_home: Option<&Path>) -> Option<PathBuf> {
    let home = user_home?;

    let standalone_agy_home = home.join(".agy");
    if let Ok(meta) = fs::symlink_metadata(&standalone_agy_home)
        && !is_reparse_or_symlink(&meta)
        && meta.is_dir()
        && agy_home_token_mtime(&standalone_agy_home).is_some()
    {
        return Some(standalone_agy_home);
    }

    if agy_home_token_mtime(home).is_some() {
        return Some(home.to_path_buf());
    }

    let providers_dir = home
        .join(".t3")
        .join("userdata")
        .join("providers")
        .join("antigravity");
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    if let Ok(entries) = fs::read_dir(&providers_dir) {
        for entry in entries.flatten() {
            let usage_home = entry.path().join("usage-home");
            if let Some(mtime) = agy_home_token_mtime(&usage_home)
                && best.as_ref().is_none_or(|(prev, _)| mtime > *prev)
            {
                best = Some((mtime, usage_home));
            }
        }
    }
    best.map(|(_, usage_home)| usage_home)
}

pub(super) fn normalize_agy_effort(raw: Option<&str>) -> Option<&'static str> {
    match raw?.trim().to_ascii_lowercase().as_str() {
        "low" => Some("low"),
        "medium" => Some("medium"),
        "high" => Some("high"),
        "xhigh" | "max" => Some("xhigh"),
        _ => None,
    }
}

#[cfg(test)]
pub(crate) fn build_agy_command_args(
    request: &ResolvedPromptRequest,
    timeout: Duration,
) -> Result<(Vec<String>, String), PromptError> {
    build_agy_command_args_for_mode(request, timeout, false)
}

pub(crate) fn build_agy_command_args_for_mode(
    request: &ResolvedPromptRequest,
    timeout: Duration,
    stream_json: bool,
) -> Result<(Vec<String>, String), PromptError> {
    let validated_model = validate_cli_prompt_and_model(request)?;
    let mut model = validated_model.unwrap_or_else(|| AGY_DEFAULT_MODEL.to_owned());
    let mut effort = normalize_agy_effort(request.effort.as_deref());

    let lower = model.to_ascii_lowercase();
    for (suffix, eff) in [
        ("-xhigh", "xhigh"),
        ("-medium", "medium"),
        ("-high", "high"),
        ("-low", "low"),
    ] {
        if lower.ends_with(suffix) && model.len() > suffix.len() {
            model.truncate(model.len() - suffix.len());
            if effort.is_none() {
                effort = Some(eff);
            }
            break;
        }
    }

    let agy_ceiling = cli_activity_hard_ceiling(timeout);
    let print_timeout_s = agy_ceiling
        .as_secs()
        .saturating_sub(AGY_PRINT_TIMEOUT_MARGIN_SECS)
        .max(AGY_MIN_PRINT_TIMEOUT_SECS);
    let mut args = vec![
        "--output-format".to_owned(),
        if stream_json {
            "stream-json".to_owned()
        } else {
            "json".to_owned()
        },
        "--disable-slash-commands".to_owned(),
        "--mode".to_owned(),
        "auto".to_owned(),
        "--print-timeout".to_owned(),
        format!("{print_timeout_s}s"),
        "--model".to_owned(),
        model.clone(),
    ];
    if let Some(eff) = effort {
        args.push("--effort".to_owned());
        args.push(eff.to_owned());
    }
    let effective_prompt = cli_prompt_with_image_names(request)?;
    args.push(format!("--print={effective_prompt}"));
    Ok((args, model))
}

pub(crate) fn parse_agy_json_reply(stdout: &str) -> Result<String, PromptError> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Err(PromptError::Backend(AGY_EMPTY_OUTPUT.into()));
    }
    let parsed: Value = serde_json::from_str(trimmed)
        .or_else(|_| {
            trimmed
                .lines()
                .rev()
                .map(str::trim)
                .find(|line| line.starts_with('{'))
                .ok_or_else(|| serde_json::Error::io(io::Error::new(io::ErrorKind::InvalidData, "no json")))
                .and_then(serde_json::from_str)
        })
        .map_err(|_| PromptError::Backend("agy_bad_json".into()))?;
    let Some(outer_obj) = parsed.as_object() else {
        return Err(PromptError::Backend("agy_bad_json".into()));
    };
    let obj = outer_obj
        .get("result")
        .and_then(Value::as_object)
        .unwrap_or(outer_obj);
    if let Some(status) = obj.get("status").and_then(Value::as_str)
        && !status.eq_ignore_ascii_case("SUCCESS")
        && !status.eq_ignore_ascii_case("OK")
    {
        let short: String = status.to_ascii_lowercase().chars().take(24).collect();
        return Err(PromptError::Backend(format!("agy_status_{short}")));
    }
    let raw_reply = ["response", "result", "text", "output", "content"]
        .iter()
        .find_map(|key| obj.get(*key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()))
        .or_else(|| {
            obj.get("message")
                .and_then(Value::as_object)
                .and_then(|m| m.get("content"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .ok_or_else(|| PromptError::Backend(AGY_EMPTY_REPLY.into()))?;
    Ok(secrets::redact_string(raw_reply))
}
