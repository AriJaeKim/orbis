//! Visibility rules only narrow the permissions of the calling subsystem.
#![forbid(unsafe_code)]
use crate::{storage, workspace_routes::is_windows_device_name};
use fw_core::file_policy::{FileAccessDecision, FilePolicy, Mode};
use fw_http_proto::{Head, Response, error, json_response};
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
    if cfg!(any(windows, target_os = "macos")) {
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

fn existing_root(path: &Path) -> io::Result<bool> {
    if path.parent().is_some() {
        storage::verify_parent_no_reparse(path)?;
    }
    match fs::symlink_metadata(path) {
        Ok(m) => Ok(!storage::is_reparse_or_symlink(&m) && (m.is_dir() || m.is_file())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn valid_pattern(s: &str) -> bool {
    !s.is_empty()
        && s.trim() == s
        && s.len() <= MAX_PATTERN_BYTES
        && !s.contains(['/', '\\', ':', '?'])
        && !s.chars().any(char::is_control)
}

fn valid(p: &FilePolicy) -> bool {
    p.allowed_roots.len()
        + p.blocked_paths.len()
        + p.blocked_globs.len()
        + p.project_exclusions.len()
        <= MAX_RULES
        && p.allowed_roots.iter().all(|s| absolute(s).is_some())
        && p.blocked_paths.iter().all(|s| {
            s.len() <= MAX_PATH_BYTES && s.trim() == s && (segment(s) || absolute(s).is_some())
        })
        && p.blocked_globs.iter().all(|s| valid_pattern(s))
        && p.project_exclusions
            .iter()
            .all(|r| absolute(&r.root).is_some() && valid_pattern(&r.pattern))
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
    match p.mode {
        Mode::Specific => true,
        Mode::Exclusions => {
            !p.blocked_paths.is_empty()
                || !p.blocked_globs.is_empty()
                || !p.project_exclusions.is_empty()
        }
        Mode::FullAccess => false,
    }
}

pub(crate) fn visible_path(path: &Path, policy: &FilePolicy) -> bool {
    try_visible_path(path, policy).unwrap_or(false)
}

fn try_visible_path(path: &Path, policy: &FilePolicy) -> io::Result<bool> {
    // Unrestricted, relative index identifiers are not filesystem paths.
    // Absolute paths still need the same safety checks as the path tester.
    if !active(policy) && !path.is_absolute() {
        return Ok(!path.components().any(|c| c == Component::ParentDir));
    }
    Ok(try_evaluate(path, policy)?.allowed)
}

mod disclosure;
pub(crate) use disclosure::{Disclosure, index_visible, registered_roots};

pub(crate) fn evaluate(path: &Path, p: &FilePolicy) -> FileAccessDecision {
    try_evaluate(path, p).unwrap_or(FileAccessDecision {
        mode: p.mode,
        allowed: false,
        reason: "unsafe_path",
        matched_rule: None,
    })
}

// Readers fail closed on I/O errors. A destructive sync must roll back instead.
fn try_evaluate(path: &Path, p: &FilePolicy) -> io::Result<FileAccessDecision> {
    let deny = |reason, rule: Option<&String>| {
        Ok(FileAccessDecision {
            mode: p.mode,
            allowed: false,
            reason,
            matched_rule: rule.cloned(),
        })
    };
    if p.mode == Mode::Specific && p.allowed_roots.is_empty() {
        return deny("mode:specific (no allowed folders)", None);
    }
    if !cfg!(windows) && path.as_os_str().as_encoded_bytes().contains(&b'\\') {
        return deny("invalid_path", None);
    }
    let Some(path) = path.to_str().and_then(absolute) else {
        return deny("invalid_path", None);
    };
    let target = key(&path);
    if p.mode != Mode::FullAccess {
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
        for rule in &p.project_exclusions {
            let Some(base) = absolute(&rule.root) else {
                return deny("invalid_project", None);
            };
            if let Ok(relative) = target.strip_prefix(key(&base)) {
                let pattern = fold(&rule.pattern);
                if relative
                    .iter()
                    .any(|n| matches_pattern(&n.to_string_lossy(), &pattern))
                {
                    return Ok(FileAccessDecision {
                        mode: p.mode,
                        allowed: false,
                        reason: "project_exclusion",
                        matched_rule: Some(format!("{} / {}", rule.root, rule.pattern)),
                    });
                }
            }
        }
    }
    let mut root = None;
    if p.mode == Mode::Specific {
        // Never expand a grant by folding names on case-sensitive volumes.
        for rule in &p.allowed_roots {
            if let Some(base) = absolute(rule)
                && path.starts_with(&base)
                && existing_root(&base)?
            {
                root = Some(rule);
                break;
            }
        }
        if root.is_none() {
            return deny("outside_allowed_roots", None);
        }
    }
    if path.parent().is_some() {
        storage::verify_parent_no_reparse(&path)?;
    }
    match fs::symlink_metadata(&path) {
        Ok(m) if !storage::is_reparse_or_symlink(&m) && (m.is_file() || m.is_dir()) => {
            if !fs::canonicalize(&path)?
                .to_str()
                .and_then(absolute)
                .is_some_and(|a| key(&a) == target)
            {
                return deny("path_alias", None);
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e),
        Ok(_) => return deny("unsafe_path", None),
    }
    Ok(FileAccessDecision {
        mode: p.mode,
        allowed: true,
        reason: match p.mode {
            Mode::Specific => "allowed_root",
            Mode::Exclusions => "no_exclusion_matched",
            Mode::FullAccess => "mode:full_access",
        },
        matched_rule: root.cloned(),
    })
}

/// A policy replaced during a personal scan must not authorize disclosure.
pub(crate) fn revision(dir: Option<&Path>) -> io::Result<Option<storage::FileStamp>> {
    let Some(dir) = dir else { return Ok(None) };
    storage::verify_dir_no_reparse(dir)?;
    let path = dir.join(FILE);
    if !storage::regular_exists_no_follow(&path)? {
        return Ok(None);
    }
    storage::file_stamp(&path)
        .map(Some)
        .ok_or_else(|| storage::invalid("file policy changed during scan"))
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
    // Serde also accepts positional arrays for structs. Require a JSON object.
    if bytes.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return None;
    }
    // A strict legacy shape prevents null, duplicate or unknown modes from
    // falling back to a more permissive default.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Legacy {
        allowed_roots: Vec<String>,
        blocked_paths: Vec<String>,
        blocked_globs: Vec<String>,
    }
    let policy = serde_json::from_slice::<FilePolicy>(bytes)
        .or_else(|_| {
            serde_json::from_slice::<Legacy>(bytes).map(|old| FilePolicy {
                mode: if old.allowed_roots.is_empty() {
                    Mode::Exclusions
                } else {
                    Mode::Specific
                },
                allowed_roots: old.allowed_roots,
                blocked_paths: old.blocked_paths,
                blocked_globs: old.blocked_globs,
                ..Default::default()
            })
        })
        .ok()?;
    valid(&policy).then_some(policy)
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
        if p.mode == Mode::Specific
            && !p
                .allowed_roots
                .iter()
                .all(|s| absolute(s).is_some_and(|a| existing_root(&a).unwrap_or(false)))
        {
            return error(400, "invalid_file_policy");
        }
        let bytes = serde_json::to_vec(&p).expect("serializable policy");
        if bytes.len() > MAX_BODY_BYTES {
            return error(413, "invalid_file_policy");
        }
        if storage::ensure_dir_no_reparse(dir)
            .and_then(|()| storage::atomic(&dir.join(FILE), &bytes, None))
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

pub(crate) const RULES_ACCESS: crate::agent_rules::Visibility = crate::agent_rules::Visibility {
    load,
    visible: visible_path,
};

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
            mode: Mode::Specific,
            project_exclusions: vec![],
            allowed_roots: vec![root.display().to_string()],
            blocked_paths: vec!["vault".into()],
            blocked_globs: vec!["*.env".into(), "*.jks".into(), "id_rsa*".into()],
        };
        assert!(valid(&p));
        assert!(evaluate(&root.join("public.txt"), &p).allowed);
        for file in ["vault/note", "a.env", "a.jks", "id_rsa.pub", "a/../b"] {
            assert!(!evaluate(&root.join(file), &p).allowed, "{file}");
        }
        #[cfg(any(windows, target_os = "macos"))]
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
    fn legacy_and_corrupt_modes() {
        let root = storage::tests::temp_root("mode-migration");
        let mut old = json!({"allowed_roots":[],"blocked_paths":[],"blocked_globs":[]});
        let parse = |v: &serde_json::Value| decode(v.to_string().as_bytes());
        assert_eq!(parse(&old).unwrap().mode, Mode::Exclusions);
        old["allowed_roots"] = json!([root]);
        assert_eq!(parse(&old).unwrap().mode, Mode::Specific);
        for bad in [json!(null), json!("full"), json!(false)] {
            old["mode"] = bad;
            assert!(parse(&old).is_none());
        }
        assert!(decode(br#"{"mode":"specific","mode":"full_access","allowed_roots":[],"blocked_paths":[],"blocked_globs":[]}"#).is_none());
        assert!(decode(br#"{"mode":"full_access"}"#).is_none());
        assert!(decode(br#"["full_access",[],[],[],[]]"#).is_none());
    }

    #[test]
    fn explicit_modes_and_scoped_denials() {
        let root = storage::tests::temp_root("policy-modes");
        let project = root.join("project");
        fs::create_dir(&project).unwrap();
        let file = project.join("public.txt");
        fs::write(&file, "ok").unwrap();
        let mut p = decode(
            json!({
                "mode":"specific","allowed_roots":[],"blocked_paths":["private"],
                "blocked_globs":["*.env"],"project_exclusions":[{"root":project,"pattern":"*.key"}]
            })
            .to_string()
            .as_bytes(),
        )
        .unwrap();
        assert!(active(&p));
        assert_eq!(
            evaluate(&file, &p).reason,
            "mode:specific (no allowed folders)"
        );
        assert!(!visible_path(Path::new("unknown"), &p));
        p.allowed_roots.push(file.display().to_string());
        assert!(visible_path(&file, &p));
        assert!(!visible_path(&root, &p));
        p.allowed_roots = vec![root.display().to_string()];
        for mode in [Mode::Specific, Mode::Exclusions] {
            p.mode = mode;
            assert!(!visible_path(&project.join("private"), &p));
            assert!(!visible_path(&project.join("secret.env"), &p));
            assert_eq!(
                evaluate(&project.join("a.key"), &p).reason,
                "project_exclusion"
            );
            assert!(visible_path(&root.join("a.key"), &p));
        }
        p.allowed_roots = vec![project.display().to_string()];
        assert!(visible_path(&root, &p));
        p.mode = Mode::FullAccess;
        assert!(!active(&p));
        for path in [
            root,
            project.join("private"),
            project.join("secret.env"),
            project.join("a.key"),
        ] {
            assert!(evaluate(&path, &p).allowed);
        }
        assert!(!evaluate(&project.join("../a"), &p).allowed);
    }

    #[test]
    fn redirects_are_denied() {
        let f = storage::tests::RedirectFixture::new("file-policy-link");
        for mode in [Mode::FullAccess, Mode::Exclusions, Mode::Specific] {
            let policy = FilePolicy {
                mode,
                allowed_roots: vec![f.root.display().to_string()],
                ..Default::default()
            };
            assert!(!evaluate(&f.link.join("note"), &policy).allowed);
            assert!(!evaluate(&f.link, &policy).allowed);
            assert!(!visible_path(&f.link.join("note"), &policy));
        }
    }
}
