//! Third vote for a group that cannot reach one member.
//!
//! The witness is one object per group, changed only by compare-and-swap. It
//! holds the whole lease, so a takeover also learns every launch the old owner
//! reserved while cut off. Healthy groups never contact it.
//!
//! R2 and GitHub are alternatives, not failovers for each other. Two stores
//! could each elect a different owner, so a lease names the one store it uses.
use super::{Fence, Lease, MAX_BYTES, MS_PER_SEC, State, TTL_SECS, WITNESS_MAX_GAP_MS, WitnessSeen};
use crate::{
    browser_url_policy::resolve_public_addrs_with_deadline, preview_routes::fetch::DeadlineTcpStream,
};
use aws_lc_rs::hmac;
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fmt::Write as _,
    io::{Read, Write},
    net::TcpStream,
    sync::Arc,
    time::{Duration, Instant},
};
use url::{Position, Url};
use zeroize::Zeroizing;

/// Covers DNS and every round trip of one read or swap.
const CALL_TIMEOUT: Duration = Duration::from_secs(4);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_HEAD_BYTES: usize = 32 * 1024;
const MAX_HEADERS: usize = 64;
/// `1xx` replies accepted before the real one.
const MAX_INTERIM_REPLIES: usize = 8;
/// JSON escaping and API wrapping need room beyond the lease itself.
const MAX_REPLY_BYTES: usize = 2 * MAX_BYTES + MAX_HEAD_BYTES;
/// R2 rejects signatures whose time is further off than 15 minutes.
const MAX_SIGNING_SKEW: TimeDelta = TimeDelta::minutes(5);
const GITHUB_API: &str = "https://api.github.com";
const LEASE_PATH: &str = "lease.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WitnessError {
    Unreachable,
    Refused(u16),
    InvalidReply,
}
type Result<T> = std::result::Result<T, WitnessError>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Record {
    /// Changes on every write.
    pub(super) tag: String,
    pub(super) body: Vec<u8>,
}

pub(super) trait WitnessClient: Send + Sync {
    /// Same on every member that uses the same store. Contains no secret.
    fn id(&self) -> &str;
    fn read(&self, cluster: &str) -> Result<Option<Record>>;
    /// `Ok(false)` when the record is no longer `expected`. `None` means absent.
    /// After an error the write may still have happened.
    fn swap(&self, cluster: &str, expected: Option<&str>, body: &[u8]) -> Result<bool>;
}

/// Same name on every member. Does not reveal the node IDs.
pub(super) fn cluster(members: &BTreeSet<String>) -> String {
    let mut hash = Sha256::new();
    for id in members {
        hash.update(id);
        hash.update([0]);
    }
    hex::encode(&hash.finalize()[..16])
}

/// A record written by another group or another version is not a vote.
pub(super) fn lease(record: &Record, next: &Lease) -> Option<Lease> {
    let lease: Lease = serde_json::from_slice(&record.body).ok()?;
    (lease.valid() && lease.members == next.members && lease.witness == next.witness).then_some(lease)
}

/// Written where no record exists, so that a wait has a tag that a later write or
/// deletion ends for good. It gives nobody authority.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Placeholder {
    /// Random. R2 derives the tag from the content, so equal bodies would share one.
    wait_id: String,
}

fn is_placeholder(record: &Record) -> bool {
    serde_json::from_slice::<Placeholder>(&record.body).is_ok_and(|p| super::valid_id(&p.wait_id))
}

