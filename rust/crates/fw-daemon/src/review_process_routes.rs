#![forbid(unsafe_code)]

//! `/v1/review-process` HTTP surface and persistence for the FW review process.
//!
//! - `GET  /v1/review-process`                 full document + derived `resolved` map
//! - `PUT  /v1/review-process`                 replace the switches (`enabled`,
//!   `default_profile`, `scope_overrides`)
//! - `POST /v1/review-process/profiles`        create a custom profile
//! - `PUT  /v1/review-process/profiles/{id}`   edit any profile (built-in included)
//! - `DELETE /v1/review-process/profiles/{id}` delete a custom profile, or reset a
//!   built-in profile to its seed
//!
//! The document is stored as pretty JSON in `review-process.json` under the daemon
//! state directory and written atomically. Writes require expected_revision
//! in the JSON object (PUT/POST) or the query string (bodyless DELETE).
use crate::{
    provider_ingest::CustomProviderStore,
    review_process::{
        Document, EFFORTS, Invalid, KNOWN_SCOPES, MAX_PROFILES, MAX_REVIEWERS, MAX_SCOPES,
        MAX_WEIGHT, Profile, SCHEMA_VERSION, Settings, default_document, is_seeded,
        seeded_profiles,
    },
    storage::{
        atomic, ensure_dir_no_reparse, read, regular, regular_exists_no_follow,
        verify_dir_no_reparse,
    },
};
use fw_http_proto::{Response, error, json_response, parse_json_body_with_limit};
use serde_json::{Value, json};
use std::{
    fs::{File, OpenOptions},
    io,
    path::Path,
};

mod receipts;

pub(crate) const ROOT: &str = "/v1/review-process";
pub(crate) const PROFILES: &str = "/v1/review-process/profiles";
pub(crate) const PROFILE_PREFIX: &str = "/v1/review-process/profiles/";
pub(crate) const FILE: &str = "review-process.json";
pub(crate) const MAX_BODY_BYTES: usize = 64 * 1024;
const MAX_FILE_BYTES: usize = (MAX_PROFILES + 1) * MAX_BODY_BYTES + MAX_BODY_BYTES;
const LOCK_FILE: &str = "review-process.lock";

/// Which review-process route a request addressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Target<'a> {
    Root,
    Profiles,
    Profile(&'a str),
    Commit,
    Reveal,
    Receipt(&'a str),
}

impl<'a> Target<'a> {
    pub(crate) fn parse(path: &'a str) -> Option<Self> {
        match path {
            ROOT => Some(Self::Root),
            PROFILES => Some(Self::Profiles),
            receipts::COMMIT => Some(Self::Commit),
            receipts::REVEAL => Some(Self::Reveal),
            _ if path.starts_with(receipts::PREFIX) => {
                let id = path.strip_prefix(receipts::PREFIX)?;
                crate::packs::valid_id(id).then_some(Self::Receipt(id))
            }
            _ => {
                let id = path.strip_prefix(PROFILE_PREFIX)?;
                crate::packs::valid_id(id).then_some(Self::Profile(id))
            }
        }
    }
    pub(crate) fn allowed_methods(self) -> &'static str {
        match self {
            Self::Root => "GET, PUT",
            Self::Profiles | Self::Commit | Self::Reveal => "POST",
            Self::Receipt(_) => "GET",
            Self::Profile(_) => "PUT, DELETE",
        }
    }
    pub(crate) fn allows(self, method: &str) -> bool {
        matches!(
            (self, method),
            (Self::Root, "GET" | "PUT")
                | (Self::Profiles | Self::Commit | Self::Reveal, "POST")
                | (Self::Receipt(_), "GET")
                | (Self::Profile(_), "PUT" | "DELETE")
        )
    }
}

fn unavailable() -> Response {
    error(503, "review_process_store_unavailable")
}

/// 400/409 with a stable code and the field name (a static string, never
/// request bytes).
fn invalid(status: u16, e: Invalid) -> Response {
    json_response(
        status,
        &json!({"schema_version": fw_http_proto::SCHEMA_VERSION,
                "error": {"code": e.code, "field": e.field}}),
    )
}

pub(crate) fn respond(
    store: Option<&CustomProviderStore>,
    method: &str,
    target: Target<'_>,
    query: Option<&str>,
    body: &[u8],
) -> Response {
    handle(store, method, target, query, body).unwrap_or_else(|e| e)
}

/// Loads the saved document, or the seeded default when nothing is saved.
/// Seeds added by a newer build are appended so built-ins always exist.
fn load(path: &Path) -> Result<(Document, bool), Response> {
    if !regular_exists_no_follow(path).map_err(|_| unavailable())? {
        return Ok((default_document(), false));
    }
    let bytes = read(path, MAX_FILE_BYTES).map_err(|_| unavailable())?;
    let raw: Value = serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
    if raw.get("schema_version").and_then(Value::as_u64) != Some(SCHEMA_VERSION.into()) {
        return Err(error(503, "review_process_schema_unsupported"));
    }
    let mut doc: Document = serde_json::from_value(raw).map_err(|_| unavailable())?;
    for seed in seeded_profiles() {
        if doc.profile(&seed.id).is_none() {
            doc.profiles.push(seed);
        }
    }
    doc.validate().map_err(|_| unavailable())?;
    Ok((doc, true))
}

