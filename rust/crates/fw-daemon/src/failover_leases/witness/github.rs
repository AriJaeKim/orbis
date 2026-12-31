//! GitHub witness store.
use super::*;

/// One branch per group in a private repository. Each write is a commit on the
/// one that was read, and `force:false` refuses anything but a fast-forward.
pub(super) struct GitHub {
    pub(super) id: String,
    pub(super) base: String,
    pub(super) auth: Zeroizing<String>,
    pub(super) send: Box<Transport>,
}

#[derive(Deserialize)]
pub(super) struct Sha { sha: String }
#[derive(Deserialize)]
pub(super) struct Ref { object: Sha }

pub(super) fn sha<T: serde::de::DeserializeOwned>(body: &[u8], pick: impl FnOnce(T) -> String) -> Result<String> {
    let sha = serde_json::from_slice(body).map(pick).map_err(|_| WitnessError::InvalidReply)?;
    let valid = matches!(sha.len(), 40 | 64) && sha.bytes().all(|b| b.is_ascii_hexdigit());
    valid.then_some(sha).ok_or(WitnessError::InvalidReply)
}

impl GitHub {
    pub(super) fn new(repo: &str, token: String) -> Option<Self> {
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

pub(super) const GITHUB_JSON: &str = "application/vnd.github+json";
pub(super) const GITHUB_RAW: &str = "application/vnd.github.raw+json";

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
