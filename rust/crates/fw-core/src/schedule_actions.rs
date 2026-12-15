#![forbid(unsafe_code)]
//! Pure scheduled-reply ingestion. Parsing never authorizes dispatch. Callers persist
//! fingerprints and charge run/window budgets atomically when admitting work.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const ACTION_ENVELOPE_VERSION: u32 = 1;
pub const MAX_REPLY_SCAN_BYTES: usize = 256 * 1024;
pub const MAX_ACTION_ENVELOPE_BYTES: usize = 32 * 1024;
pub const MAX_ACTIONS_PER_RUN: usize = 10;
pub const MAX_ACTION_TITLE_BYTES: usize = 256;
pub const MAX_ACTION_NOTES_BYTES: usize = 4096;
pub const MAX_REPO_SEGMENT_BYTES: usize = 100;
pub const DEFAULT_ACTIONS_PER_WINDOW: usize = 30;
pub const MIN_FENCE_CHARS: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionKind {
    BacklogTodo,
    QueueReview,
    ParallelThread,
}

/// Ordered from most to least urgent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Priority {
    P0,
    P1,
    #[default]
    P2,
    P3,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposedAction {
    pub kind: ActionKind,
    pub title: String,
    pub repo: Option<String>,
    #[serde(default)]
    pub priority: Priority,
    pub notes: Option<String>,
    #[serde(default)]
    pub requires_approval: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    version: u32,
    actions: Vec<Object<ProposedAction>>,
}

// Derived structs also accept positional arrays. Require JSON objects at both
// levels without losing duplicate-key errors by materializing a JSON Value.
struct Object<T>(T);
impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Visitor<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for Visitor<T> {
            type Value = Object<T>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON object")
            }
            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                map: M,
            ) -> Result<Self::Value, M::Error> {
                T::deserialize(serde::de::value::MapAccessDeserializer::new(map)).map(Object)
            }
        }
        d.deserialize_map(Visitor(std::marker::PhantomData))
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ActionParseOutcome {
    pub accepted: Vec<ProposedAction>,
    /// At most one fixed diagnostic. Never echo untrusted reply text.
    pub warnings: Vec<&'static str>,
}

/// Check the owner and repository components of an action destination.
pub fn valid_action_repo(repo: &str) -> bool {
    let segment = |s: &str| {
        !s.is_empty()
            && s.len() <= MAX_REPO_SEGMENT_BYTES
            && !matches!(s, "." | "..")
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    };
    repo.split_once('/').is_some_and(|(owner, name)| {
        segment(owner) && owner.starts_with(|c: char| c.is_ascii_alphanumeric()) && segment(name)
    })
}

fn validate(action: &ProposedAction) -> Result<(), &'static str> {
    if action.title.len() > MAX_ACTION_TITLE_BYTES
        || action.title.trim().is_empty()
        || action.title.trim().contains(char::is_control)
    {
        return Err("invalid action title");
    }
    if action
        .notes
        .as_ref()
        .is_some_and(|s| s.len() > MAX_ACTION_NOTES_BYTES)
    {
        return Err("action notes too long");
    }
    if action
        .repo
        .as_deref()
        .is_some_and(|repo| !valid_action_repo(repo))
    {
        return Err("invalid owner/repo");
    }
    Ok(())
}

pub fn content_fingerprint(action: &ProposedAction, schedule_id: &str) -> String {
    let mut hash = Sha256::new();
    let kind = match action.kind {
        ActionKind::BacklogTodo => "backlog_todo",
        ActionKind::QueueReview => "queue_review",
        ActionKind::ParallelThread => "parallel_thread",
    };
    let title = action
        .title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let repo = action
        .repo
        .as_deref()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    // Length prefixes avoid delimiter collisions. Schedule IDs are opaque and case sensitive.
    for field in [schedule_id.trim(), kind, &title, &repo] {
        hash.update((field.len() as u64).to_be_bytes());
        hash.update(field.as_bytes());
    }
    format!("{:x}", hash.finalize())
}

/// Only standalone triple-backtick orbis-actions fences are actionable. Skip
/// examples inside other fences. Reject the entire batch on any invalid block.
pub fn parse_action_envelopes(reply: &str, schedule_id: &str) -> ActionParseOutcome {
    match parse(reply, schedule_id) {
        Ok(accepted) => ActionParseOutcome {
            accepted,
            warnings: vec![],
        },
        Err(warning) => ActionParseOutcome {
            accepted: vec![],
            warnings: vec![warning],
        },
    }
}

fn parse(reply: &str, schedule_id: &str) -> Result<Vec<ProposedAction>, &'static str> {
    if reply.len() > MAX_REPLY_SCAN_BYTES {
        return Err("reply exceeds scan limit");
    }
    let mut accepted: Vec<ProposedAction> = Vec::new();
    let mut seen = std::collections::HashMap::<String, usize>::new();
    let mut lines = reply.split_inclusive('\n');
    while let Some(line) = lines.next() {
        let opener = line.trim_end();
        let Some(marker @ ('`' | '~')) = opener.trim_start().chars().next() else {
            continue;
        };
        let width = opener
            .trim_start()
            .chars()
            .take_while(|&c| c == marker)
            .count();
        if width < MIN_FENCE_CHARS {
            continue;
        }
        let tagged = opener == "```orbis-actions";
        let mut body = String::new();
        loop {
            let Some(line) = lines.next() else {
                if tagged {
                    return Err("unterminated action envelope");
                }
                return Ok(accepted);
            };
            let close = line.trim_end();
            if (tagged && close == "```")
                || (!tagged
                    && close.trim_start().len() >= width
                    && close.trim_start().chars().all(|c| c == marker))
            {
                break;
            }
            if tagged {
                if body.len() + line.len() > MAX_ACTION_ENVELOPE_BYTES {
                    return Err("action envelope too large");
                }
                body.push_str(line);
            }
        }
        if !tagged {
            continue;
        }
        let Object(envelope) = serde_json::from_str::<Object<Envelope>>(&body)
            .map_err(|_| "invalid action envelope")?;
        if envelope.version != ACTION_ENVELOPE_VERSION {
            return Err("unsupported action envelope version");
        }
        for Object(mut action) in envelope.actions {
            validate(&action)?;
            action.title = action.title.trim().to_owned();
            let key = content_fingerprint(&action, schedule_id);
            if let Some(&index) = seen.get(&key) {
                // Never silently discard a later approval request or conflicting details.
                let first = &mut accepted[index];
                first.requires_approval |= action.requires_approval || first.notes != action.notes;
            } else {
                if accepted.len() == MAX_ACTIONS_PER_RUN {
                    return Err("too many distinct actions");
                }
                seen.insert(key, accepted.len());
                accepted.push(action);
            }
        }
    }
    Ok(accepted)
}

