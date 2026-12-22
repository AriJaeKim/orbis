//! The handoff artifact a delegated child leaves behind when its context fills up.
//!
//! The `child_checkpoint` hook writes one [`ChildCheckpoint`] when a delegated child crosses
//! its token threshold and tells the child to stop with a leading `CONTINUE`. The daemon
//! verifies the artifact and starts a fresh child from it. Both sides share this module, so
//! the size cap, the redaction and the validation cannot drift apart.
#![forbid(unsafe_code)]

use crate::redact::scrub_for_export;
use crate::storage::open_verified_dir;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fmt, fs, io,
    path::{Path, PathBuf},
};

/// The key of the hook module under `modules` in `hooks-config.json`.
const HOOK_MODULE: &str = "child_checkpoint";
/// Context occupancy, in tokens, at which a delegated child checkpoints.
pub const DEFAULT_CHILD_CHECKPOINT_TOKENS: u64 = 100_000;
/// Smallest configurable threshold: below this a child would checkpoint on its own prompt.
pub const MIN_CHILD_CHECKPOINT_TOKENS: u64 = 10_000;
/// Largest configurable threshold: the widest context window in use.
pub const MAX_CHILD_CHECKPOINT_TOKENS: u64 = 1_000_000;
/// Fresh children one delegated task may start from checkpoints before the chain stops.
pub const MAX_CHILD_CHECKPOINT_RELAUNCHES: u32 = 3;
/// Token budget of one checkpoint artifact.
pub const MAX_CHECKPOINT_ARTIFACT_TOKENS: usize = 2_500;
/// Bytes counted as one token when the budget is enforced on disk.
pub const CHECKPOINT_BYTES_PER_TOKEN: usize = 4;
/// Hard byte cap of the serialized artifact, applied on write and on read.
pub const MAX_CHECKPOINT_ARTIFACT_BYTES: usize =
    MAX_CHECKPOINT_ARTIFACT_TOKENS * CHECKPOINT_BYTES_PER_TOKEN;
/// Leading word of a child's final reply that hands over to a fresh child.
pub const CONTINUE_OUTCOME: &str = "CONTINUE";

/// Directory the daemon wants a managed child's checkpoint in.
pub const CHECKPOINT_DIR_ENV: &str = "FW_CHILD_CHECKPOINT_DIR";
/// The daemon's configured threshold, in tokens.
pub const CHECKPOINT_TOKENS_ENV: &str = "FW_CHILD_CHECKPOINT_TOKENS";
/// Sequence of the checkpoint this child was started from (`0` for the first child).
pub const CHECKPOINT_SEQUENCE_ENV: &str = "FW_CHILD_CHECKPOINT_SEQUENCE";
/// Run id the daemon gives every managed child.
pub const RUN_ID_ENV: &str = "FW_RUN_ID";

const SCHEMA_VERSION: u8 = 1;
const MAX_KEY_BYTES: usize = 64;
const MAX_PINNED_SESSION_BYTES: usize = 512;
const MAX_GOAL_BYTES: usize = 2_000;
const MAX_PROGRESS_BYTES: usize = 4_000;
const MAX_ITEM_BYTES: usize = 240;
const MAX_REMAINING_ITEMS: usize = 12;
const MAX_FILES: usize = 40;
const MAX_FILE_PATH_BYTES: usize = 240;
const MAX_BRANCH_BYTES: usize = 200;
/// Files kept while other fields can still shrink.
const MIN_FILES_BEFORE_TEXT_SHRINKS: usize = 10;

/// True when a threshold is one the hook and the daemon both accept.
#[must_use]
pub fn valid_threshold(tokens: u64) -> bool {
    (MIN_CHILD_CHECKPOINT_TOKENS..=MAX_CHILD_CHECKPOINT_TOKENS).contains(&tokens)
}

/// The threshold a `modules.child_checkpoint` section sets: the default when
/// `threshold_tokens` is missing or null, `None` when it is not a valid threshold.
#[must_use]
pub fn module_threshold(module: &Value) -> Option<u64> {
    match module.get("threshold_tokens") {
        None | Some(Value::Null) => Some(DEFAULT_CHILD_CHECKPOINT_TOKENS),
        Some(raw) => raw.as_u64().filter(|n| valid_threshold(*n)),
    }
}

