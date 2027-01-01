//! Live vector provider for hybrid retrieval: embeds the query with a pluggable local
//! embedder, scans the project's compact int8 shards with the SIMD kernel in
//! `fw_core::rag_compact`, and resolves the matching chunk digests to policy-safe
//! previews. Any missing piece degrades to lexical-only retrieval with a stated reason;
//! a semantic score is never invented.
use crate::{
    dynamic_rag::{
        CompactQuery, RagHitItem, RagVectorProvider, VectorFallbackReason,
        VectorSearch, extract_query_terms,
    },
    rag_collections::{Domain, ShardSearchError, ShardSelection, search_sharded_until},
    rag_sqlite::{self, MAX_QUERY_TOP_K},
};
use serde::Deserialize;
use std::{
    collections::HashMap,
    io::{self, Read, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// Vector candidates fetched per requested hit so path demotion can reorder before the cut.
const CANDIDATE_OVERFETCH: usize = 2;
/// Directory (under the Fleet Watch dir) holding the sharded compact vector collections.
pub(crate) const VECTORS_SUBDIR: &str = "index/vectors";
/// Tokens-per-line estimate used when a chunk row carries no token count (matches the lexical probe).
const FALLBACK_TOKENS_PER_LINE: i64 = 10;

/// Optional env var: base URL of a loopback OpenAI-compatible embeddings server.
pub const EMBED_URL_ENV: &str = "FW_RAG_EMBED_URL";
/// Optional env var: model id sent to the server; it is also the vector scope queried.
pub const EMBED_MODEL_ENV: &str = "FW_RAG_EMBED_MODEL";
/// Model used when [`EMBED_URL_ENV`] is set without [`EMBED_MODEL_ENV`].
pub use crate::ports::retrieval::DEFAULT_EMBED_MODEL;
/// Hard cap on the raw HTTP response (headers + body) read from the embeddings server (bytes).
pub const MAX_EMBED_RESPONSE_BYTES: usize = 256 * 1024;
/// Most entries the query-embedding cache keeps; the least recently used is evicted first.
pub const EMBED_CACHE_MAX_ENTRIES: usize = 128;
/// How long a cached query embedding stays valid (seconds).
pub const EMBED_CACHE_TTL_SECS: u64 = 300;
/// Smallest and largest embedding width accepted from the server (components).
const MIN_EMBED_DIMS: usize = 1;
const MAX_EMBED_DIMS: usize = 4096;
/// Query text longer than this is cut (at a char boundary) before it is sent (bytes).
const MAX_EMBED_INPUT_BYTES: usize = 8 * 1024;
/// Longest accepted model id (chars).
const MAX_EMBED_MODEL_CHARS: usize = 256;
/// Request path appended to the configured base URL.
const EMBEDDINGS_PATH: &str = "/v1/embeddings";
/// Port used when the base URL names none.
const DEFAULT_HTTP_PORT: u16 = 80;
/// Bytes pulled from the socket per read.
const READ_CHUNK_BYTES: usize = 8 * 1024;
/// Response headers parsed; more than this makes the reply malformed.
const MAX_RESPONSE_HEADERS: usize = 32;

/// A query embedding and the vector namespace (`scope`) its producer wrote shards under.
#[derive(Clone, Debug, PartialEq)]
pub struct QueryEmbedding {
    /// Indexers store vectors under a scope string, normally the embedding model id.
    pub scope: String,
    pub vector: Vec<f32>,
}

/// Why a query could not be embedded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmbedError {
    /// No embedder is configured, or it reports itself unhealthy.
    Unavailable,
    /// The embedder did not answer within the budget.
    Timeout,
}

/// Pluggable query embedder (local model, loopback server, or a deterministic test double).
pub trait QueryEmbedder: Send + Sync {
    /// Nonblocking hint for an evicted local model. Remote calls get no extension.
    fn needs_reload(&self) -> bool {
        false
    }

    /// Embed `text`, giving up after `budget`.
    fn embed(&self, text: &str, budget: Duration) -> Result<QueryEmbedding, EmbedError>;
}

/// Embedder used when no local embedding model is configured: always reports unavailable.
#[derive(Clone, Copy, Debug, Default)]
pub struct UnavailableEmbedder;

impl QueryEmbedder for UnavailableEmbedder {
    fn embed(&self, _: &str, _: Duration) -> Result<QueryEmbedding, EmbedError> {
        Err(EmbedError::Unavailable)
    }
}

/// The configured embeddings URL or model was refused; the reason is a fixed label and
/// never echoes the input (it may carry credentials).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EndpointRejected(pub &'static str);

/// Validated loopback target: a literal loopback socket address (no DNS) plus request path.
#[derive(Clone, Debug, PartialEq, Eq)]
struct LoopbackEndpoint {
    addr: SocketAddr,
    host_header: String,
    path: String,
}

/// Accept only `http://` + `127.0.0.1` / `[::1]` / `localhost`, an optional port and path.
/// Anything that could redirect the request elsewhere (credentials, query, fragment,
/// other hosts, other schemes, odd characters) is refused. `localhost` maps straight to
/// `127.0.0.1`, so no name resolution can ever reach a non-loopback address.
fn parse_loopback_endpoint(raw: &str) -> Result<LoopbackEndpoint, EndpointRejected> {
    let raw = raw.trim();
    if raw
        .chars()
        .any(|c| !c.is_ascii() || c.is_ascii_control() || matches!(c, ' ' | '\\' | '%'))
    {
        return Err(EndpointRejected("invalid_characters"));
    }
    let rest = match raw.get(..7) {
        Some(scheme) if scheme.eq_ignore_ascii_case("http://") => &raw[7..],
        _ => return Err(EndpointRejected("scheme_not_http")),
    };
    if rest.contains('?') || rest.contains('#') {
        return Err(EndpointRejected("query_or_fragment"));
    }
    let (authority, path) = rest.find('/').map_or((rest, ""), |i| rest.split_at(i));
    if authority.contains('@') {
        return Err(EndpointRejected("credentials"));
    }
    let (host, port_text) = if let Some(inner) = authority.strip_prefix('[') {
        let (host, after) = inner
            .split_once(']')
            .ok_or(EndpointRejected("invalid_host"))?;
        let port = match after {
            "" => None,
            _ => Some(
                after
                    .strip_prefix(':')
                    .ok_or(EndpointRejected("invalid_host"))?,
            ),
        };
        (format!("[{host}]"), port)
    } else {
        match authority.split_once(':') {
            Some((host, port)) => (host.to_owned(), Some(port)),
            None => (authority.to_owned(), None),
        }
    };
    let ip = match host.to_ascii_lowercase().as_str() {
        "127.0.0.1" | "localhost" => IpAddr::V4(Ipv4Addr::LOCALHOST),
        "[::1]" => IpAddr::V6(Ipv6Addr::LOCALHOST),
        _ => return Err(EndpointRejected("host_not_loopback")),
    };
    let port = match port_text {
        None => DEFAULT_HTTP_PORT,
        Some(text) => text
            .parse::<u16>()
            .ok()
            .filter(|port| *port != 0 && text.bytes().all(|b| b.is_ascii_digit()))
            .ok_or(EndpointRejected("invalid_port"))?,
    };
    if path
        .split('/')
        .any(|segment| segment == "." || segment == "..")
    {
        return Err(EndpointRejected("invalid_path"));
    }
    let prefix = path.trim_end_matches('/');
    let prefix = prefix.strip_suffix("/v1").unwrap_or(prefix);
    Ok(LoopbackEndpoint {
        addr: SocketAddr::new(ip, port),
        host_header: format!("{host}:{port}"),
        path: format!("{prefix}{EMBEDDINGS_PATH}"),
    })
}

/// One cached embedding with its insertion time and recency stamp.
struct CacheEntry {
    stored: Instant,
    last_used: u64,
    value: QueryEmbedding,
}

#[derive(Default)]
struct CacheState {
    tick: u64,
    entries: HashMap<[u8; 32], CacheEntry>,
}

/// Bounded, thread-safe LRU + TTL cache of query embeddings keyed by a `blake3` hash.
struct EmbeddingCache {
    max_entries: usize,
    ttl: Duration,
    state: Mutex<CacheState>,
}

impl EmbeddingCache {
    fn new(max_entries: usize, ttl: Duration) -> Self {
        Self {
            max_entries: max_entries.max(1),
            ttl,
            state: Mutex::new(CacheState::default()),
        }
    }

    /// Length-prefixed so `(model, text)` pairs can never collide by concatenation.
    fn key(model: &str, text: &str) -> [u8; 32] {
        let mut hasher = blake3::Hasher::new();
        hasher.update(&(model.len() as u64).to_le_bytes());
        hasher.update(model.as_bytes());
        hasher.update(text.as_bytes());
        *hasher.finalize().as_bytes()
    }

    fn get(&self, key: &[u8; 32], now: Instant) -> Option<QueryEmbedding> {
        // A poisoned lock only costs a cache miss; it must never fail a query.
        let mut state = self.state.lock().ok()?;
        let expired = state
            .entries
            .get(key)
            .is_some_and(|entry| now.saturating_duration_since(entry.stored) >= self.ttl);
        if expired {
            state.entries.remove(key);
            return None;
        }
        state.tick += 1;
        let tick = state.tick;
        let entry = state.entries.get_mut(key)?;
        entry.last_used = tick;
        Some(entry.value.clone())
    }

    fn put(&self, key: [u8; 32], value: QueryEmbedding, now: Instant) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if state.entries.len() >= self.max_entries && !state.entries.contains_key(&key) {
            let ttl = self.ttl;
            state
                .entries
                .retain(|_, entry| now.saturating_duration_since(entry.stored) < ttl);
            if state.entries.len() >= self.max_entries {
                let oldest = state
                    .entries
                    .iter()
                    .min_by_key(|(_, entry)| entry.last_used)
                    .map(|(key, _)| *key);
                if let Some(oldest) = oldest {
                    state.entries.remove(&oldest);
                }
            }
        }
        state.tick += 1;
        let last_used = state.tick;
        state.entries.insert(
            key,
            CacheEntry {
                stored: now,
                last_used,
                value,
            },
        );
    }
}

