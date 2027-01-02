//! Path containment, symlink/reparse checks, bounded reads, and `.git` workspace state.

use super::{
    DEFAULT_REFERENCE_BYTES, GIT_FILE_BYTES, GIT_SEARCH_DEPTH, MAX_DISPATCH_ID_CHARS,
    SHORT_SHA_CHARS,
};
use crate::core_compat::storage::{abspath, read_bytes_bounded, ReadState};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

/// SHA-1 hex length for git commit SHAs.
const GIT_SHA1_HEX_LEN: usize = 40;
/// SHA-256 hex length for git commit SHAs and receipt digests.
const SHA256_HEX_LEN: usize = 64;

pub(super) fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

pub(super) fn is_control_char(ch: char) -> bool {
    let code = ch as u32;
    code < 0x20 || (0x7F..=0x9F).contains(&code)
}

pub(super) fn validate_dispatch_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    (1..=MAX_DISPATCH_ID_CHARS).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
}

pub(super) fn is_full_hex_sha(value: &str) -> bool {
    let len = value.len();
    (len == GIT_SHA1_HEX_LEN || len == SHA256_HEX_LEN)
        && value.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(super) fn is_sha256_hex_lower(value: &str) -> bool {
    value.len() == SHA256_HEX_LEN
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn normalize_path_key(path: &Path) -> String {
    let abs = abspath(path);
    let s = abs.to_string_lossy().replace('\\', "/");
    let trimmed = s.trim_end_matches('/');
    if cfg!(windows) {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed.to_owned()
    }
}

fn is_under_root(path: &Path, root: &Path) -> bool {
    let p = normalize_path_key(path);
    let r = normalize_path_key(root);
    if r.is_empty() {
        return false;
    }
    p == r || (p.len() > r.len() && p.starts_with(&r) && p.as_bytes()[r.len()] == b'/')
}

pub(super) fn most_specific_root<'a>(path: &Path, roots: &'a [PathBuf]) -> Option<&'a PathBuf> {
    roots
        .iter()
        .filter(|root| is_under_root(path, root))
        .max_by_key(|root| normalize_path_key(root).len())
}

pub(super) fn verify_relative_chain_no_reparse(path: &Path, root: &Path) -> io::Result<()> {
    let abs_path = abspath(path);
    let abs_root = abspath(root);
    let Ok(rel) = abs_path.strip_prefix(&abs_root) else {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "path outside reference root",
        ));
    };
    let mut cur = abs_root;
    let components: Vec<Component<'_>> = rel.components().collect();
    if components.is_empty() {
        return Ok(());
    }
    for comp in &components[..components.len().saturating_sub(1)] {
        match comp {
            Component::Normal(seg) => {
                cur.push(seg);
                let meta = fs::symlink_metadata(&cur)?;
                if is_reparse_or_symlink(&meta) || !meta.is_dir() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "redirected or non-directory parent",
                    ));
                }
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid path component",
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn read_under_roots(path: &Path, roots: &[PathBuf], limit: usize) -> Option<Vec<u8>> {
    let root = most_specific_root(path, roots)?;
    verify_relative_chain_no_reparse(path, root).ok()?;
    let (bytes, state) = read_bytes_bounded(path, Some(root), limit);
    if state == ReadState::Ok {
        bytes
    } else {
        None
    }
}

fn read_small_text(path: &Path, roots: &[PathBuf]) -> Option<String> {
    let bytes = read_under_roots(path, roots, GIT_FILE_BYTES)?;
    String::from_utf8(bytes).ok().map(|s| s.trim().to_owned())
}

/// The checked-out branch of the repository holding `cwd`, read without the `git` CLI.
/// The whole volume is in scope because a linked worktree keeps its `HEAD` elsewhere.
pub(crate) fn git_branch(cwd: &str) -> Option<String> {
    let volume = Path::new(cwd).ancestors().last()?.to_path_buf();
    let (branch, _) = read_git_state(cwd, &[volume], DEFAULT_REFERENCE_BYTES)?;
    Some(branch).filter(|branch| branch != "detached")
}

pub(super) fn read_git_state(
    cwd: &str,
    roots: &[PathBuf],
    ref_limit: usize,
) -> Option<(String, String)> {
    let cwd = cwd.trim();
    if cwd.is_empty() {
        return None;
    }
    let start = abspath(Path::new(cwd));
    let _ = most_specific_root(&start, roots)?;
    let mut folder = start;
    let mut dot_git: Option<PathBuf> = None;
    for _ in 0..GIT_SEARCH_DEPTH {
        let candidate = folder.join(".git");
        if most_specific_root(&candidate, roots).is_some() && candidate.exists() {
            dot_git = Some(candidate);
            break;
        }
        let parent = folder.parent()?;
        if parent == folder {
            return None;
        }
        folder = parent.to_path_buf();
    }
    let dot = dot_git?;
    let gitdir = if dot.is_file() {
        let pointer = read_small_text(&dot, roots)?;
        let raw_dir = pointer.strip_prefix("gitdir:")?.trim();
        let p = PathBuf::from(raw_dir);
        if p.is_absolute() {
            p
        } else {
            folder.join(p)
        }
    } else {
        dot
    };
    let head = read_small_text(&gitdir.join("HEAD"), roots)?;
    let Some(raw_ref) = head.strip_prefix("ref:") else {
        let short: String = head.chars().take(SHORT_SHA_CHARS).collect();
        return Some(("detached".to_owned(), short));
    };
    let ref_name = raw_ref.trim();
    let branch = ref_name
        .strip_prefix("refs/heads/")
        .unwrap_or(ref_name)
        .to_owned();
    let common = {
        let commondir_file = gitdir.join("commondir");
        if commondir_file.is_file() {
            if let Some(rel) = read_small_text(&commondir_file, roots) {
                let p = PathBuf::from(rel);
                if p.is_absolute() { p } else { gitdir.join(p) }
            } else {
                gitdir.clone()
            }
        } else {
            gitdir.clone()
        }
    };
    for base in [&gitdir, &common] {
        if let Some(sha) = read_small_text(&base.join(ref_name), roots) {
            let short: String = sha.chars().take(SHORT_SHA_CHARS).collect();
            return Some((branch, short));
        }
    }
    if let Some(packed_bytes) = read_under_roots(&common.join("packed-refs"), roots, ref_limit) {
        if let Ok(packed) = String::from_utf8(packed_bytes) {
            for line in packed.lines() {
                if let Some((sha, name)) = line.split_once(' ') {
                    if name.trim() == ref_name {
                        let short: String = sha.chars().take(SHORT_SHA_CHARS).collect();
                        return Some((branch, short));
                    }
                }
            }
        }
    }
    Some((branch, "unknown".to_owned()))
}
