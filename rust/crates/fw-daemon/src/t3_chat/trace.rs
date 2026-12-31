//! Select only display fields. Never forward the tool payload or task prompt.
use super::*;

const TRACE_CHARS: usize = 16_384;

fn clipped(text: &str) -> String {
    let safe = redact_secrets_only(text);
    match safe.char_indices().nth(TRACE_CHARS) {
        Some((end, _)) => format!("{}?", &safe[..end]),
        None => safe,
    }
}

// Both clocks belong to this turn item. An update time can also be a progress event.
fn elapsed_ms(data: &Value) -> Option<i64> {
    let start = millis(&data["startedAt"])?;
    let end = millis(&data["completedAt"])?;
    end.checked_sub(start).filter(|ms| *ms >= 0)
}

fn project(mut row: Value, data: &Value) -> Value {
    let kind = row["type"].as_str().unwrap_or_default();
    let keys: &[&str] = match kind {
        "command_execution" => &["input", "title"],
        "dynamic_tool" => &["title", "toolName"],
        "file_change" => &["fileName", "title"],
        _ => &["summary", "text", "title"],
    };
    let summary = keys
        .iter()
        .filter_map(|key| data[*key].as_str())
        .map(str::trim)
        .find(|s| !s.is_empty())
        .unwrap_or(kind);
    let command = kind == "command_execution";
    let delegate = kind == "dynamic_tool"
        && matches!(
            data["toolName"].as_str(),
            Some("t3-code.delegate_task" | "t3-code-direct.delegate_task")
        );
    row["summary"] = clipped(summary).into();
    let status = row["status"].as_str();
    let failed = matches!(status, Some("failed" | "error"));
    let completed = status == Some("completed");
    if (failed || completed || matches!(status, Some("interrupted" | "cancelled")))
        && let Some(ms) = elapsed_ms(data)
    {
        row["elapsed_ms"] = ms.into();
    }
    if command && (failed || completed) {
        if let Some(code) = data["exitCode"].as_i64() {
            row["exit_code"] = code.into();
        }
        if let Some(text) = data["output"].as_str().filter(|s| !s.is_empty()) {
            row["output"] = clipped(text).into();
        }
        if failed && let Some(text) = data["stderr"].as_str().filter(|s| !s.is_empty()) {
            row["stderr"] = clipped(text).into();
        }
    }
    if delegate {
        let input = &data["input"];
        for (name, field) in [
            ("task_title", &input["title"]),
            ("model", &input["target"]["model"]),
            ("provider", &input["target"]["providerInstanceId"]),
        ] {
            if let Some(text) = field.as_str() {
                row[name] = redacted_preview(text, MAX_TITLE_CHARS).into();
            }
        }
        let output = &data["output"];
        let parsed = output
            .as_str()
            .and_then(|s| serde_json::from_str::<Value>(s).ok());
        if let Some(child) = parsed.as_ref().unwrap_or(output)["childThreadId"]
            .as_str()
            .filter(|id| valid(id))
        {
            row["child_thread_id"] = child.into();
        }
    }
    row
}

pub(super) fn read(
    db: &Connection,
    id: &str,
    page: &Page,
    limit: usize,
) -> rusqlite::Result<Vec<Value>> {
    db.prepare(
        "SELECT turn_item_id,ordinal,type,status,updated_at,payload_json
        FROM orchestration_v2_projection_turn_items
        WHERE thread_id=?1 AND type IN
          ('reasoning','command_execution','dynamic_tool','file_change','file_search','web_search')
        AND (?3 IS NULL OR (ordinal,turn_item_id)<(?3,coalesce(?4,'')))
        ORDER BY ordinal DESC,turn_item_id DESC LIMIT ?2",
    )?
    .query_map(
        params![id, limit as i64 + 1, page.before_seq, page.before_trace_id],
        |r| {
            let data: Value = serde_json::from_str(&r.get::<_, String>(5)?)
                .map_err(|_| rusqlite::Error::InvalidQuery)?;
            Ok(project(
                json!({"id":r.get::<_,String>(0)?,"seq":r.get::<_,i64>(1)?,
                "type":r.get::<_,String>(2)?,"status":r.get::<_,Option<String>>(3)?,
                "updated_at":stamp(r,4)?}),
                &data,
            ))
        },
    )?
    .collect()
}

