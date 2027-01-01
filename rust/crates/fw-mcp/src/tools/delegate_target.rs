//! `target_node` for `delegate_task`: run the task here, let the daemon choose, or hand a
//! read-only task to one named linked computer.
//!
//! These checks give a clear message early. The daemon repeats them and also checks the link,
//! the shared project, the model and both computers' permissions.
#![forbid(unsafe_code)]

use super::BadArguments;
use serde_json::{json, Map, Value};

/// Longest DNS name.
const MAX_HOST_BYTES: usize = 253;
/// Arguments that only make sense on this computer, or that a linked computer refuses.
const LOCAL_ONLY: [&str; 7] =
    ["worktree", "batch_group_id", "batch_size", "items", "sections", "output_schema", "text_only"];
/// Task kinds that change files, so they need a worktree here.
const EDITING_KINDS: [&str; 3] = ["implementation", "fix", "mechanical"];

pub(super) fn schema_properties() -> Value {
    json!({
        "target_node": {
            "type": "string", "minLength": 1, "maxLength": MAX_HOST_BYTES,
            "description": "Where to run: local, auto, or a linked computer's full name. A named computer needs remote_project_id, provider, model \
                and a research, review or verification task_kind. It runs read-only in its own copy, with or without Git."
        },
        "remote_project_id": {
            "type": "string", "minLength": 1, "maxLength": super::delegate_tools::MAX_ID_BYTES,
            "pattern": super::delegate_tools::SAFE_ID_PATTERN,
            "description": "Project ID on the named computer, from its shared projects. Not this computer's ID."
        }
    })
}

