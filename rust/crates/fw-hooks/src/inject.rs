//! Compact, deduplicated, byte-capped context injection for advisory hooks.
//!
//! Three independent layers, each driven by `<skill>/config.json` key `hook_compact`:
//!
//! - **Compaction** (`enabled`, default off; `--compact` forces it on): each line keeps its data
//!   (numbers, times, commands, safety instructions) and drops repeated prose and padding.
//! - **Session dedup** (`dedup`, default on when compaction is on): a line whose hash was in the
//!   last injection for the same session, within `dedup_ttl_s`, is not injected again; only the
//!   changed lines (the delta) are. Identical state injects nothing.
//! - **Byte cap** (`max_bytes`, always on): the injected text never exceeds the cap, cut on a
//!   UTF-8 character boundary. With compaction off and output under the cap, output is
//!   byte-identical to the Python hook.
//!
//! Advisory hooks fail open: an unreadable or invalid `hook_compact` block falls back to the
//! defaults above (legacy text, capped), and a failure inside the hook injects nothing and
//! exits 0, as `usage_hook.py` does. Guard hooks keep their own fail-closed contract.

use crate::core_compat::json::{finite_number, parse_strict, JsonLimits, NonFinitePolicy};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::Read;
use std::path::Path;

/// `config.json` key holding this module's settings.
pub const CONFIG_KEY: &str = "hook_compact";
/// Config file read from the skill directory (shared with the other native hooks).
pub const CONFIG_FILE: &str = "config.json";
/// Largest `config.json` this module reads; a bigger file is treated as unreadable (defaults).
pub const CONFIG_MAX_BYTES: usize = 1 << 20;
const CONFIG_MAX_DEPTH: usize = 64;

/// Byte cap with compaction off: the longest `additionalContext` the Python Claude Code adapter
/// emits (`hooks-pack/adapters/claude_code.py` `CONTEXT_MAX_CHARS`).
pub const LEGACY_MAX_BYTES: usize = 10_000;
/// Default byte cap with compaction on.
pub const COMPACT_DEFAULT_MAX_BYTES: usize = 2_048;
/// Smallest accepted `max_bytes`; smaller values fall back to the default.
pub const MIN_MAX_BYTES: usize = 64;
/// Largest accepted `max_bytes`; larger values fall back to the default.
pub const MAX_MAX_BYTES: usize = LEGACY_MAX_BYTES;
/// Default dedup window: an unchanged line is re-injected at most this often (matches the
/// usage hook's `WARN_EVERY_S`, so a standing warning still repeats hourly).
pub const DEFAULT_DEDUP_TTL_S: f64 = crate::usage_hook::WARN_EVERY_S;
/// Largest accepted `dedup_ttl_s` (the usage hook's session retention, `KEEP_S`).
pub const MAX_DEDUP_TTL_S: f64 = crate::usage_hook::KEEP_S;
/// Per-session state key (inside the session entry of `daemon/hook_seen.json`).
pub const STATE_KEY: &str = "inject";
/// Most line hashes kept per session.
pub const MAX_STATE_HASHES: usize = 32;
/// Hex characters kept from each line's SHA-256.
pub const HASH_HEX_CHARS: usize = 16;
/// Appended when the byte cap cuts the text.
pub const TRUNCATION_MARK: &str = "…";

/// Verbose phrase -> compact phrase, applied in order after whitespace is collapsed.
/// Sources: `usage_watch.pace_line` / `advice` (pace summary) and `usage_hook.py` messages.
/// HOLD / STOP instructions are deliberately absent: safety wording is never shortened.
pub const PHRASES: &[(&str, &str)] = &[
    ("USAGE PACE ", "PACE "),
    (" (end from the meter)", ""),
    (" (end recorded)", ""),
    (" (from the meter)", ""),
    (" (budget from last week's reading)", " (last wk budget)"),
    ("even-pace ceiling ", "even "),
    (" full windows", " win"),
    ("session (5h) ", "5h "),
    ("; window ", "; "),
    ("weekly OVER even pace by ", "wk OVER by "),
    (
        ": slow down, 100% before the reset is a failure",
        ": slow down",
    ),
    ("weekly UNDER pace by ", "wk UNDER by "),
    (
        ": room to spend more across the windows left",
        ": room to spend",
    ),
    ("weekly on pace (under by ", "wk on pace (under "),
    ("weekly ~", "wk ~"),
    ("OK: session has room", "OK: room"),
    (
        "; the WEEKLY limit runs out before this session window does: stop at ",
        "; WEEKLY ends first: stop at ",
    ),
    ("usage daemon is not running (", "usage daemon down ("),
    ("; start it: ", "; start: "),
    ("; if it stays down, run: ", "; check: "),
    (" in the extracted Fleet Watch package folder", " (pkg dir)"),
    (
        " (tell the user; apply only after they say yes, with: ",
        " (ask user; on yes: ",
    ),
    (" usage events not shown; see ", " usage events hidden: "),
    ("usage daemon error: ", "daemon error: "),
    ("last known (stale): ", "stale: "),
    (" | ", "|"),
];

