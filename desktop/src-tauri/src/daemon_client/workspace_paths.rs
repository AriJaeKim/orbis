//! Map an absolute path from a transcript onto a configured workspace root. Text matching only:
//! nothing here touches the file, and the daemon still applies its own file policy.
use super::{invalid, DaemonClientError};
use std::collections::BTreeMap;
use std::path::Path;

/// The daemon serves this one file outside the workspace roots.
const ARCHITECTURE_MAP: &str = ".fleet-watch/ARCHITECTURE_MAP.md";
const UNNAMED_ROOT: &str = "workspace";

/// The `workspace_roots` of `config.json`, named as `WorkspaceRoots::from_config` names them.
pub(super) struct Roots {
    by_name: BTreeMap<String, String>,
    /// `<home>/.fleet-watch/ARCHITECTURE_MAP.md`, when a home folder is known.
    map: Option<String>,
}

fn has_drive(path: &str) -> bool {
    matches!(path.as_bytes(), [d, b':', b'/', ..] if d.is_ascii_alphabetic())
}

fn slashed(path: &str) -> String {
    let path = path.replace('\\', "/");
    let path = path.strip_prefix("//?/").unwrap_or(&path);
    path.to_owned()
}

fn absolute(path: &str) -> bool {
    path.starts_with('/') || has_drive(path)
}

/// Windows paths ignore ASCII case; Unix paths do not.
fn same(a: &str, b: &str) -> bool {
    if has_drive(&format!("{a}/")) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

/// The part of `path` below `root`, matched on whole components.
fn below<'a>(root: &str, path: &'a str) -> Option<&'a str> {
    let head = path.get(..root.len())?;
    let rest = path[root.len()..].strip_prefix('/')?;
    same(root, head).then_some(rest)
}

impl Roots {
    /// `None` when no roots are configured: only the daemon knows its default root.
    pub(super) fn from_config(
        config: &serde_json::Value,
        skill: &Path,
        home: Option<&Path>,
    ) -> Option<Self> {
        use serde_json::Value;
        let resolve = |raw: &str| {
            let raw = slashed(raw.trim());
            let path = if absolute(&raw) {
                raw
            } else {
                slashed(&skill.join(raw).to_string_lossy())
            };
            path.trim_end_matches('/').to_owned()
        };
        let by_name = match config.get("workspace_roots") {
            None | Some(Value::Null) => return None,
            Some(Value::Object(map)) => map
                .iter()
                .filter_map(|(name, raw)| Some((name.trim().to_owned(), resolve(raw.as_str()?))))
                .collect(),
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(|raw| {
                    let path = resolve(raw.as_str()?);
                    let name = path.rsplit('/').next().unwrap_or_default().trim();
                    let unnamed = name.is_empty() || name.ends_with(':');
                    let name = if unnamed { UNNAMED_ROOT } else { name };
                    Some((name.to_owned(), path))
                })
                .collect(),
            Some(_) => BTreeMap::new(),
        };
        let map = home.map(|home| slashed(&home.join(ARCHITECTURE_MAP).to_string_lossy()));
        Some(Self { by_name, map })
    }

    pub(super) fn configured() -> Option<Self> {
        use crate::runner::{home_dir, process_env, skill_dir};
        let skill = skill_dir(&process_env).ok()?;
        let config = crate::read_config(&skill).ok()??;
        Self::from_config(&config, &skill, home_dir(&process_env).as_deref())
    }
}

/// Split a checked reference into the `root` and `path` the daemon route takes.
pub(super) fn locate(
    value: &str,
    roots: Option<&Roots>,
) -> Result<(String, String), DaemonClientError> {
    if let Some((root, path)) = value
        .strip_prefix("workspace://")
        .and_then(|rest| rest.split_once('/'))
    {
        return Ok((root.to_owned(), path.to_owned()));
    }
    let as_given = || Ok((String::new(), value.to_owned()));
    let path = slashed(value);
    let Some(roots) = roots.filter(|_| absolute(&path)) else {
        return as_given();
    };
    if roots.map.as_deref().is_some_and(|map| same(map, &path)) {
        return as_given();
    }
    let (_, name, rest) = roots
        .by_name
        .iter()
        .filter_map(|(name, root)| Some((root.len(), name, below(root, &path)?)))
        .max_by_key(|(length, ..)| *length)
        .ok_or_else(invalid)?;
    let parts: Vec<&str> = rest
        .split('/')
        .filter(|part| !matches!(*part, "" | "."))
        .collect();
    // The daemon refuses hidden and stream names in an absolute path. Naming the root must not
    // get around that.
    if parts.is_empty() || parts.iter().any(|p| p.starts_with('.') || p.contains(':')) {
        return Err(invalid());
    }
    Ok((name.clone(), parts.join("/")))
}
