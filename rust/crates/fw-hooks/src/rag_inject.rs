//! Smart-gated `rag_inject` `UserPromptSubmit` hook for cross-platform RAG tail-context injection.
//!
//! Opt-in via `hooks-config.json` (`enabled: true` and `modules.rag_inject.enabled: true`) or
//! `<skill>/config.json` (`rag_inject.enabled: true`). Automatically skips trivial/short prompts
//! without network I/O, queries local `fw-daemon` over loopback HTTP/1.1 with bearer auth within
//! a strict `<= 500ms` budget, redacts secrets/paths, bounds output bytes, and fails open cleanly
//! whenever `fw-daemon` is offline, unreachable, or unconfigured.
#![forbid(unsafe_code)]

use crate::core_compat::json::{
    parse_strict, to_python_json_compact, JsonLimits, NonFinitePolicy,
};
use crate::core_compat::storage::{abspath, read_bytes_bounded};
use crate::inject::cap_utf8;
use fw_core::redact::scrub_for_export;
use serde_json::{json, Map, Value};
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::{Duration, Instant};

/// Hook module name accepted by `fw-hook-shim --module rag_inject`.
pub const MODULE_NAME: &str = "rag_inject";
/// Hook event handled by this module.
pub const HOOK_EVENT_USER_PROMPT_SUBMIT: &str = "UserPromptSubmit";
/// Default minimum prompt character length required before querying RAG.
pub const MIN_PROMPT_CHARS: usize = 12;
/// Smallest configurable `min_prompt_chars` accepted from config.
pub const MIN_CONFIG_PROMPT_CHARS: usize = 4;
/// Largest configurable `min_prompt_chars` accepted from config.
pub const MAX_CONFIG_PROMPT_CHARS: usize = 256;
/// Maximum UTF-8 bytes of the prompt forwarded as a RAG query.
pub const MAX_PROMPT_QUERY_BYTES: usize = 512;
/// Default end-to-end hook timeout budget in milliseconds.
pub const DEFAULT_TIMEOUT_MS: u64 = 400;
/// Hard ceiling on end-to-end hook timeout budget in milliseconds (`<= 500ms`).
pub const MAX_TIMEOUT_MS: u64 = 500;
/// Lower bound on configurable timeout budget in milliseconds.
pub const MIN_TIMEOUT_MS: u64 = 25;
/// Default maximum UTF-8 bytes of injected `additionalContext`.
pub const DEFAULT_MAX_CONTEXT_BYTES: usize = 2_048;
/// Hard ceiling on injected `additionalContext` bytes.
pub const MAX_CONTEXT_BYTES: usize = 4_096;
/// Lower bound on configurable `max_bytes`.
pub const MIN_CONTEXT_BYTES: usize = 128;
/// Default maximum combined RAG hits rendered into tail context.
pub const DEFAULT_HIT_LIMIT: usize = 4;
/// Minimum configurable hit limit.
pub const MIN_HIT_LIMIT: usize = 1;
/// Maximum configurable hit limit.
pub const MAX_HIT_LIMIT: usize = 10;
/// Maximum UTF-8 bytes kept per individual redacted hit snippet.
pub const MAX_SNIPPET_BYTES: usize = 240;
/// Maximum stdin payload bytes read from the host harness.
pub const MAX_STDIN_BYTES: usize = 1 << 20;
/// Maximum hooks-config / config.json file size accepted.
pub const MAX_CONFIG_BYTES: usize = 1 << 20;
/// Maximum `local-api.json` file size accepted.
pub const MAX_LOCAL_API_BYTES: usize = 4_096;
/// Maximum JSON nesting depth for stdin, config, and daemon responses.
pub const MAX_JSON_DEPTH: usize = 64;
/// Maximum HTTP response header section size in bytes.
pub const MAX_HTTP_HEADERS_BYTES: usize = 16_384;
/// Maximum HTTP response body size in bytes.
pub const MAX_HTTP_RESPONSE_BYTES: usize = 128 * 1024;
/// Read chunk size for loopback HTTP responses.
const HTTP_READ_CHUNK_BYTES: usize = 4_096;
/// Minimum accepted bearer token length.
pub const MIN_BEARER_TOKEN_LEN: usize = 32;
/// Maximum accepted bearer token length.
pub const MAX_BEARER_TOKEN_LEN: usize = 256;
/// Smallest valid TCP port number.
const MIN_TCP_PORT: u16 = 1;
/// Default HTTP port when omitted from a loopback URL authority.
const DEFAULT_HTTP_PORT: u16 = 80;
/// HTTP status code digit count.
const HTTP_STATUS_CODE_LEN: usize = 3;
/// Number of space-separated parts in an HTTP status line.
const HTTP_STATUS_LINE_PARTS: usize = 3;
/// Smallest HTTP 2xx success status code.
const HTTP_STATUS_OK_MIN: u16 = 200;
/// Largest HTTP 2xx success status code.
const HTTP_STATUS_OK_MAX: u16 = 299;
/// Smallest valid HTTP status code.
const HTTP_STATUS_VALID_MIN: u16 = 100;
/// Largest valid HTTP status code.
const HTTP_STATUS_VALID_MAX: u16 = 599;
/// High-nibble bit shift for percent-encoding.
const HEX_HIGH_SHIFT: u8 = 4;
/// Low-nibble mask for percent-encoding.
const HEX_LOW_MASK: u8 = 0x0F;
/// ASCII uppercase hex digits used for query percent-encoding.
const HEX_DIGITS: &[u8; 16] = b"0123456789ABCDEF";
/// End-of-headers delimiter in HTTP/1.x responses.
const HTTP_HEADER_TERMINATOR: &[u8] = b"\r\n\r\n";
/// Ellipsis appended when trimming an individual hit snippet.
const SNIPPET_ELLIPSIS: &str = "...";
/// Hooks config file name checked inside `<skill_dir>` when `--config` is omitted.
pub const HOOKS_CONFIG_FILE: &str = "hooks-config.json";
/// Fallback skill config file name checked inside `<skill_dir>`.
pub const SKILL_CONFIG_FILE: &str = "config.json";
/// Relative directory holding `local-api.json` inside `<skill_dir>`.
const DAEMON_DIR: &str = "daemon";
/// Daemon loopback endpoint descriptor filename.
const LOCAL_API_FILE: &str = "local-api.json";
/// Daemon route for thread & conversation RAG search.
pub const RAG_THREADS_SEARCH_PATH: &str = "/v1/rag/threads/search";
/// Daemon route for indexed document RAG probe.
pub const RAG_PROBE_PATH: &str = "/v1/rag/probe";
/// Header line for bounded tail-context RAG injection.
pub const CONTEXT_HEADER: &str = "[Fleet Watch RAG context]";
/// Input keys inspected in order for prompt text (matches `hooks-pack` adapters).
const PROMPT_KEYS: [&str; 2] = ["prompt", "user_prompt"];
/// Optional host keys in `local-api.json` checked for loopback enforcement.
const HOST_KEYS: [&str; 3] = ["host", "http_host", "bind_host"];
/// Optional URL keys in `local-api.json` checked for loopback enforcement.
const URL_KEYS: [&str; 2] = ["endpoint", "base_url"];