/// Effective injection settings.
#[derive(Clone, Debug, PartialEq)]
pub struct InjectConfig {
    pub compact: bool,
    pub dedup: bool,
    pub dedup_ttl_s: f64,
    pub max_bytes: usize,
}

impl Default for InjectConfig {
    /// Legacy behavior: Python-identical text, capped at [`LEGACY_MAX_BYTES`].
    fn default() -> Self {
        Self {
            compact: false,
            dedup: false,
            dedup_ttl_s: DEFAULT_DEDUP_TTL_S,
            max_bytes: LEGACY_MAX_BYTES,
        }
    }
}

impl InjectConfig {
    /// Compaction + dedup on with their defaults (what `--compact` selects with no config).
    pub fn compact_defaults() -> Self {
        Self {
            compact: true,
            dedup: true,
            dedup_ttl_s: DEFAULT_DEDUP_TTL_S,
            max_bytes: COMPACT_DEFAULT_MAX_BYTES,
        }
    }

    /// Build from the `hook_compact` JSON block. Any missing, mistyped or out-of-range field
    /// takes its default (fail open); `force_compact` turns compaction on regardless.
    pub fn from_value(block: Option<&Value>, force_compact: bool) -> Self {
        let block = block.and_then(Value::as_object);
        let enabled = force_compact || bool_field(block, "enabled") == Some(true);
        let mut cfg = if enabled {
            Self::compact_defaults()
        } else {
            Self::default()
        };
        if enabled {
            if let Some(dedup) = bool_field(block, "dedup") {
                cfg.dedup = dedup;
            }
        }
        if let Some(ttl) = block
            .and_then(|b| b.get("dedup_ttl_s"))
            .and_then(finite_number)
            .filter(|t| (0.0..=MAX_DEDUP_TTL_S).contains(t))
        {
            cfg.dedup_ttl_s = ttl;
        }
        if let Some(max) = block
            .and_then(|b| b.get("max_bytes"))
            .and_then(Value::as_u64)
            .and_then(|m| usize::try_from(m).ok())
            .filter(|m| (MIN_MAX_BYTES..=MAX_MAX_BYTES).contains(m))
        {
            cfg.max_bytes = max;
        }
        cfg
    }

    /// Read `<skill>/config.json`; unreadable or malformed config yields the defaults.
    pub fn load(skill: &Path, force_compact: bool) -> Self {
        let root = read_config(skill);
        Self::from_value(root.as_ref().and_then(|m| m.get(CONFIG_KEY)), force_compact)
    }
}

fn bool_field(block: Option<&Map<String, Value>>, key: &str) -> Option<bool> {
    block.and_then(|b| b.get(key)).and_then(Value::as_bool)
}

fn read_config(skill: &Path) -> Option<Map<String, Value>> {
    let file = File::open(skill.join(CONFIG_FILE)).ok()?;
    let mut bytes = Vec::new();
    file.take(CONFIG_MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    let limits = JsonLimits {
        max_bytes: CONFIG_MAX_BYTES,
        max_depth: CONFIG_MAX_DEPTH,
        allow_bom: true,
        reject_duplicate_keys: true,
        non_finite: NonFinitePolicy::Reject,
        max_int_digits: None,
        reject_out_of_range_ints: false,
    };
    match parse_strict(&bytes, limits) {
        Ok(Value::Object(map)) => Some(map),
        _ => None,
    }
}

/// Collapse whitespace runs to one space, then apply [`PHRASES`].
pub fn compact_line(line: &str) -> String {
    let mut text = line.split_whitespace().collect::<Vec<_>>().join(" ");
    for (verbose, short) in PHRASES {
        if text.contains(verbose) {
            text = text.replace(verbose, short);
        }
    }
    text
}

/// Compact every line, dropping blank lines and exact repeats (first occurrence kept).
pub fn compact_lines<S: AsRef<str>>(lines: &[S]) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    for line in lines {
        let c = compact_line(line.as_ref());
        if !c.is_empty() && !out.contains(&c) {
            out.push(c);
        }
    }
    out
}