/// The threshold of the hook that `hooks-config.json` enables, or `None` when it is off.
/// The hook and the daemon both read it here, so they always agree.
#[must_use]
pub fn hook_threshold(config: &Value) -> Option<u64> {
    let module = &config["modules"][HOOK_MODULE];
    (config["enabled"] == true && module["enabled"] == true)
        .then(|| module_threshold(module))
        .flatten()
}

/// True when the final reply opens with a standalone `CONTINUE`.
#[must_use]
pub fn reports_continue(reply: &str) -> bool {
    reply
        .trim_start()
        .split([':', '\r', '\n'])
        .next()
        .is_some_and(|word| word.trim_end() == CONTINUE_OUTCOME)
}

/// Unsanitized input for a checkpoint. [`ChildCheckpoint::from_draft`] redacts and bounds it.
#[derive(Debug, Clone, Default)]
pub struct CheckpointDraft {
    pub goal: String,
    pub progress: String,
    pub remaining: Vec<String>,
    pub files: Vec<String>,
    pub branch: Option<String>,
}

/// A redacted, size-capped summary of one delegated child's work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChildCheckpoint {
    schema_version: u8,
    /// File stem: the managed run id, or a hash of an unmanaged child's session.
    pub key: String,
    /// Position in the checkpoint chain, starting at 1.
    pub sequence: u32,
    /// Context tokens observed when the checkpoint was written.
    pub tokens: u64,
    pub threshold_tokens: u64,
    pub created_at: String,
    pub goal: String,
    pub progress: String,
    pub remaining: Vec<String>,
    /// Modified files, relative to the child's working directory.
    pub files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Text or list entries were cut to stay inside the artifact cap.
    pub truncated: bool,
    /// SHA-256 of this record with an empty digest. Detects damage, not tampering.
    digest: String,
}

/// The structured outcome a checkpointed child reports instead of compacting again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckpointContinue {
    pub outcome: String,
    pub checkpoint_path: String,
    pub tokens: u64,
    pub sequence: u32,
}

/// Why a checkpoint cannot seed a fresh child.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckpointError {
    Missing,
    Corrupt(&'static str),
    Unreadable(io::ErrorKind),
}

impl CheckpointError {
    /// Stable reason code stored on the run and shown to the parent.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Missing => "checkpoint_missing",
            Self::Corrupt(_) => "checkpoint_corrupt",
            Self::Unreadable(_) => "checkpoint_unreadable",
        }
    }
}

impl fmt::Display for CheckpointError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => f.write_str("no checkpoint was written"),
            Self::Corrupt(detail) => write!(f, "checkpoint failed verification ({detail})"),
            Self::Unreadable(kind) => write!(f, "checkpoint could not be read ({kind})"),
        }
    }
}

impl std::error::Error for CheckpointError {}

impl ChildCheckpoint {
    /// Redact, clean and cap `draft`. Redaction runs before any cut, so a credential can
    /// never survive because truncation removed the part that identified it.
    #[must_use]
    pub fn from_draft(
        key: &str,
        sequence: u32,
        tokens: u64,
        threshold_tokens: u64,
        created_at: String,
        draft: &CheckpointDraft,
        home: Option<&str>,
    ) -> Self {
        let mut truncated = false;
        let mut text = |raw: &str, max: usize| {
            let clean = clean_text(&scrub_for_export(raw, home));
            let cut = cut_at(&clean, max);
            truncated |= cut.len() < clean.len();
            cut.to_owned()
        };
        let goal = text(&draft.goal, MAX_GOAL_BYTES);
        let progress = text(&draft.progress, MAX_PROGRESS_BYTES);
        let remaining: Vec<String> = draft
            .remaining
            .iter()
            .take(MAX_REMAINING_ITEMS)
            .map(|item| text(&item.replace(['\r', '\n'], " "), MAX_ITEM_BYTES))
            .filter(|item| !item.is_empty())
            .collect();
        truncated |= draft.remaining.len() > MAX_REMAINING_ITEMS;
        let mut files: Vec<String> = Vec::new();
        for file in &draft.files {
            // A path that needs redaction is dropped: a rewritten path names nothing.
            if !safe_relative_path(file)
                || scrub_for_export(file, home) != *file
                || files.contains(file)
            {
                continue;
            }
            if files.len() == MAX_FILES {
                truncated = true;
                break;
            }
            files.push(file.clone());
        }
        let branch = draft
            .branch
            .clone()
            .filter(|b| safe_branch(b) && scrub_for_export(b, home) == *b);
        let mut checkpoint = Self {
            schema_version: SCHEMA_VERSION,
            key: key.to_owned(),
            sequence,
            tokens,
            threshold_tokens,
            created_at,
            goal,
            progress,
            remaining,
            files,
            branch,
            truncated,
            digest: String::new(),
        };
        while checkpoint.sealed_bytes().len() > MAX_CHECKPOINT_ARTIFACT_BYTES && checkpoint.shrink()
        {
        }
        checkpoint
    }

