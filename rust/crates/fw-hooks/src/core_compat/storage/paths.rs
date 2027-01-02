//! Path resolution, root containment, Windows device-path checks, and component validation.

use regex::Regex;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

/// Check that a prospective leaf is either absent or a regular non-reparse file.
/// Allows symlinks/junctions on ancestor directories (e.g. linked skill directories).
pub fn check_leaf_regular(path: &Path) -> io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if !meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a regular file",
            ));
        }
    }
    Ok(())
}

/// Expand a leading `~` or `~/` or `~\` using `USERPROFILE` / `HOME`.
pub fn expand_user(raw: &str) -> PathBuf {
    if raw == "~" {
        if let Some(home) = home_dir() {
            return home;
        }
    } else if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        if let Some(home) = home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(raw)
}

fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME").map(PathBuf::from)
    }
}

/// Return an absolute path without resolving symlinks/junctions (matching Python `os.path.abspath`).
pub fn abspath(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let mut out = PathBuf::new();
    for comp in joined.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Canonicalize a path and strip Windows verbatim `\\?\` prefix for ordinary drive paths
/// so display paths and root comparisons match Python `Path.resolve()`.
pub fn resolve_path(path: &Path) -> io::Result<PathBuf> {
    let canon = fs::canonicalize(path)?;
    Ok(strip_verbatim_prefix(canon))
}

#[cfg(windows)]
fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    if let Some(s) = path.to_str() {
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            let b = rest.as_bytes();
            if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\' {
                return PathBuf::from(rest);
            }
        }
    }
    path
}

#[cfg(not(windows))]
fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    path
}

pub(crate) fn is_windows_device_path(path: &Path) -> bool {
    if !cfg!(windows) {
        return false;
    }
    static VOL_RE: OnceLock<Regex> = OnceLock::new();
    let vol_re = VOL_RE.get_or_init(|| {
        Regex::new(r"^volume\{[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}\}\\[^\\]").unwrap()
    });
    let mut name = path.to_string_lossy().replace('/', "\\").to_lowercase();
    if let Some(rest) = name.strip_prefix(r"\\?\") {
        let rest_owned = rest.to_owned();
        if let Some(unc) = rest_owned.strip_prefix(r"unc\") {
            name = format!(r"\\{unc}");
        } else {
            let b = rest_owned.as_bytes();
            let drive = b.len() >= 3 && b[0].is_ascii_lowercase() && b[1] == b':' && b[2] == b'\\';
            if !drive && !vol_re.is_match(&rest_owned) {
                return true;
            }
            name = rest_owned;
        }
    }
    if name.starts_with(r"\\.\") || name.starts_with(r"\??\") {
        return true;
    }
    if let Some(rest) = name.strip_prefix(r"\\") {
        let mut parts = rest.split('\\');
        let _server = parts.next();
        if let Some(share) = parts.next() {
            let trimmed = share.trim_end_matches([' ', '.']);
            if trimmed == "pipe" || trimmed == "mailslot" {
                return true;
            }
        }
    }
    let basename = name.rsplit('\\').next().unwrap_or("");
    let before_colon = basename.split(':').next().unwrap_or("");
    let leaf = before_colon
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches(' ');
    if matches!(leaf, "con" | "prn" | "aux" | "nul" | "conin$" | "conout$") {
        return true;
    }
    for prefix in ["com", "lpt"] {
        if let Some(suffix) = leaf.strip_prefix(prefix) {
            if matches!(
                suffix,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            ) {
                return true;
            }
        }
    }
    false
}

pub(crate) fn path_eq_for_root(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    {
        a.to_string_lossy()
            .replace('/', "\\")
            .eq_ignore_ascii_case(&b.to_string_lossy().replace('/', "\\"))
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

pub(crate) fn safe_under_root(path: &Path, root: &Path) -> bool {
    let mut cur: Option<&Path> = Some(path);
    while let Some(part) = cur {
        let is_root = path_eq_for_root(part, root);
        match fs::symlink_metadata(part) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return false;
                }
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
                    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                        return false;
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if is_root {
                    return false;
                }
            }
            Err(_) => return false,
        }
        if is_root {
            return true;
        }
        cur = part.parent();
    }
    false
}

pub(super) fn validate_component(name: &str) -> io::Result<()> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.chars().any(|c| matches!(c, '/' | '\\' | ':' | '\0'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid gate storage component",
        ));
    }
    Ok(())
}

pub(super) fn validate_directory_path(path: &Path) -> io::Result<()> {
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "gate storage requires an absolute directory",
        ));
    }
    Ok(())
}