/// Normalized short/acknowledgment prompts skipped even when they meet the character length floor.
const TRIVIAL_PHRASES: [&str; 24] = [
    "yes",
    "no",
    "ok",
    "okay",
    "sure",
    "thanks",
    "thank you",
    "thank you very much",
    "sounds good",
    "sounds good to me",
    "looks good",
    "looks good to me",
    "go ahead",
    "yes go ahead",
    "yes please",
    "please continue",
    "keep going",
    "continue",
    "got it",
    "understood",
    "makes sense",
    "ship it",
    "same thing",
    "never mind",
];

/// Which local RAG indexes to query for prompt tail-context injection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InjectScope {
    All,
    Threads,
    Docs,
}

impl InjectScope {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "all" => Some(Self::All),
            "threads" => Some(Self::Threads),
            "docs" => Some(Self::Docs),
            _ => None,
        }
    }

    const fn includes_threads(self) -> bool {
        matches!(self, Self::All | Self::Threads)
    }

    const fn includes_docs(self) -> bool {
        matches!(self, Self::All | Self::Docs)
    }
}

/// Effective opt-in configuration for `rag_inject`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RagInjectConfig {
    pub enabled: bool,
    pub skill_dir: Option<PathBuf>,
    pub timeout_ms: u64,
    pub max_bytes: usize,
    pub limit: usize,
    pub min_prompt_chars: usize,
    pub scope: InjectScope,
    pub project_id: Option<String>,
}

