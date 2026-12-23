//! The published schema is also the runtime field registry.
use crate::{
    http::{Head, Response, error, json_response, parse_json_body_with_limit},
    storage::{
        atomic, ensure_dir_no_reparse, lock, read, regular_exists_no_follow, verify_dir_no_reparse,
    },
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::OpenOptions,
    io::{self, Read},
    path::Path,
    sync::LazyLock,
};
pub(crate) const LIMIT: usize = 65536;
pub(crate) const VERIFY_LIMIT: usize = 4096;
/// Largest binary hashed for an `expected_sha256` check.
const MAX_CORE_HASH_BYTES: u64 = 512 * 1024 * 1024;
const MAX: usize = 64;
static SCHEMA: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../../docs/custom-core.schema.json")).unwrap()
});
const TEMPLATE: &str = include_str!("../../../../docs/custom-core-template.md");
const ID: &str = "^user-[a-z0-9]+(-[a-z0-9]+)*$";
const TARGET: &str = "^([A-Za-z0-9][A-Za-z0-9_.:/-]*)?$";

pub(crate) fn suffix(path: &str) -> Option<&str> {
    let tail = path.strip_prefix("/v1/cores")?;
    if tail.is_empty() {
        Some("")
    } else {
        tail.strip_prefix('/')
    }
}
fn template() -> Value {
    json!({"version":1,"template":TEMPLATE,"schema":*SCHEMA,"examples":SCHEMA["examples"],"max_cores":MAX,"max_body_bytes":LIMIT})
}
fn preset() -> Value {
    let mut v = SCHEMA["examples"][0].clone();
    v["id"] = json!("review");
    v
}
pub(crate) fn valid_slug(s: &str) -> bool {
    if s.len() > SCHEMA["properties"]["id"]["maxLength"].as_u64().unwrap() as usize {
        return false;
    }
    s.strip_prefix("user-").is_some_and(|tail| {
        tail.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
    })
}
fn valid(v: &Value) -> bool {
    let fields = SCHEMA["properties"].as_object().unwrap();
    v.as_object().is_some_and(|obj| obj.len() == fields.len())
        && fields.iter().all(|(k, f)| {
            let val = &v[k];
            if f["type"] == "boolean" {
                return val.is_boolean();
            }
            let Some(s) = val.as_str() else { return false };
            let n = s.chars().count() as u64;
            n >= f["minLength"].as_u64().unwrap_or(0)
                && n <= f["maxLength"].as_u64().unwrap_or(u64::MAX)
                && f["enum"].as_array().is_none_or(|a| a.contains(val))
                && match f["pattern"].as_str() {
                    None => true,
                    Some(ID) => valid_slug(s),
                    Some(TARGET) => {
                        s.is_empty()
                            || (s.as_bytes()[0].is_ascii_alphanumeric()
                                && s.bytes()
                                    .all(|b| b.is_ascii_alphanumeric() || b"_.:/-".contains(&b)))
                    }
                    _ => false,
                }
        })
}
fn load(dir: &Path) -> Option<Vec<Value>> {
    verify_dir_no_reparse(dir).ok()?;
    let path = dir.join("custom-cores.json");
    if !regular_exists_no_follow(&path).ok()? {
        return Some(vec![]);
    }
    let rows: Vec<Value> = serde_json::from_slice(&read(&path, MAX * LIMIT + 1024).ok()?).ok()?;
    (rows.len() <= MAX
        && rows
            .iter()
            .enumerate()
            .all(|(i, r)| valid(r) && !rows[..i].iter().any(|a| a["id"] == r["id"])))
    .then_some(rows)
}
pub(crate) fn respond(h: &Head<'_>, dir: Option<&Path>) -> Response {
    let path = suffix(h.path).unwrap_or("");
    if h.query.is_some() {
        return error(400, "invalid_query");
    }
    if h.method == "GET" && path == "template" {
        return json_response(200, &template());
    }
    if h.method == "POST" && path == "verify" {
        return verify_endpoint(h.body);
    }
    let unavailable = || error(503, "cores_unavailable");
    let Some(dir) = dir else { return unavailable() };
    if ensure_dir_no_reparse(dir).is_err() {
        return unavailable();
    }
    let Ok(Some(_guard)) = lock(&dir.join("custom-cores.lock")) else {
        return unavailable();
    };
    let Some(mut rows) = load(dir) else {
        return unavailable();
    };
    if h.method == "GET" && path.is_empty() {
        return json_response(200, &json!({"items":rows,"presets":[preset()]}));
    }
    let bad = || error(400, "invalid_core");
    let id = path.strip_suffix("/duplicate").unwrap_or(path);
    let pos = rows.iter().position(|v| v["id"] == id);
    let result = if h.method == "DELETE" {
        if path != id || !h.body.is_empty() {
            return bad();
        }
        let Some(i) = pos else {
            return error(404, "core_not_found");
        };
        rows.remove(i)
    } else {
        let patch: Value = match parse_json_body_with_limit(h.body, LIMIT) {
            Ok(v) => v,
            Err(e) => return e,
        };
        let Some(obj) = patch.as_object() else {
            return bad();
        };
        let mut item = match h.method {
            "POST" if path.is_empty() => json!({}),
            "POST" if path != id && id == "review" => preset(),
            "POST" if path != id && pos.is_some() => rows[pos.unwrap()].clone(),
            "PATCH" if path == id && pos.is_some() && obj.get("id").is_none_or(|v| v == id) => {
                rows[pos.unwrap()].clone()
            }
            _ => return error(404, "core_not_found"),
        };
        item.as_object_mut().unwrap().extend(obj.clone());
        if !valid(&item) {
            return bad();
        }
        if h.method == "PATCH" {
            rows[pos.unwrap()] = item.clone()
        } else {
            if rows.len() >= MAX || rows.iter().any(|v| v["id"] == item["id"]) {
                return error(409, "core_conflict");
            }
            rows.push(item.clone())
        }
        item
    };
    let bytes = serde_json::to_vec(&rows).unwrap();
    if bytes.len() > MAX * LIMIT || atomic(&dir.join("custom-cores.json"), &bytes, None).is_err() {
        return unavailable();
    }
    json_response(200, &json!({"core":result}))
}
fn local_endpoint(path: &Path) -> bool {
    if !path.is_absolute()
        || path.components().any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return false;
    }
    // drive_type rejects non-disk prefixes before calling Windows. Exclude mapped drives.
    #[cfg(windows)]
    if !matches!(crate::volume::drive_type(path), 2 | 3 | 5 | 6) {
        return false;
    }
    crate::storage::verify_parent_no_reparse(path).is_ok()
}