#[test]
fn preserves_long_commands_and_only_selected_diagnostics() {
    let cmd = "arg ".repeat(120);
    let row = project(
        json!({"type":"command_execution","status":"failed"}),
        &json!({"input":cmd,"exitCode":9,"stderr":"bad","output":"log","env":"private"}),
    );
    assert_eq!(row["summary"], cmd.trim());
    assert_eq!(row["exit_code"], 9);
    assert_eq!(row["stderr"], "bad");
    assert_eq!(row["output"], "log");
    assert!(row.get("env").is_none());
}

#[test]
fn delegate_result_can_be_json_text_or_object() {
    let result = json!({"childThreadId":"thread:delegated-task:command%3A1","result":"private"});
    for name in ["t3-code.delegate_task", "t3-code-direct.delegate_task"] {
        for output in [json!(result.to_string()), result.clone()] {
            let row = project(
                json!({"type":"dynamic_tool","status":"completed"}),
                &json!({
                    "toolName":name, "output":output,
                    "input":{"title":"Inspect","target":{"model":"m","providerInstanceId":"p"},"task":"private"}
                }),
            );
            assert_eq!(row["task_title"], "Inspect");
            assert_eq!(row["model"], "m");
            assert_eq!(row["provider"], "p");
            assert_eq!(row["child_thread_id"], "thread:delegated-task:command%3A1");
            assert!(!row.to_string().contains("private"));
        }
    }
}

#[test]
fn failed_delegates_reject_malformed_results_and_unrelated_tools_stay_opaque() {
    for output in [
        json!("private invalid json"),
        json!({"childThreadId":"../private"}),
    ] {
        let row = project(
            json!({"type":"dynamic_tool","status":"failed"}),
            &json!({"toolName":"t3-code-direct.delegate_task","output":output,
                "input":{"title":"Inspect","task":"private"}}),
        );
        assert_eq!(row["task_title"], "Inspect");
        assert!(row.get("child_thread_id").is_none());
        assert!(!row.to_string().contains("private"));
    }
    let row = project(
        json!({"type":"dynamic_tool","status":"completed"}),
        &json!({"toolName":"other.delegate_task","input":{"title":"private"},
            "output":{"childThreadId":"private"}}),
    );
    assert!(!row.to_string().contains("private"));
}

#[test]
fn completed_command_redacts_before_clipping_and_reports_item_elapsed_ms() {
    let secret = format!("sk-{}", "x".repeat(32));
    let output = format!(
        "{} {secret} {} private",
        "界".repeat(TRACE_CHARS - 8),
        "x ".repeat(32)
    );
    let row = project(
        json!({"type":"command_execution","status":"completed"}),
        &json!({"input":"check","exitCode":0,"output":output,"stderr":"private",
            "startedAt":"2026-12-14T21:54:35.900Z","completedAt":"2026-12-14T21:54:37.125Z"}),
    );
    assert_eq!(row["exit_code"], 0);
    assert_eq!(row["elapsed_ms"], 1225);
    let shown = row["output"].as_str().unwrap();
    assert!(shown.starts_with('界'));
    assert_eq!(shown.chars().count(), TRACE_CHARS + 1);
    assert!(!shown.contains("sk-"));
    assert!(!row.to_string().contains("private"));
}

#[test]
fn trace_omits_unknown_duration_and_non_text_or_unfinished_output() {
    for (status, start, end) in [
        ("completed", json!(100), Value::Null),
        ("completed", json!("bad"), json!(101)),
        ("completed", json!(101), json!(100)),
        ("completed", json!(i64::MIN), json!(i64::MAX)),
        ("running", json!(100), json!(101)),
    ] {
        let output = if status == "running" {
            json!("private")
        } else {
            json!({"raw":"private"})
        };
        let row = project(
            json!({"type":"command_execution","status":status,"updated_at":150}),
            &json!({"startedAt":start,"completedAt":end,"output":output}),
        );
        assert!(row.get("elapsed_ms").is_none());
        assert!(row.get("output").is_none());
        assert!(row.get("exit_code").is_none());
    }
    let row = project(
        json!({"type":"command_execution","status":"error"}),
        &json!({"startedAt":100,"completedAt":100,"stderr":"bad","output":"Bearer opaquevalue"}),
    );
    assert_eq!(row["elapsed_ms"], 0);
    assert_eq!(row["stderr"], "bad");
    assert!(!row["output"].as_str().unwrap().contains("opaquevalue"));
}