impl Default for RagInjectConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            skill_dir: None,
            timeout_ms: DEFAULT_TIMEOUT_MS,
            max_bytes: DEFAULT_MAX_CONTEXT_BYTES,
            limit: DEFAULT_HIT_LIMIT,
            min_prompt_chars: MIN_PROMPT_CHARS,
            scope: InjectScope::All,
            project_id: None,
        }
    }
}

/// Validated loopback endpoint and bearer token loaded from `local-api.json`.
#[derive(Clone, PartialEq, Eq)]
pub struct LocalApiEndpoint {
    pub addr: SocketAddr,
    pub token: String,
}

impl fmt::Debug for LocalApiEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalApiEndpoint")
            .field("addr", &self.addr)
            .field("token", &"[REDACTED]")
            .finish()
    }
}

fn strict_limits(max_bytes: usize) -> JsonLimits {
    JsonLimits {
        max_bytes,
        max_depth: MAX_JSON_DEPTH,
        allow_bom: true,
        reject_duplicate_keys: true,
        non_finite: NonFinitePolicy::Reject,
        max_int_digits: None,
        reject_out_of_range_ints: false,
    }
}

/// Determine whether a prompt is trivial and should skip RAG lookup completely.
pub fn is_trivial_prompt(prompt: &str, min_chars: usize) -> bool {
    let trimmed = prompt.trim();
    if trimmed.is_empty() {
        return true;
    }
    if trimmed.chars().count() < min_chars {
        return true;
    }
    if !trimmed.chars().any(char::is_alphabetic) {
        return true;
    }
    // Single-token slash commands (e.g. `/compact`, `/clear`, `/status`).
    if trimmed.starts_with('/') && !trimmed.chars().any(char::is_whitespace) {
        return true;
    }
    let normalized = normalize_for_trivial_check(trimmed);
    TRIVIAL_PHRASES.contains(&normalized.as_str())
}

fn normalize_for_trivial_check(text: &str) -> String {
    let words: Vec<String> = text
        .split_whitespace()
        .map(|w| {
            w.trim_matches(|c: char| !c.is_alphanumeric())
                .to_ascii_lowercase()
        })
        .filter(|w| !w.is_empty())
        .collect();
    words.join(" ")
}