/// Checks a local core endpoint without running it: an absolute binary path must be an
/// executable regular file, and a `unix://` socket must accept a connection. An optional
/// `expected_sha256` also compares the binary's content.
fn verify_endpoint(body: &[u8]) -> Response {
    let bad = || error(400, "invalid_endpoint");
    let patch: Value = match parse_json_body_with_limit(body, VERIFY_LIMIT) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let known = |o: &&serde_json::Map<String, Value>| {
        o.keys().all(|k| matches!(k.as_str(), "endpoint" | "expected_sha256"))
    };
    let Some(request) = patch.as_object().filter(known) else {
        return bad();
    };
    let Some(endpoint) = request.get("endpoint").and_then(Value::as_str) else {
        return bad();
    };
    let expected = match request.get("expected_sha256").map(Value::as_str) {
        None => None,
        Some(Some(digest)) if is_sha256(digest) => Some(digest),
        Some(_) => return error(400, "invalid_expected_sha256"),
    };
    if endpoint.is_empty()
        || endpoint.len() > 1024
        || endpoint
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return bad();
    }
    let (kind, raw) = match endpoint.strip_prefix("unix://") {
        Some(rest) => ("unix_socket", rest),
        None => ("binary", endpoint),
    };
    if kind == "unix_socket" && expected.is_some() {
        return error(400, "digest_needs_binary");
    }
    if raw.starts_with("//")
        || (raw.starts_with(r"\\") && !raw.starts_with(r"\\?\"))
        || raw.ends_with(['/', '\\']) {
        return bad();
    }
    let path = Path::new(raw);
    let mut checks = Vec::new();
    let mut step = |name: &str, ok: bool| {
        checks.push(json!({"check": name, "ok": ok}));
        ok
    };
    if kind == "unix_socket" && !cfg!(unix) {
        if !raw.starts_with('/') {
            return bad();
        }
        step("platform_supports_unix_sockets", false);
    } else if !local_endpoint(path) {
        return bad();
    } else if let Ok(meta) = std::fs::symlink_metadata(path).map_err(|_| step("exists", false)) {
        if crate::storage::is_reparse_or_symlink(&meta) {
            return bad();
        }
        step("exists", true);
        if kind == "binary" {
            let regular = step("regular_file", meta.is_file());
            let _ = regular && step("executable", executable(path, &meta));
            if let Some(expected) = expected.filter(|_| regular) {
                checks.push(digest_check(path, expected, MAX_CORE_HASH_BYTES));
            }
        } else {
            let _ = step("socket", is_socket(&meta))
                && step("accepts_connection", socket_connects(path));
        }
    }
    let ok = checks.iter().all(|c| c["ok"] == true);
    json_response(
        200,
        &json!({"ok": ok, "kind": kind, "executed": false, "checks": checks}),
    )
}
fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
/// Hash through one no-follow handle, so the bytes come from a single opened file.
fn digest_check(path: &Path, expected: &str, limit: u64) -> Value {
    let hash = || -> io::Result<Option<String>> {
        let (file, meta) = crate::storage::regular(path, OpenOptions::new().read(true))?;
        if meta.len() > limit {
            return Ok(None);
        }
        let mut hasher = Sha256::new();
        // The file can grow after the size check, so the read is capped too.
        let copied = io::copy(&mut file.take(limit + 1), &mut hasher)?;
        Ok((copied <= limit).then(|| hex::encode(hasher.finalize())))
    };
    let reason = match hash() {
        Ok(Some(actual)) if actual == expected => return json!({"check": "sha256", "ok": true}),
        Ok(Some(_)) => "mismatch",
        Ok(None) => "too_large",
        Err(_) => "unreadable",
    };
    json!({"check": "sha256", "ok": false, "reason": reason})
}
#[cfg(unix)]
fn executable(_: &Path, meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}
#[cfg(not(unix))]
fn executable(path: &Path, _: &std::fs::Metadata) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| ["exe", "com", "bat", "cmd"].contains(&e.to_ascii_lowercase().as_str()))
}
#[cfg(unix)]
fn is_socket(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::FileTypeExt;
    meta.file_type().is_socket()
}
#[cfg(not(unix))]
fn is_socket(_: &std::fs::Metadata) -> bool {
    false
}
#[cfg(unix)]
fn socket_connects(path: &Path) -> bool {
    std::os::unix::net::UnixStream::connect(path).is_ok()
}
#[cfg(not(unix))]
fn socket_connects(_: &Path) -> bool {
    false
}
pub(crate) fn verified(reply: &str) -> bool {
    let reply = reply
        .strip_prefix('[')
        .and_then(|s| s.split_once("] "))
        .map_or(reply, |(_, text)| text);
    reply.lines().any(|l| {
        l.strip_prefix("Evidence:")
            .is_some_and(|s| !s.trim().is_empty())
    })
}
pub(crate) fn apply(
    dir: Option<&Path>,
    id: &str,
    prompt: &mut String,
    provider: &mut Option<String>,
    model: &mut Option<String>,
    interactive: bool,
) -> Result<bool, &'static str> {
    let v = if id == "review" {
        preset()
    } else {
        dir.and_then(load)
            .and_then(|r| {
                r.into_iter()
                    .find(|v| v["id"] == id && v["enabled"] == true)
            })
            .ok_or("core_unavailable")?
    };
    let field = |k: &str| v[k].as_str().unwrap();
    if !prompt
        .to_lowercase()
        .contains(&field("trigger").to_lowercase())
    {
        return Err("core_trigger_mismatch");
    }
    if !interactive
        && field("provider")
            .to_ascii_lowercase()
            .starts_with("harness:")
    {
        return Err("interactive_harness_required");
    }
    if field("profile") == "local-only" {
        *provider = Some("local".into())
    } else if !field("harness").is_empty() {
        if !interactive {
            return Err("interactive_harness_required");
        }
        *provider = Some(format!("harness:{}", field("harness")));
    } else if !field("provider").is_empty() {
        *provider = Some(field("provider").into())
    }
    if !field("model").is_empty() {
        *model = Some(field("model").into())
    }
    let evidence = field("verification") == "evidence";
    let check = if evidence {
        "Include a line beginning Evidence: followed by supporting evidence."
    } else {
        ""
    };
    *prompt = format!(
        "Core {id} — {}\n{}\n{}\n{check}\n\nTask:\n{prompt}",
        field("name"),
        field("description"),
        field("instructions")
    );
    if prompt.len() > LIMIT {
        return Err("core_prompt_too_long");
    }
    Ok(evidence)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn published_contract_matches_runtime() {
        let spec = template();
        assert!(TEMPLATE.starts_with(&format!("# Custom Core v{}", spec["version"])));
        assert_eq!(
            SCHEMA["$id"],
            format!("urn:orbis:custom-core:{}", spec["version"])
        );
        assert_eq!(spec["template"], TEMPLATE);
        assert_eq!(spec["examples"].as_array().unwrap().len(), 2);
        let fields = &SCHEMA["properties"];
        assert_eq!(fields["id"]["pattern"], ID);
        for key in ["model", "provider", "harness"] {
            assert_eq!(fields[key]["pattern"], TARGET);
        }
        assert_eq!(fields["profile"]["enum"], json!(["inherit", "local-only"]));
        assert_eq!(fields["verification"]["enum"], json!(["none", "evidence"]));
        assert_eq!(SCHEMA["additionalProperties"], false);
        assert_eq!(
            SCHEMA["required"],
            json!([
                "id",
                "name",
                "description",
                "instructions",
                "model",
                "provider",
                "harness",
                "trigger",
                "profile",
                "verification",
                "enabled"
            ])
        );
        assert_eq!(
            fields.as_object().unwrap().len(),
            SCHEMA["required"].as_array().unwrap().len()
        );
        for ex in spec["examples"].as_array().unwrap() {
            assert!(valid(ex));
            for k in SCHEMA["required"].as_array().unwrap() {
                let key = k.as_str().unwrap();
                let f = &fields[key];
                assert!(f["description"].is_string());
                let mut v = ex.clone();
                v.as_object_mut().unwrap().remove(key);
                assert!(!valid(&v));
                if let Some(n) = f["maxLength"].as_u64() {
                    v[key] = json!("a".repeat(n as usize + 1));
                    assert!(!valid(&v));
                }
            }
        }
        for id in [
            "user-",
            "user--bad",
            "review",
            "user-x/",
            "user-X",
            "user-x-",
        ] {
            assert!(!valid_slug(id))
        }
        assert!(!verified("Evidence:   "));
        assert!(verified("Result\nEvidence: checked"));
    }
    fn verify_body(endpoint: &str) -> Value {
        let body = serde_json::to_vec(&json!({ "endpoint": endpoint })).unwrap();
        let res = verify_endpoint(&body);
        assert_eq!(res.status, 200);
        serde_json::from_slice(&res.body).unwrap()
    }
    #[test]
    fn verify_refuses_network_device_and_redirected_paths() {
        let fixture = crate::storage::tests::RedirectFixture::new("core-redirect");
        for endpoint in [
            r"\\host\share\core.exe",
            r"\\?\UNC\host\share\core.exe",
            r"\\.\pipe\core",
            r"\\?\GLOBALROOT\Device\core",
            "//host/share/core",
            "unix:////host/share/socket",
            fixture.link.to_str().unwrap(),
            fixture.link.join("core.exe").to_str().unwrap(),
        ] {
            let body = serde_json::to_vec(&json!({ "endpoint": endpoint })).unwrap();
            assert_eq!(verify_endpoint(&body).status, 400, "{endpoint}");
        }
    }

    #[test]
    fn verify_checks_local_binaries_without_running_them() {
        let dir = crate::storage::tests::temp_root("fw-core-verify");
        let name = if cfg!(unix) { "fw-core" } else { "fw-core.exe" };
        let bin = dir.join(name);
        std::fs::write(&bin, b"#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let ok = verify_body(bin.to_str().unwrap());
        assert_eq!(ok["ok"], true);
        assert_eq!(ok["kind"], "binary");
        assert_eq!(ok["executed"], false);
        assert_eq!(ok["checks"].as_array().unwrap().len(), 3);
        let missing = verify_body(dir.join("absent").to_str().unwrap());
        assert_eq!(missing["ok"], false);
        assert_eq!(missing["checks"], json!([{"check": "exists", "ok": false}]));
        let folder = verify_body(dir.to_str().unwrap());
        assert_eq!(
            folder["checks"][1],
            json!({"check": "regular_file", "ok": false})
        );
        let sock = verify_body("unix:///definitely/not/a/fw.sock");
        assert_eq!(sock["ok"], false);
        assert_eq!(sock["kind"], "unix_socket");
        for body in [
            json!({"endpoint": "relative/fw-core"}),
            json!({"endpoint": "/a/../b"}),
            json!({"endpoint": "/a b"}),
            json!({"endpoint": ""}),
            json!({"endpoint": 7}),
            json!({"endpoint": "/x", "extra": 1}),
            json!({"expected_sha256": "a".repeat(64)}),
        ] {
            let res = verify_endpoint(&serde_json::to_vec(&body).unwrap());
            assert_eq!(res.status, 400, "{body}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn verify_compares_an_expected_digest() {
        let dir = crate::storage::tests::temp_root("fw-core-digest");
        let bin = dir.join("fw-core.exe");
        std::fs::write(&bin, b"abc").unwrap();
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let verify = |endpoint: &str, digest: Value| {
            let body = json!({"endpoint": endpoint, "expected_sha256": digest});
            let res = verify_endpoint(&serde_json::to_vec(&body).unwrap());
            (res.status, serde_json::from_slice::<Value>(&res.body).unwrap())
        };
        let last = |v: &Value| v["checks"].as_array().unwrap().last().unwrap().clone();
        let path = bin.to_str().unwrap();
        let (status, same) = verify(path, json!(abc));
        assert_eq!((status, last(&same)), (200, json!({"check": "sha256", "ok": true})));
        let (_, other) = verify(path, json!("0".repeat(64)));
        assert_eq!(other["ok"], false);
        assert_eq!(last(&other), json!({"check": "sha256", "ok": false, "reason": "mismatch"}));
        assert!(!other.to_string().contains(abc), "the actual digest is not disclosed");
        let large = json!({"check": "sha256", "ok": false, "reason": "too_large"});
        assert_eq!(digest_check(&bin, abc, 2), large);
        assert_eq!(digest_check(&bin, abc, 3)["ok"], true);
        for digest in [json!(abc.to_uppercase()), json!(&abc[1..]), json!(""), json!(7), Value::Null] {
            let (status, body) = verify(path, digest);
            assert_eq!((status, &body["error"]["code"]), (400, &json!("invalid_expected_sha256")));
        }
        let (status, body) = verify("unix:///tmp/fw.sock", json!(abc));
        assert_eq!((status, &body["error"]["code"]), (400, &json!("digest_needs_binary")));
        let (_, folder) = verify(dir.to_str().unwrap(), json!(abc));
        assert_eq!(last(&folder), json!({"check": "regular_file", "ok": false}));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
