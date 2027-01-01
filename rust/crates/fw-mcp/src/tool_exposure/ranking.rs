//! Deterministic tool ranking. See the parent module for attribution.
use super::{SearchableTool, MAX_RESULTS, TOOL_CALL, TOOL_SEARCH};
use fw_core::bm25::{
    ascii_identifiers as identifiers, ascii_words as words, idf as bm25_idf, stem_english,
    tf_norm as bm25_tf_norm,
};
use std::{
    borrow::Cow,
    collections::{BTreeSet, HashMap},
};
/// Search term that also surfaces the scheduling tool in proxy mode.
const SCHEDULE_TOOL: &str = "schedule_task";
const REMINDER_TERMS: [&str; 3] = ["remind", "reminder", "reminders"];

const TOOL_NAME_WEIGHT: f64 = 3.0;
const TOOL_DESCRIPTION_WEIGHT: f64 = 1.0;
const TOOL_SUBSTRING_BONUS: f64 = 0.5;
const MIN_PREFIX_MATCH_BYTES: usize = 3;
const STOP_WORDS: &[&str] = &[
    "a", "an", "the", "to", "is", "in", "by", "for", "of", "this", "my", "and", "are", "do",
    "i", "me", "on", "it", "with",
];

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum NameMatch {
    None,
    Prefix,
    ExactTerm,
    ExactQuery,
}

struct SearchDocument<'a> {
    tool: &'a SearchableTool,
    name: String,
    name_terms: BTreeSet<String>,
    description_counts: HashMap<String, usize>,
    description_length: usize,
}

impl<'a> SearchDocument<'a> {
    fn new(tool: &'a SearchableTool) -> Self {
        let name = tool.name.to_ascii_lowercase();
        let name_terms = words(&name)
            .chain(std::iter::once(name.as_str()))
            .map(|term| stem_english(term).into_owned())
            .collect();
        let mut description_counts = HashMap::new();
        let mut description_length = 0;
        let description = tool.description.to_ascii_lowercase();
        for term in words(&description) {
            *description_counts
                .entry(stem_english(term).into_owned())
                .or_default() += 1;
            description_length += 1;
        }
        // Keep underscored identifiers searchable as units, without counting the
        // same text twice towards document length.
        for term in identifiers(&description).filter(|term| term.contains('_')) {
            *description_counts.entry(term.to_owned()).or_default() += 1;
        }
        Self {
            tool,
            name,
            name_terms,
            description_counts,
            description_length,
        }
    }

    fn name_match(&self, query: &str, identifiers: &[&str]) -> NameMatch {
        let trimmed = query.trim();
        if self.name == trimmed {
            NameMatch::ExactQuery
        } else if identifiers.contains(&self.name.as_str()) {
            NameMatch::ExactTerm
        } else if (!trimmed.is_empty() && self.name.starts_with(trimmed))
            || identifiers
                .iter()
                .any(|&term| term.len() >= MIN_PREFIX_MATCH_BYTES && self.name.starts_with(term))
        {
            NameMatch::Prefix
        } else {
            NameMatch::None
        }
    }

