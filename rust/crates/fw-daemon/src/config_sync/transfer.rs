//! Conditional config pulls. Signatures cover the transmitted bytes. The envelope
//! digest and revision checks cover the reconstructed snapshot.
use super::*;
use fw_http_proto::{
    compression::{self, Coding},
    etag, none_match, tagged_bytes,
};

const MAX_REPLY: usize = 256 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Delta {
    base_sha256: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    removed: Vec<String>,
}

/// Only this extension of the peer GET is routed as config sync.
pub(crate) fn ref_prefix(query: &str) -> Option<&str> {
    query
        .strip_prefix("scope=config_sync&ref_prefix=")
        .filter(|value| !value.contains('&'))
}

// Conditional pulls use a second validator to opt in on the original signed
// target. Older servers ignore the unknown tag and return a full body or 304.
fn requested_base<'a>(head: &Head<'a>) -> Option<&'a str> {
    let prefix = head.query.and_then(ref_prefix).or_else(|| {
        head.if_none_match?
            .rsplit_once(", W/\"ref_prefix=")?
            .1
            .strip_suffix('"')
    })?;
    (!prefix.is_empty() && prefix.len() <= 64 && prefix.bytes().all(|c| c.is_ascii_hexdigit()))
        .then_some(prefix)
}

impl ConfigSync {
    fn delta(&self, mut wire: Wire, prefix: &str) -> Option<Vec<u8>> {
        if wire.role == PeerRole::Worker {
            return None;
        }
        let next = wire.snapshot.as_mut()?;
        let live = locked(&self.live);
        let mut matches = live.bases.iter().filter(|base| {
            base.source_node_id == next.source_node_id
                && base.config_revision < next.config_revision
                && base.sha256.starts_with(prefix)
        });
        let base = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        // Replace changed settings atomically. Explicit removals distinguish
        // an absent optional setting from a value containing JSON null.
        let old = base.config.as_object()?;
        let fields = next.config.as_object_mut()?;
        wire.delta = Some(Delta {
            base_sha256: base.sha256.clone(),
            removed: old
                .keys()
                .filter(|k| !fields.contains_key(*k))
                .cloned()
                .collect(),
        });
        fields.retain(|key, value| old.get(key) != Some(value));
        drop(live);
        serde_json::to_vec(&wire).ok()
    }

    pub(super) fn response(&self, head: &Head<'_>, wire: Wire) -> Result<Response, Code> {
        let full = serde_json::to_vec(&wire).map_err(|_| UNAVAILABLE)?;
        // A weak validator identifies the full state across bases and codings.
        let tag = format!("W/{}", etag(&full));
        if head.if_none_match.is_some_and(|inm| none_match(inm, &tag)) {
            return Ok(tagged_bytes(head, &[], None, &tag, "no-store"));
        }
        let body = requested_base(head)
            .and_then(|prefix| self.delta(wire, prefix))
            .filter(|patch| patch.len() < full.len())
            .unwrap_or(full);
        // Deltas are often smaller than the generic compression threshold.
        let coding = compression::negotiate(
            head.accept_encoding.as_deref(),
            compression::MIN_COMPRESS_BYTES,
        );
        if coding == Some(Coding::Zstd) {
            let encoded = Coding::Zstd.compress(&body).map_err(|_| UNAVAILABLE)?;
            return Ok(tagged_bytes(head, &encoded, Some("zstd"), &tag, "no-store"));
        }
        Ok(tagged_bytes(head, &body, None, &tag, "no-store"))
    }
}

fn decode(body: &[u8]) -> Result<Wire, Failure> {
    if body.len() > MAX_REPLY {
        return Err(Failure::Refused);
    }
    // The peer transport authenticates raw bytes and passes only body + ETag.
    // Zstd's frame magic cannot prefix JSON. Bulk decoding uses a fixed output
    // limit even for frames without a declared content size.
    let decoded;
    let bytes = if body.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        decoded = zstd::bulk::decompress(body, MAX_REPLY).map_err(|_| Failure::Refused)?;
        &decoded[..]
    } else {
        body
    };
    serde_json::from_slice::<Wire>(bytes)
        .ok()
        .filter(|wire| wire.schema_version == SCHEMA_VERSION)
        .ok_or(Failure::Refused)
}

impl Wire {
    pub(super) fn reconstruct(mut self, base: Option<&Snapshot>) -> Result<Self, Code> {
        if let Some(delta) = self.delta.take() {
            let next = self.snapshot.as_mut().ok_or("invalid_snapshot")?;
            let base = base
                .filter(|base| {
                    base.sha256 == delta.base_sha256
                        && base.source_node_id == next.source_node_id
                        && base.config_revision < next.config_revision
                })
                .ok_or("invalid_delta_base")?;
            let Value::Object(changes) = next.config.take() else {
                return Err("invalid_snapshot");
            };
            let mut fields = base.config.as_object().ok_or("invalid_delta_base")?.clone();
            for key in delta.removed {
                fields.remove(&key).ok_or("invalid_delta_base")?;
            }
            fields.extend(changes);
            next.config = Value::Object(fields);
        }
        if let Some(next) = &self.snapshot {
            if serde_json::to_vec(next).map_or(true, |bytes| bytes.len() > MAX_BYTES) {
                return Err("config_snapshot_too_large");
            }
            next.verify().map_err(|e| e.code())?;
        }
        Ok(self)
    }
}

pub(super) fn fetch(
    cached: Option<&(String, Wire)>,
    leader_probe: bool,
    mut request: impl FnMut(Option<&str>) -> Result<ConfigSyncFetch, Failure>,
) -> Result<(Wire, Option<String>), Failure> {
    let base = cached.and_then(|(_, wire)| wire.snapshot.as_ref());
    let conditional = cached.map(|(tag, _)| match base {
        Some(s) => format!("{tag}, W/\"ref_prefix={}\"", s.sha256),
        None => tag.clone(),
    });
    match request(conditional.as_deref())? {
        ConfigSyncFetch::NotModified { etag } => {
            let (tag, wire) = cached.ok_or(Failure::Refused)?;
            Ok((wire.clone(), Some(etag.unwrap_or_else(|| tag.clone()))))
        }
        ConfigSyncFetch::Body { body, etag } => {
            let mut wire = decode(&body)?;
            // Only a Main probing peer roles may discard a corrupt full copy.
            // Retain rival Main detection. Never cache or apply that snapshot.
            if leader_probe && wire.delta.is_none()
                && wire.snapshot.as_ref().is_some_and(|s| s.verify().is_err())
            {
                wire.snapshot = None;
                return Ok((wire, None));
            }
            let retry = wire.delta.is_some() && base.is_some();
            match wire.reconstruct(base) {
                Ok(full) => Ok((full, etag)),
                Err(_) if retry => {
                    // Retry once without a base or validator. An invalid response
                    // must never trigger failover, even if the retry times out.
                    let ConfigSyncFetch::Body { body, etag } =
                        request(None).map_err(|_| Failure::Refused)?
                    else {
                        return Err(Failure::Refused);
                    };
                    let full = decode(&body)?
                        .reconstruct(None)
                        .map_err(|_| Failure::Refused)?;
                    Ok((full, etag))
                }
                Err(_) => Err(Failure::Refused),
            }
        }
    }
}
