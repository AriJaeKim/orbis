//! Opt-in GitHub and collab polling. Consumers read a sequenced, metadata-only event feed.
#![forbid(unsafe_code)]

use fw_core::storage::VerifiedDir;
use fw_meters::ChildGuard;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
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
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Subscriber {
    aliases: Vec<String>,
    broadcast: bool,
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
        for path in config.channels.values_mut() {
            *path = std::path::absolute(skill.join(&*path))?;
        }
        Ok(config)
    }

    fn validate(&self) -> io::Result<()> {
        let ids_valid = self.subscribers.len() <= MAX_SUBSCRIBERS
            && self.subscribers.iter().all(|(id, sub)| {
                valid_id(id)
                    && sub.aliases.len() <= MAX_SUBSCRIBERS
                    && sub.aliases.iter().all(|alias| valid_id(alias))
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
    let mut command = Command::new(program);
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

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Event {
    sequence: u64,
    recipients: Vec<String>,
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
}

impl Default for State {
    fn default() -> Self {
        Self {
            version: STATE_VERSION,
            sequence: 0,
            events: VecDeque::new(),
            channels: BTreeMap::new(),
            repos: BTreeMap::new(),
        }
    }
}

impl State {
    fn push(&mut self, recipients: Vec<String>, wake: Wake) {
        if recipients.is_empty() {
            return;
        }
        self.sequence += 1;
        if self.events.len() == MAX_EVENTS {
            self.events.pop_front();
        }
        self.events.push_back(Event {
            sequence: self.sequence,
            recipients,
            wake,
        });
    }

    fn update_prs(&mut self, repository: &str, recipients: &[String], prs: Vec<GithubPr>) -> bool {
        let mut current = BTreeMap::new();
        let old = self.repos.get(repository);
        // A saturated result may omit open PRs. Keep the previous snapshot intact.
        if prs.len() >= MAX_OPEN_PRS {
            return false;
        }
        for pr in prs {
            if pr.number == 0
                || pr.head_ref_oid.len() != SHA_BYTES
                || !pr.head_ref_oid.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return false;
            }
            let previous = old.and_then(|snapshot| snapshot.get(&pr.number));
            let mergeable = previous
                .filter(|state| {
                    state.head.eq_ignore_ascii_case(&pr.head_ref_oid)
                        && pr.mergeable == Mergeability::Unknown
                })
                .map_or(pr.mergeable, |state| state.mergeable);
            let fp = PrState {
                regression: regression(pr.body.as_deref().unwrap_or_default(), &pr.head_ref_oid),
                head: pr.head_ref_oid.to_ascii_lowercase(),
                draft: pr.is_draft,
                mergeable,
            };
            if current.insert(pr.number, fp).is_some() {
                return false;
            }
        }
        let old = self.repos.remove(repository).unwrap_or_default();
        let targets: BTreeSet<_> = recipients.iter().cloned().collect();
        for (&number, state) in &current {
            let previous = old.get(&number);
            if previous != Some(state)
                && (!state.draft
                    || state.regression != Regression::Unreported
                    || previous.is_some_and(|prev| {
                        !prev.draft
                            || prev.regression != Regression::Unreported
                            || (prev.head == state.head
                                && prev.mergeable != state.mergeable
                                && state.mergeable != Mergeability::Unknown)
                    }))
            {
                self.push(
                    targets.iter().cloned().collect(),
                    Wake::PullRequest {
                        repository: repository.into(),
                        number,
                        state: state.clone(),
                    },
                );
            }
        }
        self.repos.insert(repository.into(), current);
        true
    }
}

struct Entry<'a> {
    author: &'a str,
    kind: &'static str,
    heading: &'a str,
    body: &'a str,
}

fn entries(text: &str) -> Vec<Entry<'_>> {
    let mut parsed: Vec<(usize, Entry<'_>)> = Vec::new();
    let mut offset = 0;
    let mut fence = None;
    for raw in text.split_inclusive('\n') {
        let line = raw.trim_end_matches(['\r', '\n']);
        let trimmed = line.trim_start();
        if let Some(mark) = fence_marker(trimmed) {
            if fence.is_none() {
                fence = Some(mark);
            } else if fence == Some(mark) {
                fence = None;
            }
        } else if fence.is_none()
            && let Some((author, rest)) =
                line.strip_prefix("### [").and_then(|l| l.split_once("] "))
            && valid_id(author)
            && let Some((_, rest)) = rest.split_once(" · ").or_else(|| rest.split_once(" | "))
            && let Some(kind) = rest.split_whitespace().next()
            && let Some(kind) = ENTRY_KINDS.iter().copied().find(|known| *known == kind)
        {
            if let Some((start, last)) = parsed.last_mut() {
                last.body = text[*start..offset].trim();
            }
            parsed.push((
                offset + raw.len(),
                Entry {
                    author,
                    kind,
                    heading: line,
                    body: "",
                },
            ));
        }
        offset += raw.len();
    }
    if let Some((start, last)) = parsed.last_mut() {
        last.body = text[*start..].trim();
    }
    parsed.into_iter().map(|(_, entry)| entry).collect()
}

fn mentioned(text: &str, alias: &str) -> bool {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '@' | '-' | '_')))
        .any(|word| {
            word.strip_prefix('@')
                .is_some_and(|id| id.eq_ignore_ascii_case(alias))
        })
}

