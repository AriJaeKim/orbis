use super::*;

fn list_fixture() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE projection_projects(project_id,title,workspace_root,deleted_at,archived_at);
         INSERT INTO projection_projects VALUES('p','Demo','root',NULL,NULL);
         CREATE TABLE orchestration_v2_projection_threads(
           thread_id,title,project_id,updated_at,payload_json,archived_at,deleted_at);
         INSERT INTO orchestration_v2_projection_threads VALUES(
           'mcp:launch:2','Main','p','2026-12-14T21:56:37Z',
           '{\"modelSelection\":{\"model\":\"neon\"}}',NULL,NULL);
         CREATE TABLE orchestration_v2_projection_runs(
           run_id,thread_id,status,ordinal,completed_at);
         INSERT INTO orchestration_v2_projection_runs VALUES('r1','mcp:launch:2','running',1,NULL);
         CREATE TABLE orchestration_v2_projection_messages(
           message_id,thread_id,role,created_at,payload_json);
         INSERT INTO orchestration_v2_projection_messages VALUES(
           'm1','mcp:launch:2','user','2026-12-14T21:54:00Z','{\"text\":\"Status\"}');
         INSERT INTO orchestration_v2_projection_messages VALUES(
           'm2','mcp:launch:2','assistant','2026-12-14T21:54:40Z','{\"text\":\"Step 1 passed\"}');
         INSERT INTO orchestration_v2_projection_messages VALUES(
           'm_ws','mcp:launch:2','assistant','2026-12-14T21:55:00Z','{\"text\":\"\\t\\n  \"}');
         INSERT INTO orchestration_v2_projection_messages VALUES(
           'm_null','mcp:launch:2','assistant','2026-12-14T21:55:10Z',NULL);
         INSERT INTO orchestration_v2_projection_messages VALUES(
           'm3','mcp:launch:2','assistant','2026-12-14T21:55:47Z','{\"text\":\"Saved checkpoint\"}');
         INSERT INTO orchestration_v2_projection_messages VALUES(
           'm4','mcp:launch:2','assistant','2026-12-14T21:56:37Z','{\"text\":\"Restored\"}');
         INSERT INTO orchestration_v2_projection_messages VALUES(
           'm5','mcp:launch:2','user','2026-12-14T21:57:00Z','{\"text\":\"Follow up\"}');
         CREATE TABLE orchestration_v2_projection_subagents(
           subagent_id,thread_id,status,updated_at,payload_json,child_thread_id,completed_at);",
    )
    .unwrap();
    db
}

#[test]
fn clipped_markdown_images_survive_all_three_preview_limits() {
    let db = list_fixture();
    let media = format!("{}?path=media%2Fplot.png", fw_contract::ROUTE_MEDIA_LOCAL);
    let t3 = history::attachment_path("photo-2");
    let first = format!("{}![plot]({media})", "界".repeat(1198));
    let text = format!("{first}{}[photo]({t3})", "x".repeat(32_768));
    db.execute(
        "UPDATE orchestration_v2_projection_messages SET payload_json=?1 WHERE message_id='m4'",
        [json!({"text":text,"attachments":[{"type":"image","id":"other"}]}).to_string()],
    )
    .unwrap();
    let listed = list(&db, 0).unwrap();
    let recent = &listed["threads"][0]["recent_outputs"][0];
    let outputs = history::outputs(&db, &Default::default(), None).unwrap();
    let output = &outputs["outputs"][0];
    assert_eq!(recent["text"], format!("{}![", "界".repeat(1198)));
    assert_eq!(recent["text"], output["preview"]);
    assert!(recent.get("link_row").is_none());
    for item in [recent, output] {
        assert_eq!(item["image_refs"], json!([media, t3]));
        assert_eq!(item["attachments"][0]["id"], "other");
    }
    let page = history::detail(&db, "mcp:launch:2", &Default::default()).unwrap();
    let item = &page["messages"][5];
    assert_eq!(item["message_id"], "m4");
    assert_eq!(item["content"].as_str().unwrap().chars().count(), 32_768);
    assert_eq!(item["image_refs"], json!([t3]));
    assert_eq!(item["attachments"], recent["attachments"]);
}