impl Fence {
    /// Asks the witness to let `next` replace whatever it holds. A vote this node
    /// cannot confirm is no vote. The caller has started its own window already.
    pub(super) fn vote(
        &self, state: &State, mut next: Lease, before_write: impl FnOnce(),
    ) -> Option<Lease> {
        let store = self.witness.as_ref().filter(|w| Some(w.id()) == next.witness.as_deref())?;
        let old = state.local.lease.as_ref()?;
        if old.witness != next.witness {
            return None;
        }
        let me = &state.local.node_id;
        let failed = |e| eprintln!("fw-daemon: failover witness unavailable: {e:?}");
        let group = cluster(&next.members);
        let record = store.read(&group).map_err(failed).ok()?;
        let read_ms = self.boot_ms()?;
        let mut newest = old.epoch;
        let mut current = false;
        let mut replaced = &old.owner_node != me;
        if let Some(record) = &record
            && let Some(held) = lease(record, &next)
        {
            current = held.epoch >= old.epoch;
            // Another owner may be live. It writes at least once per window, so
            // a tag that stays the same for a full wait means it stopped.
            if current && &held.owner_node != me && !self.witness_expired(&record.tag, read_ms)? {
                return None;
            }
            newest = newest.max(held.epoch);
            next.absorb(&held);
            replaced |= &held.owner_node != me;
        } else if record.as_ref().is_some_and(|r| !is_placeholder(r)) {
            eprintln!("fw-daemon: failover witness holds an unusable record");
            return None;
        } else if !self.holds(me, old) {
            // Someone may have deleted the record of a live owner. Only a node that
            // is still active knows that nobody else is, and it replaces a missing
            // record or a placeholder at once. All others wait on a placeholder.
            let Some(record) = &record else {
                self.start_wait(store.as_ref(), &group).map_err(failed).ok()?;
                return None;
            };
            if !self.witness_expired(&record.tag, read_ms)? {
                return None;
            }
        }
        // An excluded node lacks the newest reservations unless the record has them.
        if old.excluded.as_ref() == Some(me) && !current {
            return None;
        }
        // The previous owner can pass its last record by two epochs alone: one to
        // let a peer rejoin and one to drain. Skip both so the new lease covers them.
        next.epoch = newest.checked_add(2)?;
        if replaced && let Some(log) = &mut next.backlog {
            log.term = next.epoch;
        }
        let body = serde_json::to_vec(&next).ok().filter(|b| b.len() <= MAX_BYTES)?;
        let expected = record.as_ref().map(|r| r.tag.as_str());
        before_write();
        store.swap(&group, expected, &body).map_err(failed).ok()?.then_some(next)
    }

    /// Creates a placeholder and starts to wait on its tag. If another node wrote
    /// first or the reply is lost, the next poll waits on what is there then.
    fn start_wait(&self, store: &dyn WitnessClient, group: &str) -> Result<()> {
        if let Ok(mut slot) = self.witness_seen.lock() {
            *slot = None;
        }
        let wait_id = crate::storage::nonce().map_err(|_| WitnessError::InvalidReply)?;
        let body = serde_json::to_vec(&Placeholder { wait_id }).map_err(|_| WitnessError::InvalidReply)?;
        if store.swap(group, None, &body)?
            && let Some(record) = store.read(group)?.filter(|r| r.body == body)
            && let Some(now_ms) = self.boot_ms()
        {
            self.witness_expired(&record.tag, now_ms);
        }
        Ok(())
    }

    /// True once regular reads have returned the same `tag` for `TTL_SECS`. Every
    /// write has a new tag, so a write or deletion in between restarts the wait.
    /// So does a gap over `WITNESS_MAX_GAP_MS` or a boot clock that went back.
    pub(super) fn witness_expired(&self, tag: &str, now_ms: u64) -> Option<bool> {
        let mut slot = self.witness_seen.lock().ok()?;
        let unbroken = |s: &WitnessSeen| {
            s.tag == tag && now_ms.checked_sub(s.last_ms).is_some_and(|gap| gap <= WITNESS_MAX_GAP_MS)
        };
        let first_ms = slot.take().filter(unbroken).map_or(now_ms, |s| s.first_ms);
        *slot = Some(WitnessSeen { tag: tag.to_owned(), first_ms, last_ms: now_ms });
        Some(now_ms.checked_sub(first_ms)? >= TTL_SECS * MS_PER_SEC)
    }
}

/// The configured store. R2 wins when both are set.
pub(super) fn from_env() -> Option<Arc<dyn WitnessClient>> {
    from_lookup(&|name| std::env::var(name).ok())
}

fn from_lookup(env: &dyn Fn(&str) -> Option<String>) -> Option<Arc<dyn WitnessClient>> {
    let get = |name: &str| {
        let value = env(&format!("ORBIS_WITNESS_{name}"))?.trim().to_owned();
        (!value.is_empty()).then_some(value)
    };
    let r2 = ["R2_ACCOUNT_ID", "R2_BUCKET", "R2_ACCESS_KEY_ID", "R2_SECRET_ACCESS_KEY"].map(get);
    let github = ["GITHUB_REPO", "GITHUB_TOKEN"].map(get);
    if r2.iter().any(Option::is_some) {
        if let [Some(account), Some(bucket), Some(key), Some(secret)] = r2
            && let Some(client) = R2::new(&account, &bucket, key, secret)
        {
            return Some(Arc::new(client));
        }
    } else if github.iter().any(Option::is_some) {
        if let [Some(repo), Some(token)] = github
            && let Some(client) = GitHub::new(&repo, token)
        {
            return Some(Arc::new(client));
        }
    } else {
        return None;
    }
    eprintln!("fw-daemon: ORBIS_WITNESS_* is incomplete or invalid; failover runs without a witness");
    None
}

fn store_id(kind: &str, parts: &[&str]) -> String {
    let mut hash = Sha256::new_with_prefix(kind);
    for part in parts {
        hash.update([0]);
        hash.update(part);
    }
    hex::encode(&hash.finalize()[..16])
}