fn body_mentions(body: &str, alias: &str) -> bool {
    let mut fence = None;
    body.lines().any(|line| {
        let trimmed = line.trim_start();
        if let Some(mark) = fence_marker(trimmed) {
            if fence.is_none() {
                fence = Some(mark);
            } else if fence == Some(mark) {
                fence = None;
            }
            return false;
        }
        fence.is_none() && !trimmed.starts_with('>') && mentioned(trimmed, alias)
    })
}

fn fence_marker(line: &str) -> Option<u8> {
    const FENCE_WIDTH: usize = 3;
    let first = *line.as_bytes().first()?;
    (matches!(first, b'\x60' | b'~')
        && line
            .bytes()
            .take(FENCE_WIDTH)
            .filter(|b| *b == first)
            .count()
            == FENCE_WIDTH)
        .then_some(first)
}

fn fingerprint(entry: &Entry<'_>) -> String {
    let mut sha = Sha256::new();
    sha.update(entry.heading.as_bytes());
    sha.update(b"\n");
    // Normalize line endings so ordinary channel rotation does not replay entries.
    for line in entry.body.lines() {
        sha.update(line.as_bytes());
        sha.update(b"\n");
    }
    hex::encode(sha.finalize())
}

impl State {
    fn update_channel(
        &mut self,
        channel: &str,
        text: &str,
        subscribers: &BTreeMap<String, Subscriber>,
    ) {
        let entries = entries(text);
        let ids: Vec<_> = entries.iter().map(fingerprint).collect();
        let previous = self.channels.remove(channel);
        let start = match &previous {
            Some(cursor) if cursor.count == 0 => 0,
            Some(cursor) if ids.get(cursor.count - 1) == cursor.anchor.as_ref() => cursor.count,
            Some(cursor) => ids
                .iter()
                .position(|id| Some(id) == cursor.anchor.as_ref())
                .map_or(0, |pos| pos + 1),
            None => ids.len().saturating_sub(FIRST_RUN_LOOKBACK),
        };
        let mut recent = previous.map_or_else(VecDeque::new, |cursor| cursor.recent);
        let mut seen: BTreeSet<String> = recent.iter().cloned().collect();
        for (entry, id) in entries.iter().zip(&ids).skip(start) {
            if !seen.insert(id.clone()) {
                continue;
            }
            recent.push_back(id.clone());
            if recent.len() > RECENT_ENTRIES
                && let Some(evicted) = recent.pop_front()
            {
                seen.remove(&evicted);
            }
            let recipients = subscribers
                .iter()
                .filter(|(target, subscriber)| {
                    !entry.author.eq_ignore_ascii_case(target)
                        && !subscriber
                            .aliases
                            .iter()
                            .any(|alias| entry.author.eq_ignore_ascii_case(alias))
                        && ((subscriber.broadcast && BROADCAST_KINDS.contains(&entry.kind))
                            || std::iter::once(target.as_str())
                                .chain(subscriber.aliases.iter().map(String::as_str))
                                .any(|alias| {
                                    mentioned(entry.heading, alias)
                                        || body_mentions(entry.body, alias)
                                }))
                })
                .map(|(target, _)| target.clone())
                .collect();
            self.push(
                recipients,
                Wake::Collab {
                    channel: channel.into(),
                    entry: id.clone(),
                    entry_type: entry.kind.into(),
                },
            );
        }
        self.channels.insert(
            channel.into(),
            Cursor {
                count: ids.len(),
                anchor: ids.last().cloned(),
                recent,
            },
        );
    }
}

