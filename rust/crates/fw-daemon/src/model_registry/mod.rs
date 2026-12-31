//! Provider-scoped model evidence. Worker feedback is applied only after eligibility checks.
mod worker;
pub(crate) use worker::{Feedback, WorkerOutcome, catalog_provider};
mod probe;
mod profile;
mod routes;
#[cfg(test)]
mod tests;

use crate::{provider_ingest::validate_model_id, storage};
use chrono::{DateTime, Utc};
pub use probe::*;
pub use profile::*;
pub(crate) use routes::respond;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant, SystemTime},
};

const VERSION: u32 = 1;
const MAX_BYTES: usize = 16 * 1024 * 1024;
const FILE: &str = "model_registry.json";
const RECENT_HOURS: i64 = 24;
const MAX_REGISTRY_CACHE_ENTRIES: usize = 64;
const MODEL_REGISTRY_CACHE_TTL_SECS: u64 = 5;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Missing,
    Conflict,
    Unavailable,
    NoRunner,
    Budget,
    Failed,
}
type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    AutoIngested,
    UserCustom,
    Builtin,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provenance {
    Observed,
    InferredFromFamily,
    Unknown,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pending,
    Observed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Model {
    pub model_id: String,
    // Derived on load and never saved. v0.8.0 rejects a file with unknown fields.
    #[serde(default, skip_serializing)]
    pub(crate) sundowned: bool,
    #[serde(default, skip_serializing)]
    pub(crate) superseded_by: Option<String>,
    pub provider_id: String,
    pub family: String,
    pub discovered_at: DateTime<Utc>,
    pub source: Source,
    pub provenance: Provenance,
    pub probe_status: Status,
    pub capabilities: Capabilities,
    pub efficiency_profile: Profile,
    samples: Vec<Observation>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    schema_version: u32,
    models: Vec<Model>,
    attempts: Vec<DateTime<Utc>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: SystemTime,
}

impl FileStamp {
    fn from_metadata(meta: &std::fs::Metadata) -> Option<Self> {
        Some(Self {
            len: meta.len(),
            modified: meta.modified().ok()?,
        })
    }
}

struct CachedRegistryDoc {
    stamp: FileStamp,
    cached_at: Instant,
    doc: Arc<Document>,
}

static MODEL_REGISTRY_CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedRegistryDoc>>> = OnceLock::new();
#[cfg(test)]
static REGISTRY_DISK_PARSES: OnceLock<Mutex<HashMap<PathBuf, usize>>> = OnceLock::new();

#[cfg(test)]
fn record_disk_parse(path: &Path) {
    let map = REGISTRY_DISK_PARSES.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard.entry(path.to_path_buf()).or_insert(0) += 1;
}

#[cfg(test)]
fn disk_parses_for(path: &Path) -> usize {
    let map = REGISTRY_DISK_PARSES.get_or_init(|| Mutex::new(HashMap::new()));
    let guard = map.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.get(path).copied().unwrap_or(0)
}

fn registry_cache() -> &'static Mutex<HashMap<PathBuf, CachedRegistryDoc>> {
    MODEL_REGISTRY_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn invalidate_cached_doc(path: &Path) {
    let mut cache = registry_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cache.remove(path);
}

fn store_cached_doc(path: PathBuf, stamp: FileStamp, cached_at: Instant, doc: Arc<Document>) {
    let mut cache = registry_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if cache.len() >= MAX_REGISTRY_CACHE_ENTRIES && !cache.contains_key(&path) {
        let ttl = Duration::from_secs(MODEL_REGISTRY_CACHE_TTL_SECS);
        cache.retain(|_, entry| cached_at.saturating_duration_since(entry.cached_at) < ttl);
        if cache.len() >= MAX_REGISTRY_CACHE_ENTRIES
            && let Some(oldest) = cache
                .iter()
                .min_by_key(|(_, entry)| entry.cached_at)
                .map(|(k, _)| k.clone())
        {
            cache.remove(&oldest);
        }
    }
    cache.insert(
        path,
        CachedRegistryDoc {
            stamp,
            cached_at,
            doc,
        },
    );
}

pub(crate) fn valid_id(id: &str) -> bool {
    id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && !id.ends_with(['.', '-'])
        && !id.contains("..")
        && validate_model_id(id).is_ok()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

fn family(provider: &str, id: &str) -> String {
    let name = id.rsplit('/').next().unwrap_or(id).to_ascii_lowercase();
    for (label, prefixes) in [
        ("openai", &["gpt-", "o1", "o3", "o4", "codex-"][..]),
        ("anthropic", &["claude"]),
        ("google", &["gemini", "gemma"]),
        ("qwen", &["qwen"]),
    ] {
        if prefixes.iter().any(|p| name.starts_with(p)) {
            return label.into();
        }
    }
    if fw_core::providers::codex_api_id(provider).is_some() {
        return "openai".into();
    }
    match provider {
        "codex" | "codex_api" | "codex_2" | "openai" => "openai",
        "claude" | "claudeAgent" | "anthropic" => "anthropic",
        "gemini" | "agy" | "antigravity" | "google" => "google",
        other => other,
    }
    .into()
}

pub(crate) fn apply_model_options(id: &str, row: &mut Value) {
    use fw_core::direct_cli_runner::{CARBON_DEFAULT, CARBON_EFFORTS, is_carbon};
    if matches!(id, "claude-opus-5-6" | "claude-sonnet-5-6") {
        row["option_key"] = json!("effort");
        if row["supported_effort_levels"].is_null() {
            row["supported_effort_levels"] = json!(["low","medium","high","xhigh","max"]);
        }
    } else if id == "gemini-helium" {
        row["label"] = json!("Gemini Helium");
        if row["supported_effort_levels"].is_null() { row["supported_effort_levels"] = json!(["low", "medium", "high", "xhigh"]); }
        row["default_effort"] = json!("high");
        row["option_key"] = json!("thought_level");
    } else if is_carbon(id) {
        row["label"] = json!("Gemini 4 Carbon");
        if row["supported_effort_levels"].is_null() { row["supported_effort_levels"] = json!(CARBON_EFFORTS); }
        row["default_effort"] = json!(CARBON_DEFAULT);
        row["option_key"] = json!("thought_level");
    }
}

impl Model {
    fn new(provider: &str, id: &str, now: DateTime<Utc>) -> Self {
        let family = family(provider, id);
        let known = matches!(family.as_str(), "openai" | "anthropic" | "google" | "qwen");
        Self {
            model_id: id.into(),
            sundowned: false,
            superseded_by: None,
            provider_id: provider.into(),
            family,
            discovered_at: now,
            source: Source::AutoIngested,
            provenance: if known {
                Provenance::InferredFromFamily
            } else {
                Provenance::Unknown
            },
            probe_status: Status::Pending,
            capabilities: Capabilities::default(),
            efficiency_profile: Profile {
                recommended_cost_ratio_preset: billing_default(provider),
                ..Default::default()
            },
            samples: vec![],
        }
    }
    fn valid(&self) -> bool {
        valid_id(&self.model_id)
            && valid_id(&self.provider_id)
            && valid_id(&self.family)
            && self.capabilities.valid()
            && self.samples.len() <= WINDOW
            && self.samples.iter().all(Observation::valid)
            && self.efficiency_profile.valid(&self.capabilities)
            && self.efficiency_profile.sample_count == self.samples.len()
    }
    fn view(&self) -> Value {
        let mut v = json!(self);
        let fields = v.as_object_mut().unwrap();
        fields.remove("samples");
        fields.insert("sundowned".into(), json!(self.sundowned));
        fields.insert("superseded_by".into(), json!(self.superseded_by));
        apply_model_options(&self.model_id, &mut v);
        v
    }
}
impl Document {
    /// Derive the sundown fields. A successor counts only within the same provider instance.
    fn mark_sundowned(&mut self) {
        let mut providers = std::collections::BTreeMap::new();
        for model in &mut self.models {
            providers.entry(model.provider_id.clone()).or_insert_with(Vec::new).push(model);
        }
        for rows in providers.into_values() {
            let ids: Vec<_> = rows.iter().map(|m| m.model_id.clone()).collect();
            let replacements = crate::model_catalog_routes::successors(ids.iter().map(String::as_str));
            for row in rows {
                row.superseded_by = replacements.get(row.model_id.as_str()).map(|id| id.to_string());
                row.sundowned = row.superseded_by.is_some();
            }
        }
    }
    fn index(&self, id: &str, provider: Option<&str>) -> Result<usize> {
        let mut found = self
            .models
            .iter()
            .enumerate()
            .filter(|(_, m)| m.model_id == id && provider.is_none_or(|p| p == m.provider_id));
        let (i, _) = found.next().ok_or(Error::Missing)?;
        if found.next().is_some() {
            return Err(Error::Conflict);
        }
        Ok(i)
    }
    fn validate(&self) -> Result<()> {
        let mut keys = std::collections::HashSet::new();
        if self.schema_version != VERSION
            || self.attempts.len() > MAX_PROBES_PER_HOUR
            || !self
                .models
                .iter()
                .all(|m| m.valid() && keys.insert((&m.provider_id, &m.model_id)))
        {
            return Err(Error::Unavailable);
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct ModelRegistry {
    dir: PathBuf,
    runner: Option<Arc<dyn ModelProbeRunner>>,
}
impl ModelRegistry {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        let dir = dir.into();
        Self {
            runner: Some(Arc::new(crate::provider_ingest::runtime::CatalogProbe(dir.clone()))),
            dir,
        }
    }
    pub fn with_runner(mut self, runner: Arc<dyn ModelProbeRunner>) -> Self {
        self.runner = Some(runner);
        self
    }
    fn load_from_disk(&self) -> Result<(Document, Option<FileStamp>)> {
        let path = self.dir.join(FILE);
        storage::verify_dir_no_reparse(&self.dir).map_err(|_| Error::Unavailable)?;
        if !storage::regular_exists_no_follow(&path).map_err(|_| Error::Unavailable)? {
            invalidate_cached_doc(&path);
            return Ok((
                Document {
                    schema_version: VERSION,
                    models: vec![],
                    attempts: vec![],
                },
                None,
            ));
        }
        let stamp = std::fs::symlink_metadata(&path)
            .ok()
            .and_then(|meta| FileStamp::from_metadata(&meta));
        let bytes = storage::read(&path, MAX_BYTES).map_err(|_| {
            invalidate_cached_doc(&path);
            Error::Unavailable
        })?;
        #[cfg(test)]
        record_disk_parse(&path);
        let mut doc: Document = serde_json::from_slice(&bytes).map_err(|_| {
            invalidate_cached_doc(&path);
            Error::Unavailable
        })?;
        if let Err(err) = doc.validate() {
            invalidate_cached_doc(&path);
            return Err(err);
        }
        doc.mark_sundowned();
        Ok((doc, stamp))
    }

    fn load_cached(&self) -> Result<Arc<Document>> {
        self.load_cached_at(Instant::now())
    }

    fn load_cached_at(&self, now: Instant) -> Result<Arc<Document>> {
        let path = self.dir.join(FILE);
        storage::verify_dir_no_reparse(&self.dir).map_err(|_| Error::Unavailable)?;
        if !storage::regular_exists_no_follow(&path).map_err(|_| Error::Unavailable)? {
            invalidate_cached_doc(&path);
            return Ok(Arc::new(Document {
                schema_version: VERSION,
                models: vec![],
                attempts: vec![],
            }));
        }
        let stamp = std::fs::symlink_metadata(&path)
            .ok()
            .and_then(|meta| FileStamp::from_metadata(&meta));
        let ttl = Duration::from_secs(MODEL_REGISTRY_CACHE_TTL_SECS);
        if let Some(current_stamp) = stamp {
            let cache = registry_cache()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = cache.get(&path)
                && entry.stamp == current_stamp
                && now.saturating_duration_since(entry.cached_at) < ttl
            {
                return Ok(Arc::clone(&entry.doc));
            }
        }
        let (doc, loaded_stamp) = self.load_from_disk()?;
        let doc = Arc::new(doc);
        if let Some(final_stamp) = std::fs::symlink_metadata(&path)
            .ok()
            .and_then(|meta| FileStamp::from_metadata(&meta))
            .filter(|s| loaded_stamp == Some(*s))
        {
            store_cached_doc(path, final_stamp, now, Arc::clone(&doc));
        }
        Ok(doc)
    }

    fn edit<T>(&self, change: impl FnOnce(&mut Document) -> Result<T>) -> Result<T> {
        storage::ensure_dir_no_reparse(&self.dir).map_err(|_| Error::Unavailable)?;
        let _lock = storage::lock(&self.dir.join("model_registry.lock"))
            .map_err(|_| Error::Unavailable)?
            .ok_or(Error::Unavailable)?;
        let (mut doc, _) = self.load_from_disk()?;
        let encode = |d: &Document| serde_json::to_vec(d).map_err(|_| Error::Unavailable);
        let prior = encode(&doc)?;
        let result = change(&mut doc)?;
        doc.validate()?;
        let bytes = encode(&doc)?;
        if bytes.len() > MAX_BYTES {
            return Err(Error::Unavailable);
        }
        let changed = bytes != prior;
        if changed {
            storage::atomic(&self.dir.join(FILE), &bytes, None).map_err(|_| Error::Unavailable)?
        }
        if changed {
            let path = self.dir.join(FILE);
            invalidate_cached_doc(&path);
            doc.mark_sundowned();
            if let Some(stamp) = std::fs::symlink_metadata(&path)
                .ok()
                .and_then(|meta| FileStamp::from_metadata(&meta))
            {
                store_cached_doc(path, stamp, Instant::now(), Arc::new(doc));
            }
        }
        Ok(result)
    }
    pub fn list(&self) -> Result<Vec<Model>> {
        Ok(self.load_cached()?.models.clone())
    }
    pub(crate) fn summary(&self, now: DateTime<Utc>) -> Option<Value> {
        let doc = self.load_cached().ok()?;
        let models = &doc.models;
        let recent = models
            .iter()
            .filter(|m| {
                m.discovered_at <= now
                    && now - m.discovered_at < chrono::Duration::hours(RECENT_HOURS)
            })
            .count();
        Some(json!({
            "total_models": models.len(),
            "pending_probes": models.iter().filter(|m| m.probe_status == Status::Pending).count(),
            "recently_discovered": recent
        }))
    }
    pub fn ingest_discovered_models<'a>(
        &self,
        provider: &str,
        models: impl IntoIterator<Item = (&'a str, Capabilities)>,
        now: DateTime<Utc>,
    ) -> Result<usize> {
        if !valid_id(provider) {
            return Err(Error::Invalid);
        }
        self.ingest_catalog(models.into_iter().map(|(id, caps)| (provider, id, caps)), now)
    }

    pub(crate) fn ingest_catalog<'a, I: AsRef<str>>(
        &self,
        models: impl IntoIterator<Item = (&'a str, I, Capabilities)>,
        now: DateTime<Utc>,
    ) -> Result<usize> {
        self.edit(|doc| {
            let before = doc.models.len();
            let mut positions: std::collections::HashMap<_, _> = doc
                .models
                .iter()
                .enumerate()
                .map(|(i, m)| ((m.provider_id.clone(), m.model_id.clone()), i))
                .collect();
            for (provider, id, caps) in models {
                if !valid_id(provider) {
                    return Err(Error::Invalid);
                }
                let id = id.as_ref();
                if !valid_id(id) || !caps.valid() {
                    continue;
                }
                let i = *positions.entry((provider.into(), id.into())).or_insert_with(|| {
                    doc.models.push(Model::new(provider, id, now));
                    doc.models.len() - 1
                });
                let m = &mut doc.models[i];
                if !m.efficiency_profile.pinned_by_user && m.source != Source::UserCustom {
                    if caps != Capabilities::default() {
                        // Catalog evidence is not a usage sample.
                        m.probe_status = Status::Observed;
                    }
                    m.capabilities.fill(caps);
                    m.refresh();
                }
            }
            Ok(doc.models.len() - before)
        })
    }
    pub fn record_live_observation(
        &self,
        model_id: &str,
        observation: Observation,
    ) -> Result<Model> {
        self.record(model_id, None, observation)
    }
    pub(crate) fn record(
        &self,
        id: &str,
        provider: Option<&str>,
        obs: Observation,
    ) -> Result<Model> {
        if !obs.valid() {
            return Err(Error::Invalid);
        }
        self.edit(|doc| {
            let i = doc.index(id, provider)?;
            let m = &mut doc.models[i];
            m.observe(obs);
            Ok(m.clone())
        })
    }
}