/// Parse `rag_inject` configuration from a parsed JSON document (`hooks-config.json` or `config.json`).
pub fn parse_config_value(doc: &Value, cli_skill_dir: Option<&Path>) -> RagInjectConfig {
    let Some(root) = doc.as_object() else {
        return RagInjectConfig::default();
    };

    let (enabled, opts) = if let Some(modules) = root.get("modules").and_then(Value::as_object) {
        let root_on = root.get("enabled").and_then(Value::as_bool) == Some(true);
        let mod_obj = modules.get(MODULE_NAME).and_then(Value::as_object);
        let mod_on = mod_obj
            .and_then(|m| m.get("enabled"))
            .and_then(Value::as_bool)
            == Some(true);
        (root_on && mod_on, mod_obj)
    } else if let Some(block) = root.get(MODULE_NAME).and_then(Value::as_object) {
        let root_off = root.get("enabled").and_then(Value::as_bool) == Some(false);
        let block_on = block.get("enabled").and_then(Value::as_bool) == Some(true);
        (!root_off && block_on, Some(block))
    } else {
        (false, None)
    };

    let mut cfg = RagInjectConfig {
        enabled,
        ..RagInjectConfig::default()
    };

    let Some(opts) = opts else {
        cfg.skill_dir = cli_skill_dir.map(abspath);
        return cfg;
    };

    if let Some(dir) = cli_skill_dir {
        cfg.skill_dir = Some(abspath(dir));
    } else if let Some(raw_dir) = opts.get("skill_dir").and_then(Value::as_str) {
        let trimmed = raw_dir.trim();
        let candidate = Path::new(trimmed);
        if !trimmed.is_empty() && candidate.is_absolute() {
            cfg.skill_dir = Some(candidate.to_path_buf());
        }
    }

    if let Some(ms) = opts.get("timeout_ms").and_then(Value::as_u64) {
        if ms >= MIN_TIMEOUT_MS {
            cfg.timeout_ms = ms.min(MAX_TIMEOUT_MS);
        }
    }

    if let Some(max_b) = opts
        .get("max_bytes")
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
    {
        if (MIN_CONTEXT_BYTES..=MAX_CONTEXT_BYTES).contains(&max_b) {
            cfg.max_bytes = max_b;
        }
    }

    if let Some(lim) = opts
        .get("limit")
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
    {
        if (MIN_HIT_LIMIT..=MAX_HIT_LIMIT).contains(&lim) {
            cfg.limit = lim;
        }
    }

    if let Some(min_c) = opts
        .get("min_prompt_chars")
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
    {
        if (MIN_CONFIG_PROMPT_CHARS..=MAX_CONFIG_PROMPT_CHARS).contains(&min_c) {
            cfg.min_prompt_chars = min_c;
        }
    }

    if let Some(scope_raw) = opts.get("scope").and_then(Value::as_str) {
        if let Some(scope) = InjectScope::parse(scope_raw) {
            cfg.scope = scope;
        }
    }

    if let Some(pid) = opts.get("project_id").and_then(Value::as_str) {
        let trimmed = pid.trim();
        if !trimmed.is_empty() && !trimmed.bytes().any(|b| b.is_ascii_control()) {
            cfg.project_id = Some(trimmed.to_owned());
        }
    }

    cfg
}

/// Load opt-in configuration from `--config PATH` or `<skill_dir>/{hooks-config.json,config.json}`.
pub fn load_config(config_path: Option<&Path>, skill_dir: Option<&Path>) -> RagInjectConfig {
    if let Some(path) = config_path {
        return read_json_file(path, None, MAX_CONFIG_BYTES)
            .map(|doc| parse_config_value(&doc, skill_dir))
            .unwrap_or_default();
    }
    let Some(dir) = skill_dir else {
        return RagInjectConfig::default();
    };
    let root = abspath(dir);
    let hooks_cfg_path = root.join(HOOKS_CONFIG_FILE);
    if hooks_cfg_path.is_file() {
        return read_json_file(&hooks_cfg_path, Some(&root), MAX_CONFIG_BYTES)
            .map(|doc| parse_config_value(&doc, Some(&root)))
            .unwrap_or_default();
    }
    let skill_cfg_path = root.join(SKILL_CONFIG_FILE);
    read_json_file(&skill_cfg_path, Some(&root), MAX_CONFIG_BYTES)
        .map(|doc| parse_config_value(&doc, Some(&root)))
        .unwrap_or_default()
}

pub(crate) fn read_json_file(path: &Path, root: Option<&Path>, max_bytes: usize) -> Option<Value> {
    let (raw, _) = read_bytes_bounded(path, root, max_bytes);
    parse_strict(&raw?, strict_limits(max_bytes)).ok()
}

/// Validate a raw host string strictly as a loopback address (no DNS lookup).
pub fn parse_loopback_host(raw: &str) -> Result<IpAddr, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() != raw.len() {
        return Err("non_loopback_endpoint");
    }
    if trimmed.eq_ignore_ascii_case("localhost") {
        return Ok(IpAddr::V4(Ipv4Addr::LOCALHOST));
    }
    let bare = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    let ip = IpAddr::from_str(bare).map_err(|_| "non_loopback_endpoint")?;
    if !ip.is_loopback() {
        return Err("non_loopback_endpoint");
    }
    Ok(ip)
}

