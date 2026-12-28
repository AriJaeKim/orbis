//! A same-host restore preview. Neither a diagnostics ZIP nor an unsigned
//! settings document can authorize a restore. Never apply settings on this route.
use super::*;
use crate::{
    config_sync::{MAX_BYTES, Snapshot as Config},
    peer_identity::{headers, keys::HostKeyStore},
    storage,
    toggles::SyncableConfigSnapshot,
};
use fw_core::peer_envelope::{CanonicalRequest, PeerEnvelope, decode_hex_exact};

pub(super) const SERVICE: &str = "config_archive";
// Archive signatures have their own audience and cannot be replayed as peer RPCs.
const AUDIENCE: &str = "orbis.config-archive.v1";
const TARGET: &str = "/v1/import/service/config-archive-v1";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Archive {
    service: String,
    zstd_hex: String,
    sha256: String,
    timestamp: u64,
    nonce: String,
    signature: String,
}

fn request(raw_body: &[u8]) -> CanonicalRequest<'_> {
    CanonicalRequest {
        method: "ARCHIVE",
        path: TARGET,
        raw_body,
    }
}

fn validate(snapshot: &Config) -> Option<()> {
    snapshot.verify().ok()?;
    SyncableConfigSnapshot::decode(&snapshot.config)?;
    let safe = scrub_value(snapshot.config.clone(), &mut ExportCounter::default(), 0);
    (safe == snapshot.config && serde_json::to_vec(snapshot).ok()?.len() <= MAX_BYTES).then_some(())
}

fn current(root: &Path) -> Option<Option<Config>> {
    storage::verify_dir_no_reparse(root).ok()?;
    let path = root.join("config-sync.json");
    if !storage::regular_exists_no_follow(&path).ok()? {
        return Some(None);
    }
    let bytes = storage::read(&path, MAX_BYTES + 16 * 1024).ok()?;
    // Sync initialization and authority changes persist an empty snapshot.
    let snapshot = crate::config_sync::stored_snapshot(&bytes)?;
    if let Some(snapshot) = &snapshot {
        validate(snapshot)?;
    }
    Some(snapshot)
}

struct Preview {
    snapshot: Config,
    current_revision: Option<u64>,
    stale: bool,
}

/// Verify an archive. An older revision is still previewable, marked stale.
fn restore(root: &Path, archive: Archive) -> Option<Preview> {
    if archive.service != SERVICE {
        return None;
    }
    let identity = HostKeyStore::load_public_view(root).ok()??;
    let payload = hex::decode(archive.zstd_hex).ok()?;
    let envelope = PeerEnvelope {
        method: "ARCHIVE".into(),
        path: TARGET.into(),
        sender_peer_id: identity.peer_id.clone(),
        receiver_peer_id: AUDIENCE.into(),
        key_id: identity.active_key_id,
        body_sha256: decode_hex_exact(&archive.sha256).ok()?,
        timestamp_secs: archive.timestamp,
        nonce: decode_hex_exact(&archive.nonce).ok()?,
        signature: decode_hex_exact(&archive.signature).ok()?,
    };
    let key = decode_hex_exact(&identity.public_key_hex).ok()?;
    envelope
        .verify(request(&payload), AUDIENCE, &key)
        .ok()?;
    let raw = zstd::bulk::decompress(&payload, MAX_BYTES).ok()?;
    let snapshot: Config = serde_json::from_slice(&raw).ok()?;
    validate(&snapshot)?;
    let previous = current(root)?;
    if previous
        .as_ref()
        .is_some_and(|old| old.source_node_id != snapshot.source_node_id)
    {
        return None;
    }
    let current_revision = previous.as_ref().map(|old| old.config_revision);
    let stale = current_revision.is_some_and(|revision| snapshot.config_revision < revision);
    if !stale {
        snapshot.verify_after(previous.as_ref()).ok()?;
    }
    Some(Preview {
        snapshot,
        current_revision,
        stale,
    })
}

const UNAVAILABLE: &str = "config_archive_unavailable";
const TOO_LARGE: &str = "config_archive_too_large";

fn pack(root: &Path, now: u64) -> Result<String, &'static str> {
    let snapshot = current(root).flatten().ok_or(UNAVAILABLE)?;
    let raw = serde_json::to_vec(&snapshot).map_err(|_| UNAVAILABLE)?;
    let payload = zstd::bulk::compress(&raw, 3).map_err(|_| UNAVAILABLE)?;
    let signed = headers::sign(root, AUDIENCE, request(&payload), now).ok_or(UNAVAILABLE)?;
    let content = json!({
        "service": SERVICE, "zstd_hex":hex::encode(payload), "timestamp":now,
        "sha256":hex::encode(signed.body_sha256), "nonce":hex::encode(signed.nonce),
        "signature":hex::encode(signed.signature)
    })
    .to_string();
    // Never offer a download that this route cannot read back.
    if content.len() > MAX_EXPORT_BODY_BYTES {
        return Err(TOO_LARGE);
    }
    let archive = serde_json::from_str(&content).map_err(|_| UNAVAILABLE)?;
    if restore(root, archive).is_none_or(|preview| preview.snapshot != snapshot) {
        return Err(UNAVAILABLE);
    }
    Ok(content)
}

pub(super) fn export(live: Option<&LiveServices>, now: DateTime<Utc>) -> Response {
    let packed = live
        .and_then(|l| l.daemon_dir.as_deref())
        .ok_or(UNAVAILABLE)
        .and_then(|root| pack(root, now.timestamp().max(0) as u64));
    let content = match packed {
        Ok(content) => content,
        Err(code) => return error(422, code),
    };
    export_result_response(
        "config-archive.json",
        "application/json",
        content,
        &[SERVICE],
        &ExportCounter::default(),
        now,
    )
}

pub(super) fn preview(live: Option<&LiveServices>, archive: Archive) -> Response {
    let Some(Preview {
        snapshot,
        current_revision,
        stale,
    }) = live
        .and_then(|l| l.daemon_dir.as_deref())
        .and_then(|root| restore(root, archive))
    else {
        return error(400, "invalid_config_archive");
    };
    json_response(
        200,
        &json!({
            "schema_version":SCHEMA_VERSION, "ok":true, "service":SERVICE,
            "applied":false, "config":snapshot.config, "revision":snapshot.config_revision,
            "current_revision":current_revision, "stale":stale
        }),
    )
}

#[cfg(test)]
include!("archive/tests.rs");
