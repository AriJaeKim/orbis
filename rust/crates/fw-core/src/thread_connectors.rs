//! Provider- and harness-agnostic Thread Connector contracts & registry.
//!
//! Aligns external conversation sources (T3 Code, Claude Code, Codex, Antigravity,
//! custom JSONL directories, or future services) behind a single normalized, redacted,
//! opt-in [`ThreadConnector`] interface so Fleet Watch's Thread Inspector and Thread RAG
//! stay 100% standalone and never hard-couple to any single orchestrator or provider.
#![forbid(unsafe_code)]

use crate::redact::scrub_for_export;
use crate::secrets::looks_like_raw_secret;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Maximum normalized threads collected per connector in one poll.
pub const MAX_CONNECTOR_THREADS: usize = 500;
/// Maximum byte size of a single JSONL thread file read by [`JsonlThreadConnector`].
pub const MAX_CONNECTOR_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// Maximum messages retained per external thread record.
pub const MAX_EXTERNAL_MESSAGES: usize = 2000;

/// Built-in and extensible adapter kinds for external thread sources.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadConnectorAdapter {
    T3Code,
    ClaudeCode,
    Codex,
    Antigravity,
    JsonlDir,
    Custom(String),
}

impl ThreadConnectorAdapter {
    pub fn as_str(&self) -> &str {
        match self {
            Self::T3Code => "t3_code",
            Self::ClaudeCode => "claude_code",
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
            Self::JsonlDir => "jsonl_dir",
            Self::Custom(name) => name.as_str(),
        }
    }

    pub fn display_name(&self) -> &str {
        match self {
            Self::T3Code => "T3 Code",
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
            Self::Antigravity => "Antigravity",
            Self::JsonlDir => "JSONL Folder",
            Self::Custom(name) => name.as_str(),
        }
    }
}

fn default_true() -> bool {
    true
}

/// Opt-in configuration for one external thread connector.
///
/// Connectors default to `enabled: false`, `read_only: true`, and `redact_on_ingest: true`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThreadConnectorConfig {
    pub id: String,
    pub adapter: ThreadConnectorAdapter,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub read_only: bool,
    #[serde(default = "default_true")]
    pub redact_on_ingest: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_url: Option<String>,
}

/// Fail-closed validation & runtime errors for thread connectors (never carries secret payloads).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadConnectorError {
    InvalidId,
    InvalidAdapter,
    RedactionRequired,
    UnsafePath,
    InvalidEndpoint,
    Disabled,
    Io(String),
}

impl fmt::Display for ThreadConnectorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidId => f.write_str("invalid thread connector id"),
            Self::InvalidAdapter => f.write_str("invalid thread connector adapter"),
            Self::RedactionRequired => f.write_str("redact_on_ingest must be true"),
            Self::UnsafePath => f.write_str("unsafe or traversal source_dir path"),
            Self::InvalidEndpoint => f.write_str("invalid connector endpoint URL"),
            Self::Disabled => f.write_str("thread connector is disabled"),
            Self::Io(msg) => write!(f, "connector io error: {msg}"),
        }
    }
}

impl std::error::Error for ThreadConnectorError {}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !id.contains("..")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && !looks_like_raw_secret(id, true)
}

fn valid_source_dir(path: &str) -> bool {
    let trimmed = path.trim();
    if trimmed.is_empty() || looks_like_raw_secret(trimmed, false) {
        return false;
    }
    !Path::new(trimmed)
        .components()
        .any(|c| matches!(c, Component::ParentDir))
}