fn header_safe(value: &str) -> bool {
    !value.is_empty() && value.len() <= 512 && value.bytes().all(|b| b.is_ascii_graphic())
}

fn slug(value: &str, extra: &[u8]) -> bool {
    (1..=100).contains(&value.len())
        && value.bytes().all(|b| b.is_ascii_alphanumeric() || extra.contains(&b))
        && value.bytes().any(|b| b.is_ascii_alphanumeric())
}

struct Reply {
    status: u16,
    etag: Option<String>,
    date: Option<DateTime<Utc>>,
    body: Vec<u8>,
}

type Headers<'a> = [(&'a str, &'a str)];
type Transport = dyn Fn(&str, &Url, &Headers, &[u8], Instant) -> Result<Reply> + Send + Sync;

fn https(method: &str, url: &Url, headers: &Headers, body: &[u8], deadline: Instant) -> Result<Reply> {
    let down = |_| WitnessError::Unreachable;
    let host = url.host_str().ok_or(WitnessError::Unreachable)?;
    let addrs = resolve_public_addrs_with_deadline(url, deadline).map_err(|_| WitnessError::Unreachable)?;
    let socket = addrs
        .iter()
        .find_map(|addr| {
            let left = deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero())?;
            TcpStream::connect_timeout(addr, left.min(CONNECT_TIMEOUT)).ok()
        })
        .ok_or(WitnessError::Unreachable)?;
    let config = crate::tls::Mode::HybridPreferred.cached_client().map_err(|_| WitnessError::Unreachable)?;
    let name = rustls::pki_types::ServerName::try_from(host.to_owned()).map_err(|_| WitnessError::Unreachable)?;
    let conn = rustls::ClientConnection::new(config, name).map_err(|_| WitnessError::Unreachable)?;
    let mut stream = rustls::StreamOwned::new(conn, DeadlineTcpStream::new(socket, deadline));
    let mut wire = Zeroizing::new(format!(
        "{method} {} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: orbis-witness\r\nConnection: close\r\nContent-Length: {}\r\n",
        &url[Position::BeforePath..Position::AfterQuery],
        body.len()
    ));
    wire.reserve(2 + headers.iter().map(|(k, v)| k.len() + v.len() + 4).sum::<usize>());
    for (name, value) in headers {
        write!(&mut *wire, "{name}: {value}\r\n").map_err(|_| WitnessError::InvalidReply)?;
    }
    wire.push_str("\r\n");
    stream.write_all(wire.as_bytes()).map_err(down)?;
    stream.write_all(body).map_err(down)?;
    stream.flush().map_err(down)?;
    read_reply(&mut stream)
}

/// Reads to a complete message. A cut-off reply is an error, never a short body.
fn read_reply(stream: &mut impl Read) -> Result<Reply> {
    let mut raw = Vec::new();
    let mut chunk = [0u8; 8 * 1024];
    loop {
        if let Some(reply) = parse_reply(&raw)? {
            return Ok(reply);
        }
        match stream.read(&mut chunk) {
            Ok(0) => return Err(WitnessError::InvalidReply),
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return Err(WitnessError::Unreachable),
        }
        if raw.len() > MAX_REPLY_BYTES { return Err(WitnessError::InvalidReply); }
    }
}

/// `None` until the whole reply is there.
fn parse_reply(mut raw: &[u8]) -> Result<Option<Reply>> {
    const BAD: WitnessError = WitnessError::InvalidReply;
    for _ in 0..=MAX_INTERIM_REPLIES {
        let mut fields = [httparse::EMPTY_HEADER; MAX_HEADERS];
        let mut head = httparse::Response::new(&mut fields);
        let httparse::Status::Complete(start) = head.parse(raw).map_err(|_| BAD)? else {
            return if raw.len() > MAX_HEAD_BYTES { Err(BAD) } else { Ok(None) };
        };
        let status = head.code.ok_or(BAD)?;
        if status < 200 {
            raw = &raw[start..];
            continue;
        }
        let find = |name: &str| -> Result<Option<&str>> {
            let mut found = head.headers.iter().filter(|h| h.name.eq_ignore_ascii_case(name));
            let value = found.next().map(|h| std::str::from_utf8(h.value).map_err(|_| BAD)).transpose()?;
            if found.next().is_some() { Err(BAD) } else { Ok(value.map(str::trim)) }
        };
        let rest = &raw[start..];
        let body = match (find("transfer-encoding")?, find("content-length")?) {
            (Some(coding), None) if coding.eq_ignore_ascii_case("chunked") => dechunk(rest)?,
            (None, Some(len)) => {
                let len: usize = len.parse().ok().filter(|n| *n <= MAX_REPLY_BYTES).ok_or(BAD)?;
                rest.get(..len).map(<[u8]>::to_vec)
            }
            (None, None) if matches!(status, 204 | 304) => Some(Vec::new()),
            _ => return Err(BAD),
        };
        let date = find("date")?.and_then(|d| DateTime::parse_from_rfc2822(d).ok()).map(|d| d.to_utc());
        let etag = find("etag")?.filter(|tag| header_safe(tag)).map(str::to_owned);
        return Ok(body.map(|body| Reply { status, etag, date, body }));
    }
    Err(BAD)
}

