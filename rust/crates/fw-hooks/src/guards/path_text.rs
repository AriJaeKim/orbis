//! Compare file paths as text, for Windows and POSIX, without reading the disk.
#![forbid(unsafe_code)]

use super::Checked;
use super::Failure::Invalid;

fn drive_absolute(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'/' | b'\\')
}

pub(crate) fn windows_prefix(path: &str) -> bool {
    !path.starts_with('/') || path.starts_with("//")
}

// Normalize as text, without consulting the host filesystem or crossing a volume root.
pub(crate) fn normalized_tail(path: &str, windows: bool) -> String {
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    if windows {
        parts = parts
            .into_iter()
            .map(|s| s.trim_end_matches(['.', ' ']))
            .filter(|s| !s.is_empty())
            .collect();
    }
    parts.join("/")
}

fn windows_root(path: &str) -> Option<(String, &str)> {
    let mut p = path;
    if let Some(tail) = p.strip_prefix("//?/").or_else(|| p.strip_prefix("//./")) {
        p = tail;
        if p.get(..4)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("UNC/"))
        {
            return share_root(&p[4..]);
        }
    }
    if let Some(share) = p.strip_prefix("//") {
        return share_root(share);
    }
    if drive_absolute(p) {
        return Some((p[..2].to_owned(), &p[3..]));
    }
    let b = p.as_bytes();
    if b.first() == Some(&b'/')
        && b.get(1).is_some_and(u8::is_ascii_alphabetic)
        && matches!(b.get(2), None | Some(b'/'))
    {
        return Some((format!("{}:", b[1] as char), p.get(3..).unwrap_or("")));
    }
    None
}

fn share_root(path: &str) -> Option<(String, &str)> {
    let (host, rest) = path.split_once('/')?;
    let (share, tail) = rest.split_once('/').unwrap_or((rest, ""));
    if host.is_empty() || share.is_empty() || matches!(share, "." | "..") {
        return None;
    }
    Some((format!("//{host}/{share}"), tail))
}

pub(super) fn absolute(path: &str, windows: bool) -> Option<String> {
    if !windows {
        return path
            .starts_with('/')
            .then(|| format!("/{}", normalized_tail(path, false)));
    }
    let p = path.replace('\\', "/");
    let (root, tail) = windows_root(&p)?;
    Some(caseless::default_case_fold_str(&format!(
        "{root}/{}",
        normalized_tail(tail, true)
    )))
}

pub fn candidate(path: &str, cwd: Option<&str>, windows: bool) -> Checked<Option<String>> {
    if windows && path.as_bytes().get(1) == Some(&b':') && !drive_absolute(path) {
        return Err(Invalid);
    }
    if let Some(p) = absolute(path, windows) {
        return Ok(Some(p));
    }
    if windows && path.starts_with(r"\\") {
        return Err(Invalid);
    }
    if absolute(path, !windows).is_some() {
        return Ok(None);
    }
    let cwd = cwd
        .filter(|s| !s.is_empty() && !s.contains('\0'))
        .ok_or(Invalid)?;
    let Some(base) = absolute(cwd, windows) else {
        return if absolute(cwd, !windows).is_some() {
            Ok(None)
        } else {
            Err(Invalid)
        };
    };
    let joined = if windows && path.starts_with('\\') {
        let (root, _) = windows_root(&base).ok_or(Invalid)?;
        format!("{root}{path}")
    } else {
        format!("{}/{path}", base.trim_end_matches('/'))
    };
    absolute(&joined, windows).map(Some).ok_or(Invalid)
}

fn under_root(target: &str, root: &str) -> bool {
    target
        .strip_prefix(root.trim_end_matches('/'))
        .is_some_and(|rest| rest.starts_with('/'))
}

pub(crate) fn in_workspace(path: &str, cwd: &str) -> Checked<bool> {
    let windows = windows_prefix(cwd);
    let root = absolute(cwd, windows).ok_or(Invalid)?;
    if windows {
        let bytes = path.as_bytes();
        let first_sep = bytes.first().is_some_and(|b| matches!(b, b'/' | b'\\'));
        let second_sep = bytes.get(1).is_some_and(|b| matches!(b, b'/' | b'\\'));
        if first_sep && second_sep {
            let target = absolute(path, true).ok_or(Invalid)?;
            return Ok(under_root(&target, &root));
        }
        if first_sep {
            let (vol, _) = windows_root(&root).ok_or(Invalid)?;
            let joined = format!("{vol}{path}");
            let volume_target = absolute(&joined, true).ok_or(Invalid)?;
            if under_root(&volume_target, &root) {
                return Ok(true);
            }
            if path.starts_with('/') {
                if let Some(msys_target) = absolute(path, true) {
                    return Ok(under_root(&msys_target, &root));
                }
            }
            return Ok(false);
        }
    }
    let Some(target) = candidate(path, Some(cwd), windows)? else {
        return Ok(false);
    };
    Ok(under_root(&target, &root))
}
