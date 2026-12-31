//! Shared executable and Fleet Watch path resolution.
use fw_core::daemon_fs::is_reparse_or_symlink;
use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
};

pub(crate) fn default_fw_dir() -> Option<PathBuf> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .or_else(|| std::env::var_os("HOME"))?;
    Some(PathBuf::from(home).join(".fleet-watch"))
}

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

pub(crate) fn strip_windows_verbatim_prefix(path: PathBuf) -> PathBuf {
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

pub(crate) fn canonical_regular_file(path: &Path) -> Option<PathBuf> {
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
pub(crate) fn resolve_exe_in_path(program: &str, path_var: Option<&OsStr>) -> Option<PathBuf> {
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
pub(crate) fn extract_npm_shim_rel_script(contents: &str) -> Option<&str> {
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
pub(crate) fn resolve_npm_cmd_shim(
    cmd_path: &Path,
    path_var: &OsStr,
) -> Option<(PathBuf, PathBuf)> {
    const MAX_SHIM_BYTES: usize = 8192;
    let buf = fw_core::daemon_fs::read(cmd_path, MAX_SHIM_BYTES).ok()?;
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

#[cfg(target_os = "macos")]
pub(crate) fn macos_linked_cli(dir: &Path, program: &str) -> Option<PathBuf> {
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