#[derive(Deserialize)]
struct EmbeddingsResponse {
    data: Vec<EmbeddingDatum>,
}

#[derive(Deserialize)]
struct EmbeddingDatum {
    embedding: Vec<f32>,
}

/// Local OpenAI-compatible embeddings client (`llama.cpp`, a `bge-small-en-v1.5` server, or
/// a Colab tunnel terminating on loopback). It only ever connects to a validated loopback
/// socket, honours the caller's budget for connect, write and read together, caps the
/// response size, and remembers recent query embeddings so repeats skip the round trip.
pub struct LoopbackHttpQueryEmbedder {
    endpoint: LoopbackEndpoint,
    model: String,
    cache: EmbeddingCache,
}

impl LoopbackHttpQueryEmbedder {
    /// `base_url` must be `http://` on `127.0.0.1`, `[::1]` or `localhost`; `model` is sent
    /// as the request `model` and used as the vector scope.
    pub fn new(base_url: &str, model: impl Into<String>) -> Result<Self, EndpointRejected> {
        let model = model.into();
        if model.is_empty()
            || model.chars().count() > MAX_EMBED_MODEL_CHARS
            || model.chars().any(char::is_control)
        {
            return Err(EndpointRejected("invalid_model"));
        }
        Ok(Self {
            endpoint: parse_loopback_endpoint(base_url)?,
            model,
            cache: EmbeddingCache::new(
                EMBED_CACHE_MAX_ENTRIES,
                Duration::from_secs(EMBED_CACHE_TTL_SECS),
            ),
        })
    }

