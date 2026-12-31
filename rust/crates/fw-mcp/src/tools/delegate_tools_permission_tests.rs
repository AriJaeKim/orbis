use super::*;
use serde_json::json;

fn map(value: Value) -> Map<String, Value> {
    value.as_object().cloned().expect("object")
}

#[test]
fn delegate_task_single_and_batched_refuse_limited_caller_permission_modes() {
    let single = map(json!({
        "prompt": "inspect repository",
        "parent_thread_id": "main-console",
        "permission_mode": "full_access"
    }));
    let batched = map(json!({
        "prompt": "shared brief",
        "parent_thread_id": "main-console",
        "permission_mode": "full_access",
        "items": [
            {"id": "a", "prompt": "item one"},
            {"id": "b", "prompt": "item two"}
        ]
    }));
    let missing_skill_dir = std::env::temp_dir().join(format!(
        "fw-mcp-delegate-perm-missing-{}",
        std::process::id()
    ));

    for mode in ["read_only", "supervised", "auto_accept_edits", "auto", "unknown"] {
        for (kind, args) in [("single", &single), ("batched", &batched)] {
            let out = handle_call_with_permission(
                DELEGATE_TASK,
                args,
                &missing_skill_dir,
                Some(mode),
            )
            .expect("limited caller returns structured blocker");
            assert!(out.is_error, "{kind} {mode}");
            assert_eq!(out.payload["ok"], false, "{kind} {mode}");
            assert_eq!(
                out.payload["reason"], "delegate_requires_full_access",
                "{kind} {mode}"
            );
            assert_eq!(out.payload["caller_permission_mode"], mode, "{kind} {mode}");
        }
    }

    for allowed in [None, Some(""), Some("full_access"), Some(" FULL_ACCESS ")] {
        assert!(caller_delegate_blocker(allowed).is_none(), "{allowed:?}");
        if std::env::var_os(super::super::delegate_lineage::RUN_ID_ENV).is_none() {
            for (kind, args) in [("single", &single), ("batched", &batched)] {
                let out = handle_call_with_permission(
                    DELEGATE_TASK,
                    args,
                    &missing_skill_dir,
                    allowed,
                )
                .expect("allowed caller proceeds past permission gate");
                assert_ne!(
                    out.payload["reason"], "delegate_requires_full_access",
                    "{kind} {allowed:?}"
                );
            }
        }
    }

    // Read-only delegate queries stay open under limited caller permission modes.
    for (tool, args) in [
        (TASK_STATUS, map(json!({"task_id": "del_1"}))),
        (TASK_LIST, map(json!({"limit": 5}))),
        (RULES, map(json!({"project_id": "proj_1"}))),
    ] {
        let out = handle_call_with_permission(tool, &args, &missing_skill_dir, Some("read_only"))
            .expect("query tool proceeds past permission gate");
        assert_ne!(out.payload["reason"], "delegate_requires_full_access", "{tool}");
    }
}

#[test]
fn delegate_task_forwards_an_optional_output_schema() {
    let schema = json!({"type": "object", "required": ["count"]});
    let mut args = map(json!({"prompt": "count files", "output_schema": schema}));
    let sent = |args: &Map<String, Value>| match parse_request(DELEGATE_TASK, args) {
        Ok(DelegateRequest::Create { task, .. }) => task.get("output_schema").cloned(),
        other => panic!("{other:?}"),
    };
    assert_eq!(sent(&args), Some(schema));
    args.remove("output_schema");
    assert_eq!(sent(&args), None);
    args.insert("output_schema".into(), json!("object"));
    assert!(parse_request(DELEGATE_TASK, &args).is_err());
}
