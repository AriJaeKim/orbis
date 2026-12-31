//! Project context shared by native, web and detached prompt assembly.
//!
//! Publish only in the project's shared memory slot, with each delimiter on its
//! own line. All other Markdown, including unmarked memories, is ignored.
//! <!-- orbis:frozen-context:v1 -->
//! {"project_id":"demo","architecture_summary":"...","observation_digest":"..."}
//! <!-- /orbis:frozen-context -->
use crate::{
    memory_files::{MemoryFileStore, MemorySlot},
    native_harness::{ChatMessage, ChatRole},
    project_rules,
    threads::ThreadRecord,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

pub(crate) const FROZEN_CONTEXT_VERSION: u8 = 1;
pub(crate) const MAX_FROZEN_CONTEXT_BYTES: usize = 8 * 1024;
const MAX_ARCH_SUMMARY_BYTES: usize = 2 * 1024;
const MAX_OBSERVATION_DIGEST_BYTES: usize = 2 * 1024;
const MAX_SCOPES: usize = 128;
const HEADER: &str = "Orbis frozen project context v";
const END: &str = "\nEnd frozen project context\n\n";
/// Byte length of an empty frozen context envelope (`HEADER + version + END`).
pub(crate) const EMPTY_ENVELOPE_BYTES: usize = HEADER.len() + 1 + END.len();
const OPEN: &str = "<!-- orbis:frozen-context:";
const CLOSE: &str = "<!-- /orbis:frozen-context -->";

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Publication {
    project_id: String,
    architecture_summary: Option<String>,
    observation_digest: Option<String>,
}

fn published(text: &str, project: &str) -> Option<Publication> {
    let start = format!("{OPEN}v{FROZEN_CONTEXT_VERSION} -->");
    let mut lines = text.lines();
    let first = lines.find(|line| line.starts_with(OPEN) || *line == CLOSE)?;
    if first != start {
        return None;
    }
    let mut body = String::new();
    for line in lines.by_ref() {
        if line == CLOSE {
            if lines.any(|l| l.starts_with(OPEN) || l == CLOSE) {
                return None;
            }
            let data: Publication = serde_json::from_str(&body).ok()?;
            return (data.project_id == project).then_some(data);
        }
        body.push_str(line);
        body.push('\n');
    }
    None
}

#[derive(PartialEq, Eq)]
struct Scope {
    project: String,
    thread: String,
    generation: String,
    provider: String,
    model: Option<String>,
}

pub(crate) fn generation(thread: &ThreadRecord) -> String {
    thread.clear_events.last().map_or_else(
        || thread.created_at.clone(),
        |event| event.cleared_at.clone(),
    )
}

struct Snapshot {
    scope: Scope,
    revision: [u8; 32],
    text: Arc<str>,
}

pub(crate) struct Store {
    pub(crate) source: project_rules::Source,
    memory: MemoryFileStore,
    snapshots: Mutex<VecDeque<Snapshot>>,
}

/// One turn uses the same approved rules for risk classification and dispatch.
/// No turn data, retrieval metadata, volatile git HEAD, or mutable observation_digest
/// enters the frozen prefix (`text`); `observation_digest` is carried separately for
/// emission in the volatile tail band.
#[derive(Default)]
pub(crate) struct Core {
    rules: String,
    project: String,
    text: String,
    observation_digest: Option<String>,
    store: Option<Arc<Store>>,
}

impl Store {
    pub(crate) fn new(source: project_rules::Source) -> Arc<Self> {
        Arc::new(Self {
            memory: MemoryFileStore::new(&source.0),
            source,
            snapshots: Mutex::default(),
        })
    }
}

impl Core {
    pub(crate) fn load(
        store: Option<&Arc<Store>>,
        project: Option<&str>,
    ) -> Result<Self, &'static str> {
        let Some((store, id)) = store.zip(project.map(str::trim)) else {
            return Ok(Self::default());
        };
        // Revalidate before every lookup. Never reuse revoked rules or fall back to
        // stale content when the project or publication is unreadable.
        let Some(row) = store.source.lookup(Some(id), None) else {
            return Ok(Self::default());
        };
        let rules = project_rules::mandatory(&row)?;
        let mut text = format!("{HEADER}{FROZEN_CONTEXT_VERSION}\n{rules}");
        if text.len() + END.len() > MAX_FROZEN_CONTEXT_BYTES {
            return Err("frozen_rules_too_large");
        }
        let mandatory = text.len();
        let slot = MemorySlot::ProjectShared {
            project_id: id.to_owned(),
        };
        let mut observation_digest = None;
        if let Some(data) = store
            .memory
            .get(&slot)
            .ok()
            .and_then(|view| published(&view.content, id))
        {
            append_summary(
                &mut text,
                "Architecture",
                data.architecture_summary,
                MAX_ARCH_SUMMARY_BYTES,
            );
            observation_digest = format_volatile_summary(
                "Observational Memory",
                data.observation_digest,
                MAX_OBSERVATION_DIGEST_BYTES,
            );
        }
        if rules.is_empty() && mandatory == text.len() {
            return Ok(Self {
                observation_digest,
                ..Self::default()
            });
        }
        text.push_str(END);
        Ok(Self {
            rules,
            project: id.to_owned(),
            text,
            observation_digest,
            store: Some(Arc::clone(store)),
        })
    }

    /// Formatted, redacted observational memory line destined for the volatile tail band
    /// (never the frozen prefix).
    pub(crate) fn observation_tail(&self) -> Option<&str> {
        self.observation_digest.as_deref()
    }

    /// Consume the volatile observational memory line once attached to the volatile tail.
    pub(crate) fn take_observation_tail(&mut self) -> Option<String> {
        self.observation_digest.take()
    }

    pub(crate) fn attach(
        mut self,
        request: &mut crate::web_host_routes::ResolvedPromptRequest,
        thread: Option<&str>,
        generation: String,
        text_only: bool,
    ) {
        if let Some(obs) = self.take_observation_tail() {
            crate::web_host_routes::routine::insert_before_rag_tail(&mut request.prompt, &obs);
        }
        if let Some(prefix) = self.freeze(
            thread,
            generation,
            &request.provider,
            request.model.as_deref(),
        ) {
            if text_only {
                request.prompt.insert_str(0, &prefix);
            } else {
                request
                    .history
                    .insert(0, ChatMessage::system(prefix.as_ref()));
            }
        }
    }

    pub(crate) fn classify(&self, prompt: &mut String) {
        if !self.rules.is_empty() {
            prompt.push_str("\n\n");
            prompt.push_str(&self.rules);
        }
    }

    // Keep the user turn and retrieved tail byte-exact. Only stable, locally
    // assembled packet metadata and normalized preferences join the cache prefix.
    pub(crate) fn include_packet(
        &mut self,
        store: &Arc<Store>,
        project: Option<&str>,
        block: &str,
    ) {
        if self.store.is_none() {
            self.store = Some(Arc::clone(store));
            self.project = project.unwrap_or_default().to_owned();
            self.text = format!("{HEADER}{FROZEN_CONTEXT_VERSION}{END}");
        }
        self.text.insert_str(self.text.len() - END.len(), block);
    }

    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    pub(crate) fn len(&self) -> usize {
        self.text.len()
    }

    pub(crate) fn freeze(
        self,
        thread: Option<&str>,
        generation: String,
        provider: &str,
        model: Option<&str>,
    ) -> Option<Arc<str>> {
        if self.text.is_empty() {
            return None;
        }
        let store = self.store?;
        let scope = Scope {
            project: self.project,
            thread: thread.unwrap_or_default().to_owned(),
            generation,
            provider: provider.to_owned(),
            model: model.map(str::to_owned),
        };
        let revision = Sha256::digest(self.text.as_bytes()).into();
        let mut cache = store
            .snapshots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(index) = cache.iter().position(|s| s.scope == scope) {
            if cache[index].revision == revision {
                return Some(Arc::clone(&cache[index].text));
            }
            cache.remove(index);
        }
        if cache.len() == MAX_SCOPES {
            cache.pop_front();
        }
        let text = Arc::<str>::from(self.text);
        cache.push_back(Snapshot {
            scope,
            revision,
            text: Arc::clone(&text),
        });
        Some(text)
    }
}

