//! In-app editor API for the shared agent rules and their harness projections.
//!
//! `GET /v1/agent-rules` returns `~/.fleet-watch/SHARED_AGENT_RULES.md`, its SHA-256
//! and the sync state of the generated Gemini, Claude and Codex files.
//! `PUT` replaces the rules atomically (optimistic `base_sha256` check), then runs the
//! canonical `tools/sync_global_agent_rules.py` renderer and publishes verified outputs.
//! The path is fixed server-side; callers cannot name a file.
#![forbid(unsafe_code)]

mod sync;
mod tier0;
#[cfg(test)]
mod tier0_tests;

use crate::storage::{self, atomic_private_local, lock, regular_exists_no_follow};
use fw_http_proto::{Head, Response, SCHEMA_VERSION, error, error_with_allow, json_response};
use serde::Deserialize;
use serde_json::json;
use std::{io, path::Path};
use sync::{SyncRun, digest, harness_status, run_sync_script};

pub(crate) const PATH: &str = "/v1/agent-rules";
pub(crate) const MAX_RULES_BYTES: usize = 256 * 1024;
// A single JSON string can expand to six bytes per input byte (a Unicode escape).
pub(crate) const MAX_BODY_BYTES: usize = MAX_RULES_BYTES * 6 + 256;
const RULES_FILE: &str = "SHARED_AGENT_RULES.md";
const WRITE_LOCK_FILE: &str = "agent-rules.lock";
const SHA256_HEX_LEN: usize = 64;
const ALLOW: &str = "GET, HEAD, PUT";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Update {
    content: String,
    base_sha256: String,
}

struct Rules {
    content: String,
    sha256: String,
}

fn read_local(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    storage::verify_local_path(path, false)?;
    // The handle check compares a verbatim DOS path. Format it lexically:
    // canonicalizing here could bless a junction swapped in after policy checks.
    #[cfg(windows)]
    let verbatim = {
        let mut name = std::ffi::OsString::from(r"\\?\");
        name.push(std::path::absolute(path)?);
        name
    };
    #[cfg(windows)]
    let path = Path::new(&verbatim);
    storage::read_bounded(storage::open_local_file(path)?, limit)
}

fn read_rules(path: &Path) -> io::Result<Rules> {
    let bytes = read_local(path, MAX_RULES_BYTES)?;
    let sha256 = digest(&bytes);
    let content =
        String::from_utf8(bytes).map_err(|_| crate::storage::invalid("rules are not UTF-8"))?;
    Ok(Rules { content, sha256 })
}

fn state(fw_dir: &Path, rules: &Rules, sync: Option<SyncRun>) -> Response {
    let harnesses = harness_status(fw_dir, rules, sync.as_ref());
    let tiered = tier0::split_rules(&rules.content);
    let preservation = tier0::verify_tier0_preservation(&rules.content, &tiered);
    let result = sync.map(|run| {
        let verified = harnesses.iter().all(|h| h.status == "in_sync");
        let error = run
            .err()
            .or_else(|| (!verified).then_some("Harness verification failed"));
        json!({"ok": error.is_none(), "error": error, "source_sha256": rules.sha256})
    });
    json_response(
        200,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "path": fw_dir.join(RULES_FILE).to_string_lossy().replace('\\', "/"),
            "content": rules.content,
            "sha256": rules.sha256,
            "bytes": rules.content.len(),
            "max_bytes": MAX_RULES_BYTES,
            "tiers": tiered.summary_json(&preservation),
            "harnesses": harnesses,
            "sync": result,
        }),
    )
}

// The editor never accepts a path. Use the workspace file policy even in
// full-access mode so aliases, redirects and unsafe ancestors stay blocked.
type Policy = fw_core::file_policy::FilePolicy;
#[derive(Clone, Copy)]
pub(crate) struct Visibility {
    pub load: fn(Option<&Path>) -> io::Result<Policy>,
    pub visible: fn(&Path, &Policy) -> bool,
}
fn policy_allows(
    access: Visibility,
    fw_dir: &Path,
    policy_dir: Option<&Path>,
    write: bool,
) -> Result<(), Response> {
    let Some(dir) = policy_dir.filter(|dir| dir.is_dir()) else {
        return Err(error(503, "file_policy_unavailable"));
    };
    let policy = (access.load)(Some(dir)).map_err(|_| error(503, "file_policy_unavailable"))?;
    let Some(home) = fw_dir
        .parent()
        .filter(|_| fw_dir.is_absolute() && fw_dir.ends_with(".fleet-watch"))
    else {
        return Err(error(503, "agent_rules_unavailable"));
    };
    let check = |path: &Path| {
        if !(access.visible)(path, &policy) || regular_exists_no_follow(path).is_err() {
            return Err(error(403, "file_policy_blocked"));
        }
        Ok(())
    };
    check(&fw_dir.join(RULES_FILE))?;
    for (_, rel) in sync::HARNESS_TARGETS {
        check(&home.join(rel))?;
    }
    if write {
        check(&fw_dir.join(WRITE_LOCK_FILE))?;
        check(&fw_dir.join(sync::SYNC_SCRIPT))?;
    }
    Ok(())
}