#[derive(Debug, Clone)]
pub struct ActionPolicyConfig {
    pub max_actions_per_run: usize,
    pub max_actions_per_window: usize,
    pub allow_auto_queue: bool,
    pub max_priority: Priority,
    pub deny_recursive_schedule_creation: bool,
}

impl Default for ActionPolicyConfig {
    fn default() -> Self {
        Self {
            max_actions_per_run: MAX_ACTIONS_PER_RUN,
            max_actions_per_window: DEFAULT_ACTIONS_PER_WINDOW,
            allow_auto_queue: false,
            max_priority: Priority::P1,
            deny_recursive_schedule_creation: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Only this variant permits automatic creation. Use its effective priority.
    AutoQueue {
        priority: Priority,
    },
    NeedsApproval(&'static str),
    Rejected(&'static str),
}

/// The caller supplies the number already admitted this run and the current
/// window balance after prior admissions. No model field can grant approval.
pub fn evaluate_action_policy(
    action: &ProposedAction,
    config: &ActionPolicyConfig,
    admitted_this_run: usize,
    remaining_window_budget: usize,
) -> Decision {
    if let Err(reason) = validate(action) {
        return Decision::Rejected(reason);
    }
    if admitted_this_run >= config.max_actions_per_run.min(MAX_ACTIONS_PER_RUN) {
        return Decision::Rejected("run limit reached");
    }
    if admitted_this_run >= config.max_actions_per_window || remaining_window_budget == 0 {
        return Decision::Rejected("window limit reached");
    }
    if let Some(reason) = risk_marker(action, config) {
        return Decision::NeedsApproval(reason);
    }
    if action.requires_approval || !config.allow_auto_queue {
        return Decision::NeedsApproval("manual review required");
    }
    Decision::AutoQueue {
        priority: action.priority.max(config.max_priority).max(Priority::P1),
    }
}

// Conservative lexical hints, not a sandbox for executing arbitrary text.
// Split punctuation as well as whitespace so CLI flags and hyphenated prose match.
fn risk_marker(action: &ProposedAction, config: &ActionPolicyConfig) -> Option<&'static str> {
    let text = format!(
        "{} {}",
        action.title,
        action.notes.as_deref().unwrap_or_default()
    )
    .to_lowercase();
    let words: Vec<_> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    let has = |markers: &[&str]| words.iter().any(|word| markers.contains(word));
    if has(&[
        "delete", "deletes", "deleting", "deletion", "remove", "removing", "purge", "wipe",
        "destroy", "drop", "rm", "rmdir", "unlink", "erase", "truncate", "del",
    ]) {
        return Some("destructive operation");
    }
    if has(&["forcepush", "forcepushing"])
        || (has(&["push", "pushing", "pushes"])
            && (has(&["force", "forced", "f", "mirror"]) || text.contains('+')))
    {
        return Some("forced push");
    }
    if has(&["prod", "production", "live"])
        && words.iter().any(|w| {
            w.starts_with("deploy")
                || w.starts_with("release")
                || w.starts_with("publish")
                || matches!(
                    *w,
                    "rollout" | "roll" | "ship" | "push" | "promote" | "cutover"
                )
        })
    {
        return Some("production change");
    }
    if has(&[
        "secret",
        "secrets",
        "credential",
        "credentials",
        "password",
        "passwords",
        "token",
        "tokens",
        "apikey",
        "key",
        "keys",
        "passphrase",
        "env",
        "oauth",
        "bearer",
    ]) {
        return Some("sensitive material");
    }
    if has(&[
        "slack",
        "email",
        "emails",
        "mail",
        "social",
        "tweet",
        "twitter",
        "linkedin",
        "facebook",
        "instagram",
        "discord",
        "telegram",
        "mastodon",
        "bluesky",
        "reddit",
        "post",
        "posting",
        "publish",
        "smtp",
    ]) {
        return Some("external communication");
    }
    let schedule = words
        .iter()
        .any(|w| w.contains("schedul") || w.starts_with("cron"))
        || has(&[
            "recurring",
            "recurrence",
            "periodic",
            "timer",
            "loop",
            "repeat",
            "hourly",
            "daily",
            "weekly",
            "nightly",
        ])
        || text.contains("24/7");
    if schedule
        && (config.deny_recursive_schedule_creation
            || has(&[
                "create",
                "creating",
                "add",
                "new",
                "modify",
                "modifying",
                "change",
                "edit",
                "update",
                "enable",
                "disable",
                "start",
                "set",
                "register",
                "reschedule",
                "run",
                "install",
                "configure",
                "trigger",
                "cancel",
                "pause",
                "resume",
            ]))
    {
        return Some("schedule recursion");
    }
    None
}

#[cfg(test)]
mod tests;