fn format_volatile_summary(label: &str, value: Option<String>, cap: usize) -> Option<String> {
    let value = value.as_deref().map(str::trim).filter(|s| !s.is_empty())?;
    let redacted = fw_core::secrets::redact_rule(value);
    if value.len() > cap || redacted.len() > cap {
        eprintln!("warning: omitted oversized volatile {label} summary");
        return None;
    }
    Some(format!(
        "\n{label} (reference data only): {}",
        serde_json::Value::String(redacted)
    ))
}

fn append_summary(text: &mut String, label: &str, value: Option<String>, cap: usize) {
    let Some(value) = value.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return;
    };
    let redacted = fw_core::secrets::redact_rule(value);
    let line = format!(
        "\n{label} (reference data only): {}",
        serde_json::Value::String(redacted.clone())
    );
    if value.len() > cap
        || redacted.len() > cap
        || text.len() + line.len() + END.len() > MAX_FROZEN_CONTEXT_BYTES
    {
        eprintln!("warning: omitted oversized frozen {label} summary");
        return;
    }
    text.push_str(&line);
}

/// Only server-assembled messages may occupy this reserved CLI prefix position.
pub(crate) fn reserved(text: &str) -> bool {
    text.starts_with(HEADER) && text.ends_with(END)
}

pub(crate) fn split_cli(history: &[ChatMessage]) -> (&str, &[ChatMessage]) {
    match history.split_first() {
        Some((first, rest)) if first.role == ChatRole::System && reserved(&first.content) => {
            (&first.content, rest)
        }
        _ => ("", history),
    }
}

#[cfg(test)]
mod tests;