#[test]
fn list_counts_only_displayable_replies_and_bounds_image_metadata() {
    let db = list_fixture();
    let image = json!({"type":"image","id":"pic_1","name":"shot KEY=hiddenvalue.png",
        "mimeType":"image/png","sizeBytes":68,"url":"file:///private","path":"private"});
    let invalid = json!([null, "bad", {"type":"file","id":"doc"},
        {"type":"image","id":"../private"},{"type":"image","id":42},
        {"type":"image","id":"_bad"},{"type":"image","id":"x".repeat(257)}]);
    let mut batch = vec![json!({"type":"image","id":"../bad"}); 17];
    batch.extend((0..20).map(|i| json!({"type":"image","id":format!("img-{i}")})));
    for (id, role, payload) in [
        ("z", "user", json!({"attachments":[image]})),
        ("y", "assistant", json!({"attachments":invalid})),
        ("x", "assistant", json!({"attachments":{"nested":image}})),
        (
            "w",
            "assistant",
            json!({"attachments":[image],"streaming":true}),
        ),
        ("v", "assistant", json!({"text":" \t","attachments":batch})),
        (
            "u",
            "assistant",
            json!({"text":"caption KEY=hiddenvalue","attachments":[
                {"type":"image","id":"img","name":"C:\\private\\x","mimeType":"private"},
                {"type":"image","id":"pic","name":"/private/x"}]}),
        ),
        (
            "t",
            "assistant",
            json!({"text":"text only","attachments":invalid}),
        ),
    ] {
        db.execute(
            "INSERT INTO orchestration_v2_projection_messages
             VALUES(?1,'mcp:launch:2',?2,'2026-12-15T00:00:00Z',?3)",
            params![id, role, payload.to_string()],
        )
        .unwrap();
    }
    let listed = list(&db, 0).unwrap();
    let outputs = listed["threads"][0]["recent_outputs"].as_array().unwrap();
    let ids: Vec<_> = outputs.iter().map(|o| o["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["w", "v", "u", "t", "m4", "m3"]);
    assert_eq!(outputs[0]["text"], "");
    assert_eq!(outputs[0]["streaming"], 1);
    let expected = history::image_attachments(Some(&json!([image]).to_string()));
    assert_eq!(outputs[0]["attachments"], Value::Array(expected));
    let images = outputs[1]["attachments"].as_array().unwrap();
    assert_eq!(images.len(), 16);
    assert_eq!(images[15]["url"], "/v1/integrations/t3/attachments/img-15");
    assert!(outputs[2]["text"].as_str().unwrap().starts_with("caption"));
    assert!(outputs[2]["attachments"][0]["name"].is_null());
    assert!(outputs[2]["attachments"][1]["name"].is_null());
    assert!(outputs[3..].iter().all(|o| o.get("attachments").is_none()));
    assert!(outputs.iter().all(|o| o.get("images").is_none()));
    assert!(!listed.to_string().contains("private"));
    assert!(!listed.to_string().contains("hiddenvalue"));
}

#[test]
fn list_projects_intermediate_assistant_outputs_and_detail_includes_traces() {
    let db = list_fixture();
    // Fail-open when orchestration_v2_projection_turn_items does not exist.
    let det_no_table = history::detail(&db, "mcp:launch:2", &Default::default()).unwrap();
    assert_eq!(det_no_table["traces"].as_array().unwrap().len(), 0);

    db.execute_batch(
        "CREATE TABLE orchestration_v2_projection_turn_items(
           turn_item_id,thread_id,ordinal,type,status,updated_at,payload_json);
         INSERT INTO orchestration_v2_projection_turn_items VALUES(
           'ti1','mcp:launch:2',1,'reasoning','completed','2026-12-14T21:54:30Z',
           '{\"text\":\"Checking CI\"}');
         INSERT INTO orchestration_v2_projection_turn_items VALUES(
           'ti2','mcp:launch:2',2,'command_execution','completed','2026-12-14T21:54:35Z',
           '{\"input\":\"gh pr checks 328\",\"title\":\"Ran command\"}');
         INSERT INTO orchestration_v2_projection_turn_items VALUES(
           'ti3','mcp:launch:2',3,'dynamic_tool','completed','2026-12-14T21:54:38Z',
           '{\"input\":{\"path\":\"a\"},\"title\":\"Read index.html\",\"toolName\":\"Read\"}');
         INSERT INTO orchestration_v2_projection_turn_items VALUES(
           'ti4','mcp:launch:2',4,'file_change','completed','2026-12-14T21:54:39Z',
           '{\"fileName\":\"web/index.html\",\"title\":\"Changed files\"}');
         INSERT INTO orchestration_v2_projection_turn_items VALUES(
           'ti5','mcp:launch:2',5,'assistant_message','completed','2026-12-14T21:54:40Z',
           '{\"text\":\"Step 1 passed\"}');",
    )
    .unwrap();
    let listed = list(&db, 0).unwrap();
    let outputs = listed["threads"][0]["recent_outputs"].as_array().unwrap();
    let texts: Vec<&str> = outputs.iter().map(|v| v["text"].as_str().unwrap()).collect();
    assert_eq!(texts, vec!["Restored", "Saved checkpoint", "Step 1 passed"]);
    // Each output carries its own message time, not the thread's update time.
    let stamps: Vec<&str> = outputs.iter().map(|v| v["created_at"].as_str().unwrap()).collect();
    assert_eq!(
        stamps,
        vec!["2026-12-14T21:56:37Z", "2026-12-14T21:55:47Z", "2026-12-14T21:54:40Z"]
    );
    let paged = history::outputs(&db, &Default::default(), None).unwrap();
    let ms: Vec<i64> = paged["outputs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["created_at_ms"].as_i64().unwrap())
        .collect();
    assert_eq!(ms, vec![1_797_285_397_000, 1_797_285_347_000, 1_797_285_280_000]);
    let det = history::detail(&db, "mcp:launch:2", &Default::default()).unwrap();
    assert_eq!(det["messages"].as_array().unwrap().len(), 7);
    let traces = det["traces"].as_array().unwrap();
    assert_eq!(traces.len(), 4);
    assert_eq!(traces[0]["summary"], "Checking CI");
    assert_eq!(traces[1]["summary"], "gh pr checks 328");
    assert_eq!(traces[2]["summary"], "Read index.html");
    assert_eq!(traces[3]["summary"], "web/index.html");
}

#[test]
fn transfer_discovers_top_level_t3_threads_and_matches_the_local_origin() {
    let temp = crate::storage::tests::TempDir::new("t3-checkpoint");
    let root = temp.path();
    let git = |args: &[&str]| crate::worktrees::handoff_git(root, args).unwrap();
    git(&["init", "-q", "--initial-branch=topic"]);
    git(&["remote", "add", "origin", "git@git.example:team/demo.git"]);
    git(&["-c", "user.name=Test", "-c", "user.email=test@example.com", "commit", "--allow-empty", "-qm", "test"]);
    let db = list_fixture();
    db.execute("UPDATE projection_projects SET workspace_root=?1", [root.to_str().unwrap()]).unwrap();
    db.execute_batch(r#"INSERT INTO orchestration_v2_projection_threads VALUES(
        'child','Hidden','p','2026-12-14','{"lineage":{"parentThreadId":"main"}}',NULL,NULL);"#).unwrap();
    let path = root.join("statev2.sqlite");
    db.execute("VACUUM INTO ?1", [path.to_str().unwrap()]).unwrap();
    let threads = transfer::discover(root).unwrap();
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0]["source_thread_id"], "mcp:launch:2");
    let cp = transfer::checkpoint(root,root,"source.tailnet.example","mcp:launch:2").unwrap();
    assert_eq!(cp.repo_remote_url,"https://git.example/team/demo");
    assert_eq!(cp.branch,"topic");
    assert_eq!(cp.handoff_summary,"Restored");
    assert!(!cp.auto_failover);
    assert_eq!(transfer::project(root,&cp.repo_remote_url,None).as_deref(),Some("p"));
    assert!(transfer::project(root,"https://git.example/team/other",None).is_none());
    assert_eq!(transfer::project(root,"https://git.example/team/other",Some("p")).as_deref(),Some("p"));
    assert!(transfer::project(root,&cp.repo_remote_url,Some("missing")).is_none());
}

