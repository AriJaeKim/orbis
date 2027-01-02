//! Opt-in `child_checkpoint` hook: hand a delegated child over before it compacts.
//!
//! After each tool call this reads the child's newest per-request token count from its own
//! transcript. At the threshold it writes one bounded, redacted checkpoint and tells the
//! child to stop with a leading `CONTINUE`, so the parent can start a fresh child from it.
//! It also runs when the session starts and at each prompt, only to record which session
//! owns a daemon run before a tool call can start a nested CLI.
//! Ordinary sessions, and subagents running inside a session, are never touched.
//!
//! Threshold order: the daemon's value for its own runs, then the module setting read by
//! [`hook_threshold`].
#![forbid(unsafe_code)]

use crate::core_compat::json::{parse_strict, JsonLimits};
use crate::core_compat::storage::{read_bytes_bounded, ReadState};
use crate::handoff_snapshot::{self as snapshot, T3_SUBAGENT_PREFIX, T3_THREAD_ENV};
use crate::registry::{POST_TOOL_USE, SESSION_START, USER_PROMPT_SUBMIT};
use crate::token_guard::History;
use fw_core::child_checkpoint::{
    checkpoint_cadence_due, hook_threshold, pin_session, relative_to, valid_threshold,
    CheckpointDraft, CheckpointReason, ChildCheckpoint, CHECKPOINT_CADENCE_TOKENS_ENV,
    CHECKPOINT_DIR_ENV, CHECKPOINT_SEQUENCE_ENV, CHECKPOINT_TOKENS_ENV, RUN_ID_ENV,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

/// Hook module name accepted by `fw-hook-shim --module child_checkpoint`.
pub const MODULE_NAME: &str = "child_checkpoint";
/// Canonical configuration file inside the skill directory.
pub const HOOKS_CONFIG_FILE: &str = "hooks-config.json";
/// Skill sub-directory for children no Orbis daemon started.
pub const UNMANAGED_DIR: &str = "child-checkpoints";
/// Context growth, in tokens, before a child that kept working is told again.
pub const RENEW_AFTER_TOKENS: u64 = 10_000;
/// Marks a delegated thread id assigned by an outer orchestrator.
const CHILD_THREAD_MARKER: char = '%';
const SESSION_KEY_PREFIX: &str = "session-";
const SESSION_HASH_HEX_CHARS: usize = 32;
const RECENT_REPLIES: usize = 3;
const PATCH_FILE_PREFIXES: [&str; 3] = ["*** Update File: ", "*** Add File: ", "*** Delete File: "];

type Env<'a> = &'a dyn Fn(&str) -> Option<String>;

/// Where one child's checkpoint lives and when it is due.
#[derive(Debug, PartialEq, Eq)]
struct Target {
    dir: PathBuf,
    key: String,
    /// Sequence already used up by the chain before this child.
    base_sequence: u32,
    threshold: u64,
    /// Optional proactive Young-Daly checkpoint cadence, in tokens, below `threshold`.
    cadence: Option<u64>,
    /// Managed by an Orbis daemon (`FW_RUN_ID` + `FW_CHILD_CHECKPOINT_DIR`).
    managed: bool,
}

/// The enabled module's threshold, or `None` when the module is off or invalid.
pub fn load_config(config_path: Option<&Path>, skill_dir: Option<&Path>) -> Option<u64> {
    let path = config_path
        .map(PathBuf::from)
        .or_else(|| skill_dir.map(|dir| dir.join(HOOKS_CONFIG_FILE)))?;
    let (bytes, state) = read_bytes_bounded(&path, None, snapshot::MAX_CONFIG_BYTES);
    if state != ReadState::Ok {
        return None;
    }
    let limits = JsonLimits::strict(snapshot::MAX_CONFIG_BYTES, snapshot::MAX_JSON_DEPTH);
    hook_threshold(&parse_strict(&bytes?, limits).ok()?)
}

/// True for a thread id or event flag that marks a child started by another agent.
fn delegated(event: &Value, env: Env<'_>) -> bool {
    let child_id =
        |id: &str| id.contains(CHILD_THREAD_MARKER) || id.starts_with(T3_SUBAGENT_PREFIX);
    ["t3_thread_id", "thread_id", "session_id"]
        .iter()
        .any(|key| event[*key].as_str().is_some_and(child_id))
        || env(T3_THREAD_ENV).as_deref().is_some_and(child_id)
        || event["subagent"] == true
        || event["delegated_child"] == true
}

fn target(
    event: &Value,
    configured: u64,
    config_path: Option<&Path>,
    skill_dir: Option<&Path>,
    env: Env<'_>,
) -> Option<Target> {
    // Events from a subagent inside this session still name the main transcript, so its
    // token count says nothing about the subagent, and the subagent must not hand over.
    if event["agent_id"].as_str().is_some_and(|id| !id.is_empty()) {
        return None;
    }
    if let Some(run_id) = env(RUN_ID_ENV).filter(|id| !id.is_empty()) {
        // Without a directory the daemon will not relaunch this run (a scheduled or
        // refill run, or the feature is off), so stopping it early would lose the work.
        let dir = PathBuf::from(env(CHECKPOINT_DIR_ENV).filter(|dir| !dir.is_empty())?);
        let threshold = env(CHECKPOINT_TOKENS_ENV)
            .and_then(|n| n.parse().ok())
            .filter(|n| valid_threshold(*n))
            .unwrap_or(configured);
        let cadence = env(CHECKPOINT_CADENCE_TOKENS_ENV)
            .and_then(|n| n.parse().ok())
            .filter(|&n| valid_threshold(n) && n < threshold);
        return Some(Target {
            dir,
            key: run_id,
            base_sequence: env(CHECKPOINT_SEQUENCE_ENV)
                .and_then(|n| n.parse().ok())
                .unwrap_or(0),
            threshold,
            cadence,
            managed: true,
        });
    }
    if !delegated(event, env) {
        return None;
    }
    let session = event["session_id"].as_str().filter(|s| !s.is_empty())?;
    let digest = Sha256::digest(session.as_bytes());
    let hash: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    let base_dir = skill_dir.or_else(|| config_path.and_then(Path::parent))?;
    Some(Target {
        dir: std::path::absolute(base_dir).ok()?.join(UNMANAGED_DIR),
        key: format!("{SESSION_KEY_PREFIX}{}", &hash[..SESSION_HASH_HEX_CHARS]),
        base_sequence: 0,
        threshold: configured,
        cadence: None,
        managed: false,
    })
}

/// Text of a Claude message, or of a Codex message payload.
fn message_text(message: &Value) -> Option<String> {
    let text = match &message["content"] {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|b| matches!(b["type"].as_str(), Some("text" | "output_text")))
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => return None,
    };
    Some(text.trim().to_owned()).filter(|text| !text.is_empty())
}