    fn score(&self, idf: &[(Cow<'_, str>, f64)], average_length: f64, identifiers: &[&str]) -> f64 {
        let bm25: f64 = idf
            .iter()
            .map(|(term, idf)| {
                let term = term.as_ref();
                let text_score = self.description_counts.get(term).map_or(0.0, |&count| {
                    TOOL_DESCRIPTION_WEIGHT
                        * bm25_tf_norm(count as f64, self.description_length, average_length)
                });
                let name_score = if self.name_terms.contains(term) {
                    TOOL_NAME_WEIGHT
                } else {
                    0.0
                };
                idf * (text_score + name_score)
            })
            .sum();
        let substring_bonus = if identifiers
            .iter()
            .any(|&term| term.len() >= MIN_PREFIX_MATCH_BYTES && self.name.contains(term))
        {
            TOOL_SUBSTRING_BONUS
        } else {
            0.0
        };
        bm25 + substring_bonus
    }
}

// Expand common user vocabulary into catalog terms. The regular BM25 scorer
// still ranks enabled descriptors, including new tools that use these terms.
fn synonyms(word: &str) -> &'static [&'static str] {
    match word {
        "quota" | "consumption" | "spent" => &["usage"],
        "past" | "historical" => &["history"],
        "pool" | "pools" => &["gate"],
        "assign" | "child" => &["delegate"],
        "progress" | "progressing" | "state" => &["status"],
        "conversation" | "conversations" | "chat" | "chats" => &["thread"],
        "start" | "spawn" => &["launch"],
        "new" => &["create", "launch"],
        "inbox" | "unread" => &["poll"],
        "update" | "edit" | "modify" => &["upsert"],
        "show" | "browse" => &["list"],
        "recurring" | "periodic" | "cron" => &["schedule"],
        "remove" | "forget" => &["delete"],
        "priority" | "highest" => &["next"],
        "phone" | "emulator" | "simulator" => &["device"],
        "picture" | "image" | "screen" => &["screenshot"],
        "navigate" | "visit" => &["open"],
        "web" => &["preview"],
        "download" => &["fetch"],
        "latest" | "newest" => &["read"],
        "give" | "relinquish" => &["release"],
        "pr" => &["pull", "request"],
        "pull" => &["pr"],
        "fail" | "failure" | "failed" => &["ci", "logs"],
        "monitoring" | "track" => &["watch"],
        "detach" => &["unlink"],
        "collaboration" | "channel" => &["collab"],
        "append" | "publish" => &["post"],
        "headings" => &["headers"],
        "active" | "activity" => &["status"],
        "specific" | "retrieve" => &["get"],
        _ => &[],
    }
}

pub(super) fn rank_tools<'a>(
    tools: &'a [SearchableTool],
    query: &str,
    proxy: bool,
) -> (Vec<&'a SearchableTool>, usize) {
    let query = query.to_ascii_lowercase();
    let mut identifiers: Vec<_> = identifiers(&query).collect();
    if identifiers.is_empty() {
        return (Vec::new(), 0);
    }
    if proxy && identifiers.iter().any(|term| REMINDER_TERMS.contains(term)) {
        identifiers.push(SCHEDULE_TOOL);
    }
    // A prefix is a strong signal for a partial identifier, but a weak one for
    // prose ("work" should not put every worktree ahead of an exact topic).
    let prose = proxy && identifiers.len() > 1;
    let mut terms = BTreeSet::new();
    for &word in &identifiers {
        if prose && STOP_WORDS.contains(&word) {
            continue;
        }
        terms.insert(stem_english(word));
        if proxy {
            for alias in synonyms(word) {
                terms.insert(stem_english(alias));
            }
        }
    }
    let eligible = tools
        .iter()
        .filter(|tool| tool.enabled && tool.name != TOOL_SEARCH && tool.name != TOOL_CALL);
    if proxy {
        if let Some(exact) = eligible.clone().find(|tool| tool.name == query.trim()) {
            return (vec![exact], 1);
        }
    }
    let documents: Vec<_> = eligible.map(SearchDocument::new).collect();
    if documents.is_empty() {
        return (Vec::new(), 0);
    }
    let count = documents.len();
    let average_length = documents
        .iter()
        .map(|doc| doc.description_length)
        .sum::<usize>() as f64
        / (count as f64);
    let idf: Vec<_> = terms
        .into_iter()
        .map(|term| {
            let frequency = documents
                .iter()
                .filter(|doc| {
                    doc.name_terms.contains(term.as_ref())
                        || doc.description_counts.contains_key(term.as_ref())
                })
                .count();
            (term, bm25_idf(count, frequency))
        })
        .collect();
    let mut matches: Vec<_> = documents
        .iter()
        .filter_map(|doc| {
            let mut name_match = doc.name_match(&query, &identifiers);
            if prose && name_match == NameMatch::Prefix {
                name_match = NameMatch::None;
            }
            let score = doc.score(&idf, average_length, &identifiers);
            (name_match != NameMatch::None || score > 0.0).then_some((doc.tool, name_match, score))
        })
        .collect();
    let total = matches.len();
    let order = |a: &(&SearchableTool, NameMatch, f64), b: &(&SearchableTool, NameMatch, f64)| {
        b.1.cmp(&a.1)
            .then_with(|| b.2.total_cmp(&a.2))
            .then_with(|| a.0.name.cmp(&b.0.name))
    };
    // Only the top matches are rendered. Keep the full count for omitted_count.
    if total > MAX_RESULTS {
        matches.select_nth_unstable_by(MAX_RESULTS, order);
        matches.truncate(MAX_RESULTS);
    }
    matches.sort_by(order);
    (
        matches.into_iter().map(|(tool, _, _)| tool).collect(),
        total,
    )
}