#[test]
fn t3_handoff_deleted_source_is_stopped_but_missing_is_unknown() {
    let temp = crate::storage::tests::TempDir::new("t3-deleted");
    let db = list_fixture();
    db.execute("UPDATE orchestration_v2_projection_threads SET archived_at=1,deleted_at=2", []).unwrap();
    db.execute("VACUUM INTO ?1", [temp.path().join("statev2.sqlite").to_str().unwrap()]).unwrap();
    let mut live = LiveServices::new();
    live.bridge_userdata = Some(temp.path().into());
    assert_eq!(transfer::stop(&live, "mcp:launch:2"), Ok(()));
    assert_eq!(transfer::stop(&live, "absent"), Err("t3_stop_unconfirmed"));
}

#[test]
fn list_emits_verified_provider_only_for_verified_non_claude_t3_threads() {
    let db = list_fixture();
    for (id, payload) in [
        (
            "t3-neon",
            r#"{"modelSelection":{"provider":"antigravity","model":"gemini-4-neon"}}"#,
        ),
        (
            "t3-claude",
            r#"{"modelSelection":{"provider":"claudeAgent","model":"claude-opus-5-5"}}"#,
        ),
        (
            "t3-duplicate",
            r#"{"modelSelection":{"provider":"codex","provider":"codex","model":"gpt-6.3-astra"}}"#,
        ),
        (
            "t3-conflict",
            r#"{"providerInstanceId":"claudeAgent","modelSelection":{"provider":"codex","model":"gpt-6.3-astra"}}"#,
        ),
    ] {
        db.execute(
            "INSERT INTO orchestration_v2_projection_threads
             VALUES(?1,'T','p','2026-12-16T00:00:00Z',?2,NULL,NULL)",
            params![id, payload],
        )
        .unwrap();
    }
    let listed = list(&db, 0).unwrap();
    let by_id = |target: &str| {
        listed["threads"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == target)
            .unwrap()
            .clone()
    };
    let neon = by_id("t3-neon");
    assert_eq!(neon["provider"], "antigravity");
    assert_eq!(neon["model"], "gemini-4-neon");
    assert!(by_id("t3-claude").get("provider").is_none());
    assert!(by_id("t3-conflict").get("provider").is_none());
    assert!(by_id("t3-duplicate").get("provider").is_none());
    assert!(by_id("mcp:launch:2").get("provider").is_none());
}

#[test]
fn full_page_reads_listing_and_bindings_in_two_statements() {
    use rusqlite::trace::{TraceEvent, TraceEventCodes};
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};

    let mut db = list_fixture();
    db.execute_batch(
        "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<100)
         INSERT INTO orchestration_v2_projection_threads
         SELECT 't-'||i,'T','p','2026-12-16T00:00:00Z',
         '{\"modelSelection\":{\"provider\":\"codex\",\"model\":\"gpt-6.3-astra\"}}',
         NULL,NULL FROM n;
         BEGIN",
    ).unwrap();
    let statements = Arc::new(AtomicUsize::new(0));
    let count = statements.clone();
    db.trace_v2(TraceEventCodes::SQLITE_TRACE_STMT, Some(move |_: TraceEvent<'_>| {
        count.fetch_add(1, Ordering::Relaxed);
    })).unwrap();
    let page = list(&db, 0).unwrap();
    let threads = page["threads"].as_array().unwrap();
    assert_eq!(threads.len(), 100);
    assert!(threads.iter().all(|t| t["provider"] == "codex"));
    assert_eq!(statements.load(Ordering::Relaxed), 2);
}