/// One tool call, as `(name, input)`.
fn tool_calls(row: &Value) -> Vec<(&str, Value)> {
    let payload = &row["payload"];
    match row["type"].as_str() {
        Some("assistant") => row["message"]["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|block| block["type"] == "tool_use")
            .filter_map(|block| Some((block["name"].as_str()?, block["input"].clone())))
            .collect(),
        Some("response_item") => {
            let raw = payload["arguments"]
                .as_str()
                .or_else(|| payload["input"].as_str());
            payload["name"]
                .as_str()
                .zip(raw)
                .map(|(name, raw)| {
                    let parsed = serde_json::from_str(raw).unwrap_or_else(|_| json!(raw));
                    vec![(name, parsed)]
                })
                .unwrap_or_default()
        }
        _ => Vec::new(),
    }
}

/// The files a call edits, as the tool spelled them.
fn edited_files(name: &str, input: &Value) -> Vec<String> {
    match name {
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => ["file_path", "notebook_path"]
            .iter()
            .filter_map(|key| input[*key].as_str().map(str::to_owned))
            .collect(),
        "apply_patch" => input
            .as_str()
            .or_else(|| input["input"].as_str())
            .unwrap_or_default()
            .lines()
            .filter_map(|line| {
                PATCH_FILE_PREFIXES
                    .iter()
                    .find_map(|p| line.strip_prefix(p))
            })
            .map(|path| path.trim().to_owned())
            .collect(),
        _ => Vec::new(),
    }
}

/// Unfinished steps from a plan tool call; `None` when the call is not a plan.
fn open_steps(name: &str, input: &Value) -> Option<Vec<String>> {
    let (steps, label) = match name {
        "TodoWrite" => (&input["todos"], "content"),
        "update_plan" => (&input["plan"], "step"),
        _ => return None,
    };
    let steps = steps.as_array()?.iter();
    Some(
        steps
            .filter(|step| step["status"] != "completed")
            .filter_map(|step| step[label].as_str().map(str::to_owned))
            .collect(),
    )
}

fn first_prompt(history: &History<'_>) -> Option<Option<String>> {
    let head = history.session_head_records()?;
    Some(head.into_iter().find_map(|row| match row["type"].as_str() {
        Some("user") => message_text(&row["message"]),
        Some("event_msg") if row["payload"]["type"] == "user_message" => {
            row["payload"]["message"].as_str().map(str::to_owned)
        }
        _ => None,
    }))
}

/// Collect what the transcript already states. Nothing here is inferred.
/// Returns `None` if the transcript contains corrupt lines or belongs to another session.
fn draft(event: &Value, history: &History<'_>) -> Option<CheckpointDraft> {
    let cwd = event["cwd"].as_str().unwrap_or_default();
    let mut replies = Vec::new();
    let mut remaining = None;
    let mut files: Vec<String> = Vec::new();
    // Newest first, so the latest plan and the most recently edited files win.
    for row in history.session_tail_records()? {
        let message = match row["type"].as_str() {
            Some("assistant") => &row["message"],
            Some("response_item") if row["payload"]["role"] == "assistant" => &row["payload"],
            _ => &Value::Null,
        };
        if replies.len() < RECENT_REPLIES {
            replies.extend(message_text(message));
        }
        for (name, input) in tool_calls(&row).iter().rev() {
            if remaining.is_none() {
                remaining = open_steps(name, input);
            }
            for file in edited_files(name, input) {
                if let Some(file) = relative_to(Path::new(cwd), &file) {
                    if !files.contains(&file) {
                        files.push(file);
                    }
                }
            }
        }
    }
    replies.reverse();
    let goal = first_prompt(history)?.unwrap_or_default();
    Some(CheckpointDraft {
        goal,
        progress: replies.join("\n\n"),
        remaining: remaining.unwrap_or_default(),
        files,
        branch: snapshot::git_branch(cwd),
    })
}

/// Claim the run for this session, write the checkpoint when due and return what to tell
/// the child.
fn evaluate(
    event: &Value,
    configured: u64,
    config_path: Option<&Path>,
    skill_dir: Option<&Path>,
    env: Env<'_>,
) -> Option<Value> {
    let may_checkpoint = match event["hook_event_name"].as_str()? {
        POST_TOOL_USE => true,
        SESSION_START | USER_PROMPT_SUBMIT => false,
        _ => return None,
    };
    let target = target(event, configured, config_path, skill_dir, env)?;
    let session = event["session_id"]
        .as_str()
        .filter(|s| !s.trim().is_empty())?;
    // A nested CLI inherits `FW_RUN_ID` / `FW_CHILD_CHECKPOINT_*`. It can only start from a
    // tool call, so pinning before the first one keeps the run with the outer session.
    if target.managed && !pin_session(&target.dir, &target.key, session).ok()? {
        return None;
    }
    if !may_checkpoint {
        return None;
    }
    let history = History::load(event)?;
    let tokens = history.context_tokens()?;
    let prior = ChildCheckpoint::load(&target.dir, &target.key).ok();
    let reason = if tokens >= target.threshold {
        if let Some(prior) = &prior {
            if prior.reason == CheckpointReason::ContextThreshold
                && (prior.tokens..prior.tokens.saturating_add(RENEW_AFTER_TOKENS))
                    .contains(&tokens)
            {
                // A lower count than last time means the child compacted and filled up again.
                // Only suppress duplicate ContextThreshold prompts; an earlier PreemptYield must
                // never delay a real ContextThreshold stop.
                return None;
            }
        }
        CheckpointReason::ContextThreshold
    } else {
        let cadence = target.cadence?;
        let prior_tokens = prior.as_ref().map(|p| p.tokens);
        if !checkpoint_cadence_due(tokens, prior_tokens, cadence) {
            return None;
        }
        CheckpointReason::PreemptYield
    };
    let sequence = prior
        .map_or(0, |prior| prior.sequence)
        .max(target.base_sequence)
        .checked_add(1)?;
    let draft = draft(event, &history)?;
    let mut checkpoint = ChildCheckpoint::from_draft_with_reason(
        &target.key,
        sequence,
        tokens,
        target.threshold,
        reason,
        chrono::Utc::now().to_rfc3339(),
        &draft,
        None,
    );
    // Without a saved checkpoint the child must keep going. The next tool call retries.
    let path = checkpoint.write(&target.dir).ok()?;
    if reason == CheckpointReason::PreemptYield {
        // Proactive cadence checkpoints persist silently without interrupting the child.
        return None;
    }
    let outcome = serde_json::to_string(&checkpoint.outcome(&path)).ok()?;
    let message = format!(
        "Context checkpoint: this delegated child is at {tokens} tokens (limit {}). A checkpoint \
         was saved. Do not start new work and do not compact. Leave files in a consistent state, \
         then end with a final reply whose first line is exactly CONTINUE, followed by what is \
         done, what remains, the files you changed, and this line:\n{outcome}\n\
         A fresh child will resume from the checkpoint. If the task is already finished, give \
         your normal final reply instead.",
        target.threshold
    );
    Some(json!({"hookSpecificOutput": {
        "hookEventName": POST_TOOL_USE, "additionalContext": message
    }}))
}

/// Testable entry point. Every failure leaves the child alone and prints `{}`.
pub fn run_io(
    reader: impl Read,
    config_path: Option<&Path>,
    skill_dir: Option<&Path>,
    env: Env<'_>,
) -> Value {
    let mut input = Vec::new();
    let read = reader
        .take(snapshot::MAX_STDIN_BYTES as u64 + 1)
        .read_to_end(&mut input);
    let respond = || {
        read.ok().filter(|n| *n <= snapshot::MAX_STDIN_BYTES)?;
        let threshold = load_config(config_path, skill_dir)?;
        let limits = JsonLimits::strict(snapshot::MAX_STDIN_BYTES, snapshot::MAX_JSON_DEPTH);
        let event = parse_strict(&input, limits).ok()?;
        evaluate(&event, threshold, config_path, skill_dir, env)
    };
    respond().unwrap_or_else(|| json!({}))
}

/// Run the hook on standard input.
pub fn run(config_path: Option<&Path>, skill_dir: Option<&Path>) {
    let output = run_io(io::stdin().lock(), config_path, skill_dir, &|key| {
        std::env::var(key).ok()
    });
    let _ = writeln!(io::stdout().lock(), "{output}");
}
