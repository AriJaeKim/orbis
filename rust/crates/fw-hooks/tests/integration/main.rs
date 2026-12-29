#[path = "../child_checkpoint.rs"]
mod child_checkpoint;

#[path = "../command_guards_h03.rs"]
mod command_guards_h03;

#[path = "../compact_inject.rs"]
mod compact_inject;

#[path = "../compact_statusline.rs"]
mod compact_statusline;

#[path = "../execution_role.rs"]
mod execution_role;

#[path = "../handoff_lifecycle.rs"]
mod handoff_lifecycle;

#[path = "../hooks_parity.rs"]
mod hooks_parity;

#[path = "../rag_inject_tests.rs"]
mod rag_inject_tests;

#[path = "../token_guard.rs"]
mod token_guard;

/// Example PreInvocation input from https://antigravity.google/docs/hooks/.
fn antigravity_prompt() -> serde_json::Value {
    let id = "ec33ebf9-0cba-4100-8142-c61503f6c587";
    let brain = format!("~/.gemini/antigravity/brain/{id}");
    serde_json::json!({
        "invocationNum": 3, "initialNumSteps": 10,
        "hookEventName": "PreInvocation", "cwd": "/workspace/project",
        "conversationId": id, "workspacePaths": ["/workspace/project"],
        "transcriptPath": format!("{brain}/.system_generated/logs/transcript.jsonl"),
        "artifactDirectoryPath": brain, "modelName": "gemini-3.6-flash-medium",
        "lastUserInput": "Fix the failing unit test"
    })
}
