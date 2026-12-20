use super::*;
use crate::storage::tests::TempDir;
use Resource::{
    EfficiencyApply as Apply, EfficiencyRollback as Rollback, EfficiencyStatus as Status,
};
use std::fs;

fn call(home: &TempDir, res: Resource<'_>, body: Value, expected: u16) -> Value {
    let response = respond(res, None, body.to_string().as_bytes(), Some(home.path()));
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
    assert_eq!(c["env"]["CLAUDE_CODE_AUTO_COMPACT_WINDOW"], "155000");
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
    assert!(!home.path().join(".fleet-watch").exists());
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