    /// Drop the least useful content first. False once nothing is left to drop.
    fn shrink(&mut self) -> bool {
        self.truncated = true;
        if self.files.len() > MIN_FILES_BEFORE_TEXT_SHRINKS {
            return self.files.pop().is_some();
        }
        let longest = if self.progress.len() >= self.goal.len() {
            &mut self.progress
        } else {
            &mut self.goal
        };
        if !longest.is_empty() {
            let half = cut_at(longest, longest.len() / 2).len();
            longest.truncate(half);
            return true;
        }
        self.files.pop().is_some() || self.remaining.pop().is_some()
    }

    fn sealed_bytes(&mut self) -> Vec<u8> {
        self.digest = self.expected_digest();
        serde_json::to_vec(self).unwrap_or_default()
    }

    fn expected_digest(&self) -> String {
        let mut unsealed = self.clone();
        unsealed.digest.clear();
        hex(&Sha256::digest(
            serde_json::to_vec(&unsealed).unwrap_or_default(),
        ))
    }

    fn verify(&self, key: &str) -> Result<(), CheckpointError> {
        let check = |ok: bool, detail| ok.then_some(()).ok_or(CheckpointError::Corrupt(detail));
        check(self.schema_version == SCHEMA_VERSION, "schema version")?;
        check(self.key == key, "run identity")?;
        check(self.sequence > 0, "sequence")?;
        check(valid_threshold(self.threshold_tokens), "threshold")?;
        check(self.tokens >= self.threshold_tokens, "token count")?;
        check(
            self.files.iter().all(|f| safe_relative_path(f)),
            "file path",
        )?;
        check(self.branch.as_deref().is_none_or(safe_branch), "branch")?;
        check(self.digest == self.expected_digest(), "digest")
    }

