//! Local pack manifests. Bindings are inert data, never dispatched on import.
use crate::{
    http::{Response, error, json_response, parse_json_body_with_limit},
    provider_ingest::CustomProviderStore,
    storage::{atomic, ensure_dir_no_reparse, read, regular_exists_no_follow},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Mutex;

const FILE: &str = "polymath-packs.json";
static LOCK: Mutex<()> = Mutex::new(());
const MAX_CUSTOM: usize = 64;
const MAX_ID: usize = 64;
const MAX_LABEL: usize = 128;
const MAX_ITEMS: usize = 32;
const MAX_TEXT: usize = 4096;
pub(crate) const MAX_BODY_BYTES: usize = 64 * 1024;
const MAX_FILE_BYTES: usize = (MAX_CUSTOM + STARTERS.len()) * (MAX_BODY_BYTES + 1) + 2;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pack {
    id: String,
    name: String,
    domain: String,
    version: String,
    description: String,
    assets: Vec<Asset>,
    connectors: Vec<Connector>,
    custom_cores: Vec<String>,
    workflow_presets: Vec<String>,
    enabled: bool,
    built_in: bool,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Asset {
    kind: AssetKind,
    content: String,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum AssetKind {
    Template,
    Prompt,
    Reference,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Connector {
    kind: Binding,
    target: String,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Binding {
    App,
    DesktopCommand,
    Mcp,
    Uri,
}

pub(crate) fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_ID
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}
fn text(s: &str, max: usize) -> bool {
    !s.trim().is_empty() && s.len() <= max && !s.contains('\0')
}

impl Pack {
    fn valid(&self) -> bool {
        valid_id(&self.id)
            && text(&self.name, MAX_LABEL)
            && text(&self.domain, MAX_LABEL)
            && self.version.len() <= MAX_LABEL
            && semver::Version::parse(&self.version).is_ok()
            && text(&self.description, MAX_TEXT)
            && [
                self.assets.len(),
                self.connectors.len(),
                self.custom_cores.len(),
                self.workflow_presets.len(),
            ]
            .into_iter()
            .all(|n| n <= MAX_ITEMS)
            && self.assets.iter().all(|a| text(&a.content, MAX_TEXT))
            && self
                .connectors
                .iter()
                .all(|c| text(&c.target, MAX_TEXT) && !c.target.chars().any(char::is_control))
            && self
                .custom_cores
                .iter()
                .chain(&self.workflow_presets)
                .all(|s| text(s, MAX_TEXT))
            && self.built_in == STARTERS.iter().any(|s| s.0 == self.id)
    }
}
const STARTERS: [(&str, &str, &str, &str, &str); 5] = [
    (
        "music",
        "Music",
        "Arrange a song from a chord chart.",
        "Key | BPM | Chords | Sections",
        "https://musescore.org/",
    ),
    (
        "math",
        "Math",
        "Derive the result and check it by substitution.",
        "Given | Unknown | Constraints | Proof",
        "https://www.desmos.com/calculator",
    ),
    (
        "science",
        "Science",
        "Design a controlled experiment and identify confounders.",
        "Hypothesis | Controls | Units | Observations",
        "https://www.nature.com/",
    ),
    (
        "racing",
        "Racing",
        "Compare clean laps under matched track conditions.",
        "Lap | Sector splits | Tyres | Weather",
        "https://www.fia.com/",
    ),
    (
        "video_games",
        "Video Games",
        "Plan a reproducible playtest for a game mechanic.",
        "Build | Inputs | Expected | Observed",
        "https://docs.godotengine.org/",
    ),
];
fn starters() -> Vec<Pack> {
    STARTERS
        .iter()
        .map(|&(id, name, task, template, url)| Pack {
            id: id.into(),
            name: name.into(),
            domain: id.into(),
            version: "1.0.0".into(),
            description: task.into(),
            assets: vec![
                Asset {
                    kind: AssetKind::Template,
                    content: template.into(),
                },
                Asset {
                    kind: AssetKind::Prompt,
                    content: format!("{task} State assumptions and flag missing inputs."),
                },
                Asset {
                    kind: AssetKind::Reference,
                    content: url.into(),
                },
            ],
            connectors: vec![Connector {
                kind: Binding::Uri,
                target: url.into(),
            }],
            custom_cores: vec![],
            workflow_presets: vec![format!("Collect {template}. {task} Verify the result.")],
            enabled: true,
            built_in: true,
        })
        .collect()
}

pub(crate) fn respond(
    store: Option<&CustomProviderStore>,
    method: &str,
    id: Option<&str>,
    body: &[u8],
) -> Response {
    registry(store, method, id, body).unwrap_or_else(|e| e)
}
fn unavailable() -> Response {
    error(503, "pack_store_unavailable")
}
fn registry(
    store: Option<&CustomProviderStore>,
    method: &str,
    id: Option<&str>,
    body: &[u8],
) -> Result<Response, Response> {
    let dir = store.ok_or_else(unavailable)?.state_dir();
    let _guard = LOCK.lock().map_err(|_| unavailable())?;
    ensure_dir_no_reparse(dir).map_err(|_| unavailable())?;
    let path = dir.join(FILE);
    let mut saved: Vec<Pack> = if regular_exists_no_follow(&path).map_err(|_| unavailable())? {
        let bytes = read(&path, MAX_FILE_BYTES).map_err(|_| unavailable())?;
        serde_json::from_slice(&bytes).map_err(|_| unavailable())?
    } else {
        vec![]
    };
    if saved.len() > MAX_CUSTOM + STARTERS.len()
        || saved.iter().filter(|p| !p.built_in).count() > MAX_CUSTOM
        || saved.iter().enumerate().any(|(i, p)| {
            !p.valid()
                || saved[..i].iter().any(|q| p.id == q.id)
                || serde_json::to_vec(p).unwrap().len() > MAX_BODY_BYTES
        })
    {
        return Err(unavailable());
    }
    let defaults = starters();
    let find = |key: &str| saved.iter().chain(&defaults).find(|p| p.id == key);
    match (method, id) {
        ("GET", None) => {}
        ("POST", Some(key)) => {
            let pack = find(key).ok_or_else(|| error(404, "pack_not_found"))?;
            let mut portable = json!(pack);
            portable["built_in"] = json!(false);
            return Ok(json_response(200, &portable));
        }
        ("DELETE", Some(key)) => {
            find(key).ok_or_else(|| error(404, "pack_not_found"))?;
            saved.retain(|p| p.id != key);
        }
        ("POST", None) | ("PUT", Some(_)) => {
            let pack: Pack = parse_json_body_with_limit(body, MAX_BODY_BYTES)?;
            if id.is_some_and(|key| key != pack.id) {
                return Err(error(400, "pack_id_mismatch"));
            }
            match (id, find(&pack.id)) {
                (None, Some(_)) => return Err(error(409, "pack_id_taken")),
                (Some(_), None) => return Err(error(404, "pack_not_found")),
                _ => {}
            }
            if !pack.valid() {
                return Err(error(400, "invalid_pack"));
            }
            if id.is_none() && saved.iter().filter(|p| !p.built_in).count() >= MAX_CUSTOM {
                return Err(error(409, "pack_limit"));
            }
            saved.retain(|p| p.id != pack.id);
            saved.push(pack);
        }
        _ => return Err(error(405, "method_not_allowed")),
    }
    if method != "GET" {
        let bytes = serde_json::to_vec(&saved).map_err(|_| unavailable())?;
        atomic(&path, &bytes, None).map_err(|_| unavailable())?;
    }
    let mut packs = defaults;
    for p in saved {
        if let Some(slot) = packs.iter_mut().find(|q| q.id == p.id) {
            *slot = p
        } else {
            packs.push(p)
        }
    }
    Ok(json_response(200, &json!({"packs":packs})))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::temp_root;
    use serde_json::Value;
    #[test]
    fn packs_crud_and_portability() {
        let store = CustomProviderStore::new(&temp_root("packs-crud"));
        let call = |method: &str, id: Option<&str>, body: &Value, status| {
            use crate::http::{BearerToken, Snapshot, route_with_custom_providers};
            let secret = "0123456789abcdef0123456789abcdef";
            let token = BearerToken::new(secret).unwrap();
            let path = match (method, id) {
                ("POST", Some(key)) => format!("/v1/packs/{key}/export"),
                (_, Some(key)) => format!("/v1/packs/{key}"),
                _ => "/v1/packs".into(),
            };
            let payload = if body.is_null() {
                String::new()
            } else {
                body.to_string()
            };
            let raw = format!(
                "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\nAuthorization: Bearer {secret}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
                payload.len()
            );
            let snap = Snapshot {
                status: &json!({}),
                providers: &json!({}),
            };
            let r = route_with_custom_providers(
                raw.as_bytes(),
                &snap,
                Some(&store),
                None,
                None,
                Some(&token),
                chrono::Utc::now(),
            );
            assert_eq!(r.status, status, "{}", String::from_utf8_lossy(&r.body));
            serde_json::from_slice::<Value>(&r.body).unwrap()
        };
        let empty = Value::Null;
        let initial = call("GET", None, &empty, 200);
        assert_eq!(initial["packs"].as_array().unwrap().len(), STARTERS.len());
        assert!(starters().iter().all(Pack::valid));
        let mut music = initial["packs"][0].clone();
        music["enabled"] = json!(false);
        call("PUT", Some("math"), &music, 400);
        call("PUT", Some("music"), &music, 200);
        let mut copy = call("POST", Some("music"), &empty, 200);
        assert_eq!(copy["enabled"], false);
        assert_eq!(copy["built_in"], false);
        call("POST", None, &copy, 409);
        copy["id"] = json!("my_music");
        call("POST", None, &copy, 200);
        copy["name"] = json!("Practice");
        call("PUT", Some("my_music"), &copy, 200);
        assert_eq!(call("POST", Some("my_music"), &empty, 200), copy);
        call("DELETE", Some("my_music"), &empty, 200);
        call("POST", Some("my_music"), &empty, 404);
        assert_eq!(call("DELETE", Some("music"), &empty, 200), initial);
    }
    #[test]
    fn packs_reject_bad_imports() {
        let store = CustomProviderStore::new(&temp_root("packs-invalid"));
        let mut pack = json!(starters()[0]);
        pack["id"] = json!("custom");
        pack["built_in"] = json!(false);
        for (k, v) in [
            ("id", json!("../x")),
            ("name", json!(" ")),
            ("version", json!("latest")),
            ("built_in", json!(true)),
            ("assets", json!([{"kind":"script","content":"x"}])),
            ("connectors", json!([{"kind":"app","target":""}])),
            ("custom_cores", json!(vec!["x"; MAX_ITEMS + 1])),
            ("description", json!("x".repeat(MAX_TEXT + 1))),
            ("unknown", json!(0)),
        ] {
            let mut bad = pack.clone();
            bad[k] = v;
            assert_eq!(
                respond(
                    Some(&store),
                    "POST",
                    None,
                    &serde_json::to_vec(&bad).unwrap()
                )
                .status,
                400,
                "{k}"
            );
        }
        assert_eq!(
            respond(Some(&store), "POST", None, &vec![0; MAX_BODY_BYTES + 1]).status,
            413
        );
    }
}
