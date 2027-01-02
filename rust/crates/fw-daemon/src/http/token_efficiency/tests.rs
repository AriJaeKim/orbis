use super::*;
use crate::storage::tests::TempDir;
use Resource::{
    EfficiencyApply as Apply, EfficiencyRollback as Rollback, EfficiencyStatus as Status,
};
use std::fs;

mod recovery;
pub(super) use recovery::{after_rename, before_rename};

fn call(home: &TempDir, res: Resource<'_>, body: Value, expected: u16) -> Value {
    let store = store::Store::new(home.path(), |_| None);
    let response = execute(res, body.to_string().as_bytes(), &store).unwrap_or_else(|e| e);
    let result: Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(response.status, expected, "{result}");
    assert!(!result.to_string().contains("PRIVATE"));
    result
}

fn fixture() -> TempDir {
    let dir = TempDir::new("token-efficiency");
    for (file, data) in [
        (
            ".claude/settings.json",
            r#"{"env":{"ENABLE_TOOL_SEARCH":"false","OTHER":"PRIVATE"},"extra":[1]}"#,
        ),
        (
            ".codex/config.toml",
            "# hello\nmodel_reasoning_effort = 'high' # user\n[other]\nkey = 'PRIVATE'\n",
        ),
        (".gemini/settings.json", r#"{"auth":"PRIVATE"}"#),
    ] {
        let path = dir.path().join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }
    dir
}

#[test]
fn preview_apply_idempotence_and_byte_exact_restore() {
    let home = fixture();
    let paths = [
        ".claude/settings.json",
        ".codex/config.toml",
        ".gemini/settings.json",
    ];
    let snapshot = || paths.map(|name| fs::read_to_string(home.path().join(name)).unwrap());
    let original = snapshot();
    let status = call(&home, Status, Value::Null, 200);
    assert!(status["rtk_available"].is_boolean());
    let rows = &status["providers"];
    assert_eq!(rows[0]["drift"], "drifted");
    assert_eq!(rows[0]["current"]["enable_tool_search"], false);
    assert_eq!(rows[1]["recommended"]["tool_output_token_limit"], 10000);
    assert_eq!(rows[2]["drift"], "aligned");
    let mut request = json!({"providers":["claude","codex","gemini"],"dry_run":true});
    let preview = call(&home, Apply, request.clone(), 200);
    assert_eq!(snapshot(), original);
    assert!(!home.path().join(".fleet-watch").exists());
    request["dry_run"] = json!(false);
    let report = call(&home, Apply, request.clone(), 200);
    let [claude, codex, gemini] = snapshot();
    assert_eq!(gemini, original[2]);
    assert!(
        codex.contains("# hello")
            && codex.contains("# user")
            && codex.contains("[other]\nkey = 'PRIVATE'")
    );
    let c: Value = serde_json::from_str(&claude).unwrap();
    assert_eq!(c["env"]["OTHER"], "PRIVATE");
    assert_eq!(c["extra"], json!([1]));
    assert_eq!(c["env"]["CLAUDE_CODE_AUTO_COMPACT_WINDOW"], "175000");
    assert_eq!(c["env"]["MAX_MCP_OUTPUT_TOKENS"], "12000");
    let again = call(&home, Apply, request, 200);
    let status = call(&home, Status, Value::Null, 200);
    for (i, provider) in ["claude", "codex"].into_iter().enumerate() {
        let change = &report["changes"][i];
        assert_eq!(change["diff"], preview["changes"][i]["diff"]);
        assert_eq!(change["diff"].as_array().unwrap().len(), 3);
        assert_eq!(status["providers"][i]["backups"][0], change["backup_id"]);
        assert_eq!(status["providers"][i]["drift"], "aligned");
        assert!(again["changes"][i]["backup_id"].is_null());
        let mut rollback = json!({"provider":provider});
        if i == 0 {
            rollback["backup_id"] = change["backup_id"].clone();
        }
        call(&home, Rollback, rollback, 200);
    }
    assert_eq!(snapshot(), original);
}

#[test]
fn missing_and_custom_values_round_trip_without_losing_later_edits() {
    let home = TempDir::new("token-efficiency");
    let status = call(&home, Status, Value::Null, 200);
    assert_eq!(status["providers"][0]["drift"], "missing_file");
    let req = json!({"providers":["claude","codex"],"dry_run":false,
        "claude":{"enable_tool_search":false,"auto_compact_window":50000,"max_mcp_output_tokens":100000},
        "codex":{"model_auto_compact_token_limit":500000,"tool_output_token_limit":1000,"model_reasoning_effort":"xhigh"}});
    call(&home, Apply, req, 200);
    let status = call(&home, Status, Value::Null, 200);
    assert_eq!(
        status["providers"][0]["current"]["enable_tool_search"],
        false
    );
    assert_eq!(
        status["providers"][1]["current"]["model_reasoning_effort"],
        "xhigh"
    );
    call(&home, Rollback, json!({"provider":"codex"}), 200);
    assert!(!home.path().join(".codex/config.toml").exists());
    let path = home.path().join(".claude/settings.json");
    fs::write(&path, "{}").unwrap();
    call(&home, Rollback, json!({"provider":"claude"}), 409);
    assert_eq!(fs::read(path).unwrap(), b"{}");
}

#[test]
fn malformed_and_out_of_range_fail_before_writing() {
    let home = fixture();
    let req = json!({"providers":["claude","codex"],"dry_run":false});
    for extra in [
        json!({"providers":[]}),
        json!({"providers":["claude","claude"]}),
        json!({"providers":["bad"]}),
        json!({"dry_run":null}),
        json!({"extra":true}),
        json!({"claude":{"auto_compact_window":49999}}),
        json!({"claude":{"max_mcp_output_tokens":100001}}),
        json!({"claude":{"enable_tool_search":"true"}}),
        json!({"claude":[]}),
        json!({"codex":{"tool_output_token_limit":999}}),
        json!({"codex":{"model_auto_compact_token_limit":500001}}),
        json!({"codex":{"model_reasoning_effort":"max"}}),
        json!({"codex":{"extra":true}}),
    ] {
        let mut body = req.clone();
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        call(&home, Apply, body, 400);
    }
    fs::write(home.path().join(".codex/config.toml"), "[bad PRIVATE").unwrap();
    call(&home, Apply, req, 409);
    assert_eq!(
        call(&home, Status, Value::Null, 200)["providers"][0]["backups"],
        json!([])
    );
}

#[test]
fn traversal_cross_provider_and_tampering_are_rejected() {
    let home = fixture();
    let report = call(
        &home,
        Apply,
        json!({"providers":["claude"],"dry_run":false}),
        200,
    );
    let id = report["changes"][0]["backup_id"].as_str().unwrap();
    for bad in [
        id,
        "../config",
        r"..\config",
        "C:/temp",
        "",
        "claude-0-0-config",
    ] {
        call(
            &home,
            Rollback,
            json!({"provider":"codex","backup_id":bad}),
            400,
        );
    }
    fs::write(
        home.path()
            .join(".fleet-watch/backups/token-efficiency")
            .join(id),
        "{}",
    )
    .unwrap();
    call(
        &home,
        Rollback,
        json!({"provider":"claude","backup_id":id}),
        409,
    );
}

#[test]
fn redirected_backup_directory_is_refused() {
    let home = fixture();
    let outside = TempDir::new("efficiency-outside");
    fs::create_dir(home.path().join(".fleet-watch")).unwrap();
    let _guard = storage::tests::RedirectGuard::new(
        home.path().join(".fleet-watch").join("backups"),
        outside.path(),
    );
    call(
        &home,
        Apply,
        json!({"providers":["codex"],"dry_run":false}),
        409,
    );
    assert!(!outside.path().join("token-efficiency").exists());
}

#[test]
fn provider_overrides_isolate_backup_history_and_reject_relative_homes() {
    let home = fixture();
    let other = TempDir::new("efficiency-overrides");
    let store = store::Store::new(home.path(), |key| match key {
        "CLAUDE_CONFIG_DIR" => Some(other.path().join("custom-claude").into_os_string()),
        "CODEX_HOME" => Some(other.path().join("custom-codex").into_os_string()),
        _ => None,
    });
    let request = br#"{"providers":["claude","codex"],"dry_run":false}"#;
    let result = execute(Apply, request, &store).unwrap_or_else(|e| e);
    assert_eq!(
        result.status,
        200,
        "{}",
        String::from_utf8_lossy(&result.body)
    );
    let changes: Value = serde_json::from_slice(&result.body).unwrap();
    let status = call(&home, Status, Value::Null, 200);
    for (i, (provider, path)) in [
        ("claude", "custom-claude/settings.json"),
        ("codex", "custom-codex/config.toml"),
    ]
    .into_iter()
    .enumerate()
    {
        let path = other.path().join(path);
        assert!(path.exists());
        assert_eq!(status["providers"][i]["backups"], json!([]));
        assert_eq!(status["providers"][i]["drift"], "drifted");
        let req = json!({"provider":provider,"backup_id":changes["changes"][i]["backup_id"]});
        call(&home, Rollback, req.clone(), 404);
        assert!(execute(Rollback, req.to_string().as_bytes(), &store).is_ok());
        assert!(!path.exists());
    }
    let invalid = store::Store::new(home.path(), |_| Some("relative".into()));
    assert_eq!(execute(Apply, request, &invalid).err().unwrap().status, 409);
}

#[test]
fn bom_and_nested_duplicate_keys_are_refused_before_writing() {
    let home = fixture();
    for (provider, file, bytes) in [
        ("claude", ".claude/settings.json", "\u{feff}{}"),
        (
            "claude",
            ".claude/settings.json",
            r#"{"env":{"OTHER":"PRIVATE","OTHER":"new"}}"#,
        ),
        ("codex", ".codex/config.toml", "\u{feff}model = 'PRIVATE'"),
    ] {
        let path = home.path().join(file);
        fs::write(&path, bytes).unwrap();
        call(
            &home,
            Apply,
            json!({"providers":[provider],"dry_run":false}),
            409,
        );
        assert_eq!(fs::read(path).unwrap(), bytes.as_bytes());
    }
}

#[test]
fn target_symlink_or_reparse_point_is_rejected() {
    let home = TempDir::new("efficiency-link");
    let path = home.path().join(".claude").join("settings.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let outside = TempDir::new("efficiency-outside");
    let target = outside.path().join("target");
    fs::write(&target, "{}").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target, &path).unwrap();
    #[cfg(windows)]
    let _guard = match std::os::windows::fs::symlink_file(&target, &path) {
        Ok(()) => None,
        Err(e) if e.raw_os_error() == Some(1314) => Some(storage::tests::RedirectGuard::new(
            path,
            outside.path(),
        )),
        Err(e) => panic!("{e}"),
    };
    call(
        &home,
        Apply,
        json!({"providers":["claude"],"dry_run":false}),
        409,
    );
    assert_eq!(fs::read(target).unwrap(), b"{}");
}

#[test]
fn claude_inspect_rejects_signed_or_out_of_range_auto_and_token_strings() {
    let home = TempDir::new("token-efficiency-claude-parse");
    let path = home.path().join(".claude/settings.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    for (raw, expected) in [
        ("auto:+5", json!("invalid")),
        ("auto:101", json!("invalid")),
        ("auto:255", json!("invalid")),
        ("auto:", json!("invalid")),
        ("PRIVATE-TOKEN", json!("invalid")),
        ("auto:0", json!("auto:0")),
        ("auto:100", json!("auto:100")),
    ] {
        fs::write(
            &path,
            json!({"env":{"ENABLE_TOOL_SEARCH":raw,"MAX_MCP_OUTPUT_TOKENS":"+12000","CLAUDE_CODE_AUTO_COMPACT_WINDOW":"-500"}}).to_string(),
        )
        .unwrap();
        let status = call(&home, Status, Value::Null, 200);
        let current = &status["providers"][0]["current"];
        assert_eq!(current["enable_tool_search"], expected, "{raw}");
        assert_eq!(current["max_mcp_output_tokens"], json!("invalid"));
        assert_eq!(current["auto_compact_window"], json!("invalid"));
    }
    fs::write(
        &path,
        json!({"env":{"ENABLE_TOOL_SEARCH":"auto","MAX_MCP_OUTPUT_TOKENS":"12000","CLAUDE_CODE_AUTO_COMPACT_WINDOW":"175000"}}).to_string(),
    )
    .unwrap();
    let status = call(&home, Status, Value::Null, 200);
    let current = &status["providers"][0]["current"];
    assert_eq!(current["enable_tool_search"], json!("auto"));
    assert_eq!(current["max_mcp_output_tokens"], json!(12000));
    assert_eq!(current["auto_compact_window"], json!(175000));
}

#[test]
fn codex_inspect_redacts_invalid_effort_and_rejects_non_value_items() {
    let home = TempDir::new("token-efficiency-codex-parse");
    let path = home.path().join(".codex/config.toml");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        &path,
        "model_reasoning_effort = 'PRIVATE_EFFORT'\ntool_output_token_limit = 'not-an-int'\n",
    )
    .unwrap();
    let status = call(&home, Status, Value::Null, 200);
    let current = &status["providers"][1]["current"];
    assert_eq!(current["model_reasoning_effort"], json!("invalid"));
    assert_eq!(current["tool_output_token_limit"], json!("invalid"));

    for bad in [
        b"model_reasoning_effort = ['high']\n".as_slice(),
        b"model_reasoning_effort = { level = 'high' }\n".as_slice(),
        &[0xff, 0xfe],
    ] {
        fs::write(&path, bad).unwrap();
        let status = call(&home, Status, Value::Null, 200);
        assert_eq!(status["providers"][1]["error"], json!("config_unavailable"));
        call(
            &home,
            Apply,
            json!({"providers":["codex"],"dry_run":false}),
            409,
        );
        assert_eq!(fs::read(&path).unwrap(), bad);
    }
}