    fn fetch(&self, text: &str, budget: Duration) -> Result<QueryEmbedding, EmbedError> {
        let deadline = Instant::now() + budget;
        let body = serde_json::json!({ "model": self.model, "input": text }).to_string();
        // HTTP/1.0 keeps replies free of chunked framing and closes the connection after.
        let request = format!(
            "POST {} HTTP/1.0\r\nHost: {}\r\nContent-Type: application/json\r\nAccept: application/json\r\nContent-Length: {}\r\n\r\n{}",
            self.endpoint.path,
            self.endpoint.host_header,
            body.len(),
            body
        );
        let mut stream = TcpStream::connect_timeout(&self.endpoint.addr, time_left(deadline)?)
            .map_err(map_io_error)?;
        stream
            .set_write_timeout(Some(time_left(deadline)?))
            .map_err(map_io_error)?;
        stream.write_all(request.as_bytes()).map_err(map_io_error)?;
        let body = read_response_body(&mut stream, deadline)?;
        let parsed: EmbeddingsResponse =
            serde_json::from_slice(&body).map_err(|_| EmbedError::Unavailable)?;
        let vector = parsed
            .data
            .into_iter()
            .next()
            .map(|datum| datum.embedding)
            .ok_or(EmbedError::Unavailable)?;
        if !(MIN_EMBED_DIMS..=MAX_EMBED_DIMS).contains(&vector.len())
            || vector.iter().any(|v| !v.is_finite())
        {
            return Err(EmbedError::Unavailable);
        }
        Ok(QueryEmbedding {
            scope: self.model.clone(),
            vector,
        })
    }
}