impl ThreadConnectorConfig {
    /// Validates connector configuration fail-closed.
    pub fn validate(&self) -> Result<(), ThreadConnectorError> {
        if !valid_id(&self.id) {
            return Err(ThreadConnectorError::InvalidId);
        }
        if let ThreadConnectorAdapter::Custom(ref name) = self.adapter
            && !valid_id(name)
        {
            return Err(ThreadConnectorError::InvalidAdapter);
        }
        if !self.redact_on_ingest {
            return Err(ThreadConnectorError::RedactionRequired);
        }
        if let Some(ref dir) = self.source_dir
            && !valid_source_dir(dir)
        {
            return Err(ThreadConnectorError::UnsafePath);
        }
        if let Some(ref url) = self.endpoint_url {
            let low = url.trim().to_ascii_lowercase();
            let is_loopback_http = low.starts_with("http://127.0.0.1")
                || low.starts_with("http://localhost")
                || low.starts_with("http://[::1]");
            let is_https = low.starts_with("https://");
            if !(is_loopback_http || is_https) || looks_like_raw_secret(url, false) {
                return Err(ThreadConnectorError::InvalidEndpoint);
            }
        }
        Ok(())
    }
}

/// Returns the default opt-in connector presets (all disabled by default).
pub fn default_builtin_connector_configs() -> Vec<ThreadConnectorConfig> {
    vec![
        ThreadConnectorConfig {
            id: "t3-code".into(),
            adapter: ThreadConnectorAdapter::T3Code,
            enabled: false,
            read_only: true,
            redact_on_ingest: true,
            source_dir: None,
            endpoint_url: Some("http://127.0.0.1:3773".into()),
        },
        ThreadConnectorConfig {
            id: "claude-code".into(),
            adapter: ThreadConnectorAdapter::ClaudeCode,
            enabled: false,
            read_only: true,
            redact_on_ingest: true,
            source_dir: None,
            endpoint_url: None,
        },
        ThreadConnectorConfig {
            id: "codex".into(),
            adapter: ThreadConnectorAdapter::Codex,
            enabled: false,
            read_only: true,
            redact_on_ingest: true,
            source_dir: None,
            endpoint_url: None,
        },
        ThreadConnectorConfig {
            id: "antigravity".into(),
            adapter: ThreadConnectorAdapter::Antigravity,
            enabled: false,
            read_only: true,
            redact_on_ingest: true,
            source_dir: None,
            endpoint_url: None,
        },
        ThreadConnectorConfig {
            id: "custom-jsonl".into(),
            adapter: ThreadConnectorAdapter::JsonlDir,
            enabled: false,
            read_only: true,
            redact_on_ingest: true,
            source_dir: None,
            endpoint_url: None,
        },
    ]
}

/// One normalized message from any external thread connector.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalMessage {
    pub id: String,
    pub role: String,
    pub content: String,
    pub created_at: String,
}

/// Normalized, provider-agnostic thread record produced by any [`ThreadConnector`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalThread {
    pub connector_id: String,
    pub adapter: String,
    pub external_id: String,
    pub title: String,
    pub provider: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub messages: Vec<ExternalMessage>,
}

impl ExternalThread {
    /// Returns a copy with title and all message bodies scrubbed of secrets/tokens.
    pub fn scrubbed(&self) -> Self {
        Self {
            connector_id: self.connector_id.clone(),
            adapter: self.adapter.clone(),
            external_id: self.external_id.clone(),
            title: scrub_for_export(&self.title, None),
            provider: self.provider.clone(),
            model: self.model.clone(),
            project_id: self.project_id.clone(),
            status: self.status.clone(),
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.clone(),
            messages: self
                .messages
                .iter()
                .take(MAX_EXTERNAL_MESSAGES)
                .map(|m| ExternalMessage {
                    id: m.id.clone(),
                    role: m.role.clone(),
                    content: scrub_for_export(&m.content, None),
                    created_at: m.created_at.clone(),
                })
                .collect(),
        }
    }
}

/// Threads read from one or more connectors.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThreadListing {
    pub threads: Vec<ExternalThread>,
    /// Something was left out: an unreadable source, a skipped or malformed file, or threads
    /// past the limit.
    pub partial: bool,
}

