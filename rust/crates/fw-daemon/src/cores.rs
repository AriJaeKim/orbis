//! The published schema is also the runtime field registry.
use crate::{
    http::{Head, Response, error, json_response, parse_json_body_with_limit},
    storage::{
        atomic, ensure_dir_no_reparse, lock, read, regular_exists_no_follow, verify_dir_no_reparse,
    },
};
use serde_json::{Value, json};
use std::{path::Path, sync::LazyLock};
pub(crate) const LIMIT: usize = 65536;
const MAX: usize = 64;
static SCHEMA: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../../docs/custom-core.schema.json")).unwrap()
});
const TEMPLATE: &str = include_str!("../../../../docs/custom-core-template.md");
const ID: &str = "^user-[a-z0-9]+(-[a-z0-9]+)*$";
const TARGET: &str = "^([A-Za-z0-9][A-Za-z0-9_.:/-]*)?$";

pub(crate) fn suffix(path: &str) -> Option<&str> {
    let tail = path
        .strip_prefix("/v1/cores")
        .or_else(|| path.strip_prefix("/api/cores"))?;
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
}
