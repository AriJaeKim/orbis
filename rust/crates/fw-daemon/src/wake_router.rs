//! Opt-in GitHub and collab polling. Consumers read a sequenced, metadata-only event feed.
//!
//! Loop prevention inspired by NousResearch/hermes-agent (gateway/bot_loop_guard.py),
//! MIT. See NOTICE.
#![forbid(unsafe_code)]

use crate::delivery_ledger;
use chrono::{DateTime, Utc};
use fw_contract::delivery::DeliveryHoldReason;
use fw_core::storage::VerifiedDir;
use fw_meters::ChildGuard;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    io::{self, Read},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const STATE_FILE: &str = "wake-router.json";
const STATE_VERSION: u32 = 1;
const MAX_STATE_BYTES: usize = 2 * 1024 * 1024;
const MAX_CHANNEL_BYTES: usize = 32 * 1024 * 1024;
const MAX_GH_BYTES: usize = 8 * 1024 * 1024;
const MAX_SOURCES: usize = 8;
const MAX_SUBSCRIBERS: usize = 32;
const BOT_LOOP_WINDOW_SECS: i64 = 120;
const MAX_BOT_EXCHANGES_IN_WINDOW: usize = 4;
const MILLIS_PER_SEC: i64 = 1000;
const HTTP_UNAUTHORIZED: u16 = 401;
const HTTP_PAYMENT_REQUIRED: u16 = 402;
const HTTP_FORBIDDEN: u16 = 403;
const HTTP_SERVER_ERROR_START: u16 = 500;
const HTTP_SERVER_ERROR_END: u16 = 599;
pub(crate) const MAX_WAKE_DELIVERY_BODY_BYTES: usize = 512;
const MAX_ID_BYTES: usize = 32;
const MAX_REPO_PART_BYTES: usize = 100;
const MAX_OPEN_PRS: usize = 1000;
const MAX_EVENTS: usize = 128;
const RECENT_ENTRIES: usize = 512;
const FIRST_RUN_LOOKBACK: usize = 20;
const SHORT_SHA_BYTES: usize = 7;
const SHA_BYTES: usize = 40;
const GH_TIMEOUT: Duration = Duration::from_secs(20);
const CHILD_POLL: Duration = Duration::from_millis(20);
const GH_FIELDS: &str = "number,headRefOid,isDraft,body,mergeable";
const BROADCAST_KINDS: &[&str] = &[
    "FINDING", "HANDOFF", "READY", "SIGN-OFF", "WARNING", "ALERT",
];
const ENTRY_KINDS: &[&str] = &[
    "NOTE",
    "STATUS",
    "READY",
    "FINDING",
    "RESPONSE",
    "HANDOFF",
    "SIGN-OFF",
    "QUESTION",
    "ANSWER",
    "WARNING",
    "ALERT",
    "CLAIM",
    "REQUEST",
    "REVIEW",
    "DECISION",
    "CORRECTION",
];

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WakeConfig {
    enabled: bool,
    repositories: BTreeMap<String, Vec<String>>,
    channels: BTreeMap<String, PathBuf>,
    subscribers: BTreeMap<String, Subscriber>,
    human_authors: BTreeSet<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Subscriber {
    aliases: Vec<String>,
    broadcast: bool,
    provider: Option<String>,
}

impl WakeConfig {
    pub fn from_config(root: &Value, skill: &Path) -> io::Result<Self> {
        let block = &root["daemon_wake_router"];
        if block["enabled"] != true {
            return Ok(Self::default());
        }
        let mut config: Self = serde_json::from_value(block.clone()).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, "invalid wake router config")
        })?;
        config.validate()?;
        config.human_authors = config
            .human_authors
            .into_iter()
            .map(|author| author.to_ascii_lowercase())
            .collect();
        for path in config.channels.values_mut() {
            *path = std::path::absolute(skill.join(&*path))?;
        }
        Ok(config)
    }

    fn validate(&self) -> io::Result<()> {
        let ids_valid = self.subscribers.len() <= MAX_SUBSCRIBERS
            && self.human_authors.len() <= MAX_SUBSCRIBERS
            && self.human_authors.iter().all(|author| valid_id(author))
            && self.subscribers.iter().all(|(id, sub)| {
                valid_id(id)
                    && sub.provider.as_deref().is_none_or(valid_id)
                    && sub.aliases.len() <= MAX_SUBSCRIBERS
                    && sub.aliases.iter().all(|alias| valid_id(alias))
                    && !self.human_authors.iter().any(|author| {
                        author.eq_ignore_ascii_case(id)
                            || sub
                                .aliases
                                .iter()
                                .any(|alias| author.eq_ignore_ascii_case(alias))
                    })
            });
        let channels_valid = self.channels.len() <= MAX_SOURCES
            && self.channels.iter().all(|(id, path)| {
                valid_id(id)
                    && path
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
                    && !path
                        .components()
                        .any(|part| part == std::path::Component::ParentDir)
            });
        let mut repos = BTreeSet::new();
        let repos_valid = self.repositories.len() <= MAX_SOURCES
            && self.repositories.iter().all(|(repo, targets)| {
                valid_repo(repo)
                    && repos.insert(repo.to_ascii_lowercase())
                    && !targets.is_empty()
                    && targets.len() <= MAX_SUBSCRIBERS
                    && targets.iter().all(|id| self.subscribers.contains_key(id))
            });
        if ids_valid
            && channels_valid
            && repos_valid
            && !self.subscribers.is_empty()
            && !(self.channels.is_empty() && self.repositories.is_empty())
        {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid wake router sources or subscribers",
            ))
        }
    }
}

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_ID_BYTES
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn valid_repo(repo: &str) -> bool {
    repo.split_once('/').is_some_and(|(owner, name)| {
        [owner, name].iter().all(|part| {
            !part.is_empty()
                && part.len() <= MAX_REPO_PART_BYTES
                && !matches!(*part, "." | "..")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        })
    })
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
enum Regression {
    #[serde(rename = "PASS@head")]
    Pass,
    #[serde(rename = "FAIL@head")]
    Fail,
    #[serde(rename = "unreported")]
    Unreported,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum Mergeability {
    Mergeable,
    Conflicting,
    Unknown,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct PrState {
    head: String,
    draft: bool,
    regression: Regression,
    mergeable: Mergeability,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GithubPr {
    number: u64,
    head_ref_oid: String,
    is_draft: bool,
    body: Option<String>,
    mergeable: Mergeability,
}

fn regression(body: &str, head: &str) -> Regression {
    let mut result = Regression::Unreported;
    for line in body.lines() {
        let line = line.trim_start_matches([' ', '\t', '-', '*']);
        let Some((label, value)) = line.split_once(':') else {
            continue;
        };
        if !label.trim().eq_ignore_ascii_case("regression") {
            continue;
        }
        let parts = value
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|part| !part.is_empty());
        let mut outcome = Regression::Unreported;
        for part in parts {
            match part.to_ascii_lowercase().as_str() {
                "pass" | "passed" | "green" => outcome = Regression::Pass,
                "fail" | "failed" | "red" => outcome = Regression::Fail,
                "at" | "on" => {}
                _ => {
                    if (SHORT_SHA_BYTES..=SHA_BYTES).contains(&part.len())
                        && part.bytes().all(|b| b.is_ascii_hexdigit())
                        && head[..part.len()].eq_ignore_ascii_case(part)
                    {
                        // Conflicting evidence for the same head stays failed.
                        if outcome == Regression::Fail {
                            return outcome;
                        }
                        if outcome == Regression::Pass {
                            result = outcome;
                        }
                    }
                    outcome = Regression::Unreported;
                }
            }
        }
    }
    result
}

fn fetch_prs(repo: &str) -> io::Result<Vec<GithubPr>> {
    let program = if cfg!(windows) { "gh.exe" } else { "gh" };
    let mut command = fw_core::child_env::command(program, fw_core::child_env::Child::Github);
    command
        .args([
            "pr",
            "list",
            "--repo",
            &format!("github.com/{repo}"),
            "--state",
            "open",
            "--limit",
            &MAX_OPEN_PRS.to_string(),
            "--json",
            GH_FIELDS,
        ])
        .env("GH_HOST", "github.com")
        .env("GH_PROMPT_DISABLED", "1")
        .env_remove("GH_DEBUG")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let mut child = ChildGuard::spawn_in_tree(&mut command)?;
    let stdout = child
        .child_mut()
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("missing gh pipe"))?;
    let (send, recv) = mpsc::sync_channel(1);
    let reader = thread::Builder::new()
        .name("fw-wake-gh-output".into())
        .spawn(move || {
            let mut data = Vec::new();
            let result = stdout
                .take((MAX_GH_BYTES + 1) as u64)
                .read_to_end(&mut data);
            let _ = send.send(result.map(|_| data));
        })?;
    let deadline = Instant::now() + GH_TIMEOUT;
    let status = loop {
        if let Some(status) = child.try_wait_exited()? {
            break status;
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "gh timed out"));
        }
        thread::sleep(CHILD_POLL);
    };
    drop(child);
    let data = recv
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(|_| io::Error::other("gh output unavailable"))??;
    let _ = reader.join();
    if !status.success() || data.len() > MAX_GH_BYTES {
        return Err(io::Error::other("gh poll failed"));
    }
    serde_json::from_slice(&data).map_err(|_| io::Error::other("invalid gh response"))
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Wake {
    PullRequest {
        repository: String,
        number: u64,
        state: PrState,
    },
    Collab {
        channel: String,
        entry: String,
        entry_type: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum WakeHoldReason {
    BotLoop,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(crate) struct BotPair {
    last: Option<(bool, i64)>,
    exchanges_ms: VecDeque<i64>,
    hold_until_ms: Option<i64>,
}

mod bot_pairs_serde {
    use super::BotPair;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::collections::BTreeMap;

    pub(super) fn serialize<S: Serializer>(
        pairs: &BTreeMap<(String, String), BotPair>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let rows: Vec<(&(String, String), &BotPair)> = pairs.iter().collect();
        rows.serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<BTreeMap<(String, String), BotPair>, D::Error> {
        let rows: Vec<((String, String), BotPair)> = Vec::deserialize(deserializer)?;
        Ok(rows.into_iter().collect())
    }
}

/// One pair per configured bot pair, independent of the channel that carried
/// the handoff. Each pair keeps up to MAX_BOT_EXCHANGES_IN_WINDOW reversals.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(crate) struct BotLoopGuard {
    #[serde(default, with = "bot_pairs_serde")]
    pairs: BTreeMap<(String, String), BotPair>,
}

impl BotLoopGuard {
    pub(crate) fn reset_for(&mut self, target: &str) {
        self.pairs
            .retain(|(first, second), _| first != target && second != target);
    }

    pub(crate) fn prune(&mut self, now_ms: i64) {
        let cutoff_ms = now_ms.saturating_sub(BOT_LOOP_WINDOW_SECS * MILLIS_PER_SEC);
        self.pairs.retain(|_, pair| {
            pair.last.is_some_and(|(_, at_ms)| at_ms > cutoff_ms)
                || pair.hold_until_ms.is_some_and(|until_ms| until_ms > now_ms)
        });
    }

    pub(crate) fn trim_to(&mut self, max_pairs: usize) {
        while self.pairs.len() > max_pairs {
            let oldest = self
                .pairs
                .iter()
                .min_by_key(|(_, pair)| {
                    pair.hold_until_ms
                        .or_else(|| pair.last.map(|(_, at)| at))
                        .unwrap_or(i64::MIN)
                })
                .map(|(k, _)| k.clone());
            let Some(key) = oldest else { break };
            self.pairs.remove(&key);
        }
    }

    fn pair_key(sender: &str, target: &str) -> (String, String) {
        if sender < target {
            (sender.into(), target.into())
        } else {
            (target.into(), sender.into())
        }
    }

    pub(crate) fn hold_until(&self, sender: &str, target: &str, now_ms: i64) -> Option<i64> {
        let pair = self.pairs.get(&Self::pair_key(sender, target))?;
        pair.hold_until_ms.filter(|&until_ms| now_ms < until_ms)
    }

    pub(crate) fn is_held(&self, sender: &str, target: &str, now_ms: i64) -> bool {
        self.hold_until(sender, target, now_ms).is_some()
    }

    pub(crate) fn admit(&mut self, sender: &str, target: &str, now_ms: i64) -> bool {
        let key = Self::pair_key(sender, target);
        let forward = sender < target;
        let pair = self.pairs.entry(key).or_default();
        if pair.hold_until_ms.is_some_and(|until_ms| now_ms < until_ms) {
            return false;
        }
        pair.hold_until_ms = None;
        let window_ms = BOT_LOOP_WINDOW_SECS * MILLIS_PER_SEC;
        let cutoff_ms = now_ms.saturating_sub(window_ms);
        while pair
            .exchanges_ms
            .front()
            .is_some_and(|&at_ms| at_ms <= cutoff_ms)
        {
            pair.exchanges_ms.pop_front();
        }
        if pair
            .last
            .is_some_and(|(last_forward, at_ms)| last_forward != forward && at_ms > cutoff_ms)
        {
            if pair.exchanges_ms.len() == MAX_BOT_EXCHANGES_IN_WINDOW {
                pair.hold_until_ms = pair
                    .exchanges_ms
                    .front()
                    .map(|at_ms| at_ms.saturating_add(window_ms));
                return false;
            }
            pair.exchanges_ms.push_back(now_ms);
        }
        pair.last = Some((forward, now_ms));
        true
    }

    fn active_holds(&self, now_ms: i64) -> Vec<BotLoopHold<'_>> {
        self.pairs
            .iter()
            .filter_map(|((first, second), pair)| {
                let until_ms = pair.hold_until_ms.filter(|&until_ms| until_ms > now_ms)?;
                Some(BotLoopHold {
                    first,
                    second,
                    reason: WakeHoldReason::BotLoop,
                    until_ms,
                })
            })
            .collect()
    }
}

#[derive(Serialize)]
struct BotLoopHold<'a> {
    first: &'a str,
    second: &'a str,
    reason: WakeHoldReason,
    until_ms: i64,
}

#[derive(Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum WakeDeliveryFeedback {
    Failed {
        target: String,
        provider: String,
        http_status: Option<u16>,
        code: Option<String>,
    },
    Cleared {
        target: String,
        provider: String,
    },
}

fn auth_billing_failure(status: Option<u16>, code: Option<&str>) -> Option<DeliveryHoldReason> {
    match (status, code) {
        (Some(HTTP_SERVER_ERROR_START..=HTTP_SERVER_ERROR_END), _) => None,
        (Some(HTTP_PAYMENT_REQUIRED), _)
        | (_, Some("insufficient_quota" | "credit_balance_too_low")) => {
            Some(DeliveryHoldReason::Billing)
        }
        (Some(HTTP_UNAUTHORIZED | HTTP_FORBIDDEN), _) | (_, Some("invalid_api_key")) => {
            Some(DeliveryHoldReason::Authentication)
        }
        _ => None,
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Event {
    sequence: u64,
    recipients: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    human_originated: bool,
    #[serde(flatten)]
    wake: Wake,
}

#[derive(Clone, Default, Deserialize, Serialize)]
struct Cursor {
    count: usize,
    anchor: Option<String>,
    recent: VecDeque<String>,
}

#[derive(Clone, Deserialize, Serialize)]
struct State {
    version: u32,
    sequence: u64,
    events: VecDeque<Event>,
    channels: BTreeMap<String, Cursor>,
    repos: BTreeMap<String, BTreeMap<u64, PrState>>,
    #[serde(skip)]
    bot_loops: BotLoopGuard,
}

impl Default for State {
    fn default() -> Self {
        Self {
            version: STATE_VERSION,
            sequence: 0,
            events: VecDeque::new(),
            channels: BTreeMap::new(),
            repos: BTreeMap::new(),
            bot_loops: BotLoopGuard::default(),
        }
    }
}

mod runtime;
pub use runtime::body_mentions;
pub(crate) use runtime::WakeRouter;
