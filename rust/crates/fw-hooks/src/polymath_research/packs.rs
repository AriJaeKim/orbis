//! Read-only view of the daemon's Polymath Pack store.
//!
//! `fw-daemon` owns the format and depends on this crate, so its rules are repeated here:
//! removed packs, pinned packs whose content changed and packs with a blocking scan finding stay
//! out. Waivers are not read, so a waived pack stays out too. `packs/tests.rs` in `fw-daemon`
//! checks both sides against one store.
use crate::core_compat::json::parse_strict;
use crate::core_compat::storage::{ReadState, read_bytes_bounded};
use crate::lesson_prompt_inject::{
    DEFAULT_MIN_SCORE_MILLI, MAX_PROMPT_INPUT_CHARS, MIN_IDF_CORPUS_SIZE, extract_keywords,
    strict_limits, tokenize, validate_id,
};
use crate::registry::DAEMON_DIR_NAME;
use fw_core::bm25::{Bm25Document, Bm25Index, stem_english};
use fw_core::commit_pin::SourceRepo;
use fw_core::skills_guard::{SkillGuardCategory, SkillGuardSeverity, scan_skill_lines};
use serde::Deserialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

const PACKS_FILE: &str = "polymath-packs.json";
const REMOVALS_FILE: &str = "pack-removals.json";
/// The daemon's own limits: 64 saved packs, 5 starters and 256 removals.
const MAX_PACKS: usize = 69;
const MAX_PACKS_BYTES: usize = MAX_PACKS * (64 * 1024 + 32 * (512 * 6 + 640) + 1) + 2;
const MAX_REMOVALS: usize = 256;
const MAX_REMOVALS_BYTES: usize = MAX_REMOVALS * (512 * 6 + 1024) + 256;
const REMOVALS_SCHEMA_VERSION: u64 = 1;
const SHIPPED_REMOVALS: &str = include_str!("../../../fw-daemon/src/packs/removed.json");
const BODY_WEIGHT: f64 = 1.0;
const LABEL_WEIGHT: f64 = 2.0;

#[derive(Deserialize)]
pub(super) struct Pack {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) domain: String,
    pub(super) description: String,
    assets: Vec<Asset>,
    custom_cores: Vec<String>,
    workflow_presets: Vec<String>,
    enabled: bool,
    built_in: bool,
    source: Option<Source>,
    /// Digest of the stored content, computed for a pinned pack.
    #[serde(skip)]
    digest: Option<String>,
}

#[derive(Deserialize)]
struct Asset {
    content: String,
}

#[derive(Deserialize)]
struct Source {
    repo: String,
    content_sha256: Option<String>,
}

#[derive(Deserialize)]
struct RemovalFile {
    schema_version: u64,
    entries: Vec<Removal>,
}

#[derive(Deserialize)]
struct Removal {
    id: String,
    #[serde(rename = "match")]
    kind: Match,
    repo: Option<String>,
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Match {
    IdOrRepo,
    IdOnly,
}

pub(super) struct PackStore {
    enabled: Vec<Pack>,
    shipped: Vec<Removal>,
    /// `None` when the local list exists but cannot be used.
    local: Option<Vec<Removal>>,
}

impl PackStore {
    /// `None` when the store is missing or cannot be trusted.
    pub(super) fn load(skill_dir: &Path) -> Option<Self> {
        let (dir, bytes) = read_store(skill_dir)?;
        let doc = parse_strict(&bytes, strict_limits(MAX_PACKS_BYTES)).ok()?;
        let items = doc.as_array().filter(|items| items.len() <= MAX_PACKS)?;
        let mut ids = HashSet::new();
        let mut enabled = Vec::new();
        for item in items {
            let mut pack = Pack::deserialize(item).ok()?;
            if validate_id(&pack.id)? != pack.id || !ids.insert(pack.id.clone()) {
                return None;
            }
            if pack.enabled {
                pack.digest = pack.source.is_some().then(|| content_sha256(item));
                enabled.push(pack);
            }
        }
        let path = dir.join(REMOVALS_FILE);
        let local = match read_bytes_bounded(&path, Some(skill_dir), MAX_REMOVALS_BYTES) {
            (_, ReadState::Missing) => Some(Vec::new()),
            (bytes, _) => bytes.and_then(|bytes| parse_removals(&bytes)),
        };
        Some(Self {
            enabled,
            shipped: parse_removals(SHIPPED_REMOVALS.as_bytes())?,
            local,
        })
    }