fn view(doc: &Document, persisted: bool) -> Value {
    let mut out = json!(doc);
    let resolved: serde_json::Map<String, Value> = doc
        .scopes()
        .into_iter()
        .map(|s| {
            let r = doc.resolve(&s);
            (s, json!(r))
        })
        .collect();
    // Resolution previews the saved policy. No run or receipt consumes it.
    out["enforcement"] = json!("advisory_only");
    out["resolved"] = Value::Object(resolved);
    out["enabled_weights"] = doc
        .profiles
        .iter()
        .map(|p| (p.id.clone(), json!(p.enabled_weight())))
        .collect::<serde_json::Map<_, _>>()
        .into();
    out["storage"] = json!({"file": FILE, "persisted": persisted});
    out["limits"] = json!({
        "efforts": EFFORTS, "known_scopes": KNOWN_SCOPES, "max_weight": MAX_WEIGHT,
        "max_reviewers": MAX_REVIEWERS, "max_profiles": MAX_PROFILES, "max_scopes": MAX_SCOPES,
    });
    out
}

// Lock a stable sibling because atomic replacement changes the document's file identity.
fn lock_writer(dir: &Path) -> io::Result<File> {
    ensure_dir_no_reparse(dir)?;
    let (file, _) = regular(
        &dir.join(LOCK_FILE),
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false),
    )?;
    file.lock()?;
    Ok(file)
}

fn write_request(method: &str, query: Option<&str>, body: &[u8]) -> Result<(u64, Value), Response> {
    let invalid_revision = || error(400, "invalid_expected_revision");
    if method == "DELETE" {
        let revision = query
            .and_then(|q| q.strip_prefix("expected_revision="))
            .filter(|v| v.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|v| v.parse().ok())
            .ok_or_else(invalid_revision)?;
        return Ok((revision, Value::Null));
    }
    if query.is_some() {
        return Err(error(400, "invalid_query"));
    }
    let mut payload: Value = parse_json_body_with_limit(body, MAX_BODY_BYTES)?;
    let revision = payload
        .as_object_mut()
        .and_then(|object| object.remove("expected_revision"))
        .and_then(|v| v.as_u64())
        .ok_or_else(invalid_revision)?;
    Ok((revision, payload))
}

fn parse_profile(payload: Value) -> Result<Profile, Response> {
    let mut profile: Profile =
        serde_json::from_value(payload).map_err(|_| error(400, "invalid_request"))?;
    // `built_in` is server-owned: it follows the seed list, not the client.
    profile.built_in = is_seeded(&profile.id);
    profile.validate().map_err(|e| invalid(400, e))?;
    Ok(profile)
}

fn handle(
    store: Option<&CustomProviderStore>,
    method: &str,
    target: Target<'_>,
    query: Option<&str>,
    body: &[u8],
) -> Result<Response, Response> {
    let dir = store.ok_or_else(unavailable)?.state_dir();
    if matches!(target, Target::Commit | Target::Reveal | Target::Receipt(_)) {
        if query.is_some() {
            return Err(error(400, "invalid_query"));
        }
        return receipts::handle(dir, target, body);
    }
    let path = dir.join(FILE);
    if method == "GET" && target == Target::Root {
        verify_dir_no_reparse(dir).map_err(|_| unavailable())?;
        let (doc, persisted) = load(&path)?;
        return Ok(json_response(200, &view(&doc, persisted)));
    }

    let (expected, payload) = write_request(method, query, body)?;
    let guard = lock_writer(dir).map_err(|_| unavailable())?;
    let (mut doc, _) = load(&path)?;
    if doc.revision != expected {
        return Err(json_response(
            409,
            &json!({
                "schema_version": fw_http_proto::SCHEMA_VERSION,
                "error": {"code": "review_process_revision_conflict"},
                "revision": doc.revision,
            }),
        ));
    }
    match (method, target) {
        ("PUT", Target::Root) => {
            let settings: Settings =
                serde_json::from_value(payload).map_err(|_| error(400, "invalid_request"))?;
            settings
                .validate(&doc.profiles)
                .map_err(|e| invalid(400, e))?;
            doc.settings = settings;
        }
        ("POST", Target::Profiles) => {
            let profile = parse_profile(payload)?;
            if doc.profile(&profile.id).is_some() {
                return Err(error(409, "review_profile_id_taken"));
            }
            if doc.profiles.iter().filter(|p| !p.built_in).count() >= MAX_PROFILES {
                return Err(error(409, "review_profile_limit"));
            }
            doc.profiles.push(profile);
        }
        ("PUT", Target::Profile(id)) => {
            let profile = parse_profile(payload)?;
            if profile.id != id {
                return Err(error(400, "review_profile_id_mismatch"));
            }
            let slot = doc.profiles.iter_mut().find(|p| p.id == id);
            *slot.ok_or_else(|| error(404, "review_profile_not_found"))? = profile;
        }
        ("DELETE", Target::Profile(id)) => {
            let index = doc.profiles.iter().position(|p| p.id == id);
            let index = index.ok_or_else(|| error(404, "review_profile_not_found"))?;
            if let Some(seed) = seeded_profiles().into_iter().find(|p| p.id == id) {
                doc.profiles[index] = seed;
            } else if doc.settings.references(id) {
                return Err(error(409, "review_profile_in_use"));
            } else {
                doc.profiles.remove(index);
            }
        }
        _ => return Err(error(405, "method_not_allowed")),
    }
    doc.validate().map_err(|e| invalid(400, e))?;
    doc.advance_revision().map_err(|e| invalid(503, e))?;
    let bytes = serde_json::to_vec_pretty(&doc).map_err(|_| unavailable())?;
    atomic(&path, &bytes, None).map_err(|_| unavailable())?;
    drop(guard);
    Ok(json_response(200, &view(&doc, true)))
}

#[cfg(test)]
mod tests;
