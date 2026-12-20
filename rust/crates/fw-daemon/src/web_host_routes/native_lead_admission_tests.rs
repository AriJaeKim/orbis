use super::*;
use crate::{storage::tests::TempDir, threads::NewThread};
use std::sync::Arc;

#[test]
fn native_lead_uses_project_policy_and_the_existing_transcript() {
    let temp = TempDir::new("native-lead-admission");
    let store = ThreadStore::open(temp.path()).unwrap();
    let chat = store
        .create_thread_with_user_message(
            NewThread {
                id: Some("chat".into()),
                title: "Original".into(),
                provider: "codex".into(),
                model: "gpt-6.3-astra".into(),
                project_id: None,
            },
            "original history",
            false,
            Utc::now(),
        )
        .unwrap();
    let config = WebHostConfig::new().with_prompt_threads(Arc::new(Mutex::new(store)));
    let run = |project: Value| {
        std::fs::write(
            temp.path().join("projects.json"),
            json!([project]).to_string(),
        )
        .unwrap();
        let mut req: PromptRequest = serde_json::from_value(json!({
            "prompt":"next", "record_in_thread":true, "thread_id":"chat",
            "project":"untrusted", "provider":"claude", "model":"wrong-model",
            "resolved_model":"stale", "effort":"max"
        }))
        .unwrap();
        let admitted = admit_thread(
            &mut req,
            Some("chat"),
            &Snapshot {
                status: &json!({}),
                providers: &json!({}),
            },
            PromptServices {
                config: Some(&config),
                auto_policy: None,
                provider_eval: None,
                now: Utc::now(),
            },
            None,
            None,
        )
        .unwrap();
        assert_eq!(admitted.recording.unwrap().1, "chat");
        assert_eq!(req.history, Some(recent_thread_history(&chat)));
        assert_eq!(req.resolved_model, None);
        (req, admitted.assignment)
    };
    let (target, ids) = run(json!({
        "id":"demo", "orchestrator_thread_id":"chat",
        "target":{"provider":"agy","model":"gemini-4-neon","effort":"high"}
    }));
    assert_eq!(target.project.as_deref(), Some("demo"));
    assert_eq!(target.provider.as_deref(), Some("gemini"));
    assert_eq!(target.model.as_deref(), Some("gemini-4-neon"));
    assert_eq!(target.effort.as_deref(), Some("high"));
    assert_eq!(ids, Some(vec!["gemini".into()]));

    let (permitted, ids) = run(json!({
        "id":"demo", "mainThreadId":"chat", "providers":["gemini","codex"]
    }));
    assert_eq!(permitted.project.as_deref(), Some("demo"));
    assert_eq!(permitted.provider, Some(chat.provider.clone()));
    assert_eq!(permitted.model, Some(chat.model.clone()));
    assert_eq!(ids, Some(vec!["gemini".into(), "codex".into()]));

    let (released, ids) = run(json!({"id":"demo","orchestrator_thread_id":null}));
    assert_eq!(released.project, None);
    assert_eq!(released.provider, Some(chat.provider));
    assert_eq!(released.model, Some(chat.model));
    assert_eq!(ids, None);
}
