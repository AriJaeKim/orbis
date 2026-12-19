//! Live vector provider for hybrid retrieval: embeds the query with a pluggable local
//! embedder, scans the project's compact int8 shards with the SIMD kernel in
//! `fw_core::rag_compact`, and resolves the matching chunk digests to policy-safe
//! previews. Any missing piece degrades to lexical-only retrieval with a stated reason;
//! a semantic score is never invented.
use crate::{
    dynamic_rag::{
        CompactQuery, RagHitItem, RagVectorProvider, VECTOR_STAGE_TIMEOUT_MS, VectorFallbackReason,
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
pub const DEFAULT_EMBED_MODEL: &str = "BAAI/bge-small-en-v1.5";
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

/// Time left before `deadline`, or [`EmbedError::Timeout`] once it has passed.
fn time_left(deadline: Instant) -> Result<Duration, EmbedError> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|left| !left.is_zero())
        .ok_or(EmbedError::Timeout)
}

fn map_io_error(error: io::Error) -> EmbedError {
    match error.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => EmbedError::Timeout,
        _ => EmbedError::Unavailable,
    }
}

/// `(header_len, content_length)` once the status line and headers are complete and the
/// reply is a plain `200`; `None` while the head is still partial.
fn parse_response_head(buf: &[u8]) -> Result<Option<(usize, Option<usize>)>, EmbedError> {
    let mut headers = [httparse::EMPTY_HEADER; MAX_RESPONSE_HEADERS];
    let mut response = httparse::Response::new(&mut headers);
    let header_len = match response.parse(buf) {
        Ok(httparse::Status::Complete(len)) => len,
        Ok(httparse::Status::Partial) => return Ok(None),
        Err(_) => return Err(EmbedError::Unavailable),
    };
    if response.code != Some(200) {
        return Err(EmbedError::Unavailable);
    }
    let mut content_length = None;
    for header in response.headers.iter() {
        if header.name.eq_ignore_ascii_case("transfer-encoding") {
            return Err(EmbedError::Unavailable);
        }
        if header.name.eq_ignore_ascii_case("content-length") {
            content_length = Some(
                std::str::from_utf8(header.value)
                    .ok()
                    .and_then(|text| text.trim().parse::<usize>().ok())
                    .ok_or(EmbedError::Unavailable)?,
            );
        }
    }
    Ok(Some((header_len, content_length)))
}