/// Validate an HTTP URL strictly as a loopback endpoint (fail-closed on non-loopback).
pub fn validate_loopback_endpoint(raw_url: &str) -> Result<SocketAddr, &'static str> {
    let authority = raw_url
        .strip_prefix("http://")
        .ok_or("non_loopback_endpoint")?;
    let authority = authority.strip_suffix('/').unwrap_or(authority);
    if authority.is_empty()
        || authority.contains('@')
        || authority.contains('/')
        || authority.contains('?')
        || authority.contains('#')
        || authority.bytes().any(|b| b.is_ascii_control() || b == b' ')
    {
        return Err("non_loopback_endpoint");
    }
    let (host, port_str) = if let Some(rest) = authority.strip_prefix('[') {
        let (ipv6, after) = rest.split_once(']').ok_or("non_loopback_endpoint")?;
        if after.is_empty() {
            (ipv6, None)
        } else {
            let port_part = after.strip_prefix(':').ok_or("non_loopback_endpoint")?;
            (ipv6, Some(port_part))
        }
    } else if let Some((h, p)) = authority.split_once(':') {
        (h, Some(p))
    } else {
        (authority, None)
    };
    let port = match port_str {
        Some(p) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => p
            .parse::<u16>()
            .ok()
            .filter(|&port| port >= MIN_TCP_PORT)
            .ok_or("non_loopback_endpoint")?,
        Some(_) => return Err("non_loopback_endpoint"),
        None => DEFAULT_HTTP_PORT,
    };
    let ip = parse_loopback_host(host)?;
    let addr = SocketAddr::new(ip, port);
    if !addr.ip().is_loopback() {
        return Err("non_loopback_endpoint");
    }
    Ok(addr)
}

/// Validate that a bearer token meets length and safe ASCII character bounds.
pub fn valid_bearer_token(token: &str) -> bool {
    let core = token.trim_end_matches('=');
    (MIN_BEARER_TOKEN_LEN..=MAX_BEARER_TOKEN_LEN).contains(&token.len())
        && !core.is_empty()
        && core
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~+/".contains(&b))
}

/// Load and validate `<skill_dir>/daemon/local-api.json` with fail-closed loopback enforcement.
pub fn load_local_api(skill_dir: &Path) -> Option<LocalApiEndpoint> {
    let root = abspath(skill_dir);
    let path = root.join(DAEMON_DIR).join(LOCAL_API_FILE);
    let Value::Object(record) = read_json_file(&path, Some(&root), MAX_LOCAL_API_BYTES)? else {
        return None;
    };
    let http_port = record
        .get("http_port")
        .and_then(Value::as_u64)
        .and_then(|p| u16::try_from(p).ok())
        .filter(|&p| p >= MIN_TCP_PORT)?;

    let mut target_ip: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
    for key in HOST_KEYS {
        if let Some(val) = record.get(key) {
            let host = val.as_str()?;
            target_ip = parse_loopback_host(host).ok()?;
        }
    }
    for key in URL_KEYS {
        if let Some(val) = record.get(key) {
            let raw_url = val.as_str()?;
            let parsed = validate_loopback_endpoint(raw_url).ok()?;
            if parsed.port() != http_port {
                return None;
            }
            target_ip = parsed.ip();
        }
    }

    let addr = SocketAddr::new(target_ip, http_port);
    if !addr.ip().is_loopback() {
        return None;
    }

    let token = record
        .get("token")
        .and_then(Value::as_str)
        .filter(|t| valid_bearer_token(t))?
        .to_owned();

    Some(LocalApiEndpoint { addr, token })
}

/// Evaluate one `UserPromptSubmit` JSON event against `cfg`, returning an optional hook envelope.
///
/// Fails open (returns `None`) on disabled config, wrong hook event, trivial/short prompt,
/// missing/non-loopback `local-api.json`, offline daemon, timeout, or empty hit set.
pub fn evaluate_event(event: &Value, cfg: &RagInjectConfig) -> Option<Value> {
    if !cfg.enabled {
        return None;
    }
    let obj = event.as_object()?;
    if let Some(event_name) = obj.get("hook_event_name").and_then(Value::as_str) {
        if event_name != HOOK_EVENT_USER_PROMPT_SUBMIT {
            return None;
        }
    }

    let prompt = extract_prompt(obj)?;
    if is_trivial_prompt(&prompt, cfg.min_prompt_chars) {
        return None;
    }

    let skill_dir = cfg.skill_dir.as_deref()?;
    let endpoint = load_local_api(skill_dir)?;
    let query = trim_query_bytes(&prompt, MAX_PROMPT_QUERY_BYTES);
    let timeout = Duration::from_millis(cfg.timeout_ms.clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS));
    let context = query_and_format_context(&endpoint, &query, cfg, timeout)?;
    if context.is_empty() {
        return None;
    }

    let mut envelope = build_hook_envelope(context);
    let session_id = obj.get("session_id").and_then(Value::as_str);
    crate::output_spill::spill_hook_envelope_context(
        &mut envelope,
        session_id,
        MODULE_NAME,
        Some(skill_dir),
    );
    let overhead = to_python_json_compact(&build_hook_envelope(String::new())).len() + 1 - 2;
    let budget = cfg.max_bytes.min(MAX_CONTEXT_BYTES).checked_sub(overhead)?;
    crate::output_spill::fit_context(&mut envelope, budget)?;
    Some(envelope)
}