    /// Enabled packs that match the prompt, best first. They still need [`Self::usable`].
    pub(super) fn rank(&self, prompt: &str) -> Vec<&Pack> {
        let prompt: String = prompt.chars().take(MAX_PROMPT_INPUT_CHARS).collect();
        let words = extract_keywords(&prompt);
        let docs = self.enabled.iter().map(document).collect();
        let index = Bm25Index::with_min_idf_corpus_size(docs, MIN_IDF_CORPUS_SIZE);
        let mut ranked: Vec<(usize, &Pack)> = index
            .score_terms(&words, BODY_WEIGHT, LABEL_WEIGHT)
            .into_iter()
            .map(|hit| ((hit.score * 1000.0).round() as usize, hit))
            // The same threshold as Coach lessons: two words, or one from a label.
            .filter(|(score, hit)| {
                *score >= DEFAULT_MIN_SCORE_MILLI
                    && (hit.matched_terms.len() >= 2 || hit.matched_boosted)
            })
            .map(|(score, hit)| (score, &self.enabled[hit.doc_index]))
            .collect();
        ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.id.cmp(&b.1.id)));
        ranked.into_iter().map(|(_, pack)| pack).collect()
    }

    /// Whether the pack may reach a prompt.
    pub(super) fn usable(&self, pack: &Pack) -> bool {
        let modified = pack
            .source
            .as_ref()
            .is_some_and(|s| s.content_sha256.is_none() || s.content_sha256 != pack.digest);
        let removed = self
            .shipped
            .iter()
            .chain(self.local.iter().flatten())
            .any(|removal| removal.matches(pack));
        (pack.built_in || self.local.is_some()) && !modified && !removed && !blocked(pack)
    }
}

impl Removal {
    fn matches(&self, pack: &Pack) -> bool {
        let key = |repo: &str| SourceRepo::parse(repo).map(|r| r.match_key().to_owned());
        let removed = self.repo.as_deref().and_then(key);
        self.id == pack.id
            || self.kind == Match::IdOrRepo
                && removed.is_some()
                && removed == pack.source.as_ref().and_then(|s| key(&s.repo))
    }
}

/// The store the daemon writes, or one placed directly in the skill directory. Only a missing
/// file moves on to the second place.
fn read_store(skill_dir: &Path) -> Option<(PathBuf, Vec<u8>)> {
    for dir in [skill_dir.join(DAEMON_DIR_NAME), skill_dir.to_path_buf()] {
        match read_bytes_bounded(&dir.join(PACKS_FILE), Some(skill_dir), MAX_PACKS_BYTES) {
            (_, ReadState::Missing) => {}
            (bytes, _) => return bytes.map(|bytes| (dir, bytes)),
        }
    }
    None
}

fn parse_removals(bytes: &[u8]) -> Option<Vec<Removal>> {
    let doc = parse_strict(bytes, strict_limits(MAX_REMOVALS_BYTES)).ok()?;
    let file: RemovalFile = serde_json::from_value(doc).ok()?;
    let valid = file.schema_version == REMOVALS_SCHEMA_VERSION
        && file.entries.len() <= MAX_REMOVALS
        && file.entries.iter().all(|entry| match entry.kind {
            Match::IdOnly => entry.repo.is_none(),
            Match::IdOrRepo => entry.repo.as_deref().and_then(SourceRepo::parse).is_some(),
        });
    valid.then_some(file.entries)
}

fn document(pack: &Pack) -> Bm25Document {
    fn terms(texts: &[&str]) -> Vec<String> {
        let tokens = tokenize(&texts.join(" ")).into_iter();
        tokens.map(|t| stem_english(&t).into_owned()).collect()
    }
    // The host is left out, because "github" would match most prompts about code.
    let repo = pack
        .source
        .as_ref()
        .and_then(|s| s.repo.trim_end_matches('/').rsplit('/').next());
    let mut body = vec![pack.description.as_str()];
    body.extend(
        pack.custom_cores
            .iter()
            .chain(&pack.workflow_presets)
            .map(String::as_str),
    );
    let labels = [pack.name.as_str(), &pack.domain, repo.unwrap_or_default()];
    Bm25Document::from_terms(terms(&body), terms(&labels))
}

/// Any finding that the daemon would refuse without a waiver.
fn blocked(pack: &Pack) -> bool {
    // A label is scanned as the single line that a prompt shows.
    let line = |label: &str| {
        let spaced = label.replace(char::is_control, " ");
        spaced.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    let labels = [&pack.name, &pack.domain, &pack.description];
    let pinned = pack.source.is_some();
    let blocks = |text: &str| {
        scan_skill_lines(text.as_bytes(), 1).iter().any(|found| {
            found.category == SkillGuardCategory::ScanCoverage
                || found.severity == SkillGuardSeverity::Critical
                || (pinned && found.severity == SkillGuardSeverity::High)
        })
    };
    labels.iter().any(|label| blocks(&line(label)))
        || pack.assets.iter().any(|asset| blocks(&asset.content))
}

/// Object keys in sorted order at every level.
fn canonical(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<_> = map.iter().collect();
            entries.sort_by_key(|(key, _)| *key);
            let sorted = entries.into_iter().map(|(k, v)| (k.clone(), canonical(v)));
            Value::Object(sorted.collect::<Map<_, _>>())
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical).collect()),
        other => other.clone(),
    }
}

/// Digest of the pack's own content. Local settings and the pin itself are left out.
fn content_sha256(pack: &Value) -> String {
    let mut content = canonical(pack);
    if let Some(map) = content.as_object_mut() {
        map.retain(|key, _| !matches!(key.as_str(), "source" | "enabled" | "built_in" | "waivers"));
    }
    format!("{:x}", Sha256::digest(content.to_string().as_bytes()))
}
