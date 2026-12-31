//! Per-hit expiry under the usage hook's sidecar lock. Never lock during retrieval.
use super::{strict_limits, DAEMON_DIR, MODULE_NAME};
use crate::core_compat::json::{parse_strict, to_python_json_compact};
use crate::core_compat::storage::{lock_sidecar, SidecarLock};
use crate::turn_budget::{Budget, Source};
use crate::{inject, usage_hook};
use fw_core::storage::{open_verified_dir, VerifiedDir};
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;

const FILE: &str = "hook_seen.json";
const MAX_BYTES: usize = 16 << 20;

pub(super) struct History {
    _lock: SidecarLock,
    dir: VerifiedDir,
    root: Value,
    sid: String,
    now: f64,
    hits: Vec<(String, f64)>,
}

impl History {
    pub(super) fn open(skill: &Path, sid: Option<String>, ttl: Duration) -> Option<Self> {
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
        if root["v"] != 1 {
            return None;
        }
        let sessions = root.get_mut("sessions")?.as_object_mut()?;
        let me = sessions
            .entry(&sid)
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
            now,
            hits,
        })
    }

    fn hit_hash(&self, line: &str) -> String {
        inject::line_hash(&format!("{}:{line}", self.sid))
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
        let Some(mut me) = sessions.remove(&self.sid) else {
            return;
        };
        me[MODULE_NAME] = json!(self.hits);
        me["seen"] = json!(self.now);
        usage_hook::prune_sessions(sessions, self.now);
        sessions.insert(self.sid, me);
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
    event: Value,
    mut stdout: impl std::io::Write,
) {
    let Some(skill) = cfg.skill_dir.as_deref() else {
        return;
    };
    // Skip a duplicate before retrieval. Recheck under the delivery lock in
    // case another shim finished while this one was waiting for the daemon.
    if event[crate::event::PROMPT_DIGEST].is_string()
        && Budget::open(skill, &event, Source::Rag).is_some_and(|b| b.duplicate(&event))
    {
        let _ = stdout.write_all(b"{}\n");
        return;
    }
    let Some(mut prepared) = super::prepare_event(&event, cfg) else {
        return;
    };
    let Some(budget) = Budget::open(skill, &event, Source::Rag) else {
        return;
    };
    if budget.duplicate(&event) {
        let _ = stdout.write_all(b"{}\n");
        return;
    }
    let overhead =
        to_python_json_compact(&wire.reply(super::build_hook_envelope(String::new()))).len() - 1;
    if crate::output_spill::fit_context(
        &mut prepared.envelope,
        budget.limit().saturating_sub(overhead),
    )
    .is_none()
    {
        return;
    }
    let context = prepared.envelope["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let line = format!(
        "{}\n",
        to_python_json_compact(&wire.reply(prepared.envelope))
    );
    if budget.write(stdout, &line) {
        if let Some(state) = prepared.history {
            state.record(&prepared.lines, &context);
        }
    }
}