fn extract_prompt(event: &Map<String, Value>) -> Option<String> {
    for key in PROMPT_KEYS {
        if let Some(s) = event.get(key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn build_hook_envelope(additional_context: String) -> Value {
    json!({
        "hookSpecificOutput": {
            "hookEventName": HOOK_EVENT_USER_PROMPT_SUBMIT,
            "additionalContext": additional_context,
        }
    })
}

fn query_and_format_context(
    endpoint: &LocalApiEndpoint,
    query: &str,
    cfg: &RagInjectConfig,
    timeout: Duration,
) -> Option<String> {
    if !endpoint.addr.ip().is_loopback() {
        return None;
    }
    let deadline = Instant::now() + timeout;
    let mut lines: Vec<String> = Vec::new();

    if cfg.scope.includes_threads() {
        let mut body_map = Map::new();
        body_map.insert("query".to_owned(), Value::String(query.to_owned()));
        body_map.insert("limit".to_owned(), json!(cfg.limit));
        if let Some(ref pid) = cfg.project_id {
            body_map.insert("project_id".to_owned(), Value::String(pid.clone()));
        }
        let body = Value::Object(body_map).to_string();
        if let Some(resp) =
            loopback_request(endpoint, "POST", RAG_THREADS_SEARCH_PATH, &body, deadline)
        {
            collect_thread_lines(&resp, cfg.limit, &mut lines);
        }
    }

    if cfg.scope.includes_docs() && lines.len() < cfg.limit {
        let route = format!("{RAG_PROBE_PATH}?q={}", percent_encode(query));
        if let Some(resp) = loopback_request(endpoint, "GET", &route, "", deadline) {
            let remaining = cfg.limit.saturating_sub(lines.len());
            collect_probe_lines(&resp, remaining, &mut lines);
        }
    }

    if lines.is_empty() {
        return None;
    }

    let mut out = String::from(CONTEXT_HEADER);
    for line in lines {
        out.push('\n');
        out.push_str(&line);
    }

    let capped = cap_utf8(&out, cfg.max_bytes.min(MAX_CONTEXT_BYTES));
    if capped.is_empty() {
        None
    } else {
        Some(capped)
    }
}

fn collect_thread_lines(resp: &Value, limit: usize, out: &mut Vec<String>) {
    let Some(hits) = resp.get("hits").and_then(Value::as_array) else {
        return;
    };
    for hit in hits.iter().take(limit) {
        let Some(obj) = hit.as_object() else {
            continue;
        };
        let snippet_raw = obj.get("snippet").and_then(Value::as_str).unwrap_or("");
        let snippet_clean = collapse_whitespace(&scrub_for_export(snippet_raw, None));
        let snippet = truncate_utf8(&snippet_clean, MAX_SNIPPET_BYTES);
        if snippet.is_empty() {
            continue;
        }
        let title_raw = obj
            .get("thread_title")
            .and_then(Value::as_str)
            .unwrap_or("thread");
        let title = collapse_whitespace(&scrub_for_export(title_raw, None));
        let role = obj
            .get("role")
            .and_then(Value::as_str)
            .map(|r| collapse_whitespace(&scrub_for_export(r, None)))
            .unwrap_or_default();
        if role.is_empty() {
            out.push(format!("- [thread] {title}: {snippet}"));
        } else {
            out.push(format!("- [thread] {title} ({role}): {snippet}"));
        }
    }
}

fn collect_probe_lines(resp: &Value, limit: usize, out: &mut Vec<String>) {
    if resp.get("available").and_then(Value::as_bool) == Some(false) {
        return;
    }
    let Some(hits) = resp.get("hits").and_then(Value::as_array) else {
        return;
    };
    for hit in hits.iter().take(limit) {
        let Some(obj) = hit.as_object() else {
            continue;
        };
        let path_raw = obj.get("path").and_then(Value::as_str).unwrap_or("");
        let path = collapse_whitespace(&scrub_for_export(path_raw, None));
        if path.is_empty() {
            continue;
        }
        let kind = obj
            .get("kind")
            .and_then(Value::as_str)
            .map(|k| collapse_whitespace(&scrub_for_export(k, None)))
            .filter(|s| !s.is_empty());
        let lines_count = obj.get("lines").and_then(Value::as_u64);
        match (kind, lines_count) {
            (Some(k), Some(n)) => out.push(format!("- [doc] {path} ({k}, {n} lines)")),
            (Some(k), None) => out.push(format!("- [doc] {path} ({k})")),
            (None, Some(n)) => out.push(format!("- [doc] {path} ({n} lines)")),
            (None, None) => out.push(format!("- [doc] {path}")),
        }
    }
}

fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn trim_query_bytes(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].trim().to_owned()
}

fn truncate_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    if max_bytes <= SNIPPET_ELLIPSIS.len() {
        let mut end = max_bytes;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        return text[..end].to_owned();
    }
    let mut end = max_bytes - SNIPPET_ELLIPSIS.len();
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(end + SNIPPET_ELLIPSIS.len());
    out.push_str(&text[..end]);
    out.push_str(SNIPPET_ELLIPSIS);
    out
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX_DIGITS[(byte >> HEX_HIGH_SHIFT) as usize] as char);
            out.push(HEX_DIGITS[(byte & HEX_LOW_MASK) as usize] as char);
        }
    }
    out
}

