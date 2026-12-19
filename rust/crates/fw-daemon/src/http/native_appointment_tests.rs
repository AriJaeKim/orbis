use super::*;
use crate::{
    runner::StubAgentRunner,
    storage::tests::TempDir,
    threads::{NewDelegate, NewThread, StoreError, ThreadStore},
};
use std::sync::Arc;

fn patch(dir: &Path, svc: &SessionService, id: Value) -> Response {
    let body = json!({"orchestrator_thread_id": id}).to_string();
    let raw = format!(
        "PATCH /v1/projects/demo HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    projects::respond(
        Resource::Project("demo"),
        &parse_head(raw.as_bytes()).unwrap(),
        Some(&DesignDocStore::new(dir)),
        Some(svc),
        None,
        None,
        Utc::now(),
        None,
    )
}

fn chat(store: &ThreadStore, project: Option<&str>) -> crate::threads::ThreadRecord {
    store
        .create_thread_with_user_message(
            NewThread {
                id: Some("chat".into()),
                title: "Original".into(),
                provider: "codex".into(),
                model: "gpt-6.3-astra".into(),
                project_id: project.map(str::to_owned),
            },
            "keep this message",
            false,
            Utc::now(),
        )
        .unwrap()
}

#[test]
fn native_lead_follows_only_committed_appointments_and_preserves_history() {
    let temp = TempDir::new("native-lead");
    let dir = temp.path();
    let store = ThreadStore::open(dir).unwrap();
    let original = chat(&store, None);
    let svc = SessionService::new(store.clone(), Arc::new(StubAgentRunner::new()));
    let projects = json!([{"id":"demo","name":"Demo","providers":["gemini"]}]);
    save(&dir.join("projects.json"), &projects).unwrap();
    // Simulate a failure between validation and the outer project commit.
    appoint(
        dir,
        None,
        &svc,
        projects.as_array().unwrap(),
        0,
        &json!("chat"),
    )
    .unwrap();
    assert_eq!(svc.get_thread("chat").unwrap(), original);

    assert_eq!(patch(dir, &svc, json!("chat")).status, 200);
    let reopened = ThreadStore::open(dir).unwrap();
    let mut expected = original.clone();
    expected.project_id = Some("demo".into());
    assert_eq!(reopened.get_thread("chat").unwrap(), expected);
    assert_eq!(
        reopened
            .get_thread_tail_page("chat", 4096, None)
            .unwrap()
            .thread,
        expected
    );
    assert_eq!(reopened.list_by_project("demo", None).unwrap(), [expected]);
    let result = reopened.create_delegate(
        NewDelegate {
            id: None,
            parent_thread_id: "chat".into(),
            provider: "codex".into(),
            model: "auto".into(),
            worktree: None,
        },
        Utc::now(),
    );
    assert!(
        matches!(result, Err(StoreError::InvalidInput(code)) if code == "project_provider_not_assigned")
    );
    assert_eq!(patch(dir, &svc, Value::Null).status, 200);
    assert_eq!(reopened.get_thread("chat").unwrap(), original);
}

#[test]
fn native_lead_rejects_archived_and_ambiguous_chats() {
    let temp = TempDir::new("native-lead-invalid");
    let dir = temp.path();
    let store = ThreadStore::open(dir).unwrap();
    chat(&store, None);
    let svc = SessionService::new(store.clone(), Arc::new(StubAgentRunner::new()));
    let path = dir.join("projects.json");
    save(&path, &json!([{"id":"demo", "name":"Demo"}])).unwrap();
    store
        .patch_thread(
            "chat",
            ThreadPatch {
                archived: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(patch(dir, &svc, json!("chat")).status, 400);
    assert_eq!(
        patch(dir, &svc, json!(crate::threads::MAIN_CONSOLE_THREAD_ID)).status,
        400
    );
    store
        .patch_thread(
            "chat",
            ThreadPatch {
                archived: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
    save(
        &path,
        &json!([
            {"id":"demo", "name":"Demo", "orchestrator_thread_id":"chat"},
            {"id":"other", "name":"Other", "mainThreadId":"chat"}
        ]),
    )
    .unwrap();
    assert!(matches!(
        store.get_thread("chat"),
        Err(StoreError::Corrupt(_))
    ));
}

#[test]
fn native_lead_rejects_conflicts_and_preserves_an_existing_membership() {
    for (project, other, status) in [
        (Some("other"), json!({}), 400),
        (None, json!({"mainThreadId":"chat"}), 400),
        (None, json!({"orchestrator_thread_id":"chat"}), 400),
        (Some("demo"), json!({}), 200),
    ] {
        let temp = TempDir::new("native-lead-conflict");
        let dir = temp.path();
        let store = ThreadStore::open(dir).unwrap();
        let original = chat(&store, project);
        let svc = SessionService::new(store, Arc::new(StubAgentRunner::new()));
        let mut other = other;
        other["id"] = json!("other");
        other["name"] = json!("Other");
        let rows = json!([{"id":"demo","name":"Demo"}, other]);
        let path = dir.join("projects.json");
        save(&path, &rows).unwrap();
        assert_eq!(patch(dir, &svc, json!("chat")).status, status);
        if status == 400 {
            assert_eq!(
                projects::read_projects(&path).unwrap(),
                *rows.as_array().unwrap()
            );
        } else {
            assert_eq!(patch(dir, &svc, Value::Null).status, 200);
        }
        assert_eq!(svc.get_thread("chat").unwrap().messages, original.messages);
        if project.is_some() {
            assert_eq!(
                svc.get_thread("chat").unwrap().project_id,
                original.project_id
            );
        }
    }
}