/// A full lowercase computer name, as the daemon lists linked computers.
fn linked_name(name: &str) -> bool {
    name.contains('.')
        && !name.ends_with(".localhost")
        && name.len() <= MAX_HOST_BYTES
        && name.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

fn bad(message: &str) -> BadArguments {
    BadArguments(message.to_owned())
}

/// Checks the placement arguments. Returns the fields to forward and whether the task goes to
/// a named computer.
pub(super) fn parse(args: &Map<String, Value>) -> Result<(Map<String, Value>, bool), BadArguments> {
    let text = |key: &str| args.get(key).and_then(Value::as_str);
    let agy = text("provider").is_some_and(|provider| {
        matches!(provider.to_ascii_lowercase().as_str(), "antigravity" | "agy" | "gemini")
    });
    if let Some(model) = text("model").filter(|_| agy) {
        fw_core::direct_cli_runner::validate_agy_model(model).map_err(|err| bad(&err.to_string()))?;
    }
    let mut fields = Map::new();
    let target = match args.get("target_node") {
        None => None,
        Some(Value::String(name)) if matches!(name.as_str(), "auto" | "local") || linked_name(name) => Some(name.as_str()),
        Some(_) => return Err(bad("target_node must be auto, local or a linked computer's full lowercase name")),
    };
    if let Some(name) = target {
        fields.insert("target_node".to_owned(), json!(name));
    }
    let named = target.is_some_and(|name| !matches!(name, "auto" | "local"));
    if !named {
        return match args.get("remote_project_id") {
            Some(_) => Err(bad("remote_project_id needs target_node to name a linked computer")),
            None => Ok((fields, false)),
        };
    }
    match text("remote_project_id") {
        Some(id) if super::delegate_tools::is_safe_id(id) => {
            fields.insert("remote_project_id".to_owned(), json!(id));
        }
        _ => return Err(bad("a named target_node needs a valid remote_project_id")),
    }
    if matches!(text("provider"), None | Some("auto")) || matches!(text("model"), None | Some("auto")) {
        return Err(bad("a named target_node needs an explicit provider and model"));
    }
    if text("task_kind").is_none_or(|kind| EDITING_KINDS.contains(&kind)) {
        return Err(bad("a named target_node needs a task_kind that does not change files"));
    }
    if !matches!(args.get("permission_mode"), None | Some(Value::String(_)))
        || text("permission_mode").is_some_and(|mode| mode != "read_only")
    {
        return Err(bad("a named target_node runs read_only tasks only"));
    }
    if let Some(key) = LOCAL_ONLY.iter().find(|key| args.contains_key(**key)) {
        return Err(BadArguments(format!("{key} cannot be combined with a named target_node")));
    }
    if text("isolation") == Some("worktree") {
        return Err(bad("isolation cannot be combined with a named target_node"));
    }
    Ok((fields, true))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NODE: &str = "pc-b.example.org";

    fn handoff() -> Value {
        json!({"prompt": "p", "target_node": NODE, "remote_project_id": "shared", "provider": "codex",
            "model": "gpt-6.2-sol", "task_kind": "research"})
    }

    fn check(value: &Value) -> Result<(Map<String, Value>, bool), String> {
        parse(value.as_object().unwrap()).map_err(|err| err.0)
    }

    #[test]
    fn reject_bare_agy_aliases_for_local_and_linked_delegation() {
        for provider in ["antigravity", "agy", "gemini"] {
            for mut args in [json!({}), handoff()] {
                args["provider"] = json!(provider);
                for model in ["pro", "flash", "flash_lite", " FLASH ", "pro-high"] {
                    args["model"] = json!(model);
                    assert!(check(&args).unwrap_err().contains("explicit model ID"));
                }
                args["model"] = json!("gemini-4-carbon");
                assert!(check(&args).is_ok());
            }
        }
        assert!(check(&json!({"provider":"antigravity","model":"inherit"})).is_ok());
        assert!(check(&json!({"provider":"codex","model":"pro"})).is_ok());
    }

    #[test]
    fn target_node_accepts_only_known_placements_and_linked_names() {
        assert_eq!(check(&json!({"prompt": "p"})).unwrap(), (Map::new(), false));
        for name in ["auto", "local"] {
            let (fields, named) = check(&json!({"target_node": name})).unwrap();
            assert!(!named && fields["target_node"] == name);
        }
        for name in ["", "pc-b", "PC-B.example.org", "https://pc-b.example.org", "pc-b.example.org:443", "a..b",
            "-a.example.org", "x.localhost", "pc b.example.org"] {
            let mut value = handoff();
            value["target_node"] = json!(name);
            assert!(check(&value).unwrap_err().contains("target_node"), "{name}");
        }
        assert!(check(&json!({"target_node": 1})).is_err());
        for local in [json!({"remote_project_id": "x"}), json!({"target_node": "auto", "remote_project_id": "x"})] {
            assert!(check(&local).unwrap_err().contains("remote_project_id"));
        }
    }

    #[test]
    fn a_named_target_needs_an_explicit_read_only_task() {
        let (fields, named) = check(&handoff()).unwrap();
        assert!(named && fields["target_node"] == NODE && fields["remote_project_id"] == "shared");
        for key in ["remote_project_id", "provider", "model", "task_kind"] {
            let mut value = handoff();
            value.as_object_mut().unwrap().remove(key);
            assert!(check(&value).is_err(), "missing {key}");
        }
        for (key, change) in [
            ("provider", json!("auto")),
            ("model", json!("auto")),
            ("remote_project_id", json!("../x")),
            ("task_kind", json!("implementation")),
            ("task_kind", json!("fix")),
            ("task_kind", json!("mechanical")),
            ("permission_mode", json!("full_access")),
            ("permission_mode", json!("supervised")),
            ("isolation", json!("worktree")),
            ("worktree", json!("C:/work")),
            ("batch_size", json!(2)),
            ("items", json!([])),
            ("output_schema", json!({})),
            ("text_only", json!(true)),
        ] {
            let mut value = handoff();
            value[key] = change;
            assert!(check(&value).is_err(), "{key}");
        }
        let mut value = handoff();
        value["permission_mode"] = json!("read_only");
        value["isolation"] = json!("none");
        assert!(check(&value).unwrap().1);
    }
}
