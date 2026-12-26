use super::*;

impl State {
    fn push(&mut self, recipients: Vec<String>, wake: Wake, human_originated: bool) {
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
            human_originated,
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
                    false,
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
    published_ms: Option<i64>,
}

fn collab_lines(mut text: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        if text.is_empty() {
            return None;
        }
        // ASCII LF cannot occur inside a multibyte UTF-8 character.
        let end = memchr::memchr(b'\n', text.as_bytes()).map_or(text.len(), |i| i + 1);
        let (line, rest) = text.split_at(end);
        text = rest;
        Some(line)
    })
}

fn entries(text: &str) -> Vec<Entry<'_>> {
    let mut parsed: Vec<(usize, Entry<'_>)> = Vec::new();
    let mut offset = 0;
    let mut fence = None;
    for raw in collab_lines(text) {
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
            && let Some((stamp, rest)) = rest.split_once(" · ").or_else(|| rest.split_once(" | "))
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
                    published_ms: DateTime::parse_from_rfc3339(stamp.trim())
                        .or_else(|_| DateTime::parse_from_str(stamp.trim(), "%Y-%m-%d %H:%M %z"))
                        .ok()
                        .map(|stamp| stamp.timestamp_millis()),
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

/// Exposed for the hot_paths benchmark.
#[doc(hidden)]
pub fn body_mentions(body: &str, alias: &str) -> bool {
    if !body.contains('@') {
        return false;
    }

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
    fn update_channel(&mut self, channel: &str, text: &str, config: &WakeConfig, now_ms: i64) {
        let subscribers = &config.subscribers;
        self.bot_loops.prune(now_ms);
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
        let is_first_poll = previous.is_none();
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
            let human = config
                .human_authors
                .contains(&entry.author.to_ascii_lowercase());
            let mut senders = subscribers.iter().filter(|(target, sub)| {
                entry.author.eq_ignore_ascii_case(target)
                    || sub
                        .aliases
                        .iter()
                        .any(|alias| entry.author.eq_ignore_ascii_case(alias))
            });
            let bot = senders.next().filter(|_| senders.next().is_none());
            let recent = if is_first_poll {
                entry.published_ms.is_some_and(|at_ms| {
                    at_ms <= now_ms
                        && at_ms > now_ms.saturating_sub(BOT_LOOP_WINDOW_SECS * MILLIS_PER_SEC)
                })
            } else {
                true
            };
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
                .map(|(target, _)| target)
                .filter(|target| {
                    if human {
                        if recent {
                            self.bot_loops.reset_for(target);
                        }
                        return true;
                    }
                    // A historical replay or an unknown author has no evidence
                    // of a live bot-to-bot exchange.
                    bot.is_none_or(|(sender, _)| {
                        if recent {
                            self.bot_loops.admit(sender, target, now_ms)
                        } else {
                            !self.bot_loops.is_held(sender, target, now_ms)
                        }
                    })
                })
                .cloned()
                .collect();
            self.push(
                recipients,
                Wake::Collab {
                    channel: channel.into(),
                    entry: id.clone(),
                    entry_type: entry.kind.into(),
                },
                human,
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
    delivery: DeliveryOps,
    config: WakeConfig,
    dir: VerifiedDir,
    /// Also holds the delivery ledger, which keeps authentication and billing holds.
    state_dir: PathBuf,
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

#[cfg(test)]
mod tests;

include!("runtime/routing.rs");