pub(crate) fn loopback_request(
    endpoint: &LocalApiEndpoint,
    method: &str,
    route: &str,
    body: &str,
    deadline: Instant,
) -> Option<Value> {
    if !endpoint.addr.ip().is_loopback() {
        return None;
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return None;
    }
    let mut stream = TcpStream::connect_timeout(&endpoint.addr, remaining).ok()?;
    let write_budget = deadline.saturating_duration_since(Instant::now());
    if write_budget.is_zero() {
        return None;
    }
    use fw_core::trace_context::{Hop, Span};
    let mut trace = Span::outbound(Hop::Hook);
    trace.set_success(false);
    let trace_headers = trace.context().headers();
    stream.set_write_timeout(Some(write_budget)).ok()?;
    write!(
        stream,
        "{method} {route} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nAccept: application/json\r\nConnection: close\r\n{trace_headers}",
        endpoint.addr, endpoint.token
    )
    .ok()?;
    if !body.is_empty() {
        write!(
            stream,
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        )
        .ok()?;
    }
    stream.write_all(b"\r\n").ok()?;
    stream.write_all(body.as_bytes()).ok()?;

    let response = read_http_json_response(&mut stream, deadline);
    trace.set_success(response.is_some());
    response
}

fn read_http_json_response(stream: &mut TcpStream, deadline: Instant) -> Option<Value> {
    let mut received = Vec::new();
    let header_end = loop {
        if let Some(pos) = received
            .windows(HTTP_HEADER_TERMINATOR.len())
            .position(|win| win == HTTP_HEADER_TERMINATOR)
        {
            break pos + HTTP_HEADER_TERMINATOR.len();
        }
        if received.len() >= MAX_HTTP_HEADERS_BYTES {
            return None;
        }
        if !read_more(stream, deadline, &mut received, HTTP_READ_CHUNK_BYTES)? {
            return None;
        }
    };
    if header_end > MAX_HTTP_HEADERS_BYTES {
        return None;
    }

    let head = std::str::from_utf8(&received[..header_end - HTTP_HEADER_TERMINATOR.len()]).ok()?;
    let mut lines = head.split("\r\n");
    let mut status_parts = lines.next()?.splitn(HTTP_STATUS_LINE_PARTS, ' ');
    if !matches!(status_parts.next(), Some("HTTP/1.1" | "HTTP/1.0")) {
        return None;
    }
    let status = status_parts
        .next()
        .filter(|code| code.len() == HTTP_STATUS_CODE_LEN)
        .and_then(|code| code.parse::<u16>().ok())
        .filter(|&code| (HTTP_STATUS_VALID_MIN..=HTTP_STATUS_VALID_MAX).contains(&code))?;
    if !(HTTP_STATUS_OK_MIN..=HTTP_STATUS_OK_MAX).contains(&status) {
        return None;
    }

    let mut content_length: Option<usize> = None;
    for line in lines {
        let (key, value) = line.split_once(':')?;
        if key.eq_ignore_ascii_case("transfer-encoding") {
            return None;
        }
        if key.eq_ignore_ascii_case("content-length") {
            if content_length.is_some() {
                return None;
            }
            let parsed = value
                .trim()
                .parse::<usize>()
                .ok()
                .filter(|&len| len <= MAX_HTTP_RESPONSE_BYTES)?;
            content_length = Some(parsed);
        }
    }

    let body_slice = match content_length {
        Some(len) => {
            let end = header_end.checked_add(len)?;
            if received.len() > end {
                return None;
            }
            while received.len() < end {
                let remaining = end - received.len();
                if !read_more(stream, deadline, &mut received, remaining)? {
                    return None;
                }
            }
            &received[header_end..end]
        }
        None => {
            let max_total = header_end + MAX_HTTP_RESPONSE_BYTES;
            while received.len() <= max_total {
                if !read_more(stream, deadline, &mut received, HTTP_READ_CHUNK_BYTES)? {
                    break;
                }
            }
            if received.len() > max_total {
                return None;
            }
            &received[header_end..]
        }
    };

    parse_strict(body_slice, strict_limits(MAX_HTTP_RESPONSE_BYTES)).ok()
}

