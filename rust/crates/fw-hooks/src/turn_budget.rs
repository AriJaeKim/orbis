//! A host can run the shims in either order or concurrently. Charge actual wire
//! bytes under a short sidecar lock, after retrieval and through stdout flush.
//! Reserve the cache guard (which has no skill directory) and the empty replies
//! of child_checkpoint, handoff_snapshot and native duplicate prompts up front.
use crate::core_compat::json::{parse_strict, JsonLimits};
use crate::core_compat::storage::{abspath, lock_sidecar, resolve_path, SidecarLock};
use crate::handoff_snapshot::{sha256_hex, GIT_SEARCH_DEPTH};
use crate::inject::TURN_ONE_HOOK_BUDGET_BYTES;
use crate::registry::DAEMON_DIR_NAME;
use fw_core::storage::{open_verified_dir, VerifiedDir};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::io::{ErrorKind, Write};
use std::path::Path;
use std::time::Duration;

pub(crate) const GUARD_BYTES: usize = 184;
const AVAILABLE: usize = TURN_ONE_HOOK_BUDGET_BYTES - GUARD_BYTES - 7 * b"{}\n".len();
pub(crate) const USAGE_RESERVE: usize = 490;
const FILE: &str = "prompt-inject-dedup.json";
const MAX_BYTES: usize = 256 * 1024;
const MAX_SESSIONS: usize = 512;