fn read_channel(path: &Path) -> io::Result<String> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("missing channel parent"))?;
    let name = path
        .file_name()
        .and_then(|leaf| leaf.to_str())
        .ok_or_else(|| io::Error::other("invalid channel name"))?;
    let data = VerifiedDir::strict(parent)?.bounded_read(name, MAX_CHANNEL_BYTES)?;
    String::from_utf8(data).map_err(|_| io::Error::other("channel is not UTF-8"))
}

pub(crate) struct WakeRouter {
    config: WakeConfig,
    dir: VerifiedDir,
    state: Mutex<State>,
    issues: Mutex<Vec<String>>,
    running: AtomicBool,
}

struct PollSlot(Arc<WakeRouter>);

impl Drop for PollSlot {
    fn drop(&mut self) {
        self.0.running.store(false, Ordering::Release);
    }
}

impl WakeRouter {
    pub(crate) fn open(config: WakeConfig, dir: &Path) -> io::Result<Option<Arc<Self>>> {
        if !config.enabled {
            return Ok(None);
        }
        let dir = VerifiedDir::strict(&std::path::absolute(dir)?)?;
        let state = match dir.bounded_read(STATE_FILE, MAX_STATE_BYTES) {
            Ok(data) => serde_json::from_slice::<State>(&data)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => State::default(),
            Err(e) => return Err(e),
        };
        if state.version != STATE_VERSION
            || state.events.len() > MAX_EVENTS
            || state
                .channels
                .values()
                .any(|cursor| cursor.recent.len() > RECENT_ENTRIES)
            || state.repos.values().any(|repo| repo.len() > MAX_OPEN_PRS)
            || state.sequence > u64::MAX / 2
        {
            return Err(io::Error::other("invalid wake router state"));
        }
        Ok(Some(Arc::new(Self {
            config,
            dir,
            state: Mutex::new(state),
            issues: Mutex::new(Vec::new()),
            running: AtomicBool::new(false),
        })))
    }

    pub(crate) fn start(self: &Arc<Self>) -> io::Result<bool> {
        if self.running.swap(true, Ordering::AcqRel) {
            return Ok(false);
        }
        let slot = PollSlot(Arc::clone(self));
        thread::Builder::new()
            .name("fw-wake-poll".into())
            .spawn(move || {
                slot.0.poll();
                drop(slot);
            })?;
        Ok(true)
    }

    fn poll(&self) {
        self.poll_with(read_channel, fetch_prs);
    }

    fn poll_with(
        &self,
        channel_reader: impl Fn(&Path) -> io::Result<String>,
        pr_fetcher: impl Fn(&str) -> io::Result<Vec<GithubPr>>,
    ) {
        let mut next = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let mut issues = Vec::new();
        next.channels
            .retain(|id, _| self.config.channels.contains_key(id));
        next.repos
            .retain(|id, _| self.config.repositories.contains_key(id));
        for (channel, path) in &self.config.channels {
            match channel_reader(path) {
                Ok(data) => next.update_channel(channel, &data, &self.config.subscribers),
                Err(_) => issues.push(format!("channel_unavailable:{channel}")),
            }
        }
        for (repo, targets) in &self.config.repositories {
            let valid = match pr_fetcher(repo) {
                Ok(prs) => next.update_prs(repo, targets, prs),
                Err(_) => false,
            };
            if !valid {
                issues.push(format!("github_poll_failed:{repo}"));
            }
        }
        match serde_json::to_vec(&next) {
            Ok(data)
                if data.len() <= MAX_STATE_BYTES
                    && self.dir.atomic_replace(STATE_FILE, &data).is_ok() =>
            {
                *self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = next;
            }
            _ => issues.push("state_write_failed".into()),
        }
        *self
            .issues
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = issues;
    }