fn dechunk(mut raw: &[u8]) -> Result<Option<Vec<u8>>> {
    const BAD: WitnessError = WitnessError::InvalidReply;
    let mut out = Vec::new();
    loop {
        let httparse::Status::Complete((at, len)) = httparse::parse_chunk_size(raw).map_err(|_| BAD)? else {
            return Ok(None);
        };
        if len == 0 {
            return Ok(Some(out));
        }
        let len = usize::try_from(len).ok().filter(|n| *n <= MAX_REPLY_BYTES).ok_or(BAD)?;
        let Some(data) = raw.get(at..at + len + 2) else { return Ok(None) };
        out.extend_from_slice(data.strip_suffix(b"\r\n").ok_or(BAD)?);
        raw = &raw[at + len + 2..];
    }
}

/// Cloudflare R2 through its S3 API. `If-Match` and `If-None-Match` do the CAS.
struct R2 {
    id: String,
    base: Url,
    key: String,
    secret: Zeroizing<String>,
    send: Box<Transport>,
}

impl R2 {
    fn new(account: &str, bucket: &str, key: String, secret: String) -> Option<Self> {
        // Members may spell the same store differently and must still agree on its ID.
        let (account, bucket) = (&account.to_ascii_lowercase(), &bucket.to_ascii_lowercase());
        let ok = slug(account, b"") && slug(bucket, b"-") && slug(&key, b"") && header_safe(&secret);
        let base = format!("https://{account}.r2.cloudflarestorage.com/{bucket}/");
        Some(Self {
            id: store_id("r2", &[account, bucket]),
            base: ok.then(|| Url::parse(&base).ok())??,
            key,
            secret: Zeroizing::new(secret),
            send: Box::new(https),
        })
    }

    fn call(&self, method: &str, cluster: &str, when: Option<(&str, &str)>, body: &[u8]) -> Result<Reply> {
        let url = self.base.join(&format!("orbis-lease-{cluster}.json")).map_err(|_| WitnessError::InvalidReply)?;
        let deadline = Instant::now() + CALL_TIMEOUT;
        let digest = hex::encode(Sha256::digest(body));
        let attempt = |now: DateTime<Utc>| {
            let stamp = now.format("%Y%m%dT%H%M%SZ").to_string();
            let mut headers = vec![
                ("host", url.host_str().unwrap_or_default()),
                ("x-amz-content-sha256", digest.as_str()),
                ("x-amz-date", stamp.as_str()),
            ];
            let auth = Zeroizing::new(sign_v4(&self.key, &self.secret, "auto", method, url.path(), &headers));
            // `https` writes Host itself.
            headers.remove(0);
            headers.push(("authorization", &auth));
            headers.extend(when);
            (self.send)(method, &url, &headers, body, deadline)
        };
        let now = Utc::now();
        let reply = attempt(now)?;
        // A wrong wall clock must not cost this node its vote. Lease timing never uses this date.
        match reply.date {
            Some(date) if reply.status == 403 && (date - now).abs() > MAX_SIGNING_SKEW => attempt(date),
            _ => Ok(reply),
        }
    }
}

// A wildcard or list would allow the PUT to replace a different version.
fn strong_etag(tag: &str) -> bool {
    tag.strip_prefix('"').and_then(|s| s.strip_suffix('"'))
        .is_some_and(|s| header_safe(s) && !s.contains('"'))
}

impl WitnessClient for R2 {
    fn id(&self) -> &str { &self.id }
    fn read(&self, cluster: &str) -> Result<Option<Record>> {
        let reply = self.call("GET", cluster, None, b"")?;
        match (reply.status, reply.etag) {
            (200, Some(tag)) if strong_etag(&tag) => Ok(Some(Record { tag, body: reply.body })),
            (200, _) => Err(WitnessError::InvalidReply),
            // A missing bucket is also 404. The swap then fails, so nobody is elected.
            (404, _) => Ok(None),
            (status, _) => Err(WitnessError::Refused(status)),
        }
    }
    fn swap(&self, cluster: &str, expected: Option<&str>, body: &[u8]) -> Result<bool> {
        if !expected.is_none_or(strong_etag) { return Err(WitnessError::InvalidReply); }
        let when = expected.map_or(("if-none-match", "*"), |tag| ("if-match", tag));
        match self.call("PUT", cluster, Some(when), body)?.status {
            200 => Ok(true),
            409 | 412 => Ok(false),
            status => Err(WitnessError::Refused(status)),
        }
    }
}