/// Agnostic trait implemented by every external thread source (T3 Code, Claude Code,
/// Codex, Antigravity, custom JSONL, or third-party services).
pub trait ThreadConnector: Send + Sync {
    fn config(&self) -> &ThreadConnectorConfig;
    fn list_threads(&self, limit: usize) -> Result<ThreadListing, ThreadConnectorError>;
}

/// Registry aggregating any number of agnostic [`ThreadConnector`] implementations.
#[derive(Default)]
pub struct ThreadConnectorRegistry {
    connectors: Vec<Box<dyn ThreadConnector>>,
}

impl ThreadConnectorRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a connector after validating its configuration fail-closed.
    pub fn register(
        &mut self,
        connector: Box<dyn ThreadConnector>,
    ) -> Result<(), ThreadConnectorError> {
        connector.config().validate()?;
        self.connectors.push(connector);
        Ok(())
    }

    pub fn configs(&self) -> Vec<&ThreadConnectorConfig> {
        self.connectors.iter().map(|c| c.config()).collect()
    }

    /// Collects normalized, secret-scrubbed threads from every **enabled** connector,
    /// deduplicating by `(connector_id, external_id)` and sorting newest-first. A connector
    /// that fails leaves the others readable and marks the listing partial.
    pub fn collect_enabled_threads(&self, per_connector_limit: usize) -> ThreadListing {
        let cap = per_connector_limit.clamp(1, MAX_CONNECTOR_THREADS);
        let mut seen: HashSet<(String, String)> = HashSet::new();
        let mut out = Vec::new();
        let mut partial = false;
        for conn in &self.connectors {
            if !conn.config().enabled {
                continue;
            }
            let Ok(listing) = conn.list_threads(cap) else {
                partial = true;
                continue;
            };
            partial |= listing.partial || listing.threads.len() > cap;
            for thread in listing.threads.into_iter().take(cap) {
                let key = (thread.connector_id.clone(), thread.external_id.clone());
                if seen.insert(key) {
                    out.push(thread.scrubbed());
                }
            }
        }
        out.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.connector_id.cmp(&b.connector_id))
                .then_with(|| a.external_id.cmp(&b.external_id))
        });
        ThreadListing { threads: out, partial }
    }
}

/// Generic file-backed connector reading normalized JSON thread files (`*.json`) from a
/// configured directory without following symlinks and enforcing [`MAX_CONNECTOR_FILE_BYTES`].
pub struct JsonlThreadConnector {
    config: ThreadConnectorConfig,
}

impl JsonlThreadConnector {
    pub fn new(config: ThreadConnectorConfig) -> Result<Self, ThreadConnectorError> {
        config.validate()?;
        Ok(Self { config })
    }
}

impl ThreadConnector for JsonlThreadConnector {
    fn config(&self) -> &ThreadConnectorConfig {
        &self.config
    }

    fn list_threads(&self, limit: usize) -> Result<ThreadListing, ThreadConnectorError> {
        if !self.config.enabled {
            return Err(ThreadConnectorError::Disabled);
        }
        let Some(ref dir_str) = self.config.source_dir else {
            return Ok(ThreadListing::default());
        };
        let dir = Path::new(dir_str);
        let entries = fs::read_dir(dir).map_err(|e| ThreadConnectorError::Io(e.to_string()))?;
        let cap = limit.clamp(1, MAX_CONNECTOR_THREADS);
        let paths = entries.map(|entry| entry.ok().map(|e| e.path()));
        let mut listing = read_thread_files(paths, cap);
        for thread in &mut listing.threads {
            thread.connector_id = self.config.id.clone();
            thread.adapter = self.config.adapter.as_str().to_owned();
            *thread = thread.scrubbed();
        }
        Ok(listing)
    }
}

/// Reads at most `cap` `.json` files from `paths`, where `None` is a failed directory entry.
/// A file that fails to load still counts, so a folder of bad files cannot be read without bound.
fn read_thread_files(paths: impl Iterator<Item = Option<PathBuf>>, cap: usize) -> ThreadListing {
    let mut listing = ThreadListing::default();
    let mut attempted = 0;
    for path in paths {
        let Some(path) = path else {
            listing.partial = true;
            continue;
        };
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if attempted >= cap {
            listing.partial = true;
            break;
        }
        attempted += 1;
        match read_thread_file(&path) {
            Some(thread) => listing.threads.push(thread),
            None => listing.partial = true,
        }
    }
    listing
}

