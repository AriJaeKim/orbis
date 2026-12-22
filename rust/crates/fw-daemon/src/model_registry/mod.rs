//! Provider-scoped model evidence. Worker feedback is applied only after eligibility checks.
mod worker;
pub(crate) use worker::{Feedback, WorkerOutcome, catalog_provider};
mod probe;
mod profile;
mod routes;
#[cfg(test)]
mod rollback_tests;
#[cfg(test)]
mod tests;

use crate::{provider_ingest::validate_model_id, storage};
use chrono::{DateTime, Utc};
pub use probe::*;
pub use profile::*;
pub(crate) use routes::respond;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};

const VERSION: u32 = 1;
const EXTENSIONS_VERSION: u32 = 1;
const MAX_BYTES: usize = 16 * 1024 * 1024;
const FILE: &str = "model_registry.json";
const EXTENSIONS_FILE: &str = "model_registry_extensions.json";
const RECENT_HOURS: i64 = 24;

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

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    schema_version: u32,
    models: Vec<Model>,
    attempts: Vec<DateTime<Utc>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct ModelExtensionEntry {
    #[serde(default)]
    record_sha256: Option<String>,
    #[serde(default)]
    discovered_at: Option<DateTime<Utc>>,
    provider_id: String,
    model_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    supported_effort_levels: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    sample_effort_levels: Vec<Option<Vec<String>>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct ModelExtensionsDocument {
    schema_version: u32,
    #[serde(default)]
    models: Vec<ModelExtensionEntry>,
}

impl Default for ModelExtensionsDocument {
    fn default() -> Self {
        Self {
            schema_version: EXTENSIONS_VERSION,
            models: Vec::new(),
        }
    }
}

impl ModelExtensionsDocument {
    fn validate(&self) -> Result<()> {
        if self.schema_version != EXTENSIONS_VERSION {
            return Err(Error::Unavailable);
        }
        let mut keys = std::collections::HashSet::new();
        for entry in &self.models {
            if !valid_id(&entry.provider_id)
                || !valid_id(&entry.model_id)
                || !keys.insert((&entry.provider_id, &entry.model_id))
                || entry
                    .supported_effort_levels
                    .as_deref()
                    .is_some_and(|levels| !Capabilities::valid_effort_levels(levels))
                || entry.sample_effort_levels.len() > WINDOW
                || entry.sample_effort_levels.iter().any(|levels| {
                    levels
                        .as_deref()
                        .is_some_and(|list| !Capabilities::valid_effort_levels(list))
                })
            {
                return Err(Error::Unavailable);
            }
        }
        Ok(())
    }
}

fn split_document_for_disk(doc: &Document) -> (Document, ModelExtensionsDocument) {
    let mut disk_models = Vec::with_capacity(doc.models.len());
    let mut ext_models = Vec::new();
    for m in &doc.models {
        let mut disk_model = m.clone();
        let supported_effort_levels = disk_model.capabilities.supported_effort_levels.take();
        let mut sample_effort_levels = Vec::with_capacity(disk_model.samples.len());
        let mut any_sample_efforts = false;
        for sample in &mut disk_model.samples {
            let levels = sample.capabilities.supported_effort_levels.take();
            if levels.is_some() {
                any_sample_efforts = true;
            }
            sample_effort_levels.push(levels);
        }
        if !any_sample_efforts {
            sample_effort_levels.clear();
        }
        if supported_effort_levels.is_some() || !sample_effort_levels.is_empty() {
            ext_models.push(ModelExtensionEntry {
                record_sha256: Some(storage::model_sidecar::record_hash(&disk_model)),
                discovered_at: Some(m.discovered_at),
                provider_id: m.provider_id.clone(),
                model_id: m.model_id.clone(),
                supported_effort_levels,
                sample_effort_levels,
            });
        }
        disk_models.push(disk_model);
    }
    ext_models.sort_by(|a, b| {
        a.provider_id
            .cmp(&b.provider_id)
            .then_with(|| a.model_id.cmp(&b.model_id))
    });
    (
        Document {
            schema_version: doc.schema_version,
            models: disk_models,
            attempts: doc.attempts.clone(),
        },
        ModelExtensionsDocument {
            schema_version: EXTENSIONS_VERSION,
            models: ext_models,
        },
    )
}

fn doc_has_inline_extensions(doc: &Document) -> bool {
    doc.models.iter().any(|m| {
        m.capabilities.supported_effort_levels.is_some()
            || m.samples
                .iter()
                .any(|s| s.capabilities.supported_effort_levels.is_some())
    })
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

pub(crate) fn is_claude_provider(provider: &str) -> bool {
    matches!(provider, "claudeAgent" | "claude" | "anthropic")
        || provider
            .strip_prefix("claudeAgent_")
            .is_some_and(|suffix| !suffix.is_empty())
}

pub(crate) fn claude_56_label(id: &str) -> Option<&'static str> {
    if id.eq_ignore_ascii_case("claude-opus-5-6") {
        Some("Claude Opus 5.6")
    } else if id.eq_ignore_ascii_case("claude-sonnet-5-6") {
        Some("Claude Sonnet 5.6")
    } else {
        None
    }
}

pub(crate) fn apply_model_options(
    provider: &str,
    id: &str,
    capabilities: &Capabilities,
    row: &mut Value,
) {
    use fw_core::direct_cli_runner::{
        CARBON_DEFAULT, CARBON_EFFORTS, CLAUDE_56_DEFAULT, CLAUDE_56_EFFORTS, is_carbon,
    };
    if id == "gemini-helium" {
        row["label"] = json!("Gemini Helium");
        if capabilities.supports_reasoning_effort == Some(false) {
            clear_reasoning_options(row);
            return;
        }
        row["supported_effort_levels"] = json!(["low", "medium", "high", "xhigh"]);
        row["default_effort"] = json!("high");
        row["option_key"] = json!("thought_level");
    } else if is_carbon(id) {
        row["label"] = json!("Gemini 4 Carbon");
        if capabilities.supports_reasoning_effort == Some(false) {
            clear_reasoning_options(row);
            return;
        }
        row["supported_effort_levels"] = json!(CARBON_EFFORTS);
        row["default_effort"] = json!(CARBON_DEFAULT);
        row["option_key"] = json!("thought_level");
    } else if let Some(label) = claude_56_label(id)
        && is_claude_provider(provider)
    {
        row["label"] = json!(label);
        if capabilities.supports_reasoning_effort == Some(false) {
            clear_reasoning_options(row);
            return;
        }
        let existing_efforts = row
            .get("supported_effort_levels")
            .and_then(Value::as_array)
            .filter(|arr| !arr.is_empty())
            .cloned()
            .or_else(|| {
                capabilities
                    .supported_effort_levels
                    .as_ref()
                    .filter(|levels| !levels.is_empty())
                    .map(|levels| levels.iter().map(|s| json!(s)).collect())
            });
        let efforts = match existing_efforts {
            Some(explicit) => {
                row["supported_effort_levels"] = Value::Array(explicit.clone());
                explicit
            }
            None => {
                let defaults: Vec<Value> = CLAUDE_56_EFFORTS.iter().map(|s| json!(s)).collect();
                row["supported_effort_levels"] = Value::Array(defaults.clone());
                defaults
            }
        };
        let default_effort = if efforts.iter().any(|v| v.as_str() == Some(CLAUDE_56_DEFAULT)) {
            CLAUDE_56_DEFAULT
        } else {
            efforts
                .first()
                .and_then(Value::as_str)
                .unwrap_or(CLAUDE_56_DEFAULT)
        };
        row["default_effort"] = json!(default_effort);
        row["option_key"] = json!("effort");
        if let Some(obj) = row.as_object_mut() {
            obj.remove("ultracode");
        }
    } else if capabilities.supports_reasoning_effort == Some(false) {
        clear_reasoning_options(row);
    }
}

fn clear_reasoning_options(row: &mut Value) {
    if let Some(obj) = row.as_object_mut() {
        if obj.contains_key("supported_effort_levels") {
            obj.insert("supported_effort_levels".to_owned(), json!([]));
        }
        obj.remove("default_effort");
        obj.remove("option_key");
        obj.remove("ultracode");
        if let Some(caps) = obj.get_mut("capabilities").and_then(Value::as_object_mut) {
            caps.remove("supported_effort_levels");
        }
    }
}

impl Model {
    fn new(provider: &str, id: &str, now: DateTime<Utc>) -> Self {
        let family = family(provider, id);
        let known = matches!(family.as_str(), "openai" | "anthropic" | "google" | "qwen");
        Self {
            model_id: id.into(),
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
    pub(crate) fn view(&self) -> Value {
        let mut v = json!(self);
        v.as_object_mut().unwrap().remove("samples");
        apply_model_options(&self.provider_id, &self.model_id, &self.capabilities, &mut v);
        v
    }
}
impl Document {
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
    fn load_extensions(&self) -> Result<(ModelExtensionsDocument, bool)> {
        let ext_path = self.dir.join(EXTENSIONS_FILE);
        if !storage::regular_exists_no_follow(&ext_path).map_err(|_| Error::Unavailable)? {
            return Ok((ModelExtensionsDocument::default(), false));
        }
        let bytes = storage::read(&ext_path, storage::model_sidecar::staged_limit(MAX_BYTES))
            .map_err(|_| Error::Unavailable)?;
        let ext: ModelExtensionsDocument =
            serde_json::from_value(storage::model_sidecar::select(
                serde_json::from_slice(&bytes).map_err(|_| Error::Unavailable)?,
                &self.dir.join(FILE), MAX_BYTES,
            ).map_err(|_| Error::Unavailable)?).map_err(|_| Error::Unavailable)?;
        ext.validate()?;
        Ok((ext, true))
    }
    fn load_with_meta(&self) -> Result<(Document, bool, ModelExtensionsDocument)> {
        let path = self.dir.join(FILE);
        storage::verify_dir_no_reparse(&self.dir).map_err(|_| Error::Unavailable)?;
        let (ext, _) = self.load_extensions()?;
        if !storage::regular_exists_no_follow(&path).map_err(|_| Error::Unavailable)? {
            return Ok((
                Document {
                    schema_version: VERSION,
                    models: vec![],
                    attempts: vec![],
                },
                false,
                ext,
            ));
        }
        let bytes = storage::read(&path, MAX_BYTES).map_err(|_| Error::Unavailable)?;
        let mut doc: Document = serde_json::from_slice(&bytes).map_err(|_| Error::Unavailable)?;
        let had_inline_extensions = doc_has_inline_extensions(&doc);
        if !ext.models.is_empty() {
            let ext_map: std::collections::HashMap<_, _> = ext
                .models
                .iter()
                .map(|e| ((e.provider_id.clone(), e.model_id.clone()), e))
                .collect();
            for m in &mut doc.models {
                if let Some(entry) = ext_map.get(&(m.provider_id.clone(), m.model_id.clone())) {
                    if entry.discovered_at != Some(m.discovered_at)
                        || entry.record_sha256.as_ref() != Some(&storage::model_sidecar::record_hash(m)) {
                        continue;
                    }
                    if m.capabilities.supports_reasoning_effort != Some(false)
                        && entry.supported_effort_levels.is_some()
                    {
                        m.capabilities.supported_effort_levels =
                            entry.supported_effort_levels.clone();
                    }
                    if entry.sample_effort_levels.len() == m.samples.len() {
                        for (sample, levels) in
                            m.samples.iter_mut().zip(entry.sample_effort_levels.iter())
                        {
                            if sample.capabilities.supports_reasoning_effort != Some(false)
                                && levels.is_some()
                            {
                                sample.capabilities.supported_effort_levels = levels.clone();
                            }
                        }
                    }
                }
            }
        }
        doc.validate()?;
        Ok((doc, had_inline_extensions, ext))
    }
    fn load(&self) -> Result<Document> {
        storage::ensure_dir_no_reparse(&self.dir).map_err(|_| Error::Unavailable)?;
        let _lock = storage::store_lock(&self.dir.join("model_registry.lock"))
            .map_err(|_| Error::Unavailable)?;
        Ok(self.load_with_meta()?.0)
    }
    fn edit<T>(&self, change: impl FnOnce(&mut Document) -> Result<T>) -> Result<T> {
        storage::ensure_dir_no_reparse(&self.dir).map_err(|_| Error::Unavailable)?;
        let _lock = storage::store_lock(&self.dir.join("model_registry.lock"))
            .map_err(|_| Error::Unavailable)?;
        let (mut doc, had_inline_extensions, prior_ext_doc) = self.load_with_meta()?;
        let encode_doc = |d: &Document| serde_json::to_vec(d).map_err(|_| Error::Unavailable);
        let encode_ext =
            |e: &ModelExtensionsDocument| serde_json::to_vec(e).map_err(|_| Error::Unavailable);
        let (prior_disk_doc, _) = split_document_for_disk(&doc);
        let prior_disk = encode_doc(&prior_disk_doc)?;
        let prior_ext = encode_ext(&prior_ext_doc)?;
        let result = change(&mut doc)?;
        doc.validate()?;
        let (next_disk_doc, next_ext_doc) = split_document_for_disk(&doc);
        next_disk_doc.validate()?;
        next_ext_doc.validate()?;
        let next_disk = encode_doc(&next_disk_doc)?;
        let next_ext = encode_ext(&next_ext_doc)?;
        if next_disk.len() > MAX_BYTES || next_ext.len() > MAX_BYTES {
            return Err(Error::Unavailable);
        }
        if next_ext != prior_ext || next_disk != prior_disk || had_inline_extensions {
            let ext_path = self.dir.join(EXTENSIONS_FILE);
            storage::model_sidecar::commit(
                &self.dir.join(FILE), &next_disk, &ext_path, &prior_ext, &next_ext, MAX_BYTES,
            ).map_err(|_| Error::Unavailable)?;
        }
        Ok(result)
    }
    pub fn list(&self) -> Result<Vec<Model>> {
        Ok(self.load()?.models)
    }
    pub(crate) fn summary(&self, now: DateTime<Utc>) -> Option<Value> {
        let models = self.list().ok()?;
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
        self.ingest_catalog_with_defaults(
            models
                .into_iter()
                .map(|(provider, id, caps)| (provider, id, caps, Capabilities::default())),
            now,
        )
    }

    pub(crate) fn ingest_catalog_with_defaults<'a, I: AsRef<str>>(
        &self,
        models: impl IntoIterator<Item = (&'a str, I, Capabilities, Capabilities)>,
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
            for (provider, id, caps, defaults) in models {
                if !valid_id(provider) {
                    return Err(Error::Invalid);
                }
                let id = id.as_ref();
                if !valid_id(id) || !caps.valid() || !defaults.valid() {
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
                    let mut updated = caps;
                    updated.fill(m.capabilities.clone());
                    updated.fill(defaults);
                    m.capabilities = updated;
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