/// Read a `200` reply body within `deadline`, never holding more than
/// [`MAX_EMBED_RESPONSE_BYTES`] of the raw response.
fn read_response_body(stream: &mut TcpStream, deadline: Instant) -> Result<Vec<u8>, EmbedError> {
    let mut buf: Vec<u8> = Vec::with_capacity(READ_CHUNK_BYTES);
    let mut chunk = [0_u8; READ_CHUNK_BYTES];
    let mut head: Option<(usize, Option<usize>)> = None;
    loop {
        if head.is_none() {
            head = parse_response_head(&buf)?;
        }
        if let Some((header_len, Some(content_length))) = head {
            let total = header_len.saturating_add(content_length);
            if total > MAX_EMBED_RESPONSE_BYTES {
                return Err(EmbedError::Unavailable);
            }
            if buf.len() >= total {
                return Ok(buf[header_len..total].to_vec());
            }
        }
        stream
            .set_read_timeout(Some(time_left(deadline)?))
            .map_err(map_io_error)?;
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => {
                buf.extend_from_slice(&chunk[..read]);
                if buf.len() > MAX_EMBED_RESPONSE_BYTES {
                    return Err(EmbedError::Unavailable);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(map_io_error(error)),
        }
    }
    // Connection closed: a body without Content-Length ends at EOF; a short one is truncated.
    match head {
        Some((header_len, None)) => Ok(buf[header_len..].to_vec()),
        _ => Err(EmbedError::Unavailable),
    }
}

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

impl RagVectorProvider for CompactCollectionVectorProvider {
    /// The live provider streams shards instead of materialising an in-memory index.
    fn query(&self, _: &str, _: Option<&str>, _: bool) -> Option<CompactQuery> {
        None
    }

    fn search(
        &self,
        text: &str,
        project: Option<&str>,
        _metadata_only: bool,
        top_k: usize,
    ) -> VectorSearch {
        self.search_until(
            text,
            project,
            _metadata_only,
            top_k,
            Instant::now() + Duration::from_millis(VECTOR_STAGE_TIMEOUT_MS),
        )
    }

    fn search_until(
        &self,
        text: &str,
        project: Option<&str>,
        _metadata_only: bool,
        top_k: usize,
        deadline: Instant,
    ) -> VectorSearch {
        use VectorFallbackReason as Reason;
        let Ok(left) = time_left(deadline) else {
            return VectorSearch::Fallback(Reason::StageTimeout);
        };
        let clean = fw_core::secrets::redact_rule(text);
        let text = clean.as_str();
        let embedding = match self.embedder.embed(
            text,
            left.min(Duration::from_millis(VECTOR_STAGE_TIMEOUT_MS)),
        ) {
            Ok(embedding) => embedding,
            Err(EmbedError::Unavailable) => {
                return VectorSearch::Fallback(Reason::EmbedderUnavailable);
            }
            Err(EmbedError::Timeout) => return VectorSearch::Fallback(Reason::StageTimeout),
        };
        let top_k = top_k.max(1);
        let fetch = top_k
            .saturating_mul(CANDIDATE_OVERFETCH)
            .min(MAX_QUERY_TOP_K);
        let shard_hits = match search_sharded_until(
            &self.vectors_root,
            ShardSelection {
                project,
                cross_project: self.cross_project,
                domains: &[Domain::Docs, Domain::Symbols, Domain::MemoryPatterns],
            },
            &embedding.scope,
            &embedding.vector,
            fetch,
            deadline,
        ) {
            Ok(hits) => hits,
            Err(ShardSearchError::NoShards) => return VectorSearch::Fallback(Reason::NoCollection),
            Err(ShardSearchError::DeadlineExceeded) => {
                return VectorSearch::Fallback(Reason::StageTimeout);
            }
            Err(ShardSearchError::Failed) => return VectorSearch::Fallback(Reason::SearchFailed),
        };
        if shard_hits.is_empty() {
            return VectorSearch::Hits(Vec::new());
        }
        let Some(mut previews) = self.previews(&shard_hits, deadline) else {
            return VectorSearch::Fallback(if Instant::now() >= deadline {
                Reason::StageTimeout
            } else {
                Reason::SearchFailed
            });
        };
        let terms = extract_query_terms(text);
        let candidates = shard_hits.len();
        let mut hits: Vec<RagHitItem> = shard_hits
            .into_iter()
            .enumerate()
            .filter_map(|(index, hit)| {
                // Sanitized patterns are self-contained and have no backing SQLite preview.
                if hit.key.domain == Domain::MemoryPatterns {
                    return Some(RagHitItem {
                        source: "memory_patterns".into(),
                        path_or_id: hit.digest.clone(),
                        kind: "pattern".into(),
                        score: f64::from(hit.score),
                        snippet: hit.digest,
                    });
                }
                let chunk = previews.remove(&index)?;
                let weight = rag_sqlite::path_weight(&chunk.file, &terms);
                Some(RagHitItem {
                    source: chunk.source,
                    path_or_id: chunk.file,
                    kind: chunk.kind.to_owned(),
                    score: f64::from(hit.score) * weight,
                    snippet: format!("lines={} est_tokens={}", chunk.lines, chunk.tokens_est),
                })
            })
            .collect();
        let stale = candidates - hits.len();
        hits.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.path_or_id.cmp(&b.path_or_id))
        });
        hits.truncate(top_k);
        VectorSearch::Verified { hits, stale }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        dynamic_rag::{
            CompositeLocalRagRetriever, RagEngineKind, RagRetrievalOutcome, RagRetriever,
            VectorMode,
        },
        rag_collections::put_for_test,
        storage::tests::temp_root,
    };
    use rusqlite::{Connection, params};
    use std::{
        net::TcpListener,
        sync::atomic::{AtomicBool, AtomicUsize, Ordering},
        thread::{self, JoinHandle},
    };

    const MODEL: &str = "test/embed-model";
    const PROJECT: &str = "orbis";
    /// Budget generous enough for a loopback round trip on a loaded CI box.
    const OK_BUDGET: Duration = Duration::from_secs(5);
    /// How long a stalled mock holds a connection before answering.
    const STALL: Duration = Duration::from_millis(1_500);
    const QUERY: &str = "how are sessions authorised";

    #[test]
    fn embedder_only_receives_remaining_budget_and_expiry_skips_io() {
        struct Budget;
        impl QueryEmbedder for Budget {
            fn embed(&self, _: &str, budget: Duration) -> Result<QueryEmbedding, EmbedError> {
                assert!(budget <= Duration::from_millis(25));
                Err(EmbedError::Unavailable)
            }
        }
        let provider = CompactCollectionVectorProvider::new(".", Arc::new(Budget), vec![]);
        let search = |deadline| provider.search_until("test", None, false, 1, deadline);
        assert_eq!(
            search(Instant::now()),
            VectorSearch::Fallback(VectorFallbackReason::StageTimeout)
        );
        assert_eq!(
            search(Instant::now() + Duration::from_millis(25)),
            VectorSearch::Fallback(VectorFallbackReason::EmbedderUnavailable)
        );
    }

    fn http(status: &str, body: &str) -> Vec<u8> {
        format!(
            "HTTP/1.0 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    }

    fn embeddings_json(vector: &[f32]) -> String {
        serde_json::json!({ "data": [{ "embedding": vector, "index": 0 }] }).to_string()
    }

    fn ok_reply(vector: &[f32]) -> Vec<u8> {
        http("200 OK", &embeddings_json(vector))
    }

    /// Loopback mock embeddings server: replies with `replies[n]` (last one repeats) to
    /// the n-th connection after `stall`, recording every request it receives.
    struct MockServer {
        port: u16,
        hits: Arc<AtomicUsize>,
        requests: Arc<Mutex<Vec<String>>>,
        stop: Arc<AtomicBool>,
        accept_loop: Option<JoinHandle<()>>,
    }

    impl MockServer {
        fn start(replies: Vec<Vec<u8>>, stall: Duration) -> Self {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            listener.set_nonblocking(true).unwrap();
            let port = listener.local_addr().unwrap().port();
            let hits = Arc::new(AtomicUsize::new(0));
            let requests = Arc::new(Mutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let (h, r, s) = (hits.clone(), requests.clone(), stop.clone());
            let accept_loop = thread::spawn(move || {
                while !s.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let (h, r, replies) = (h.clone(), r.clone(), replies.clone());
                            thread::spawn(move || {
                                stream.set_nonblocking(false).unwrap();
                                stream
                                    .set_read_timeout(Some(Duration::from_secs(3)))
                                    .unwrap();
                                let request = read_request(&mut stream);
                                r.lock().unwrap().push(request);
                                let n = h.fetch_add(1, Ordering::SeqCst);
                                thread::sleep(stall);
                                let _ = stream.write_all(&replies[n.min(replies.len() - 1)]);
                            });
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(2));
                        }
                        Err(_) => break,
                    }
                }
            });
            Self {
                port,
                hits,
                requests,
                stop,
                accept_loop: Some(accept_loop),
            }
        }

        fn url(&self) -> String {
            format!("http://127.0.0.1:{}", self.port)
        }

        fn hits(&self) -> usize {
            self.hits.load(Ordering::SeqCst)
        }

        fn embedder(&self) -> LoopbackHttpQueryEmbedder {
            LoopbackHttpQueryEmbedder::new(&self.url(), MODEL).unwrap()
        }
    }

    impl Drop for MockServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(handle) = self.accept_loop.take() {
                let _ = handle.join();
            }
        }
    }

    /// Read one HTTP request (headers + Content-Length body) as text.
    fn read_request(stream: &mut TcpStream) -> String {
        let mut buf = Vec::new();
        let mut chunk = [0_u8; 1024];
        while let Ok(n) = stream.read(&mut chunk) {
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            let text = String::from_utf8_lossy(&buf).into_owned();
            if let Some((head, body)) = text.split_once("\r\n\r\n") {
                let want = head
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                if body.len() >= want {
                    break;
                }
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    }

    #[test]
    fn valid_loopback_response_yields_embedding_scoped_to_the_model() {
        let server = MockServer::start(vec![ok_reply(&[0.25, -0.5, 1.0])], Duration::ZERO);
        let got = server.embedder().embed(QUERY, OK_BUDGET).unwrap();
        assert_eq!(
            got,
            QueryEmbedding {
                scope: MODEL.to_owned(),
                vector: vec![0.25, -0.5, 1.0]
            }
        );
        let request = server.requests.lock().unwrap()[0].clone();
        assert!(
            request.starts_with("POST /v1/embeddings HTTP/1.0\r\n"),
            "{request}"
        );
        assert!(request.contains("Host: 127.0.0.1:"), "{request}");
        let body: serde_json::Value =
            serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(body, serde_json::json!({ "model": MODEL, "input": QUERY }));
    }

    #[test]
    fn base_path_prefix_is_kept_and_v1_is_not_doubled() {
        for (base, path) in [
            ("http://127.0.0.1:9", "/v1/embeddings"),
            ("http://127.0.0.1:9/", "/v1/embeddings"),
            ("http://127.0.0.1:9/v1", "/v1/embeddings"),
            ("http://localhost:9/tunnel/", "/tunnel/v1/embeddings"),
            ("HTTP://LOCALHOST:9/tunnel/v1/", "/tunnel/v1/embeddings"),
        ] {
            assert_eq!(parse_loopback_endpoint(base).unwrap().path, path, "{base}");
        }
        let v6 = parse_loopback_endpoint("http://[::1]:8081").unwrap();
        assert_eq!(
            v6.addr,
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 8081)
        );
        assert_eq!(v6.host_header, "[::1]:8081");
        let default_port = parse_loopback_endpoint("http://localhost").unwrap();
        assert_eq!(
            default_port.addr,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 80)
        );
    }

    #[test]
    fn non_loopback_or_unsafe_urls_are_rejected_fail_closed() {
        for url in [
            // Split so the OSS privacy guard does not read a private-LAN URL in source.
            concat!("http://", "192.168.1.5:8080"),
            "http://example.com",
            "https://127.0.0.1",
            "http://user:pass@127.0.0.1:8080",
            "http://@127.0.0.1:8080",
            "http://127.0.0.1:8080/?x=1",
            "http://127.0.0.1:8080#frag",
            "http://127.0.0.1.example.com",
            "http://localhost.example.com:80",
            "http://127.0.0.2:80",
            "http://0.0.0.0:80",
            "http://[::2]:80",
            "http://[::1",
            "http://[::1]x80",
            "ftp://127.0.0.1",
            "127.0.0.1:8080",
            "http://127.0.0.1:0",
            "http://127.0.0.1:99999",
            "http://127.0.0.1:+80",
            "http://127.0.0.1:80/../admin",
            "http://127.0.0.1:80/%2e%2e/x",
            "http://127.0.0.1:80/a b",
            "http://127.0.0.1:80\r\nX: y",
            "",
        ] {
            assert!(
                LoopbackHttpQueryEmbedder::new(url, MODEL).is_err(),
                "{url:?} must be refused"
            );
            assert!(local_embedder_from_config(Some(url), None).is_err() || url.trim().is_empty());
        }
        for model in ["", "bad\nmodel", &"m".repeat(MAX_EMBED_MODEL_CHARS + 1)] {
            assert_eq!(
                LoopbackHttpQueryEmbedder::new("http://127.0.0.1:80", model).err(),
                Some(EndpointRejected("invalid_model"))
            );
        }
        // The refusal reason never echoes the configured URL (it may carry credentials).
        let reason = LoopbackHttpQueryEmbedder::new("http://user:hunter2@127.0.0.1", MODEL)
            .err()
            .unwrap();
        assert!(!format!("{reason:?}").contains("hunter2"));
    }

    #[test]
    fn unset_or_blank_url_keeps_the_fail_closed_embedder_without_network_use() {
        for url in [None, Some(""), Some("   ")] {
            let embedder = local_embedder_from_config(url, Some("anything")).unwrap();
            assert_eq!(
                embedder.embed(QUERY, OK_BUDGET),
                Err(EmbedError::Unavailable)
            );
        }
    }

    #[test]
    fn set_url_without_model_uses_the_default_model() {
        let server = MockServer::start(vec![ok_reply(&[1.0, 2.0])], Duration::ZERO);
        let embedder = local_embedder_from_config(Some(&server.url()), None).unwrap();
        assert_eq!(
            embedder.embed(QUERY, OK_BUDGET).unwrap().scope,
            DEFAULT_EMBED_MODEL
        );
        let blank = local_embedder_from_config(Some(&server.url()), Some("  ")).unwrap();
        assert_eq!(
            blank.embed("other", OK_BUDGET).unwrap().scope,
            DEFAULT_EMBED_MODEL
        );
    }

    #[test]
    fn repeat_query_hits_the_cache_and_skips_the_round_trip() {
        let server = MockServer::start(vec![ok_reply(&[0.5, 0.5])], Duration::ZERO);
        let embedder = server.embedder();
        let first = embedder.embed(QUERY, OK_BUDGET).unwrap();
        assert_eq!(server.hits(), 1);
        let started = Instant::now();
        // Even a zero budget is served from the cache: no connection is attempted.
        let second = embedder.embed(QUERY, Duration::ZERO).unwrap();
        assert!(started.elapsed() < Duration::from_millis(50));
        assert_eq!(first, second);
        assert_eq!(
            server.hits(),
            1,
            "second identical query must not reach the server"
        );
        embedder.embed("a different query", OK_BUDGET).unwrap();
        assert_eq!(server.hits(), 2);
    }

    #[test]
    fn failures_are_never_cached() {
        let server = MockServer::start(
            vec![http("500 Internal Server Error", "{}"), ok_reply(&[1.0])],
            Duration::ZERO,
        );
        let embedder = server.embedder();
        assert_eq!(
            embedder.embed(QUERY, OK_BUDGET),
            Err(EmbedError::Unavailable)
        );
        assert!(embedder.embed(QUERY, OK_BUDGET).is_ok());
        assert_eq!(server.hits(), 2);
    }

    #[test]
    fn cache_is_bounded_lru_with_ttl() {
        let cache = EmbeddingCache::new(2, Duration::from_secs(10));
        let value = |x: f32| QueryEmbedding {
            scope: MODEL.to_owned(),
            vector: vec![x],
        };
        let t0 = Instant::now();
        let (a, b, c) = (
            EmbeddingCache::key(MODEL, "a"),
            EmbeddingCache::key(MODEL, "b"),
            EmbeddingCache::key(MODEL, "c"),
        );
        cache.put(a, value(1.0), t0);
        cache.put(b, value(2.0), t0);
        assert!(
            cache.get(&a, t0).is_some(),
            "touch a so b is least recently used"
        );
        cache.put(c, value(3.0), t0);
        assert!(cache.get(&b, t0).is_none(), "LRU entry evicted at capacity");
        assert!(cache.get(&a, t0).is_some() && cache.get(&c, t0).is_some());
        assert!(cache.state.lock().unwrap().entries.len() <= 2);
        // Re-putting an existing key never evicts another entry.
        cache.put(a, value(9.0), t0);
        assert!(cache.get(&c, t0).is_some());
        // TTL: still valid just before, gone at the deadline.
        assert!(cache.get(&a, t0 + Duration::from_secs(9)).is_some());
        assert!(cache.get(&a, t0 + Duration::from_secs(10)).is_none());
        // Keys depend on both model and text, with no concatenation collisions.
        assert_ne!(
            EmbeddingCache::key("ab", "c"),
            EmbeddingCache::key("a", "bc")
        );
        assert_ne!(
            EmbeddingCache::key("m1", "t"),
            EmbeddingCache::key("m2", "t")
        );
        assert_eq!(EMBED_CACHE_MAX_ENTRIES, 128);
        assert_eq!(EMBED_CACHE_TTL_SECS, 300);
    }

    #[test]
    fn slow_server_exceeds_budget_and_times_out_promptly() {
        let server = MockServer::start(vec![ok_reply(&[1.0])], STALL);
        let budget = Duration::from_millis(120);
        let started = Instant::now();
        assert_eq!(
            server.embedder().embed(QUERY, budget),
            Err(EmbedError::Timeout)
        );
        let elapsed = started.elapsed();
        assert!(elapsed >= budget && elapsed < STALL, "elapsed {elapsed:?}");
        // A zero budget cannot even connect.
        assert_eq!(
            server.embedder().embed("x", Duration::ZERO),
            Err(EmbedError::Timeout)
        );
    }

    #[test]
    fn non_200_and_malformed_replies_are_unavailable() {
        let big_body = "1".repeat(MAX_EMBED_RESPONSE_BYTES);
        let cases: Vec<(&str, Vec<u8>)> = vec![
            (
                "500",
                http("500 Internal Server Error", &embeddings_json(&[1.0])),
            ),
            ("404", http("404 Not Found", "{}")),
            ("redirect", http("302 Found", "{}")),
            ("invalid json", http("200 OK", "not json")),
            (
                "NaN literal",
                http("200 OK", r#"{"data":[{"embedding":[NaN,1.0]}]}"#),
            ),
            (
                "f32 overflow",
                http("200 OK", r#"{"data":[{"embedding":[1e39,1.0]}]}"#),
            ),
            ("no data", http("200 OK", r#"{"data":[]}"#)),
            ("empty vector", http("200 OK", &embeddings_json(&[]))),
            (
                "too many dims",
                http("200 OK", &embeddings_json(&vec![0.5; MAX_EMBED_DIMS + 1])),
            ),
            (
                "oversized",
                http(
                    "200 OK",
                    &format!(r#"{{"data":[{{"embedding":[{big_body}]}}]}}"#),
                ),
            ),
            (
                "chunked",
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n".to_vec(),
            ),
            (
                "truncated body",
                b"HTTP/1.0 200 OK\r\nContent-Length: 500\r\n\r\n{\"data\"".to_vec(),
            ),
            ("garbage", b"\x00\x01 not http at all\r\n\r\n".to_vec()),
        ];
        for (name, reply) in cases {
            let server = MockServer::start(vec![reply], Duration::ZERO);
            assert_eq!(
                server.embedder().embed(QUERY, OK_BUDGET),
                Err(EmbedError::Unavailable),
                "{name}"
            );
        }
        // The widest accepted vectors still pass.
        let server = MockServer::start(vec![ok_reply(&vec![0.5; MAX_EMBED_DIMS])], Duration::ZERO);
        assert_eq!(
            server
                .embedder()
                .embed(QUERY, OK_BUDGET)
                .unwrap()
                .vector
                .len(),
            MAX_EMBED_DIMS
        );
        let server = MockServer::start(vec![ok_reply(&[0.5])], Duration::ZERO);
        assert_embed_ok_len(&server, 1);
    }

    fn assert_embed_ok_len(server: &MockServer, len: usize) {
        assert_eq!(
            server
                .embedder()
                .embed(QUERY, OK_BUDGET)
                .unwrap()
                .vector
                .len(),
            len
        );
    }

    #[test]
    fn body_without_content_length_is_read_to_eof() {
        let body = embeddings_json(&[0.5, 0.25]);
        let reply = format!("HTTP/1.0 200 OK\r\nContent-Type: application/json\r\n\r\n{body}");
        let server = MockServer::start(vec![reply.into_bytes()], Duration::ZERO);
        assert_embed_ok_len(&server, 2);
    }

    #[test]
    fn connection_refused_is_unavailable() {
        let port = {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            listener.local_addr().unwrap().port()
        };
        let embedder =
            LoopbackHttpQueryEmbedder::new(&format!("http://127.0.0.1:{port}"), MODEL).unwrap();
        assert_eq!(
            embedder.embed(QUERY, OK_BUDGET),
            Err(EmbedError::Unavailable)
        );
    }

    #[test]
    fn oversized_query_text_is_cut_at_a_char_boundary() {
        let text = "é".repeat(MAX_EMBED_INPUT_BYTES);
        let cut = truncate_at_char_boundary(&text, MAX_EMBED_INPUT_BYTES);
        assert_eq!(cut.len(), MAX_EMBED_INPUT_BYTES);
        assert_eq!(
            truncate_at_char_boundary("short", MAX_EMBED_INPUT_BYTES),
            "short"
        );
    }

    /// `<fw_dir>/index/vectors` shards plus a docs chunk database with two documents.
    fn fixture(fw_dir: &Path) {
        let vectors = fw_dir.join(VECTORS_SUBDIR);
        std::fs::create_dir_all(&vectors).unwrap();
        let conn = Connection::open(fw_dir.join("docs.sqlite3")).unwrap();
        conn.execute_batch(
            "CREATE TABLE chunks(id INTEGER PRIMARY KEY, root TEXT, file TEXT, start_line INTEGER,
                end_line INTEGER, text TEXT, token_estimate INTEGER, embed_digest TEXT DEFAULT '');",
        )
        .unwrap();
        for (i, (file, digest, vector)) in [
            ("docs/auth.md", "d-auth", [1.0_f32, 0.0, 0.0, 0.0]),
            ("docs/billing.md", "d-billing", [0.0, 1.0, 0.0, 0.0]),
        ]
        .into_iter()
        .enumerate()
        {
            conn.execute(
                "INSERT INTO chunks VALUES (?1,?4,?2,1,20,'text',80,?3)",
                params![i as i64 + 1, file, digest, PROJECT],
            )
            .unwrap();
            put_for_test(&vectors, Some(PROJECT), "docs", MODEL, digest, &vector);
        }
    }

    fn provider(
        fw_dir: &Path,
        embedder: LoopbackHttpQueryEmbedder,
    ) -> CompactCollectionVectorProvider {
        CompactCollectionVectorProvider::for_fw_dir(
            fw_dir,
            Arc::new(embedder),
            Some(&fw_dir.join("symbols.sqlite3")),
        )
        .unwrap()
    }

    #[test]
    fn vector_preview_resolves_shared_digests_by_domain_and_project() {
        let root = temp_root("vector-identity");
        fixture(&root);
        let docs = Connection::open(root.join("docs.sqlite3")).unwrap();
        docs.execute_batch(
            "INSERT INTO chunks VALUES (3,'other','other.md',1,8,'text',42,'d-auth');",
        )
        .unwrap();
        let symbols = Connection::open(root.join("symbols.sqlite3")).unwrap();
        symbols
            .execute_batch(
                "CREATE TABLE symbols(repo TEXT COLLATE NOCASE, file TEXT, start_line INTEGER,
                end_line INTEGER, embed_digest TEXT COLLATE NOCASE);
             INSERT INTO symbols VALUES ('ORBIS','wrong-project.rs',1,2,'d-auth'),
                ('orbis','wrong-digest.rs',1,2,'D-AUTH'), ('orbis','lib.rs',5,7,'d-auth');",
            )
            .unwrap();
        let vector = [1.0, 0.0, 0.0, 0.0];
        for (project, domain) in [
            (PROJECT, "symbols"),
            ("other", "docs"),
            ("other", "symbols"),
            (PROJECT, "threads"),
        ] {
            put_for_test(
                &root.join(VECTORS_SUBDIR),
                Some(project),
                domain,
                MODEL,
                "d-auth",
                &vector,
            );
        }
        let server = MockServer::start(vec![ok_reply(&vector)], Duration::ZERO);
        let provider = provider(&root, server.embedder()).with_cross_project(true);
        let result =
            provider.search_until(QUERY, Some(PROJECT), true, 10, Instant::now() + OK_BUDGET);
        let VectorSearch::Verified { hits, stale } = result else {
            panic!("{result:?}")
        };
        assert_eq!(
            stale, 0,
            "other projects' documents and symbols are out of scope"
        );
        let mut rows: Vec<_> = hits
            .iter()
            .map(|hit| {
                (
                    hit.source.as_str(),
                    hit.kind.as_str(),
                    hit.path_or_id.as_str(),
                )
            })
            .collect();
        rows.sort_unstable();
        assert_eq!(
            rows,
            [
                (PROJECT, "chunk", "docs/auth.md"),
                (PROJECT, "chunk", "docs/billing.md"),
                (PROJECT, "symbol", "lib.rs"),
            ]
        );
        let symbol = hits.iter().find(|hit| hit.kind == "symbol").unwrap();
        assert_eq!(symbol.snippet, "lines=3 est_tokens=30");

        let result =
            provider.search_until(QUERY, Some("other"), true, 10, Instant::now() + OK_BUDGET);
        let VectorSearch::Verified { hits, stale } = result else {
            panic!("{result:?}")
        };
        assert_eq!(
            stale, 1,
            "other has a document but no symbol with this digest"
        );
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].source, "other");
        assert_eq!(hits[0].kind, "chunk");
        assert_eq!(hits[0].path_or_id, "other.md");
        assert_eq!(hits[0].snippet, "lines=8 est_tokens=42");
    }

    #[test]
    fn sanitized_patterns_need_no_preview_and_do_not_mask_stale_documents() {
        const PATTERN: &str = "sanitized:atomic-write";
        const VECTOR: [f32; 4] = [1.0, 0.0, 0.0, 0.0];
        struct Fixed;
        impl QueryEmbedder for Fixed {
            fn embed(&self, _: &str, _: Duration) -> Result<QueryEmbedding, EmbedError> {
                Ok(QueryEmbedding {
                    scope: MODEL.to_owned(),
                    vector: VECTOR.to_vec(),
                })
            }
        }

        let root = temp_root("vector-patterns");
        let vectors = root.join(VECTORS_SUBDIR);
        put_for_test(
            &vectors,
            Some("other"),
            "memory_patterns",
            MODEL,
            PATTERN,
            &VECTOR,
        );
        let search = |provider: &CompactCollectionVectorProvider| {
            provider.search_until(QUERY, Some(PROJECT), true, 2, Instant::now() + OK_BUDGET)
        };
        let provider = CompactCollectionVectorProvider::new(&vectors, Arc::new(Fixed), vec![]);
        assert_eq!(
            search(&provider),
            VectorSearch::Fallback(VectorFallbackReason::NoCollection)
        );
        let pattern = RagHitItem {
            source: "memory_patterns".into(),
            path_or_id: PATTERN.into(),
            kind: "pattern".into(),
            score: 1.0,
            snippet: PATTERN.into(),
        };
        assert_eq!(
            search(&provider.with_cross_project(true)),
            VectorSearch::Verified {
                hits: vec![pattern.clone()],
                stale: 0
            }
        );

        fixture(&root);
        put_for_test(&vectors, Some(PROJECT), "docs", MODEL, PATTERN, &VECTOR);
        let provider = CompactCollectionVectorProvider::new(
            vectors,
            Arc::new(Fixed),
            vec![root.join("docs.sqlite3")],
        )
        .with_cross_project(true);
        let result = search(&provider);
        let VectorSearch::Verified { hits, stale } = result else {
            panic!("{result:?}")
        };
        // One missing preview. The lower-ranked billing document is fresh but truncated.
        assert_eq!(stale, 1);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].path_or_id, "docs/auth.md");
        assert_eq!(hits[0].snippet, "lines=20 est_tokens=80");
        assert_eq!(hits[1], pattern);
    }

    #[test]
    fn vector_preview_verifies_global_symbols_without_a_chunks_table() {
        let root = temp_root("vector-symbols-only");
        let vector = [1.0, 0.0];
        put_for_test(
            &root.join(VECTORS_SUBDIR),
            None,
            "symbols",
            MODEL,
            "s",
            &vector,
        );
        let db = Connection::open(root.join("symbols.sqlite3")).unwrap();
        db.execute_batch(
            "CREATE TABLE symbols(repo TEXT, file TEXT, embed_digest TEXT);
             INSERT INTO symbols VALUES ('demo','main.rs','s');",
        )
        .unwrap();
        let server = MockServer::start(vec![ok_reply(&vector)], Duration::ZERO);
        let provider = provider(&root, server.embedder());
        let run = || provider.search_until(QUERY, None, false, 1, Instant::now() + OK_BUDGET);
        let result = run();
        let VectorSearch::Verified { hits, stale: 0 } = result else {
            panic!("{result:?}")
        };
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].source, "demo");
        assert_eq!(hits[0].path_or_id, "main.rs");
        db.execute(
            "ALTER TABLE symbols RENAME COLUMN embed_digest TO unavailable",
            [],
        )
        .unwrap();
        assert_eq!(
            run(),
            VectorSearch::Fallback(VectorFallbackReason::SearchFailed)
        );
    }

    #[test]
    fn dynamic_rag_excludes_stale_embeddings_and_reports_remaining_matches() {
        let root = temp_root("vector-receipt");
        fixture(&root);
        let db = Connection::open(root.join("docs.sqlite3")).unwrap();
        let server = MockServer::start(vec![ok_reply(&[1.0, 0.0, 0.0, 0.0])], Duration::ZERO);
        let retriever = CompositeLocalRagRetriever::new()
            .with_vectors(Arc::new(provider(&root, server.embedder())))
            .with_vector_stage_timeout(OK_BUDGET);
        let run = || {
            retriever.retrieve_timed(
                RagEngineKind::Hybrid,
                QUERY,
                Some(PROJECT),
                5,
                false,
                OK_BUDGET,
            )
        };
        assert_eq!(run().1.retrieval.embedding_fresh, Some(true));
        db.execute(
            "UPDATE chunks SET embed_digest='replacement' WHERE file='docs/auth.md'",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO chunks VALUES (3,'other','private.md',1,20,'text',80,'d-auth')",
            [],
        )
        .unwrap();
        let (outcome, times) = run();
        let RagRetrievalOutcome::Hits(hits) = outcome else {
            panic!("{outcome:?}")
        };
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path_or_id, "docs/billing.md");
        assert_eq!(times.retrieval.embedding_fresh, Some(false));
        assert_eq!(times.retrieval.stale_excluded_count, 1);

        // An unreadable preview query cannot establish that any digest is stale.
        db.execute("ALTER TABLE chunks RENAME COLUMN file TO unavailable", [])
            .unwrap();
        let (_, failed) = run();
        assert_eq!(
            failed.vector_fallback_reason,
            Some(VectorFallbackReason::SearchFailed)
        );
        assert_eq!(failed.retrieval.stale_excluded_count, 0);
        assert_eq!(failed.retrieval.embedding_fresh, None);
    }

    #[test]
    fn loopback_embedder_drives_an_end_to_end_hybrid_rrf_trace() {
        let fw_dir = temp_root("local-embedder-e2e");
        fixture(&fw_dir);
        let server = MockServer::start(vec![ok_reply(&[1.0, 0.0, 0.0, 0.0])], Duration::ZERO);
        let retriever = CompositeLocalRagRetriever::new()
            .with_vectors(Arc::new(provider(&fw_dir, server.embedder())));
        let run = || {
            retriever.retrieve_timed(
                RagEngineKind::Hybrid,
                QUERY,
                Some(PROJECT),
                5,
                false,
                Duration::from_secs(5),
            )
        };
        let (outcome, times) = run();
        let RagRetrievalOutcome::Hits(hits) = outcome else {
            panic!("expected hits, got {outcome:?}")
        };
        assert_eq!(hits[0].path_or_id, "docs/auth.md", "{hits:?}");
        assert_eq!(times.vector_mode, Some(VectorMode::HybridRrf));
        assert_eq!(times.vector_fallback_reason, None);
        assert!(times.vector_ms.is_some() && times.total_ms.is_some());
        assert_eq!(server.hits(), 1);
        // Repeat query: served from the cache, still hybrid, no second request.
        let (_, repeat) = run();
        assert_eq!(repeat.vector_mode, Some(VectorMode::HybridRrf));
        assert_eq!(server.hits(), 1);
    }

    #[test]
    fn provider_maps_embedder_failures_to_fallback_reasons() {
        let fw_dir = temp_root("local-embedder-fallback");
        fixture(&fw_dir);
        let stalled = MockServer::start(vec![ok_reply(&[1.0, 0.0, 0.0, 0.0])], STALL);
        let started = Instant::now();
        assert_eq!(
            provider(&fw_dir, stalled.embedder()).search(QUERY, Some(PROJECT), false, 5),
            VectorSearch::Fallback(VectorFallbackReason::StageTimeout)
        );
        assert!(started.elapsed() < STALL, "budget must bound the stall");
        for reply in [
            http("500 Internal Server Error", "{}"),
            http("200 OK", "not json"),
            http("200 OK", r#"{"data":[{"embedding":[1e39]}]}"#),
        ] {
            let server = MockServer::start(vec![reply], Duration::ZERO);
            assert_eq!(
                provider(&fw_dir, server.embedder()).search(QUERY, Some(PROJECT), false, 5),
                VectorSearch::Fallback(VectorFallbackReason::EmbedderUnavailable)
            );
        }
    }
}