    pub(crate) fn status(&self) -> Value {
        let running = self.running.load(Ordering::Acquire);
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let issues = self
            .issues
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        serde_json::json!({
            "schema_version": STATE_VERSION,
            "running": running,
            "latest_sequence": state.sequence,
            "discarded_through": state.events.front().map_or(state.sequence, |event| event.sequence - 1),
            "events": state.events,
            "issues": *issues,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const REPO: &str = "owner/repository";
    const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
    const NEW_HEAD: &str = "abcdef0123456789abcdef0123456789abcdef01";

    fn pr(head: &str, draft: bool, body: &str, mergeable: Mergeability) -> GithubPr {
        GithubPr {
            number: 42,
            head_ref_oid: head.into(),
            is_draft: draft,
            body: Some(body.into()),
            mergeable,
        }
    }

    #[test]
    fn wake_router_tracks_exact_head_regression_draft_and_mergeability() {
        let mut state = State::default();
        let targets = ["review".into(), "review".into()];
        let mut update = |head, draft, body, mergeable| {
            assert!(state.update_prs(REPO, &targets, vec![pr(head, draft, body, mergeable)]));
            state.sequence
        };
        assert_eq!(update(HEAD, true, "", Mergeability::Unknown), 0);
        assert_eq!(
            update(
                HEAD,
                true,
                "Regression: PASS at abcdef0",
                Mergeability::Unknown
            ),
            0
        );
        assert_eq!(
            update(
                HEAD,
                true,
                "- Regression: PASS@0123456",
                Mergeability::Mergeable
            ),
            1
        );
        assert_eq!(
            update(
                HEAD,
                true,
                "- Regression: PASS@0123456",
                Mergeability::Unknown
            ),
            1
        );
        assert_eq!(
            update(
                HEAD,
                true,
                "Regression: PASS at 0123456, FAIL@0123456",
                Mergeability::Conflicting
            ),
            2
        );
        assert_eq!(
            update(
                HEAD,
                false,
                "Regression: FAIL@0123456",
                Mergeability::Conflicting
            ),
            3
        );
        assert_eq!(
            update(
                NEW_HEAD,
                false,
                "Regression: FAIL@0123456",
                Mergeability::Unknown
            ),
            4
        );
        assert_eq!(
            update(
                NEW_HEAD,
                false,
                "Regression: FAIL@0123456",
                Mergeability::Mergeable
            ),
            5
        );
        let report = serde_json::to_value(&state.events).unwrap();
        assert_eq!(report[0]["state"]["regression"], "PASS@head");
        assert_eq!(report[1]["state"]["regression"], "FAIL@head");
        assert_eq!(report[1]["state"]["mergeable"], "CONFLICTING");
        assert_eq!(report[3]["state"]["regression"], "unreported");
        assert_eq!(report[0]["recipients"], json!(["review"]));
    }

    #[test]
    fn wake_router_rejects_incomplete_or_invalid_github_snapshot_without_mutating_state() {
        let mut state = State::default();
        let targets = ["review".into()];
        assert!(state.update_prs(
            REPO,
            &targets,
            vec![pr(HEAD, false, "", Mergeability::Unknown)]
        ));
        let before = serde_json::to_vec(&state).unwrap();
        let saturated = (0..MAX_OPEN_PRS)
            .map(|_| pr(HEAD, false, "", Mergeability::Unknown))
            .collect();
        assert!(!state.update_prs(REPO, &targets, saturated));
        let duplicate = || pr(NEW_HEAD, false, "", Mergeability::Unknown);
        assert!(!state.update_prs(REPO, &targets, vec![duplicate(), duplicate()]));
        assert!(!state.update_prs(
            REPO,
            &targets,
            vec![pr("invalid", false, "", Mergeability::Unknown)]
        ));
        assert_eq!(serde_json::to_vec(&state).unwrap(), before);
    }

    fn config(dir: &Path) -> WakeConfig {
        WakeConfig::from_config(
            &json!({"daemon_wake_router": {
                "enabled": true,
                "channels": {"team": "channel.md"},
                "subscribers": {"review": {"aliases":["reviewer"]}}
            }}),
            dir,
        )
        .unwrap()
    }

    #[test]
    fn wake_router_cursors_survive_restart_rotation_and_source_failure() {
        let dir = crate::storage::tests::temp_root("fw-wake-cursor");
        let channel = dir.join("channel.md");
        let a = "### [author] 2026-01-01 00:00 +0000 · NOTE — sensitive heading\n\n@reviewer ghp_example_secret\n";
        let b = "### [author] 2026-01-01 00:01 +0000 · HANDOFF — work\n\n@review see channel\n";
        let ignored = "### [reviewer] 2026-01-01 00:02 +0000 · READY — own note\n\n@review\n";
        let quoted =
            "### [author] 2026-01-01 00:03 +0000 · NOTE — quoted evidence\n\n> @reviewer\n";
        std::fs::write(&channel, a).unwrap();
        let router = WakeRouter::open(config(&dir), &dir).unwrap().unwrap();
        router.poll();
        assert_eq!(router.status()["latest_sequence"], 1);
        drop(router);

        let router = WakeRouter::open(config(&dir), &dir).unwrap().unwrap();
        router.poll_with(
            |_| Err(io::Error::other("sensitive read error")),
            |_| unreachable!(),
        );
        assert_eq!(
            router.status()["issues"],
            json!(["channel_unavailable:team"])
        );
        assert_eq!(router.status()["latest_sequence"], 1);
        std::fs::write(&channel, format!("{a}\n{b}\n{ignored}\n{quoted}")).unwrap();
        router.poll();
        std::fs::write(&channel, format!("{b}\n{quoted}")).unwrap();
        router.poll();
        let status = router.status();
        assert_eq!(status["latest_sequence"], 2);
        assert_eq!(status["events"][1]["entry_type"], "HANDOFF");
        assert_eq!(status["events"][1]["recipients"], json!(["review"]));
        assert!(!status.to_string().contains("sensitive"));
        assert!(!status.to_string().contains("ghp_example_secret"));
        drop(router);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn wake_router_bounds_feed_and_reports_discarded_sequences() {
        let dir = crate::storage::tests::temp_root("fw-wake-cap");
        let channel = dir.join("channel.md");
        std::fs::write(&channel, "").unwrap();
        let router = WakeRouter::open(config(&dir), &dir).unwrap().unwrap();
        router.poll();
        let data: String = (0..MAX_EVENTS + 3)
            .map(|i| {
                format!("### [author] 2026-01-01 00:00 +0000 · NOTE — task {i}\n\n@review\n\n")
            })
            .collect();
        std::fs::write(&channel, data).unwrap();
        router.poll();
        let status = router.status();
        assert_eq!(status["events"].as_array().unwrap().len(), MAX_EVENTS);
        assert_eq!(status["discarded_through"], 3);
        assert_eq!(status["events"][0]["sequence"], 4);
        router.poll();
        assert_eq!(router.status(), status);
        drop(router);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn wake_router_rejects_invalid_sources_and_defaults_off() {
        let root = Path::new(".");
        assert!(!WakeConfig::from_config(&json!({}), root).unwrap().enabled);
        for invalid in [
            "--help",
            "github.example/owner/repo",
            "owner/../repo",
            "owner/name?query",
        ] {
            assert!(
                WakeConfig::from_config(
                    &json!({"daemon_wake_router": {
                        "enabled": true,
                        "repositories": {(invalid): ["review"]},
                        "subscribers": {"review": {}}
                    }}),
                    root
                )
                .is_err()
            );
        }
        assert!(WakeConfig::from_config(&json!({"daemon_wake_router": {
            "enabled": true, "channels": {"team": "../channel.md"}, "subscribers": {"review": {}}
        }}), root).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn wake_router_rejects_linked_files_and_ancestors() {
        use std::os::unix::fs::symlink;
        let dir = crate::storage::tests::temp_root("fw-wake-links");
        let real = dir.join("real");
        std::fs::create_dir(&real).unwrap();
        let alias = dir.join("alias");
        symlink(&real, &alias).unwrap();
        assert!(WakeRouter::open(config(&alias), &alias).is_err());

        let other = real.join("other.md");
        std::fs::write(&other, "").unwrap();
        symlink(&other, real.join("channel.md")).unwrap();
        assert!(read_channel(&real.join("channel.md")).is_err());
        let router = WakeRouter::open(config(&real), &real).unwrap().unwrap();
        symlink(&other, real.join(STATE_FILE)).unwrap();
        router.poll();
        assert_eq!(
            router.status()["issues"],
            json!(["channel_unavailable:team", "state_write_failed"])
        );
        assert_eq!(std::fs::read(&other).unwrap(), b"");
        assert!(WakeRouter::open(config(&real), &real).is_err());
        drop(router);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