/// Keep all checkouts in the same bounded session ring, without storing paths.
/// A worktree's .git marker can be a file. Never run git on hook input.
fn repo_scope(event: &Value) -> String {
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

/// A session can span checkouts. When the host omits cwd use the process
/// working directory, just as for a relative cwd. Never persist the path.
pub(crate) fn session(event: &Value) -> Option<String> {
    let id = event["session_id"].as_str()?.trim();
    if id.is_empty() || id == "?" || id.len() > 512 {
        return None;
    }
    Some(sha256_hex(format!("{}:{id}", repo_scope(event)).as_bytes()))
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Source {
    Start,
    Handoff,
    Usage,
    Rag,
    Lesson,
    Pack,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Turn {
    bytes: [Option<usize>; 6],
    prompt: Option<String>,
    #[serde(default)]
    flushed: u8,
    #[serde(default)]
    snapshot: Option<String>,
}

impl Turn {
    fn valid(&self) -> bool {
        let Some(free) = self
            .bytes
            .iter()
            .flatten()
            .try_fold(AVAILABLE, |n, b| n.checked_sub(*b))
        else {
            return false;
        };
        // A record which spent a pending usage reservation cannot be genuine.
        let pending = usize::from(self.bytes[Source::Usage as usize].is_none())
            + usize::from(
                self.bytes[Source::Handoff as usize].is_some()
                    && self.bytes[Source::Start as usize].is_none()
                    && self.bytes[Source::Usage as usize..]
                        .iter()
                        .all(Option::is_none),
            );
        free >= pending * USAGE_RESERVE
            && self
                .prompt
                .as_ref()
                .is_none_or(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
    }

    fn begin(&mut self, source: Source, event: &Value) {
        if matches!(source, Source::Start | Source::Handoff) {
            // SessionStart can arrive after compaction with an unchanged session ID.
            if self.bytes[Source::Usage as usize..]
                .iter()
                .any(Option::is_some)
            {
                *self = Self::default();
            }
        } else if let Some(prompt) = event["prompt"]
            .as_str()
            .or_else(|| event["user_prompt"].as_str())
        {
            let digest = sha256_hex(prompt.as_bytes());
            if self.prompt.as_ref().is_some_and(|old| old != &digest) {
                *self = Self::default();
            }
            self.prompt = Some(digest);
        }
    }

    fn remaining(&self, source: Source) -> usize {
        let mut slots = self.bytes;

        // When the usage shim runs last it must still be able to deliver a full
        // stop/hold. Release the unused reservation once it has flushed.
        if source == Source::Handoff {
            slots[Source::Start as usize].get_or_insert(USAGE_RESERVE);
        }
        if source != Source::Usage {
            slots[Source::Usage as usize].get_or_insert(USAGE_RESERVE);
        }
        AVAILABLE.saturating_sub(slots.iter().flatten().sum())
    }
}

pub(crate) struct Budget {
    _lock: SidecarLock,
    dir: VerifiedDir,
    sessions: Map<String, Value>,
    key: String,
    turn: Turn,
    source: Source,
    limit: usize,
}

impl Budget {
    pub(crate) fn open(skill: &Path, event: &Value, source: Source) -> Option<Self> {
        Self::open_inner(skill, event, source, None)
    }

    pub(crate) fn handoff(skill: &Path, event: &Value, snapshot: Option<&str>) -> Option<Self> {
        Self::open_inner(skill, event, Source::Handoff, snapshot)
    }

    fn open_inner(
        skill: &Path,
        event: &Value,
        source: Source,
        snapshot: Option<&str>,
    ) -> Option<Self> {
        let root = open_verified_dir(skill).ok()?;
        let daemon = skill.join(DAEMON_DIR_NAME);
        if !daemon.exists() {
            let _ = std::fs::create_dir(&daemon);
        }
        let dir = root.open_subdir(DAEMON_DIR_NAME).ok()?;
        let lock = lock_sidecar(
            &daemon.join("prompt-inject-dedup.lock"),
            Duration::from_millis(100),
            Duration::from_millis(5),
        )
        .ok()?;
        let mut sessions = match dir.bounded_read(FILE, MAX_BYTES) {
            Ok(bytes) => match parse_strict(&bytes, JsonLimits::strict(MAX_BYTES, 5)) {
                Ok(Value::Object(map)) if map.len() <= MAX_SESSIONS => map,
                _ => Map::new(),
            },
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::InvalidData) => {
                Map::new()
            }
            Err(_) => return None,
        };
        let sid = session(event);
        let key = sid.clone().unwrap_or_else(|| repo_scope(event));
        let mut turn: Turn = sessions
            .shift_remove(&key)
            .and_then(|value| serde_json::from_value(value).ok())
            .filter(Turn::valid)
            .unwrap_or_default();
        // Each new PreCompact snapshot starts a distinct restore cycle, even
        // if there has been no intervening user prompt.
        if let Some(id) = snapshot {
            if turn.snapshot.as_deref().is_some_and(|old| old != id) {
                turn = Turn::default();
            }
            turn.snapshot = Some(id.to_owned());
        }
        turn.begin(source, event);
        let mut limit = turn.remaining(source);
        if !matches!(source, Source::Start | Source::Usage)
            && turn.bytes[Source::Usage as usize].is_none()
            && limit != 0
        {
            let start = source == Source::Handoff && turn.bytes[Source::Start as usize].is_none();
            let needed =
                crate::usage_hook::reservation(skill, sid.as_deref().unwrap_or("?"), start);
            limit = limit.saturating_sub(needed.saturating_sub(USAGE_RESERVE));
        }
        Some(Self {
            _lock: lock,
            dir,
            sessions,
            key,
            turn,
            source,
            limit,
        })
    }

    pub(crate) fn limit(&self) -> usize {
        self.limit
    }

    pub(crate) fn duplicate(&self, event: &Value) -> bool {
        event[crate::event::PROMPT_DIGEST].is_string()
            && event["session_id"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty() && s.len() <= 512)
            && self.turn.flushed & (1 << self.source as usize) != 0
    }

    fn persist(&mut self) -> bool {
        if self.sessions.len() == MAX_SESSIONS && !self.sessions.contains_key(&self.key) {
            if let Some(key) = self.sessions.keys().next().cloned() {
                self.sessions.shift_remove(&key);
            }
        }
        self.sessions
            .insert(self.key.clone(), serde_json::json!(self.turn));
        serde_json::to_vec(&self.sessions).is_ok_and(|bytes| {
            bytes.len() <= MAX_BYTES && self.dir.atomic_replace(FILE, &bytes).is_ok()
        })
    }

    pub(crate) fn write(self, out: impl Write, line: &str) -> bool {
        self.try_write(out, line).unwrap_or(false)
    }

    /// None signals a storage failure before any stdout write. Keep the charge
    /// even on a failed flush: some bytes may already have reached the host.
    pub(crate) fn try_write(mut self, mut out: impl Write, line: &str) -> Option<bool> {
        if line.len() > self.limit() {
            return Some(false);
        }
        let index = self.source as usize;
        *self.turn.bytes[index].get_or_insert(0) += line.len();
        if !self.persist() {
            return None;
        }
        if out
            .write_all(line.as_bytes())
            .and_then(|()| out.flush())
            .is_err()
        {
            return Some(false);
        }
        if matches!(self.source, Source::Rag | Source::Pack | Source::Lesson) && !line.is_empty() {
            self.turn.flushed |= 1 << index;
            // Failure here leaves a charged, retryable delivery.
            let _ = self.persist();
        }
        Some(true)
    }
}

/// Fit only the optional suffix. Count the final encoded line, including any
/// prefix, JSON escaping, host adapter and line terminator.
pub(crate) fn fit_suffix(
    text: &str,
    max: usize,
    limit: usize,
    encode: impl Fn(&str) -> String,
) -> (String, bool) {
    let mut low = 0;
    let mut high = max.min(text.len()).min(limit);
    let render = |n| encode(&crate::inject::cap_utf8(text, n));
    if high == text.len() {
        let line = encode(text);
        if line.len() <= limit {
            return (line, true);
        }
    }
    while low < high {
        let mid = (low + high).div_ceil(2);
        if render(mid).len() <= limit {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    (render(low), false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use Source::*;

    #[test]
    fn every_start_and_submit_order_honors_the_reservations() {
        fn visit(turn: Turn, remaining: &[Source]) {
            if remaining.is_empty() {
                assert!(
                    turn.bytes.iter().flatten().sum::<usize>() + GUARD_BYTES + 21
                        <= TURN_ONE_HOOK_BUDGET_BYTES
                );
            }
            for &next in remaining {
                if remaining.iter().any(|s| matches!(s, Start | Handoff))
                    && !matches!(next, Start | Handoff)
                {
                    continue;
                }
                let mut state = Turn {
                    bytes: turn.bytes,
                    prompt: turn.prompt.clone(),
                    ..Turn::default()
                };
                state.begin(next, &serde_json::json!({"prompt":"first turn"}));
                let cap = state.remaining(next);
                if matches!(next, Start | Usage) {
                    assert!(cap >= USAGE_RESERVE);
                }
                state.bytes[next as usize] = Some(cap);
                assert!(state.valid());
                let rest = remaining
                    .iter()
                    .copied()
                    .filter(|&s| s != next)
                    .collect::<Vec<_>>();
                visit(state, &rest);
            }
        }
        visit(Turn::default(), &[Start, Handoff, Usage, Rag, Lesson, Pack]);
        visit(Turn::default(), &[Usage, Rag, Lesson, Pack]);
        visit(Turn::default(), &[Handoff, Usage, Rag, Lesson, Pack]);
    }

    #[test]
    fn damaged_charges_cannot_consume_the_safety_reserve() {
        for bytes in [usize::MAX, AVAILABLE] {
            let mut turn = Turn::default();
            turn.bytes[Rag as usize] = Some(bytes);
            assert!(!turn.valid());
        }
    }

    #[test]
    fn repeated_sources_spend_only_the_remaining_bytes() {
        let event = serde_json::json!({"session_id":"same","prompt":"first"});
        for source in [Start, Handoff, Usage, Rag, Lesson, Pack] {
            let mut turn = Turn::default();
            turn.begin(source, &event);
            let limit = turn.remaining(source);
            turn.bytes[source as usize] = Some(111);
            turn.begin(source, &event);
            assert_eq!(turn.remaining(source), limit - 111);
        }
    }

    #[test]
    fn persist_failure_prevents_output_and_a_second_charge_is_additive() {
        let dir = std::env::temp_dir().join(format!(
            "fw-hooks-budget-{}-{}",
            std::process::id(),
            crate::usage_hook::now_unix()
        ));
        std::fs::create_dir(&dir).unwrap();
        let event = serde_json::json!({"session_id":"test", "prompt":"one"});
        let open = || Budget::open(&dir, &event, Rag).unwrap();
        let mut out = Vec::new();
        let initial = open().limit();
        assert!(open().write(&mut out, "abc"));
        assert!(open().write(&mut out, "defgh"));
        assert_eq!(open().limit(), initial - 8);
        let budget = open();
        let file = dir.join(DAEMON_DIR_NAME).join(FILE);
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        assert_eq!(budget.try_write(&mut out, "must not escape"), None);
        assert_eq!(out, b"abcdefgh");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