/// One thread file, or `None` when it is a link, too large, unreadable or malformed.
fn read_thread_file(path: &Path) -> Option<ExternalThread> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_CONNECTOR_FILE_BYTES {
        return None;
    }
    serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockConnector {
        config: ThreadConnectorConfig,
        threads: Vec<ExternalThread>,
    }

    impl ThreadConnector for MockConnector {
        fn config(&self) -> &ThreadConnectorConfig {
            &self.config
        }

        fn list_threads(&self, limit: usize) -> Result<ThreadListing, ThreadConnectorError> {
            Ok(ThreadListing {
                threads: self.threads.iter().take(limit).cloned().collect(),
                partial: self.threads.len() > limit,
            })
        }
    }

    #[test]
    fn default_presets_are_valid_and_disabled_by_default() {
        let presets = default_builtin_connector_configs();
        assert!(presets.iter().any(|c| c.adapter == ThreadConnectorAdapter::T3Code));
        assert!(presets.iter().any(|c| c.adapter == ThreadConnectorAdapter::ClaudeCode));
        assert!(presets.iter().any(|c| c.adapter == ThreadConnectorAdapter::Codex));
        assert!(presets.iter().any(|c| c.adapter == ThreadConnectorAdapter::Antigravity));
        assert!(presets.iter().any(|c| c.adapter == ThreadConnectorAdapter::JsonlDir));
        for cfg in presets {
            assert!(!cfg.enabled);
            assert!(cfg.read_only);
            assert!(cfg.redact_on_ingest);
            assert!(cfg.validate().is_ok());
        }
    }

    #[test]
    fn malformed_json_files_count_toward_the_file_limit() {
        let dir = std::env::temp_dir().join(format!("orbis-thread-limit-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let valid = serde_json::json!({
            "connector_id": "", "adapter": "", "external_id": "ok", "title": "t",
            "provider": "p", "model": "m", "project_id": null, "status": "completed",
            "created_at": "", "updated_at": "", "messages": []
        });
        let files = [("a.json", "{bad".to_owned()), ("b.json", "{bad".to_owned()), ("c.json", valid.to_string())];
        for (name, body) in &files {
            fs::write(dir.join(name), body).unwrap();
        }
        let read = |cap| read_thread_files(files.iter().map(|(name, _)| Some(dir.join(name))), cap);
        let (limited, complete) = (read(2), read(3));
        fs::remove_dir_all(&dir).unwrap();

        // Two bad files use up a limit of two, so the valid third file is never read.
        assert_eq!((limited.threads.len(), limited.partial), (0, true));
        assert_eq!((complete.threads.len(), complete.partial), (1, true));
    }

    #[test]
    fn rejects_unsafe_configs_fail_closed() {
        let mut cfg = default_builtin_connector_configs().remove(0);
        cfg.redact_on_ingest = false;
        assert_eq!(cfg.validate(), Err(ThreadConnectorError::RedactionRequired));

        cfg.redact_on_ingest = true;
        cfg.source_dir = Some("../secrets".into());
        assert_eq!(cfg.validate(), Err(ThreadConnectorError::UnsafePath));

        cfg.source_dir = None;
        cfg.endpoint_url = Some("http://example.com/threads".into());
        assert_eq!(cfg.validate(), Err(ThreadConnectorError::InvalidEndpoint));
    }

    #[test]
    fn registry_aggregates_enabled_connectors_skips_disabled_and_scrubs_secrets() {
        let mut reg = ThreadConnectorRegistry::new();

        let t3_cfg = ThreadConnectorConfig {
            id: "t3-code".into(),
            adapter: ThreadConnectorAdapter::T3Code,
            enabled: true,
            read_only: true,
            redact_on_ingest: true,
            source_dir: None,
            endpoint_url: Some("http://127.0.0.1:3773".into()),
        };
        let codex_cfg = ThreadConnectorConfig {
            id: "codex".into(),
            adapter: ThreadConnectorAdapter::Codex,
            enabled: true,
            read_only: true,
            redact_on_ingest: true,
            source_dir: None,
            endpoint_url: None,
        };
        let claude_disabled = ThreadConnectorConfig {
            id: "claude-code".into(),
            adapter: ThreadConnectorAdapter::ClaudeCode,
            enabled: false,
            read_only: true,
            redact_on_ingest: true,
            source_dir: None,
            endpoint_url: None,
        };

        let synthetic_token = format!("{}{}{}", "sk-ant-", "api03-", "TESTSECRET1234567890ABCDEF");
        reg.register(Box::new(MockConnector {
            config: t3_cfg,
            threads: vec![ExternalThread {
                connector_id: "t3-code".into(),
                adapter: "t3_code".into(),
                external_id: "t3-1".into(),
                title: "T3 Orchestrator thread".into(),
                provider: "agy".into(),
                model: "gemini-4-neon".into(),
                project_id: Some("fleet-watch".into()),
                status: "running".into(),
                created_at: "2026-12-09T04:00:00Z".into(),
                updated_at: "2026-12-09T04:55:00Z".into(),
                messages: vec![ExternalMessage {
                    id: "m1".into(),
                    role: "assistant".into(),
                    content: format!("Key {synthetic_token} must be redacted."),
                    created_at: "2026-12-09T04:55:00Z".into(),
                }],
            }],
        }))
        .unwrap();

        reg.register(Box::new(MockConnector {
            config: codex_cfg,
            threads: vec![ExternalThread {
                connector_id: "codex".into(),
                adapter: "codex".into(),
                external_id: "cx-1".into(),
                title: "Codex refactor".into(),
                provider: "codex".into(),
                model: "gpt-6.2-sol".into(),
                project_id: Some("fleet-watch".into()),
                status: "completed".into(),
                created_at: "2026-12-09T03:00:00Z".into(),
                updated_at: "2026-12-09T04:10:00Z".into(),
                messages: vec![],
            }],
        }))
        .unwrap();

        reg.register(Box::new(MockConnector {
            config: claude_disabled,
            threads: vec![ExternalThread {
                connector_id: "claude-code".into(),
                adapter: "claude_code".into(),
                external_id: "cc-1".into(),
                title: "Disabled thread".into(),
                provider: "claude".into(),
                model: "claude-opus-5-5".into(),
                project_id: None,
                status: "completed".into(),
                created_at: "2026-12-09T04:59:00Z".into(),
                updated_at: "2026-12-09T04:59:00Z".into(),
                messages: vec![],
            }],
        }))
        .unwrap();

        assert!(!reg.collect_enabled_threads(10).partial);
        let collected = reg.collect_enabled_threads(10).threads;
        assert_eq!(collected.len(), 2);
        assert_eq!(collected[0].connector_id, "t3-code");
        assert_eq!(collected[1].connector_id, "codex");
        assert!(!collected[0].messages[0].content.contains("TESTSECRET1234567890ABCDEF"));

        // A failed read is reported, and the other connectors are still listed.
        let missing = std::env::temp_dir().join("orbis-thread-connector-that-does-not-exist");
        let config = ThreadConnectorConfig {
            id: "gone".into(),
            adapter: ThreadConnectorAdapter::JsonlDir,
            enabled: true,
            read_only: true,
            redact_on_ingest: true,
            source_dir: Some(missing.to_string_lossy().into_owned()),
            endpoint_url: None,
        };
        reg.register(Box::new(JsonlThreadConnector::new(config).unwrap())).unwrap();
        let listing = reg.collect_enabled_threads(10);
        assert_eq!((listing.threads.len(), listing.partial), (2, true));
    }
}
