//! Per-hit expiry under the usage hook's sidecar lock. Never lock during retrieval.
use super::{strict_limits, DAEMON_DIR, MODULE_NAME};
use crate::core_compat::json::{parse_strict, to_python_json_compact};
use crate::core_compat::storage::{abspath, lock_sidecar, resolve_path, SidecarLock};
use crate::handoff_snapshot::{sha256_hex, GIT_SEARCH_DEPTH};
use crate::{inject, usage_hook};
use fw_core::storage::{open_verified_dir, VerifiedDir};
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;

const FILE: &str = "hook_seen.json";
const MAX_BYTES: usize = 16 << 20;

/// Keep all checkouts in the same bounded session ring, without storing paths.
/// A worktree's .git marker can be a file. Never run git on hook input.
pub(super) fn repo_scope(event: &Value) -> String {
    let cwd = event["cwd"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(".");
    let path = Path::new(cwd);
    // Do not probe a network path supplied by the event.
    if cwd.starts_with(r"\\") || cwd.starts_with("//") {
        return sha256_hex(cwd.as_bytes());
    }
    let Ok(dir) = resolve_path(path) else {
        return sha256_hex(abspath(path).as_os_str().as_encoded_bytes());
    };
    let root = dir
        .ancestors()
        .take(GIT_SEARCH_DEPTH)
        .find(|p| p.join(".git").exists())
        .unwrap_or(&dir);
    sha256_hex(root.as_os_str().as_encoded_bytes())
}

pub(super) struct History<'a> {
    _lock: SidecarLock,
    dir: VerifiedDir,
    root: Value,
    sid: &'a str,
    scope: &'a str,
    now: f64,
    hits: Vec<(String, f64)>,
}

impl<'a> History<'a> {
    pub(super) fn open(
        skill: &Path,
        sid: Option<&'a str>,
        scope: &'a str,
        ttl: Duration,
    ) -> Option<Self> {
        let sid = sid.filter(|s| !s.trim().is_empty() && s.len() <= 512)?;
        if ttl.is_zero() {
            return None;
        }
        let dir = open_verified_dir(skill)
            .ok()?
            .open_subdir(DAEMON_DIR)
            .ok()?;
        let lock = lock_sidecar(
            &skill.join(DAEMON_DIR).join("hook_seen.lock"),
            Duration::ZERO,
            Duration::ZERO,
        )
        .ok()?;
        // Never replace an unreadable or malformed shared cursor file.
        let mut root = match dir.bounded_read(FILE, MAX_BYTES) {
            Ok(bytes) => parse_strict(&bytes, strict_limits(MAX_BYTES)).ok()?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({"v": 1, "sessions": {}}),
            Err(_) => return None,
        };
        let sessions = root.get_mut("sessions")?.as_object_mut()?;
        let me = sessions
            .entry(sid)
            .or_insert_with(|| json!({}))
            .as_object_mut()?;
        let now = usage_hook::now_unix();
        let mut hits: Vec<(String, f64)> = me
            .remove(MODULE_NAME)
            .filter(|v| {
                v.as_array()
                    .is_some_and(|a| a.len() <= inject::MAX_STATE_HASHES)
            })
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        hits.retain(|(hash, at)| {
            hash.len() == inject::HASH_HEX_CHARS
                && hash.bytes().all(|b| b.is_ascii_hexdigit())
                && (0.0..ttl.as_secs_f64()).contains(&(now - at))
        });
        Some(Self {
            _lock: lock,
            dir,
            root,
            sid,
            scope,
            now,
            hits,
        })
    }

    fn hit_hash(&self, line: &str) -> String {
        inject::line_hash(&format!("{}:{line}", self.scope))
    }

    pub(super) fn filter(&self, lines: &mut Vec<String>) {
        let mut novel = Vec::new();
        lines.retain(|line| {
            let hash = self.hit_hash(line);
            if self.hits.iter().any(|(seen, _)| seen == &hash) || novel.contains(&hash) {
                return false;
            }
            novel.push(hash);
            true
        });
    }

    pub(super) fn record(mut self, lines: &[String], delivered: &str) {
        // Bytes lost to JSON escaping, spilling or the cap must not suppress a later hit.
        let before = self.hits.len();
        for line in lines {
            if delivered.lines().any(|s| s == line) {
                self.hits.push((self.hit_hash(line), self.now));
            }
        }
        if self.hits.len() == before {
            return;
        }
        self.hits
            .drain(..self.hits.len().saturating_sub(inject::MAX_STATE_HASHES));
        let Some(sessions) = self.root["sessions"].as_object_mut() else {
            return;
        };
        let Some(mut me) = sessions.remove(self.sid) else {
            return;
        };
        me[MODULE_NAME] = json!(self.hits);
        me["seen"] = json!(self.now);
        usage_hook::prune_sessions(sessions, self.now);
        sessions.insert(self.sid.into(), me);
        if let Ok(bytes) = serde_json::to_vec(&self.root) {
            if bytes.len() <= MAX_BYTES {
                let _ = self.dir.atomic_replace(FILE, &bytes);
            }
        }
    }
}

pub(super) fn deliver(
    cfg: &super::RagInjectConfig,
    wire: crate::event::Wire,
    mut event: Value,
    mut stdout: impl std::io::Write,
) {
    let skill = cfg.skill_dir.as_deref();
    let scope = repo_scope(&event);
    // Native PreInvocation also deduplicates the prompt before retrieval.
    if let Some(digest) = event[crate::event::PROMPT_DIGEST].as_str() {
        let scoped = sha256_hex(format!("{scope}:{digest}").as_bytes());
        event[crate::event::PROMPT_DIGEST] = Value::String(scoped);
    }
    let mut pending = None;
    let evaluate = || {
        let prepared = super::prepare_event(&event, cfg, &scope)?;
        pending = prepared.history.map(|state| (state, prepared.lines));
        Some(prepared.envelope)
    };
    let Some(envelope) = inject::once_per_prompt(&event, skill, MODULE_NAME, evaluate) else {
        return;
    };
    let context = envelope["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .map(str::to_owned);
    let encoded = to_python_json_compact(&wire.reply(envelope));
    if writeln!(stdout, "{encoded}")
        .and_then(|()| stdout.flush())
        .is_ok()
    {
        if let (Some((state, lines)), Some(delivered)) = (pending, context.as_deref()) {
            state.record(&lines, delivered);
        }
    } else if context.is_some() {
        drop(pending);
        if let (Some(skill), Some(id), Some(digest)) = (
            skill,
            event["conversation_id"].as_str(),
            event.get(crate::event::PROMPT_DIGEST),
        ) {
            inject::forget_prompt(skill, MODULE_NAME, id, Some(digest));
        }
    }
}
