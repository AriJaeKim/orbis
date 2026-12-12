//! Visibility rules only narrow the permissions of the calling subsystem.
#![forbid(unsafe_code)]
use crate::{
    http::{Head, Response, error, json_response},
    storage,
    workspace_routes::is_windows_device_name,
};
use fw_core::file_policy::{FileAccessDecision, FilePolicy};
use serde::Deserialize;
use serde_json::json;
use std::{
    fs, io,
    path::{Component, Path, PathBuf},
};

pub(crate) const MAX_BODY_BYTES: usize = 64 * 1024;
const MAX_RULES: usize = 256;
const MAX_PATH_BYTES: usize = 4096;
const MAX_PATTERN_BYTES: usize = 128;
const FILE: &str = "file-policy.json";

fn fold(s: &str) -> String {
    if cfg!(windows) {
        s.to_uppercase()
    } else {
        s.to_owned()
    }
}

fn segment(s: &str) -> bool {
    !s.is_empty()
        && !s.contains(['/', '\\', ':', '*', '?'])
        && !s.chars().any(char::is_control)
        && !s.ends_with(['.', ' '])
        && !is_windows_device_name(s)
}

fn absolute(raw: &str) -> Option<PathBuf> {
    if raw.len() > MAX_PATH_BYTES || raw.trim() != raw {
        return None;
    }
    let raw = if cfg!(windows) {
        raw.strip_prefix(r"\\?\").unwrap_or(raw)
    } else {
        raw
    };
    let path = PathBuf::from(raw.replace('\\', "/"));
    if !path.is_absolute()
        || path.components().any(|c| match c {
            Component::Normal(s) => !s.to_str().is_some_and(segment),
            Component::RootDir => false,
            Component::Prefix(p) => !matches!(p.kind(), std::path::Prefix::Disk(_)),
            _ => true,
        })
    {
        return None;
    }
    Some(path)
}

fn key(p: &Path) -> PathBuf {
    PathBuf::from(fold(&p.to_string_lossy()))
}

fn existing_root(path: &Path) -> bool {
    storage::verify_dir_no_reparse(path).is_ok() && path.is_dir()
}

fn valid(p: &FilePolicy) -> bool {
    p.allowed_roots.len() + p.blocked_paths.len() + p.blocked_globs.len() <= MAX_RULES
        && p.allowed_roots.iter().all(|s| absolute(s).is_some())
        && p.blocked_paths.iter().all(|s| {
            s.len() <= MAX_PATH_BYTES && s.trim() == s && (segment(s) || absolute(s).is_some())
        })
        && p.blocked_globs.iter().all(|s| {
            !s.is_empty()
                && s.trim() == s
                && s.len() <= MAX_PATTERN_BYTES
                && !s.contains(['/', '\\', ':', '?'])
                && !s.chars().any(char::is_control)
        })
}

// '*' consumes zero or more bytes within one component. No recursive backtracking.
fn matches_pattern(name: &str, pattern: &str) -> bool {
    let mut rest = name;
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(last) = parts.next_back() else {
        return name == first;
    };
    let Some(mid) = rest.strip_prefix(first).and_then(|s| s.strip_suffix(last)) else {
        return false;
    };
    rest = mid;
    for part in parts {
        let Some((_, tail)) = rest.split_once(part) else {
            return false;
        };
        rest = tail;
    }
    true
}

pub(crate) fn active(p: &FilePolicy) -> bool {
    !p.allowed_roots.is_empty() || !p.blocked_paths.is_empty() || !p.blocked_globs.is_empty()
}

pub(crate) fn visible_path(path: &Path, policy: &FilePolicy) -> bool {
    !active(policy) || evaluate(path, policy).allowed
}

// Previously indexed results can have relative or redacted paths. Under a
// restriction these cannot prove membership in an allowed directory.
pub(crate) fn visible_hit(path: &str, policy: &FilePolicy) -> bool {
    visible_path(Path::new(path), policy)
}

pub(crate) fn evaluate(path: &Path, p: &FilePolicy) -> FileAccessDecision {
    let deny = |reason, rule: Option<&String>| FileAccessDecision {
        allowed: false,
        reason,
        matched_rule: rule.cloned(),
    };
    if !cfg!(windows) && path.as_os_str().as_encoded_bytes().contains(&b'\\') {
        return deny("invalid_path", None);
    }
    let Some(path) = path.to_str().and_then(absolute) else {
        return deny("invalid_path", None);
    };
    let target = key(&path);
    let names = target
        .components()
        .filter_map(|c| match c {
            Component::Normal(n) => n.to_str(),
            _ => None,
        })
        .collect::<Vec<_>>();
    for rule in &p.blocked_paths {
        if absolute(rule).map_or_else(
            || names.contains(&fold(rule).as_str()),
            |a| target.starts_with(key(&a)),
        ) {
            return deny("blocked_path", Some(rule));
        }
    }
    for rule in &p.blocked_globs {
        let pattern = fold(rule);
        if names.iter().any(|n| matches_pattern(n, &pattern)) {
            return deny("blocked_pattern", Some(rule));
        }
    }
    let root = p
        .allowed_roots
        .iter()
        .find(|r| absolute(r).is_some_and(|a| target.starts_with(key(&a)) && existing_root(&a)));
    if root.is_none() && !p.allowed_roots.is_empty() {
        return deny("outside_allowed_roots", None);
    }
    if path.parent().is_some() && storage::verify_parent_no_reparse(&path).is_err() {
        return deny("unsafe_path", None);
    }
    match fs::symlink_metadata(&path) {
        Ok(m) if !storage::is_reparse_or_symlink(&m) && (m.is_file() || m.is_dir()) => {
            if !fs::canonicalize(&path)
                .ok()
                .and_then(|a| a.to_str().and_then(absolute))
                .is_some_and(|a| key(&a) == target)
            {
                return deny("path_alias", None);
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        _ => return deny("unsafe_path", None),
    }
    FileAccessDecision {
        allowed: true,
        reason: "allowed",
        matched_rule: root.cloned(),
    }
}

pub(crate) fn load(dir: Option<&Path>) -> io::Result<FilePolicy> {
    let Some(dir) = dir else {
        return Ok(FilePolicy::default());
    };
    storage::verify_dir_no_reparse(dir)?;
    let path = dir.join(FILE);
    if !storage::regular_exists_no_follow(&path)? {
        return Ok(FilePolicy::default());
    }
    decode(&storage::read(&path, MAX_BODY_BYTES)?)
        .ok_or_else(|| storage::invalid("invalid file policy"))
}

fn decode(bytes: &[u8]) -> Option<FilePolicy> {
    serde_json::from_slice(bytes).ok().filter(valid)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Check {
    path: String,
}

pub(crate) fn respond(head: &Head<'_>, dir: Option<&Path>, check: bool) -> Response {
    let Some(dir) = dir else {
        return error(503, "file_policy_unavailable");
    };
    if !check && head.method == "POST" {
        let Some(p) = decode(head.body) else {
            return error(400, "invalid_file_policy");
        };
        if !p
            .allowed_roots
            .iter()
            .all(|s| absolute(s).is_some_and(|a| existing_root(&a)))
        {
            return error(400, "invalid_file_policy");
        }
        if storage::ensure_dir_no_reparse(dir)
            .and_then(|()| storage::atomic(&dir.join(FILE), head.body, None))
            .is_err()
        {
            return error(503, "file_policy_unavailable");
        }
        return json_response(200, &json!(p));
    }
    let Ok(p) = load(Some(dir)) else {
        return error(503, "file_policy_unavailable");
    };
    if check {
        let Ok(c) = serde_json::from_slice::<Check>(head.body) else {
            return error(400, "invalid_path");
        };
        return json_response(200, &json!(evaluate(Path::new(&c.path), &p)));
    }
    json_response(200, &json!(p))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn empty_policy_preserves_native_names() {
        assert!(visible_path(
            Path::new("12:34:56.txt"),
            &FilePolicy::default()
        ));
    }

    #[test]
    fn boundaries_and_denials() {
        let root = storage::tests::temp_root("visibility");
        let mut p = FilePolicy {
            allowed_roots: vec![root.display().to_string()],
            blocked_paths: vec!["vault".into()],
            blocked_globs: vec!["*.env".into(), "*.jks".into(), "id_rsa*".into()],
        };
        assert!(valid(&p));
        assert!(evaluate(&root.join("public.txt"), &p).allowed);
        for file in ["vault/note", "a.env", "a.jks", "id_rsa.pub", "a/../b"] {
            assert!(!evaluate(&root.join(file), &p).allowed, "{file}");
        }
        #[cfg(windows)]
        assert!(!evaluate(&root.join("VAULT/note"), &p).allowed);
        assert_eq!(
            evaluate(&root.with_extension("other"), &p).reason,
            "outside_allowed_roots"
        );
        p.allowed_roots = vec!["relative".into()];
        assert!(!valid(&p));
        p.allowed_roots.clear();
        p.blocked_globs = vec!["*".into(); MAX_RULES + 1];
        assert!(!valid(&p));
    }
    #[test]
    fn redirects_are_denied() {
        let f = storage::tests::RedirectFixture::new("file-policy-link");
        assert!(!evaluate(&f.link.join("note"), &FilePolicy::default()).allowed);
    }
}