/// Each shim runs in a separate process. Claim the prompt before querying
/// the local daemon, including when there will be no matching results.
pub(crate) fn once_per_prompt(
    event: &Value,
    skill: Option<&Path>,
    module: &str,
    evaluate: impl FnOnce() -> Option<Value>,
) -> Option<Value> {
    let Some(digest) = event
        .get(crate::event::PROMPT_DIGEST)
        .filter(|v| v.is_string())
    else {
        return evaluate();
    };
    let conversation = event["conversation_id"].as_str()?.trim();
    if conversation.is_empty() {
        return None;
    }
    let key = prompt_key(module, conversation);
    if update_prompt(skill?, key, PromptChange::Claim(digest)) == Some(true) {
        evaluate()
    } else {
        // A concurrent shim or an unavailable state store must not duplicate
        // persistent context. Never hold the lock across retrieval.
        Some(json!({}))
    }
}

fn prompt_key(module: &str, conversation: &str) -> String {
    format!("{module}:{:x}", Sha256::digest(conversation.trim().as_bytes()))
}

enum PromptChange<'a> {
    Claim(&'a Value),
    Forget(Option<&'a Value>),
}

/// On failed delivery, only release the claim if no newer prompt replaced it.
/// A fresh session context invalidates the previous claim unconditionally.
pub(crate) fn forget_prompt(
    skill: &Path,
    module: &str,
    conversation: &str,
    expected: Option<&Value>,
) {
    let key = prompt_key(module, conversation);
    let _ = update_prompt(skill, key, PromptChange::Forget(expected));
}

fn update_prompt(skill: &Path, key: String, change: PromptChange<'_>) -> Option<bool> {
    use crate::core_compat::storage::lock_sidecar;
    use crate::registry::DAEMON_DIR_NAME;
    use std::time::Duration;

    const FILE: &str = "prompt-inject-dedup.json";
    const MAX_BYTES: usize = 128 * 1024;
    const MAX_ENTRIES: usize = 512;
    let root = fw_core::storage::open_verified_dir(skill).ok()?;
    let daemon = skill.join(DAEMON_DIR_NAME);
    if matches!(change, PromptChange::Forget(_)) && !daemon.join(FILE).is_file() {
        return None;
    }
    let dir = match root.open_subdir(DAEMON_DIR_NAME) {
        // A lesson store can live directly under the skill directory.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let _ = std::fs::create_dir(&daemon);
            root.open_subdir(DAEMON_DIR_NAME).ok()?
        }
        result => result.ok()?,
    };
    let _lock = lock_sidecar(
        &daemon.join("prompt-inject-dedup.lock"),
        Duration::from_millis(250),
        Duration::from_millis(10),
    )
    .ok()?;
    let mut seen = match dir.bounded_read(FILE, MAX_BYTES) {
        Ok(bytes) => match parse_strict(&bytes, JsonLimits::strict(MAX_BYTES, 2)).ok()? {
            Value::Object(map) if map.len() <= MAX_ENTRIES => map,
            _ => return None,
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Map::new(),
        Err(_) => return None,
    };
    match change {
        PromptChange::Claim(digest) => {
            if seen.get(&key) == Some(digest) {
                return Some(false);
            }
            // preserve_order keeps the most recently changed conversations last.
            seen.shift_remove(&key);
            if seen.len() == MAX_ENTRIES {
                let oldest = seen.keys().next()?.clone();
                seen.shift_remove(&oldest);
            }
            seen.insert(key, digest.clone());
        }
        PromptChange::Forget(expected) => {
            if expected.is_some_and(|digest| seen.get(&key) != Some(digest)) {
                return Some(false);
            }
            seen.shift_remove(&key)?;
        }
    }
    let bytes = serde_json::to_vec(&seen).ok()?;
    if bytes.len() > MAX_BYTES {
        return None;
    }
    dir.atomic_replace(FILE, &bytes).ok()?;
    Some(true)
}

/// First [`HASH_HEX_CHARS`] lowercase hex characters of the line's SHA-256.
pub fn line_hash(line: &str) -> String {
    let digest = format!("{:x}", Sha256::digest(line.as_bytes()));
    digest[..HASH_HEX_CHARS].to_owned()
}

/// Session dedup. `prev` is the session's saved `inject` state (`{"h": [hash..], "at": t, "block": digest}`).
///
/// Returns the lines to inject now and, when anything is injected, the new state to save
/// (the hashes of the full current line set). Within `ttl_s` of the last injection a line whose
/// hash is already saved is skipped; malformed state or an expired window injects everything.
pub fn dedup(
    lines: &[String],
    prev: Option<&Value>,
    now: f64,
    ttl_s: f64,
) -> (Vec<String>, Option<Value>) {
    // Length framing distinguishes a single multi-line advisory from multiple lines.
    // Empty output is the hook protocol's skip marker. Never refresh the TTL on a hit.
    let mut digest = Sha256::new();
    for line in lines {
        digest.update((line.len() as u64).to_be_bytes());
        digest.update(line.as_bytes());
    }
    let block = format!("{:x}", digest.finalize());
    let prev_hashes = prev.and_then(|p| {
        let obj = p.as_object()?;
        let at = obj.get("at").and_then(finite_number)?;
        if !now.is_finite() || !ttl_s.is_finite() || at > now || now - at >= ttl_s {
            return None;
        }
        let list = obj.get("h")?.as_array()?;
        let prior = obj.get("block")?.as_str()?;
        if prior.len() != 64
            || !prior.bytes().all(|b| b.is_ascii_hexdigit())
            || list.len() > MAX_STATE_HASHES
        {
            return None;
        }
        let seen = list.iter().map(Value::as_str).collect::<Option<Vec<_>>>()?;
        Some((prior, seen))
    });
    if prev_hashes
        .as_ref()
        .is_some_and(|(prior, _)| *prior == block)
    {
        return (Vec::new(), None);
    }
    let hashes: Vec<String> = lines.iter().map(|l| line_hash(l)).collect();
    let emit: Vec<String> = match prev_hashes {
        Some((_, seen)) => lines
            .iter()
            .zip(&hashes)
            .filter(|(_, h)| !seen.contains(&h.as_str()))
            .map(|(l, _)| l.clone())
            .collect(),
        None => lines.to_vec(),
    };
    if emit.is_empty() {
        return (emit, None);
    }
    let keep = hashes.len().saturating_sub(MAX_STATE_HASHES);
    let state = json!({ "h": hashes[keep..], "at": now, "block": block });
    (emit, Some(state))
}

/// Largest index `<= max` that is a char boundary of `s`.
fn floor_boundary(s: &str, max: usize) -> usize {
    let mut i = max.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Cap `text` at `max_bytes` UTF-8 bytes, cutting on a character boundary and ending with
/// [`TRUNCATION_MARK`] when there is room for it. Text within the cap is returned unchanged.
pub fn cap_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    if max_bytes < TRUNCATION_MARK.len() {
        return text[..floor_boundary(text, max_bytes)].to_owned();
    }
    let cut = floor_boundary(text, max_bytes - TRUNCATION_MARK.len());
    let mut out = text[..cut].trim_end().to_owned();
    out.push_str(TRUNCATION_MARK);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floor_boundary_never_splits_a_character() {
        let s = "aé€😀";
        for max in 0..=s.len() + 2 {
            let i = floor_boundary(s, max);
            assert!(s.is_char_boundary(i) && i <= max.min(s.len()));
        }
    }

    #[test]
    fn compact_line_collapses_whitespace() {
        assert_eq!(compact_line("  a \t b\u{3000}c  "), "a b c");
    }

    #[test]
    fn block_hit_survives_line_eviction_and_refresh_replays_everything() {
        let lines: Vec<_> = (0..MAX_STATE_HASHES + 1)
            .map(|i| format!("alert {i}"))
            .collect();
        let (first, state) = dedup(&lines, None, 10., 60.);
        assert_eq!(first, lines);
        let saved = state.unwrap();
        assert_eq!(dedup(&lines, Some(&saved), 11., 60.), (vec![], None));
        assert_eq!(dedup(&lines, None, 11., 60.).0, lines);
        assert_eq!(dedup(&lines, Some(&saved), 11., 0.).0, lines);
        assert_eq!(dedup(&lines, Some(&saved), 70., 60.).0, lines);
        let mut changed = lines.clone();
        changed[0] = "replacement".into();
        assert_eq!(dedup(&changed, Some(&saved), 11., 60.).0, ["replacement"]);
    }

    #[test]
    fn hash_is_stable_and_sized() {
        assert_eq!(line_hash("x"), line_hash("x"));
        assert_ne!(line_hash("x"), line_hash("y"));
        assert_eq!(line_hash("x").len(), HASH_HEX_CHARS);
    }
}