/// AWS Signature Version 4 for S3. `headers` are lowercase, sorted and include `x-amz-*`.
fn sign_v4(key: &str, secret: &str, region: &str, method: &str, path: &str, headers: &Headers) -> String {
    let value = |name| headers.iter().find(|(k, _)| *k == name).map_or("", |(_, v)| *v);
    let stamp = value("x-amz-date");
    let day = &stamp[..stamp.len().min(8)];
    let names = headers.iter().map(|(k, _)| *k).collect::<Vec<_>>().join(";");
    let lines: String = headers.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
    let request = format!("{method}\n{path}\n\n{lines}\n{names}\n{}", value("x-amz-content-sha256"));
    let scope = format!("{day}/{region}/s3/aws4_request");
    let text = format!("AWS4-HMAC-SHA256\n{stamp}\n{scope}\n{}", hex::encode(Sha256::digest(request)));
    let mac = |key: &[u8], msg: &str| hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), msg.as_bytes());
    let mut signing = mac(Zeroizing::new(format!("AWS4{secret}")).as_bytes(), day);
    for part in [region, "s3", "aws4_request"] {
        signing = mac(signing.as_ref(), part);
    }
    let signature = hex::encode(mac(signing.as_ref(), &text));
    format!("AWS4-HMAC-SHA256 Credential={key}/{scope},SignedHeaders={names},Signature={signature}")
}

/// One branch per group in a private repository. Each write is a commit on the
/// one that was read, and `force:false` refuses anything but a fast-forward.
struct GitHub {
    id: String,
    base: String,
    auth: Zeroizing<String>,
    send: Box<Transport>,
}

#[derive(Deserialize)]
struct Sha { sha: String }
#[derive(Deserialize)]
struct Ref { object: Sha }

fn sha<T: serde::de::DeserializeOwned>(body: &[u8], pick: impl FnOnce(T) -> String) -> Result<String> {
    let sha = serde_json::from_slice(body).map(pick).map_err(|_| WitnessError::InvalidReply)?;
    let valid = matches!(sha.len(), 40 | 64) && sha.bytes().all(|b| b.is_ascii_hexdigit());
    valid.then_some(sha).ok_or(WitnessError::InvalidReply)
}

impl GitHub {
    fn new(repo: &str, token: String) -> Option<Self> {
        let (owner, name) = repo.split_once('/')?;
        (slug(owner, b"-") && slug(name, b"-_.") && header_safe(&token)).then(|| Self {
            id: store_id("github", &[&repo.to_ascii_lowercase()]),
            base: format!("{GITHUB_API}/repos/{repo}"),
            auth: Zeroizing::new(format!("Bearer {token}")),
            send: Box::new(https),
        })
    }

    fn call(&self, method: &str, path: &str, accept: &str, body: Option<Value>, by: Instant) -> Result<Reply> {
        let url = Url::parse(&format!("{}/{path}", self.base)).map_err(|_| WitnessError::InvalidReply)?;
        let headers = [
            ("accept", accept),
            ("authorization", self.auth.as_str()),
            ("content-type", "application/json"),
            ("x-github-api-version", "2022-11-28"),
        ];
        let body = body.map(|b| b.to_string()).unwrap_or_default();
        (self.send)(method, &url, &headers, body.as_bytes(), by)
    }

    fn create(&self, path: &str, body: Value, by: Instant) -> Result<String> {
        let reply = self.call("POST", path, GITHUB_JSON, Some(body), by)?;
        if reply.status != 201 { return Err(WitnessError::Refused(reply.status)); }
        sha(&reply.body, |s: Sha| s.sha)
    }
}

const GITHUB_JSON: &str = "application/vnd.github+json";
const GITHUB_RAW: &str = "application/vnd.github.raw+json";