    /// Atomically write this checkpoint as `<dir>/<key>.json` and return its path.
    pub fn write(&mut self, dir: &Path) -> io::Result<PathBuf> {
        let name = file_name(&self.key).ok_or(io::ErrorKind::InvalidInput)?;
        let bytes = self.sealed_bytes();
        if self.verify(&self.key).is_err() || bytes.len() > MAX_CHECKPOINT_ARTIFACT_BYTES {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if !dir.is_absolute() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        fs::create_dir_all(dir)?;
        open_verified_dir(dir)?.atomic_replace(&name, &bytes)?;
        Ok(dir.join(name))
    }

    /// Read and verify `<dir>/<key>.json` without following links.
    pub fn load(dir: &Path, key: &str) -> Result<Self, CheckpointError> {
        let name = file_name(key).ok_or(CheckpointError::Corrupt("run identity"))?;
        let bytes = open_verified_dir(dir)
            .and_then(|dir| dir.bounded_read(&name, MAX_CHECKPOINT_ARTIFACT_BYTES))
            .map_err(|err| match err.kind() {
                io::ErrorKind::NotFound => CheckpointError::Missing,
                io::ErrorKind::InvalidData => CheckpointError::Corrupt("size"),
                kind => CheckpointError::Unreadable(kind),
            })?;
        let checkpoint: Self =
            serde_json::from_slice(&bytes).map_err(|_| CheckpointError::Corrupt("format"))?;
        checkpoint.verify(key)?;
        Ok(checkpoint)
    }

    /// The outcome that points a parent at this checkpoint.
    #[must_use]
    pub fn outcome(&self, path: &Path) -> CheckpointContinue {
        CheckpointContinue {
            outcome: CONTINUE_OUTCOME.into(),
            checkpoint_path: path.to_string_lossy().into_owned(),
            tokens: self.tokens,
            sequence: self.sequence,
        }
    }

    /// Render the checkpoint for the next child's prompt.
    #[must_use]
    pub fn render(&self) -> String {
        let list = |items: &[String]| {
            if items.is_empty() {
                "- none recorded".to_owned()
            } else {
                items
                    .iter()
                    .map(|item| format!("- {item}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            }
        };
        let or_none = |text: &str| {
            if text.is_empty() {
                "none recorded".to_owned()
            } else {
                text.to_owned()
            }
        };
        format!(
            "Goal:\n{}\n\nProgress:\n{}\n\nRemaining:\n{}\n\nModified files:\n{}\n\nBranch: {}",
            or_none(&self.goal),
            or_none(&self.progress),
            list(&self.remaining),
            list(&self.files),
            self.branch.as_deref().unwrap_or("unknown"),
        )
    }
}

/// The artifact file for `key`, or `None` when the key is not a plain file stem.
fn file_name(key: &str) -> Option<String> {
    safe_key(key).then(|| format!("{key}.json"))
}

fn safe_key(key: &str) -> bool {
    (1..=MAX_KEY_BYTES).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        && !key.starts_with('.')
}

/// Pin `session_id` to `key` on first event under `dir/<key>.session`.
/// Returns `Ok(true)` if `session_id` owns `key`, `Ok(false)` if another session already
/// pinned it (for example a nested CLI inheriting `FW_RUN_ID`), and `Err` on invalid
/// inputs or unreadable/unsafe directories.
pub fn pin_session(dir: &Path, key: &str, session_id: &str) -> io::Result<bool> {
    let trimmed = session_id.trim();
    if !safe_key(key)
        || trimmed.is_empty()
        || trimmed.len() > MAX_PINNED_SESSION_BYTES
        || trimmed.chars().any(char::is_control)
        || !dir.is_absolute()
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    fs::create_dir_all(dir)?;
    let verified = open_verified_dir(dir)?;
    let name = format!("{key}.session");
    if verified.create_exclusive(&name, trimmed.as_bytes())? {
        return Ok(true);
    }
    let existing = verified.published_read(&name, MAX_PINNED_SESSION_BYTES)?;
    Ok(std::str::from_utf8(&existing).is_ok_and(|stored| stored.trim() == trimmed))
}

/// Turn a tool's file argument into a path relative to `cwd`; `None` when it lies outside.
#[must_use]
pub fn relative_to(cwd: &Path, raw: &str) -> Option<String> {
    let slashed = |s: &str| s.replace('\\', "/");
    let file = slashed(raw.trim());
    let relative = if Path::new(raw.trim()).is_absolute() || file.starts_with('/') {
        let base = slashed(&cwd.to_string_lossy());
        let base = base.trim_end_matches('/');
        let head = file.get(..base.len())?;
        let same = if cfg!(windows) {
            head.eq_ignore_ascii_case(base)
        } else {
            head == base
        };
        file.get(base.len()..)
            .filter(|_| same && !base.is_empty())?
            .strip_prefix('/')?
            .to_owned()
    } else {
        file.strip_prefix("./").unwrap_or(&file).to_owned()
    };
    safe_relative_path(&relative).then_some(relative)
}

fn safe_relative_path(path: &str) -> bool {
    (1..=MAX_FILE_PATH_BYTES).contains(&path.len())
        && !path.starts_with('~')
        && !path.contains(['\\', ':'])
        && !path.chars().any(char::is_control)
        && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

fn safe_branch(branch: &str) -> bool {
    (1..=MAX_BRANCH_BYTES).contains(&branch.len())
        && !branch.contains("..")
        && !branch.chars().any(|c| c.is_control() || c.is_whitespace())
}

fn clean_text(text: &str) -> String {
    text.chars()
        .filter(|c| *c == '\n' || *c == '\t' || !c.is_control())
        .collect::<String>()
        .trim()
        .to_owned()
}

fn cut_at(text: &str, max: usize) -> &str {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
#[path = "child_checkpoint_tests.rs"]
mod tests;
