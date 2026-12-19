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
    let delegate = kind == "dynamic_tool" && data["toolName"] == "t3-code.delegate_task";
    row["summary"] = clipped(summary).into();
    if command && matches!(row["status"].as_str(), Some("failed" | "error")) {
        if let Some(code) = data["exitCode"].as_i64() {
            row["exit_code"] = code.into();
        }
        for field in ["stderr", "output"] {
            if let Some(text) = data[field].as_str().filter(|s| !s.is_empty()) {
                row[field] = clipped(text).into();
            }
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
    let result = json!({"childThreadId":"thread:delegated-task:command%3A1"});
    for output in [json!(result.to_string()), result] {
        let row = project(
            json!({"type":"dynamic_tool"}),
            &json!({"toolName":"t3-code.delegate_task",
            "input":{"title":"Inspect","target":{"model":"m","providerInstanceId":"p"},"task":"private"},"output":output}),
        );
        assert_eq!(row["task_title"], "Inspect");
        assert_eq!(row["model"], "m");
        assert_eq!(row["provider"], "p");
        assert_eq!(row["child_thread_id"], "thread:delegated-task:command%3A1");
        assert!(!row.to_string().contains("private"));
    }
}