fn valid_update(update: &Update) -> Result<(), Response> {
    if update.content.len() > MAX_RULES_BYTES {
        return Err(error(413, "agent_rules_too_large"));
    }
    if update
        .content
        .trim_start_matches('\u{feff}')
        .trim()
        .is_empty()
    {
        return Err(error(400, "agent_rules_empty"));
    }
    if update.content.contains('\0') {
        return Err(error(400, "agent_rules_invalid"));
    }
    let base = &update.base_sha256;
    if base.len() != SHA256_HEX_LEN || !base.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(error(400, "invalid_base_sha256"));
    }
    Ok(())
}

/// Write under the lock, then sync. `sync` is injected so tests never touch real harness files.
fn write_rules(
    fw_dir: &Path,
    update: &Update,
    sync: impl FnOnce(&Path, &str) -> SyncRun,
) -> Response {
    let path = fw_dir.join(RULES_FILE);
    let _guard = match lock(&fw_dir.join(WRITE_LOCK_FILE)) {
        Ok(Some(guard)) => guard,
        Ok(None) => return error(409, "agent_rules_busy"),
        Err(_) => return error(503, "agent_rules_unavailable"),
    };
    let current = match read_rules(&path) {
        Ok(rules) => rules,
        Err(_) => return error(503, "agent_rules_unavailable"),
    };
    if !current.sha256.eq_ignore_ascii_case(&update.base_sha256) {
        return json_response(
            409,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "error": {"code": "agent_rules_changed"},
                "sha256": current.sha256,
            }),
        );
    }
    if current.content != update.content
        && atomic_private_local(&path, update.content.as_bytes()).is_err()
    {
        return error(503, "agent_rules_unavailable");
    }
    let expected = digest(update.content.as_bytes());
    let run = sync(fw_dir, &expected);
    match read_rules(&path) {
        Ok(saved) if saved.sha256 == expected => state(fw_dir, &saved, Some(run)),
        Ok(_) => error(409, "agent_rules_changed"),
        Err(_) => error(503, "agent_rules_unavailable"),
    }
}

fn respond_using(
    access: Visibility,
    head: &Head<'_>,
    fw_dir: Option<&Path>,
    policy_dir: Option<&Path>,
    sync: impl FnOnce(&Path, &str) -> SyncRun,
) -> Response {
    let Some(fw_dir) = fw_dir else {
        return error(503, "agent_rules_unavailable");
    };
    if head.query.is_some() {
        return error(400, "unknown_query_parameter");
    }
    if !matches!(head.method, "GET" | "HEAD" | "PUT") {
        return error_with_allow(405, "method_not_allowed", Some(ALLOW));
    }
    if let Err(response) = policy_allows(access, fw_dir, policy_dir, head.method == "PUT") {
        return response;
    }
    if head.method != "PUT" {
        return match read_rules(&fw_dir.join(RULES_FILE)) {
            Ok(rules) => state(fw_dir, &rules, None),
            Err(e) if e.kind() == io::ErrorKind::NotFound => error(404, "agent_rules_missing"),
            Err(_) => error(503, "agent_rules_unavailable"),
        };
    }
    if head.body.len() > MAX_BODY_BYTES {
        return error(413, "payload_too_large");
    }
    if head.body.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return error(400, "invalid_agent_rules_request");
    }
    let Ok(update) = serde_json::from_slice::<Update>(head.body) else {
        return error(400, "invalid_agent_rules_request");
    };
    if let Err(response) = valid_update(&update) {
        return response;
    }
    write_rules(fw_dir, &update, sync)
}

pub(crate) fn respond(
    access: Visibility,
    head: &Head<'_>,
    fw_dir: Option<&Path>,
    policy_dir: Option<&Path>,
) -> Response {
    respond_using(access, head, fw_dir, policy_dir, run_sync_script)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
fn respond_with(
    head: &Head<'_>,
    fw_dir: Option<&Path>,
    policy_dir: Option<&Path>,
    sync: impl FnOnce(&Path, &str) -> SyncRun,
) -> Response {
    respond_using(
        crate::file_policy::RULES_ACCESS,
        head,
        fw_dir,
        policy_dir,
        sync,
    )
}