impl WitnessClient for GitHub {
    fn id(&self) -> &str { &self.id }
    fn read(&self, cluster: &str) -> Result<Option<Record>> {
        let by = Instant::now() + CALL_TIMEOUT;
        let head = self.call("GET", &format!("git/ref/heads/orbis-lease-{cluster}"), GITHUB_JSON, None, by)?;
        let tag = match head.status {
            200 => sha(&head.body, |r: Ref| r.object.sha)?,
            // Also a missing repository. The swap then fails, so nobody is elected.
            404 => return Ok(None),
            status => return Err(WitnessError::Refused(status)),
        };
        let file = self.call("GET", &format!("contents/{LEASE_PATH}?ref={tag}"), GITHUB_RAW, None, by)?;
        match file.status {
            200 => Ok(Some(Record { tag, body: file.body })),
            status => Err(WitnessError::Refused(status)),
        }
    }
    fn swap(&self, cluster: &str, expected: Option<&str>, body: &[u8]) -> Result<bool> {
        let by = Instant::now() + CALL_TIMEOUT;
        let text = std::str::from_utf8(body).map_err(|_| WitnessError::InvalidReply)?;
        let file = json!([{"path": LEASE_PATH, "mode": "100644", "type": "blob", "content": text}]);
        let tree = self.create("git/trees", json!({"tree": file}), by)?;
        let parents: Vec<&str> = expected.into_iter().collect();
        let commit = json!({"message": "Update failover lease", "tree": tree, "parents": parents});
        let next = self.create("git/commits", commit, by)?;
        let branch = format!("heads/orbis-lease-{cluster}");
        let reply = if expected.is_some() {
            let update = json!({"sha": next, "force": false});
            self.call("PATCH", &format!("git/refs/{branch}"), GITHUB_JSON, Some(update), by)?
        } else {
            let create = json!({"ref": format!("refs/{branch}"), "sha": next});
            self.call("POST", "git/refs", GITHUB_JSON, Some(create), by)?
        };
        let success = if expected.is_some() { 200 } else { 201 };
        match reply.status {
            status if status == success => Ok(sha(&reply.body, |r: Ref| r.object.sha)? == next),
            // Not a fast-forward, or the branch already exists.
            409 | 422 => Ok(false),
            status => Err(WitnessError::Refused(status)),
        }
    }
}

#[cfg(test)]
type Versioned = (u64, Option<Vec<u8>>);
#[cfg(test)]
type Hook = Box<dyn FnOnce() + Send>;

/// One client of a store in memory. Clients made from each other share the store.
/// The version survives a deletion, so no tag is ever used twice.
#[cfg(test)]
#[derive(Default)]
pub(super) struct Memory {
    store: Arc<std::sync::Mutex<Versioned>>,
    calls: std::sync::atomic::AtomicUsize,
    down: std::sync::atomic::AtomicBool,
    lose_reply: std::sync::atomic::AtomicBool,
    before_swap: std::sync::Mutex<Option<Hook>>,
}

#[cfg(test)]
mod memory {
    use super::*;
    use std::sync::atomic::Ordering::SeqCst;

    impl Memory {
        pub(in super::super) fn another_client(&self) -> Self {
            Self { store: self.store.clone(), ..Self::default() }
        }
        pub(in super::super) fn calls(&self) -> usize {
            self.calls.load(SeqCst)
        }
        pub(in super::super) fn set_up(&self, up: bool) {
            self.down.store(!up, SeqCst);
        }
        pub(in super::super) fn lose_next_reply(&self) {
            self.lose_reply.store(true, SeqCst);
        }
        pub(in super::super) fn before_swap(&self, action: impl FnOnce() + Send + 'static) {
            *self.before_swap.lock().unwrap() = Some(Box::new(action));
        }
        pub(in super::super) fn delete(&self) {
            self.store.lock().unwrap().1 = None;
        }
        fn call(&self) -> Result<()> {
            self.calls.fetch_add(1, SeqCst);
            if self.down.load(SeqCst) { Err(WitnessError::Unreachable) } else { Ok(()) }
        }
    }

