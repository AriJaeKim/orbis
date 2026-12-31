//! Where a pack says it came from. A pin records a repository, a full commit ID and a
//! digest of the content that was imported. Nothing is fetched, so a pin shows that the
//! content has not changed since import. It never shows that the repository holds it.
use super::{Pack, admission, removals::Removals};
use fw_core::commit_pin::{CommitPin, SourceRepo, valid_subdir};
use fw_http_proto::{Response, error};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Source {
    pub(super) repo: String,
    sha: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    subdir: Option<String>,
    /// Computed here. An incoming value is only compared, never trusted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    content_sha256: Option<String>,
}

impl Source {
    pub(super) fn valid(&self) -> bool {
        SourceRepo::parse(&self.repo).is_some()
            && CommitPin::parse(&self.sha).is_some()
            && self.subdir.as_deref().is_none_or(valid_subdir)
            && self.content_sha256.as_deref().is_none_or(is_sha256)
    }

    pub(super) fn same_pin(&self, other: &Self) -> bool {
        self.sha == other.sha
            && self.subdir == other.subdir
            && repo_key(&self.repo) == repo_key(&other.repo)
    }
}

pub(super) fn repo_key(repo: &str) -> Option<String> {
    SourceRepo::parse(repo).map(|r| r.match_key().to_owned())
}

pub(super) fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub(super) fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Object keys in sorted order at every level, whatever order the map type keeps.
fn canonical(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<_> = map.into_iter().collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            let sorted = entries.into_iter().map(|(k, v)| (k, canonical(v)));
            Value::Object(sorted.collect::<Map<_, _>>())
        }
        Value::Array(items) => Value::Array(items.into_iter().map(canonical).collect()),
        other => other,
    }
}

/// Digest of the pack's own content. Local settings and the pin itself are left out.
pub(super) fn content_sha256(pack: &Pack) -> String {
    let content = match canonical(json!(pack)) {
        Value::Object(map) => map
            .into_iter()
            .filter(|(key, _)| {
                !matches!(key.as_str(), "source" | "enabled" | "built_in" | "waivers")
            })
            .collect::<Map<_, _>>(),
        _ => Map::new(),
    };
    sha256(Value::Object(content).to_string().as_bytes())
}

/// Record the content digest of a pinned pack. The same pin cannot name new content.
pub(super) fn pin_content(pack: &mut Pack, old: Option<&Pack>) -> Result<(), Response> {
    let digest = content_sha256(pack);
    let Some(source) = pack.source.as_mut() else {
        return Ok(());
    };
    let incoming = source.content_sha256.as_ref();
    match old.and_then(|p| p.source.as_ref()) {
        Some(stored) => {
            let recorded = stored.content_sha256.as_ref();
            let same_pin = stored.same_pin(source);
            if same_pin && recorded.is_some_and(|d| *d != digest) {
                return Err(error(409, "pin_content_changed"));
            }
            // An update to another commit may still carry the digest of the last one.
            if incoming.is_some_and(|d| *d != digest && (same_pin || Some(d) != recorded)) {
                return Err(error(400, "content_digest_mismatch"));
            }
        }
        // An exported pack carries its digest. Edited copies must drop the pin or digest.
        None if incoming.is_some_and(|d| *d != digest) => {
            return Err(error(409, "pin_content_changed"));
        }
        None => {}
    }
    source.content_sha256 = Some(digest);
    Ok(())
}

/// A pinned pack whose stored content no longer matches its recorded digest.
pub(super) fn is_modified(pack: &Pack) -> bool {
    pack.source
        .as_ref()
        .is_some_and(|s| s.content_sha256.as_deref() != Some(content_sha256(pack).as_str()))
}

/// Whether a pack may reach the loop prompt.
pub(super) fn usable(pack: &Pack, removals: &Removals) -> bool {
    (pack.built_in || removals.available())
        && !removals.matches(pack)
        && !is_modified(pack)
        && !admission::blocked(pack, &admission::findings(pack))
}

/// State shown beside a pack, or `None` for a starter with nothing to report.
pub(super) fn describe(pack: &Pack, removals: &Removals) -> Option<Value> {
    let removal = removals.find(pack);
    let findings = admission::findings(pack);
    let state = if removal.is_some() {
        "removed"
    } else if !pack.built_in && !removals.available() {
        "removals_unavailable"
    } else if is_modified(pack) {
        "modified"
    } else if admission::blocked(pack, &findings) {
        "blocked"
    } else if pack.source.is_some() {
        "pinned"
    } else if pack.built_in && findings.is_empty() && pack.waivers.is_empty() {
        return None;
    } else {
        "local"
    };
    Some(json!({
        "state": state,
        "removal_reason": removal.map(|r| r.reason.as_str()),
        "findings": findings,
        "waivers": pack.waivers,
    }))
}

pub(super) fn without_waivers(pack: &Pack) -> Value {
    let mut value = json!(pack);
    if let Some(map) = value.as_object_mut() {
        map.remove("waivers");
    }
    value
}
