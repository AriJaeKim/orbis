//! Bounded JSON object reader and double-read settled source snapshots (`mcp_sources.py` parity).

use super::atomic_io::{read_bytes_bounded, ReadState};
use super::paths::resolve_path;
use super::{MCP_MAX_BYTES, SOURCE_NAMES};
use crate::core_compat::json::{parse_strict, JsonLimits, NonFinitePolicy};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io;
use std::path::Path;

/// Bounded JSON object read with SHA-256 byte digest (`mcp_sources.read_file`).
pub fn read_json_object(
    path: &Path,
    root: Option<&Path>,
    preserve_nonfinite: bool,
) -> (Option<Value>, ReadState, Option<String>) {
    let (raw_opt, state) = read_bytes_bounded(path, root, MCP_MAX_BYTES);
    let Some(raw) = raw_opt else {
        return (None, state, None);
    };
    let mut hasher = Sha256::new();
    hasher.update(&raw);
    let digest = format!("{:x}", hasher.finalize());

    let limits = JsonLimits {
        max_bytes: MCP_MAX_BYTES,
        max_depth: 128,
        allow_bom: false,
        reject_duplicate_keys: true,
        non_finite: if preserve_nonfinite {
            NonFinitePolicy::Preserve
        } else {
            NonFinitePolicy::Null
        },
        max_int_digits: None,
        reject_out_of_range_ints: false,
    };
    match parse_strict(&raw, limits) {
        Ok(v) if v.is_object() => (Some(v), ReadState::Ok, Some(digest)),
        _ => (None, ReadState::Malformed, Some(digest)),
    }
}

pub struct SourceSnapshot {
    pub claude: Option<Value>,
    pub status: Option<Value>,
    pub claude_state: ReadState,
    pub status_state: ReadState,
    pub stable: bool,
}

/// Exact parity with `mcp_sources.snapshot(skill_root)`.
pub fn snapshot_sources(skill_root: &Path) -> Result<SourceSnapshot, io::Error> {
    if !skill_root.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "absolute configured skill root required",
        ));
    }
    let root = match resolve_path(skill_root) {
        Ok(r) if r.is_dir() => r,
        _ => {
            return Ok(SourceSnapshot {
                claude: None,
                status: None,
                claude_state: ReadState::Unreadable,
                status_state: ReadState::Unreadable,
                stable: false,
            });
        }
    };

    let mut pending: Vec<&'static str> = SOURCE_NAMES.to_vec();
    let mut settled: HashMap<&'static str, (Option<Value>, ReadState, Option<String>)> =
        HashMap::new();

    for _attempt in 0..2 {
        let mut first = HashMap::new();
        for &name in &pending {
            let p = root.join("daemon").join(name);
            first.insert(name, read_json_object(&p, Some(&root), true));
        }
        let mut second = HashMap::new();
        for &name in &pending {
            let f_state = first[name].1;
            if matches!(f_state, ReadState::Unreadable | ReadState::UnsafePath) {
                second.insert(
                    name,
                    (first[name].0.clone(), f_state, first[name].2.clone()),
                );
            } else {
                let p = root.join("daemon").join(name);
                second.insert(name, read_json_object(&p, Some(&root), true));
            }
        }
        for &name in &pending {
            let (_, fs, ref fd) = first[name];
            let (_, ss, ref sd) = second[name];
            if fs == ss && fd == sd && ss != ReadState::ChangedDuringRead {
                settled.insert(name, second.remove(name).unwrap());
            }
        }
        pending.retain(|name| !settled.contains_key(name));
        if pending.is_empty() {
            break;
        }
    }
    for &name in &pending {
        settled.insert(name, (None, ReadState::ChangedDuringRead, None));
    }

    let (claude_val, claude_state, _) = settled.remove("claude_meter.json").unwrap();
    let (status_val, status_state, _) = settled.remove("status.json").unwrap();
    Ok(SourceSnapshot {
        claude: if claude_state == ReadState::Ok {
            claude_val
        } else {
            None
        },
        status: if status_state == ReadState::Ok {
            status_val
        } else {
            None
        },
        claude_state,
        status_state,
        stable: pending.is_empty(),
    })
}