    impl WitnessClient for Memory {
        fn id(&self) -> &str {
            "00000000000000000000000000000001"
        }
        fn read(&self, _: &str) -> Result<Option<Record>> {
            self.call()?;
            let (version, held) = self.store.lock().unwrap().clone();
            Ok(held.map(|body| Record { tag: version.to_string(), body }))
        }
        fn swap(&self, _: &str, expected: Option<&str>, body: &[u8]) -> Result<bool> {
            self.call()?;
            let action = self.before_swap.lock().unwrap().take();
            if let Some(action) = action {
                action();
            }
            let mut held = self.store.lock().unwrap();
            if held.1.as_ref().map(|_| held.0.to_string()).as_deref() != expected {
                return Ok(false);
            }
            *held = (held.0 + 1, Some(body.to_vec()));
            if self.lose_reply.swap(false, SeqCst) { Err(WitnessError::Unreachable) } else { Ok(true) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    type Log = Arc<Mutex<Vec<String>>>;

    /// Answers in order and records `METHOD path headers body`.
    fn script(answers: Vec<(u16, Option<&'static str>, String)>) -> (Box<Transport>, Log) {
        let log = Log::default();
        let seen = log.clone();
        let answers = Mutex::new(answers.into_iter());
        let send = move |method: &str, url: &Url, headers: &Headers, body: &[u8], _: Instant| {
            let path = &url[Position::BeforePath..];
            let body = String::from_utf8_lossy(body);
            seen.lock().unwrap().push(format!("{method} {path} {headers:?} {body}"));
            let (status, etag, body) = answers.lock().unwrap().next().expect("unexpected request");
            let date = (status == 403).then(|| Utc::now() + TimeDelta::hours(1));
            Ok(Reply { status, etag: etag.map(Into::into), date, body: body.into_bytes() })
        };
        (Box::new(send), log)
    }

    fn r2(answers: Vec<(u16, Option<&'static str>, String)>) -> (R2, Log) {
        let (send, log) = script(answers);
        let client = R2::new("account1", "bucket-1", "KEY1".into(), "not-a-real-secret".into()).unwrap();
        (R2 { send, ..client }, log)
    }
    fn github(answers: Vec<(u16, Option<&'static str>, String)>) -> (GitHub, Log) {
        let (send, log) = script(answers);
        let client = GitHub::new("example/leases", "not-a-real-token".into()).unwrap();
        (GitHub { send, ..client }, log)
    }

    #[test]
    fn signature_matches_the_published_aws_example() {
        let empty = hex::encode(Sha256::digest(b""));
        let headers = [
            ("host", "examplebucket.s3.amazonaws.com"),
            ("range", "bytes=0-9"),
            ("x-amz-content-sha256", empty.as_str()),
            ("x-amz-date", "20130524T000000Z"),
        ];
        let secret = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";
        let auth = sign_v4(concat!("AKIA", "IOSFODNN7EXAMPLE"), secret, "us-east-1", "GET", "/test.txt", &headers);
        assert!(auth.ends_with("Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"));
    }

    #[test]
    fn r2_swaps_only_the_version_it_read() {
        let (store, log) = r2(vec![
            (200, Some("\"v1\""), "body".into()),
            (200, None, String::new()),
            (404, None, String::new()),
            (200, None, String::new()),
            (412, None, String::new()),
            (500, None, String::new()),
        ]);
        let record = store.read("c1").unwrap().unwrap();
        assert_eq!(record, Record { tag: "\"v1\"".into(), body: b"body".into() });
        assert_eq!(store.swap("c1", Some(&record.tag), b"next"), Ok(true));
        assert_eq!(store.read("c1"), Ok(None));
        assert_eq!(store.swap("c1", None, b"first"), Ok(true));
        assert_eq!(store.swap("c1", None, b"late"), Ok(false));
        assert_eq!(store.swap("c1", None, b"late"), Err(WitnessError::Refused(500)));
        let log = log.lock().unwrap();
        assert!(log[1].starts_with("PUT /bucket-1/orbis-lease-c1.json "));
        assert!(log[1].contains(r#"("if-match", "\"v1\"")"#));
        assert!(log[3].contains(r#"("if-none-match", "*")"#));
        assert!(log.iter().all(|line| !line.contains("not-a-real-secret")));
    }

    #[test]
    fn r2_requires_one_strong_etag() {
        for tag in [None, Some("*"), Some("W/\"v1\""), Some("\"a\",\"b\"")] {
            let (store, _) = r2(vec![(200, tag, String::new())]);
            assert_eq!(store.read("c"), Err(WitnessError::InvalidReply));
            if tag.is_some() { assert_eq!(store.swap("c", tag, b"next"), Err(WitnessError::InvalidReply)); }
        }
    }

    #[test]
    fn r2_signs_again_once_when_the_wall_clock_is_wrong() {
        let (store, log) = r2(vec![(403, None, String::new()), (404, None, String::new())]);
        assert_eq!(store.read("c1"), Ok(None));
        assert_eq!(log.lock().unwrap().len(), 2);
        let (store, _) = r2(vec![(403, None, String::new()), (403, None, String::new())]);
        assert_eq!(store.read("c1"), Err(WitnessError::Refused(403)));
    }

    #[test]
    fn github_adds_a_commit_and_never_forces() {
        let sha = |c: &str| c.repeat(40);
        let object = |c: &str| json!({"sha": sha(c)}).to_string();
        let (store, log) = github(vec![
            (200, None, json!({"object": {"sha": sha("a")}}).to_string()),
            (200, None, "body".into()),
            (201, None, object("b")),
            (201, None, object("c")),
            (200, None, json!({"object":{"sha":sha("c")}}).to_string()),
            (201, None, object("b")),
            (201, None, object("c")),
            (422, None, String::new()),
            (404, None, String::new()),
            (201, None, object("b")),
            (201, None, object("c")),
            (201, None, json!({"object":{"sha":sha("c")}}).to_string()),
            (201, None, object("b")),
            (201, None, object("c")),
            (200, None, json!({"object":{"sha":sha("d")}}).to_string()),
            (401, None, String::new()),
        ]);
        let record = store.read("c1").unwrap().unwrap();
        assert_eq!(record, Record { tag: sha("a"), body: b"body".into() });
        assert_eq!(store.swap("c1", Some(&record.tag), b"next"), Ok(true));
        assert_eq!(store.swap("c1", Some(&record.tag), b"late"), Ok(false));
        assert_eq!(store.read("c1"), Ok(None));
        assert_eq!(store.swap("c1", None, b"first"), Ok(true));
        assert_eq!(store.swap("c1", Some(&record.tag), b"wrong tip"), Ok(false));
        assert_eq!(store.swap("c1", None, b"first"), Err(WitnessError::Refused(401)));
        let log = log.lock().unwrap();
        assert!(log[1].contains(&format!("/contents/lease.json?ref={}", sha("a"))));
        assert!(log[3].contains(&format!(r#""parents":["{}"]"#, sha("a"))));
        assert!(log[4].starts_with("PATCH /repos/example/leases/git/refs/heads/orbis-lease-c1 "));
        assert!(log[4].contains(r#""force":false"#));
        assert!(log[11].starts_with("POST /repos/example/leases/git/refs "));
    }

    #[test]
    fn replies_are_complete_or_refused() {
        let whole = |raw: &str| read_reply(&mut raw.as_bytes()).map(|r| (r.status, r.body));
        let ok = |body: &str| Ok((200, body.as_bytes().to_vec()));
        assert_eq!(whole("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok"), ok("ok"));
        let chunked = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nok\r\n1;x=y\r\n!\r\n0\r\n\r\n";
        assert_eq!(whole(chunked), ok("ok!"));
        assert_eq!(whole("HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"), ok(""));
        let interim = |n: usize| {
            whole(&("HTTP/1.1 103 Early Hints\r\n\r\n".repeat(n) + "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"))
        };
        assert_eq!(interim(MAX_INTERIM_REPLIES), ok(""));
        assert_eq!(interim(MAX_INTERIM_REPLIES + 1), Err(WitnessError::InvalidReply));
        for bad in [
            "HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nok",
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Length: 2\r\n\r\nok",
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nTransfer-Encoding: chunked\r\n\r\nok",
            "HTTP/1.1 200 OK\r\nContent-Length: 99999999\r\n\r\n",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nokay",
            "HTTP/1.1 200 OK\r\n\r\nok",
            "not http\r\n\r\n",
            "",
        ] {
            assert_eq!(whole(bad), Err(WitnessError::InvalidReply), "{bad:?}");
        }
    }

    #[test]
    fn configuration_is_complete_or_ignored() {
        let r2 = [
            ("ORBIS_WITNESS_R2_ACCOUNT_ID", "account1"),
            ("ORBIS_WITNESS_R2_BUCKET", "bucket-1"),
            ("ORBIS_WITNESS_R2_ACCESS_KEY_ID", "KEY1"),
            ("ORBIS_WITNESS_R2_SECRET_ACCESS_KEY", "not-a-real-secret"),
        ];
        let github = [
            ("ORBIS_WITNESS_GITHUB_REPO", "Example/Leases"),
            ("ORBIS_WITNESS_GITHUB_TOKEN", "not-a-real-token"),
        ];
        let id = |vars: &[(&str, &str)]| {
            let find = |name: &str| vars.iter().find(|(k, _)| *k == name).map(|(_, v)| (*v).to_owned());
            from_lookup(&find).map(|w| w.id().to_owned())
        };
        assert_eq!(id(&[]), None);
        let (cloud, hub) = (id(&r2).unwrap(), id(&github).unwrap());
        assert_ne!(cloud, hub);
        let shouted = [("ORBIS_WITNESS_R2_ACCOUNT_ID", "ACCOUNT1"), ("ORBIS_WITNESS_R2_BUCKET", "Bucket-1"), r2[2], r2[3]];
        assert_eq!(id(&shouted), Some(cloud.clone()));
        assert_eq!(id(&[&r2[..], &github[..]].concat()), Some(cloud));
        assert_eq!(id(&[github[0], ("ORBIS_WITNESS_GITHUB_TOKEN", "rotated")]), Some(hub));
        // Half a setup must not quietly switch to the other store.
        assert_eq!(id(&[&r2[..3], &github[..]].concat()), None);
        for repo in ["leases", "a/b/c", "../x", "a/..", "a b/c", "a/b?c"] {
            assert_eq!(id(&[("ORBIS_WITNESS_GITHUB_REPO", repo), github[1]]), None, "{repo}");
        }
        assert_eq!(id(&[github[0], ("ORBIS_WITNESS_GITHUB_TOKEN", "a\r\nb: c")]), None);
    }
}
