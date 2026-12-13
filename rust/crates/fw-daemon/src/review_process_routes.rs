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
//! state directory and written atomically. Every write bumps `revision`.
use crate::{
    http::{Response, error, json_response, parse_json_body_with_limit},
    provider_ingest::CustomProviderStore,
    review_process::{
        Document, EFFORTS, Invalid, KNOWN_SCOPES, MAX_PROFILES, MAX_REVIEWERS, MAX_SCOPES,
        MAX_WEIGHT, Profile, SCHEMA_VERSION, Settings, default_document, is_seeded,
        seeded_profiles,
    },
    storage::{atomic, ensure_dir_no_reparse, read, regular_exists_no_follow},
};
use serde_json::{Value, json};
use std::sync::Mutex;

pub(crate) const ROOT: &str = "/v1/review-process";
pub(crate) const PROFILES: &str = "/v1/review-process/profiles";
pub(crate) const PROFILE_PREFIX: &str = "/v1/review-process/profiles/";
pub(crate) const FILE: &str = "review-process.json";
pub(crate) const MAX_BODY_BYTES: usize = 64 * 1024;
const MAX_FILE_BYTES: usize = (MAX_PROFILES + 1) * MAX_BODY_BYTES + MAX_BODY_BYTES;
static LOCK: Mutex<()> = Mutex::new(());

/// Which review-process route a request addressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Target<'a> {
    Root,
    Profiles,
    Profile(&'a str),
}

impl<'a> Target<'a> {
    pub(crate) fn parse(path: &'a str) -> Option<Self> {
        match path {
            ROOT => Some(Self::Root),
            PROFILES => Some(Self::Profiles),
            _ => {
                let id = path.strip_prefix(PROFILE_PREFIX)?;
                crate::packs::valid_id(id).then_some(Self::Profile(id))
            }
        }
    }
    pub(crate) fn allowed_methods(self) -> &'static str {
        match self {
            Self::Root => "GET, PUT",
            Self::Profiles => "POST",
            Self::Profile(_) => "PUT, DELETE",
        }
    }
    pub(crate) fn allows(self, method: &str) -> bool {
        matches!(
            (self, method),
            (Self::Root, "GET" | "PUT")
                | (Self::Profiles, "POST")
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
        &json!({"schema_version": crate::http::SCHEMA_VERSION,
                "error": {"code": e.code, "field": e.field}}),
    )
}

pub(crate) fn respond(
    store: Option<&CustomProviderStore>,
    method: &str,
    target: Target<'_>,
    body: &[u8],
) -> Response {
    handle(store, method, target, body).unwrap_or_else(|e| e)
}