impl QueryEmbedder for LoopbackHttpQueryEmbedder {
    fn embed(&self, text: &str, budget: Duration) -> Result<QueryEmbedding, EmbedError> {
        let text = truncate_at_char_boundary(text, MAX_EMBED_INPUT_BYTES);
        let key = EmbeddingCache::key(&self.model, text);
        if let Some(hit) = self.cache.get(&key, Instant::now()) {
            return Ok(hit);
        }
        let embedding = self.fetch(text, budget)?;
        self.cache.put(key, embedding.clone(), Instant::now());
        Ok(embedding)
    }
}

/// Embedder for the daemon from the two optional env values: unset or blank URL keeps the
/// fail-closed [`UnavailableEmbedder`] (no network use); a set URL must pass loopback
/// validation or the whole configuration is refused.
pub fn local_embedder_from_config(
    url: Option<&str>,
    model: Option<&str>,
) -> Result<Arc<dyn QueryEmbedder>, EndpointRejected> {
    let Some(url) = url.map(str::trim).filter(|url| !url.is_empty()) else {
        return Ok(Arc::new(UnavailableEmbedder));
    };
    let model = model
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .unwrap_or(DEFAULT_EMBED_MODEL);
    Ok(Arc::new(LoopbackHttpQueryEmbedder::new(url, model)?))
}

fn truncate_at_char_boundary(text: &str, max_bytes: usize) -> &str {
    let mut end = text.len().min(max_bytes);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

mod response;
use response::{map_io_error, read_response_body, time_left};

/// [`RagVectorProvider`] over `<fw_dir>/index/vectors` compact shards.
pub struct CompactCollectionVectorProvider {
    vectors_root: PathBuf,
    embedder: Arc<dyn QueryEmbedder>,
    chunk_dbs: Vec<PathBuf>,
    cross_project: bool,
}

mod previews;

impl CompactCollectionVectorProvider {
    /// `chunk_dbs` hold the symbols and document chunks referenced by the shards.
    #[must_use]
    pub fn new(
        vectors_root: impl Into<PathBuf>,
        embedder: Arc<dyn QueryEmbedder>,
        chunk_dbs: Vec<PathBuf>,
    ) -> Self {
        Self {
            vectors_root: vectors_root.into(),
            embedder,
            chunk_dbs,
            cross_project: false,
        }
    }

    /// Build the provider for a Fleet Watch dir, or `None` when it has no vector collections dir.
    /// `symbols_db` is the primary index; its sibling `docs.sqlite3` is read too.
    #[must_use]
    pub fn for_fw_dir(
        fw_dir: &Path,
        embedder: Arc<dyn QueryEmbedder>,
        symbols_db: Option<&Path>,
    ) -> Option<Self> {
        let root = fw_dir.join(VECTORS_SUBDIR);
        if !root.is_dir() {
            return None;
        }
        let mut dbs = Vec::new();
        if let Some(symbols) = symbols_db {
            dbs.push(symbols.to_owned());
            if let Some(parent) = symbols.parent() {
                dbs.push(parent.join("docs.sqlite3"));
            }
        }
        // Either sibling may be absent. Once configured, a failed open is an error.
        dbs.retain(|db| db.try_exists().unwrap_or(true));
        Some(Self::new(root, embedder, dbs))
    }

    /// Include sanitized pattern shards from other projects alongside exact-scope hits.
    #[must_use]
    pub fn with_cross_project(mut self, enabled: bool) -> Self {
        self.cross_project = enabled;
        self
    }
}

#[cfg(test)]
mod tests;

include!("rag_vector_provider/query.rs");