fn read_more(
    stream: &mut TcpStream,
    deadline: Instant,
    bytes: &mut Vec<u8>,
    limit: usize,
) -> Option<bool> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return None;
    }
    stream.set_read_timeout(Some(remaining)).ok()?;
    let mut chunk = [0u8; HTTP_READ_CHUNK_BYTES];
    let cap = limit.min(chunk.len());
    let count = stream.read(&mut chunk[..cap]).ok()?;
    if count == 0 {
        return Some(false);
    }
    bytes.extend_from_slice(&chunk[..count]);
    Some(true)
}

/// Testable I/O entry point: reads hook event JSON from `stdin` and writes compact JSON to `stdout`
/// only when opted in, prompt is substantive, and bounded RAG snippets were retrieved.
pub fn run_io(
    config_path: Option<&Path>,
    skill_dir: Option<&Path>,
    stdin: impl Read,
    mut stdout: impl Write,
) {
    let cfg = load_config(config_path, skill_dir);
    if !cfg.enabled {
        return;
    }
    let mut raw = Vec::new();
    let _ = stdin.take(MAX_STDIN_BYTES as u64).read_to_end(&mut raw);
    let Some((wire, event)) = parse_strict(&raw, strict_limits(MAX_STDIN_BYTES)).ok().and_then(crate::event::decode) else {
        return;
    };
    let skill = cfg.skill_dir.as_deref();
    let evaluate = || evaluate_event(&event, &cfg);
    if let Some(envelope) = crate::inject::once_per_prompt(&event, skill, MODULE_NAME, evaluate) {
        let encoded = to_python_json_compact(&wire.reply(envelope));
        let _ = stdout.write_all(encoded.as_bytes());
        let _ = stdout.write_all(b"\n");
        let _ = stdout.flush();
    }
}

/// Binary entry point. Advisory `UserPromptSubmit` hook: always fails open and exits 0.
pub fn run(config_path: Option<&Path>, skill_dir: Option<&Path>) {
    std::panic::set_hook(Box::new(|_| {}));
    let _ = std::panic::catch_unwind(|| {
        run_io(config_path, skill_dir, io::stdin().lock(), io::stdout().lock());
    });
}