/// Loads the saved document, or the seeded default when nothing is saved.
/// Seeds added by a newer build are appended so built-ins always exist.
fn load(path: &std::path::Path) -> Result<(Document, bool), Response> {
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

fn parse_profile(body: &[u8]) -> Result<Profile, Response> {
    let mut profile: Profile = parse_json_body_with_limit(body, MAX_BODY_BYTES)?;
    // `built_in` is server-owned: it follows the seed list, not the client.
    profile.built_in = is_seeded(&profile.id);
    profile.validate().map_err(|e| invalid(400, e))?;
    Ok(profile)
}

fn handle(
    store: Option<&CustomProviderStore>,
    method: &str,
    target: Target<'_>,
    body: &[u8],
) -> Result<Response, Response> {
    let dir = store.ok_or_else(unavailable)?.state_dir();
    let _guard = LOCK.lock().map_err(|_| unavailable())?;
    ensure_dir_no_reparse(dir).map_err(|_| unavailable())?;
    let path = dir.join(FILE);
    let (mut doc, persisted) = load(&path)?;
    match (method, target) {
        ("GET", Target::Root) => return Ok(json_response(200, &view(&doc, persisted))),
        ("PUT", Target::Root) => {
            let settings: Settings = parse_json_body_with_limit(body, MAX_BODY_BYTES)?;
            settings
                .validate(&doc.profiles)
                .map_err(|e| invalid(400, e))?;
            doc.settings = settings;
        }
        ("POST", Target::Profiles) => {
            let profile = parse_profile(body)?;
            if doc.profile(&profile.id).is_some() {
                return Err(error(409, "review_profile_id_taken"));
            }
            if doc.profiles.iter().filter(|p| !p.built_in).count() >= MAX_PROFILES {
                return Err(error(409, "review_profile_limit"));
            }
            doc.profiles.push(profile);
        }
        ("PUT", Target::Profile(id)) => {
            let profile = parse_profile(body)?;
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
    doc.revision = doc.revision.saturating_add(1);
    let bytes = serde_json::to_vec_pretty(&doc).map_err(|_| unavailable())?;
    atomic(&path, &bytes, None).map_err(|_| unavailable())?;
    Ok(json_response(200, &view(&doc, true)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review_process::DEFAULT_PROFILE_ID;
    use crate::storage::tests::temp_root;

    const SECRET: &str = "0123456789abcdef0123456789abcdef";

    fn http(
        store: &CustomProviderStore,
        method: &str,
        path: &str,
        body: &Value,
        bearer: bool,
    ) -> (u16, Value) {
        use crate::http::{BearerToken, Snapshot, route_with_custom_providers};
        let token = BearerToken::new(SECRET).unwrap();
        let payload = if body.is_null() {
            String::new()
        } else {
            body.to_string()
        };
        let auth = if bearer {
            format!("Authorization: Bearer {SECRET}\r\n")
        } else {
            String::new()
        };
        let raw = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
            payload.len()
        );
        let snap = Snapshot {
            status: &json!({}),
            providers: &json!({}),
        };
        let r = route_with_custom_providers(
            raw.as_bytes(),
            &snap,
            Some(store),
            None,
            None,
            Some(&token),
            chrono::Utc::now(),
        );
        (
            r.status,
            serde_json::from_slice(&r.body).unwrap_or(Value::Null),
        )
    }

    fn call(
        store: &CustomProviderStore,
        method: &str,
        path: &str,
        body: &Value,
        status: u16,
    ) -> Value {
        let (got, value) = http(store, method, path, body, true);
        assert_eq!(got, status, "{method} {path}: {value}");
        value
    }

    #[test]
    fn requires_bearer_and_checks_methods() {
        let store = CustomProviderStore::new(temp_root("review-process-auth"));
        assert_eq!(http(&store, "GET", ROOT, &Value::Null, false).0, 401);
        call(&store, "DELETE", ROOT, &Value::Null, 405);
        call(&store, "GET", PROFILES, &Value::Null, 405);
        call(
            &store,
            "GET",
            "/v1/review-process/profiles/..%2Fx",
            &Value::Null,
            404,
        );
        assert_eq!(Target::parse("/v1/review-process/profiles/a/b"), None);
    }

    #[test]
    fn toggle_edit_create_delete_and_reset_round_trip() {
        let store = CustomProviderStore::new(temp_root("review-process-crud"));
        let empty = Value::Null;
        let initial = call(&store, "GET", ROOT, &empty, 200);
        assert_eq!(initial["enabled"], false);
        assert_eq!(initial["storage"]["persisted"], false);
        assert_eq!(
            initial["resolved"]["plan"]["reason"],
            "review_process_disabled"
        );
        assert_eq!(
            initial["profiles"][0]["reviewers"][0]["model"],
            "gpt-6.3-astra"
        );
        assert_eq!(initial["limits"]["max_weight"], MAX_WEIGHT);
        assert_eq!(initial["enabled_weights"][DEFAULT_PROFILE_ID], 3.25);

        // Global on/off plus a per-scope override.
        let on = json!({"enabled": true, "default_profile": DEFAULT_PROFILE_ID,
                        "scope_overrides": {"pr_low_risk": {"enabled": false}}});
        let doc = call(&store, "PUT", ROOT, &on, 200);
        assert_eq!(doc["revision"], 1);
        assert_eq!(doc["resolved"]["plan"]["profile_id"], DEFAULT_PROFILE_ID);
        assert_eq!(doc["resolved"]["pr_low_risk"]["reason"], "scope_disabled");
        let mut bad = on.clone();
        bad["default_profile"] = json!("missing");
        let err = call(&store, "PUT", ROOT, &bad, 400);
        assert_eq!(err["error"]["field"], "default_profile");

        // Built-in profiles are editable; client cannot flip built_in.
        let one = format!("{PROFILE_PREFIX}{DEFAULT_PROFILE_ID}");
        let mut seed = doc["profiles"][0].clone();
        seed["quorum_required"] = json!(3);
        seed["reviewers"][2]["weight"] = json!(2.5);
        seed["built_in"] = json!(false);
        let edited = call(&store, "PUT", &one, &seed, 200);
        assert_eq!(edited["profiles"][0]["quorum_required"], 3);
        assert_eq!(edited["profiles"][0]["built_in"], true);
        seed["reviewers"][0]["enabled"] = json!(false);
        let err = call(&store, "PUT", &one, &seed, 400);
        assert_eq!(err["error"]["field"], "quorum_required");

        // Custom profiles can be created, pinned to a scope, then deleted.
        let mut custom = doc["profiles"][0].clone();
        custom["id"] = json!("fast-pair");
        custom["name"] = json!("Fast pair");
        custom["blind_mode"] = json!(false);
        custom["quorum_required"] = json!(1);
        custom["scopes"] = json!(["hotfix"]);
        call(&store, "POST", PROFILES, &custom, 200);
        call(&store, "POST", PROFILES, &custom, 409);
        let mut pinned = on.clone();
        pinned["scope_overrides"]["release"] = json!({"enabled": true, "profile_id": "fast-pair"});
        let doc = call(&store, "PUT", ROOT, &pinned, 200);
        assert_eq!(doc["resolved"]["release"]["profile_id"], "fast-pair");
        assert_eq!(doc["resolved"]["hotfix"]["profile_id"], "fast-pair");
        let custom_path = format!("{PROFILE_PREFIX}fast-pair");
        call(&store, "PUT", &one, &custom, 400);
        call(&store, "DELETE", &custom_path, &empty, 409);
        call(&store, "PUT", ROOT, &on, 200);
        let doc = call(&store, "DELETE", &custom_path, &empty, 200);
        assert_eq!(doc["profiles"].as_array().unwrap().len(), 1);
        call(&store, "DELETE", &custom_path, &empty, 404);

        // Deleting a built-in resets it to the seed.
        let reset = call(&store, "DELETE", &one, &empty, 200);
        assert_eq!(reset["profiles"], initial["profiles"]);
        assert_eq!(reset["storage"]["persisted"], true);

        // What GET shows is what is on disk.
        let disk: Value =
            serde_json::from_slice(&std::fs::read(store.state_dir().join(FILE)).unwrap()).unwrap();
        let again = call(&store, "GET", ROOT, &empty, 200);
        assert_eq!(disk["revision"], again["revision"]);
        assert_eq!(disk["profiles"], again["profiles"]);
        assert_eq!(disk["schema_version"], SCHEMA_VERSION);
    }

    #[test]
    fn rejects_bad_bodies_and_unknown_schema() {
        let store = CustomProviderStore::new(temp_root("review-process-bad"));
        let mut custom = json!(seeded_profiles()[0]);
        custom["id"] = json!("x");
        custom["unknown"] = json!(0);
        call(&store, "POST", PROFILES, &custom, 400);
        assert_eq!(
            respond(
                Some(&store),
                "POST",
                Target::Profiles,
                &vec![b' '; MAX_BODY_BYTES + 1]
            )
            .status,
            413
        );
        let mut future = json!(default_document());
        future["schema_version"] = json!(SCHEMA_VERSION + 1);
        std::fs::create_dir_all(store.state_dir()).unwrap();
        std::fs::write(store.state_dir().join(FILE), future.to_string()).unwrap();
        let (status, value) = http(&store, "GET", ROOT, &Value::Null, true);
        assert_eq!(
            (status, value["error"]["code"].as_str()),
            (503, Some("review_process_schema_unsupported"))
        );
        assert_eq!(respond(None, "GET", Target::Root, b"").status, 503);
    }
}
