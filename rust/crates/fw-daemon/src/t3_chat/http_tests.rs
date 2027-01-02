mod t3_chat_pagination {
    use super::*;
    use crate::{
        live_routes::{LiveServices, LocalServiceStatus, ServiceProbeBackend},
        worktrees::tests::TempGitFixture,
    };
    use rusqlite::{Connection, params};
    use std::{collections::BTreeMap, sync::Arc};

    const OUTPUTS: &str = "/v1/integrations/t3/outputs";
    const THREAD: &str = "/v1/integrations/t3/threads/t%3A1";
    const STAMP: &str = "2026-01-01T00:00:00.123456Z";
    const PREVIEW_CHARS: usize = 1_200;
    const DETAIL_CHARS: usize = 16_384;
    const DEFAULT_CHARS: usize = 32 * 1024;
    const FULL_BYTES: usize = 256 * 1024;

    struct Online;
    impl ServiceProbeBackend for Online {
        fn probe_services(&self) -> BTreeMap<String, LocalServiceStatus> {
            [(
                "t3_code".into(),
                LocalServiceStatus {
                    up: true,
                    port: 3773,
                    latency_ms: None,
                },
            )]
            .into()
        }
    }

    struct Fixture {
        db: Connection,
        live: LiveServices,
        _dir: TempGitFixture,
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            // Release the database before the folder is deleted.
            crate::t3_chat::cache::forget(&self._dir.outside);
        }
    }
    include!("page_tests.rs");
    impl Fixture {
        fn new() -> Self {
            let dir = TempGitFixture::new("t3-pages");
            let mut live = LiveServices::new().with_service_prober(Arc::new(Online));
            live.bridge_userdata = Some(dir.outside.clone());
            let db = Connection::open(dir.outside.join("statev2.sqlite")).unwrap();
            db.execute_batch("
                CREATE TABLE projection_projects(project_id TEXT PRIMARY KEY,title,deleted_at,archived_at);
                INSERT INTO projection_projects VALUES('p','Demo',NULL,NULL),('q','Hidden',NULL,1);
                CREATE TABLE orchestration_v2_projection_threads(
                    thread_id TEXT PRIMARY KEY,title,project_id,updated_at,payload_json,archived_at,deleted_at);
                INSERT INTO orchestration_v2_projection_threads VALUES
                    ('t:1','Old','p',0,'{}',NULL,NULL),('t2','New','p',1,'{}',NULL,NULL),
                    ('arch','Hidden','p',1,'{}',1,NULL),('gone','Deleted','p',1,'{}',NULL,1),
                    ('other','Hidden project','q',1,'{}',NULL,NULL);
                CREATE TABLE orchestration_v2_projection_messages(
                    message_id TEXT PRIMARY KEY,thread_id,role,created_at TEXT,payload_json);
                CREATE INDEX thread_created ON orchestration_v2_projection_messages(thread_id,created_at,message_id);
                CREATE TABLE orchestration_v2_projection_runs(thread_id,ordinal,status,completed_at);
                CREATE TABLE orchestration_v2_projection_subagents(
                    subagent_id,thread_id,status,updated_at,payload_json,child_thread_id,completed_at);
                CREATE TABLE orchestration_v2_projection_turn_items(
                    turn_item_id TEXT PRIMARY KEY,thread_id,ordinal,type,status,updated_at,payload_json);
            ").unwrap();
            Self {
                db,
                live,
                _dir: dir,
            }
        }
        fn insert(&self, thread: &str, id: &str, at: &str, text: &str) {
            self.db.execute("INSERT INTO orchestration_v2_projection_messages VALUES(?1,?2,'assistant',?3,json_object('text',?4))",params![id,thread,at,text]).unwrap();
        }
        fn request(&self, path: &str) -> Response {
            self.request_with_headers(path, "")
        }
        fn request_with_headers(&self, path: &str, extra: &str) -> Response {
            let st = t3_quota_status(NOW);
            let p = providers();
            route_with_live_services(
                &get(path, &(auth(&format!("Bearer {TOKEN}")) + extra)),
                &Snapshot {
                    status: &st.into(),
                    providers: &p,
                },
                Some(&self.live),
                Some(&bearer()),
                at(NOW),
            )
        }
        fn json(&self, path: &str) -> Value {
            let response = self.request(path);
            assert_eq!(
                response.status,
                200,
                "{path} {}",
                String::from_utf8_lossy(&response.body)
            );
            body(&response)
        }
    }

    #[test]
    fn thread_detail_revalidates_until_history_changes() {
        let f = Fixture::new();
        let first = f.request(THREAD);
        assert_eq!(first.status, 200);
        let tag = first.header("ETag").unwrap();
        assert_eq!(tag, etag(&first.body));
        let headers = format!("If-None-Match: {tag}\r\n");
        let hit = f.request_with_headers(THREAD, &headers);
        assert_eq!(hit.status, 304);
        assert_eq!(hit.header("ETag"), Some(tag));
        assert!(hit.body.is_empty());

        f.insert("t:1", "m1", STAMP, "New reply");
        let changed = f.request_with_headers(THREAD, &headers);
        assert_eq!(changed.status, 200);
        assert_ne!(changed.header("ETag").unwrap(), tag);
        assert_eq!(body(&changed)["messages"][0]["content"], "New reply");
    }

    #[test]
    fn completed_child_round_trips_through_encoded_chat_route() {
        let f = Fixture::new();
        let id = "thread:delegated-task:command%3A1";
        f.db.execute("INSERT INTO orchestration_v2_projection_threads VALUES(
            ?1,'Review','p',2,json_object('lineage',json_object('parentThreadId','t:1',
            'relationshipToParent','subagent')),NULL,NULL)", [id]).unwrap();
        f.db.execute("INSERT INTO orchestration_v2_projection_subagents VALUES(
            'agent','t:1','completed',2,'{}',?1,2)", [id]).unwrap();
        f.insert(id, "message", STAMP, "Review finished");
        let list = f.json("/v1/integrations/t3/threads");
        assert_eq!(list["threads"][0]["parent_thread_id"], "t:1");
        assert_eq!(f.json(THREAD)["subagents"][0]["child_thread_id"], id);
        let child = f.json("/v1/integrations/t3/threads/thread%3Adelegated-task%3Acommand%253A1");
        assert_eq!(child["parent_thread_id"], "t:1");
        assert_eq!(child["messages"][0]["content"], "Review finished");
    }

    #[test]
    fn list_previews_redact_tokens_split_at_display_limits() {
        let f = Fixture::new();
        let token = ["sk-", &"x".repeat(32)].concat();
        for (id, limit) in [("z", 180), ("a", PREVIEW_CHARS)] {
            let text = format!("{} {token} end", "a".repeat(limit - 9));
            f.insert("t2", id, STAMP, &text);
        }
        let list = f.json("/v1/integrations/t3/threads");
        let thread = &list["threads"][0];
        for (field, limit) in [
            (&thread["preview"], 180),
            (&thread["recent_outputs"][1]["text"], PREVIEW_CHARS),
        ] {
            let preview = field.as_str().unwrap();
            assert_eq!(preview.chars().count(), limit);
            assert!(!preview.contains("sk-"));
            assert!(preview.ends_with("<redacte"));
        }
    }

    #[test]
    fn outputs_resume_unusual_keys_and_reject_reused_anchors() {
        let f = Fixture::new();
        f.db.execute(
            "UPDATE orchestration_v2_projection_threads SET title=NULL",
            [],
        )
        .unwrap();
        let long = "y".repeat(8192);
        for id in ["z/import", &long, "a"] {
            f.insert("t2", id, STAMP, "reply");
        }
        let first = f.json(&format!("{OUTPUTS}?limit=1"));
        assert_eq!(first["outputs"][0]["thread_title"], "");
        assert_eq!(first["outputs"][0]["message_id"], "z/import");
        let next = format!(
            "{OUTPUTS}?limit=1&cursor={}",
            first["next_cursor"].as_str().unwrap()
        );
        let second = f.json(&next);
        assert_eq!(second["outputs"][0]["message_id"], long);
        let last = f.json(&format!(
            "{OUTPUTS}?cursor={}",
            second["next_cursor"].as_str().unwrap()
        ));
        assert_eq!(last["outputs"][0]["message_id"], "a");
        assert!(last["next_cursor"].is_null());
        f.db.execute("UPDATE orchestration_v2_projection_messages SET message_id='new' WHERE message_id='z/import'", []).unwrap();
        assert_eq!(f.request(&next).status, 409);
    }

    #[test]
    fn message_named_send_is_readable_and_list_and_detail_scrub_spans() {
        let f = Fixture::new();
        let text = "Before KEY=hiddenvalue then Bearer opaquevalue after";
        f.insert("t2", "send", STAMP, text);
        f.db.execute("INSERT INTO orchestration_v2_projection_subagents VALUES('s','t2','running',1,json_object('title',?1),NULL,NULL)", [text]).unwrap();
        f.db.execute(
            "UPDATE orchestration_v2_projection_threads SET title=?1 WHERE thread_id='t2'",
            [text],
        )
        .unwrap();
        let base = "/v1/integrations/t3/threads";
        let list = f.json(base);
        let thread = &list["threads"][0];
        let detail = f.json(&format!("{base}/t2"));
        let message = f.json(&format!("{base}/t2/messages/send"));
        let outputs = f.json(OUTPUTS);
        let clean = message["content"].as_str().unwrap();
        assert!(
            clean.starts_with("Before ") && clean.contains(" then ") && clean.ends_with(" after"),
            "{clean}"
        );
        assert!(!clean.contains("hiddenvalue") && !clean.contains("opaquevalue"));
        assert_eq!(message["total_chars"], clean.chars().count());
        for field in [
            &thread["title"],
            &thread["preview"],
            &thread["recent_outputs"][0]["text"],
            &detail["messages"][0]["content"],
            &detail["subagents"][0]["title"],
            &outputs["outputs"][0]["preview"],
            &outputs["outputs"][0]["thread_title"],
        ] {
            assert_eq!(field, clean);
        }
    }

    /// Authenticated chat keeps local home paths readable (copy-paste, local images) while
    /// every credential shape is still scrubbed.
    #[test]
    fn messages_keep_home_paths_and_scrub_secrets() {
        let f = Fixture::new();
        let user = ["sam", "ple"].concat();
        let win = format!(
            "C:{}Users{}{user}{}Documents{}shot.png",
            '\\', '\\', '\\', '\\'
        );
        let win_fwd = format!("C:/Users/{user}/Documents/Yura/a.png");
        let mac = format!("/Users/{user}/repo/x.rs");
        let linux = format!("/home/{user}/repo/y.rs");
        let file_url = format!("file:///C:/Users/{user}/Pictures/b.png");
        let ghp = ["ghp_", &"A".repeat(36)].concat();
        let sk = ["sk-", &"b".repeat(32)].concat();
        let text = format!(
            "see {win} {win_fwd} ![i]({file_url}) {mac} {linux} token {ghp} key {sk} \
             Authorization: Bearer opaquevalue123"
        );
        f.insert("t2", "paths", STAMP, &text);
        let message = f.json("/v1/integrations/t3/threads/t2/messages/paths");
        let clean = message["content"].as_str().unwrap();
        for path in [&win, &win_fwd, &mac, &linux, &file_url] {
            assert!(clean.contains(path.as_str()), "{path} missing from {clean}");
        }
        assert!(
            !clean.contains("%USERPROFILE%") && !clean.contains("~/repo"),
            "{clean}"
        );
        for secret in [ghp.as_str(), sk.as_str(), "opaquevalue123"] {
            assert!(!clean.contains(secret), "{secret} leaked in {clean}");
        }
        let preview = f.json("/v1/integrations/t3/threads")["threads"][0]["preview"].clone();
        assert!(preview.as_str().unwrap().contains(&win), "{preview}");
    }

    #[test]
    fn messages_expose_only_valid_image_attachments_as_daemon_routes() {
        let f = Fixture::new();
        let items = serde_json::json!([
            {"type":"image","id":"t2-img-1","name":"shot KEY=hiddenvalue.png","mimeType":"image/png","sizeBytes":68},
            {"type":"image","id":"t2-img-2","name":"raw.svg","mimeType":"image/svg+xml"},
            {"type":"file","id":"t2-doc","name":"notes.txt","mimeType":"text/plain"},
            {"type":"image","id":"../escape","name":"x.png","mimeType":"image/png"},
            {"type":"image","id":"C:\\Windows\\x.png","mimeType":"image/png"}
        ]);
        f.db.execute(
            "INSERT INTO orchestration_v2_projection_messages VALUES('m','t2','user',?1,json_object('text','see','attachments',json(?2)))",
            params![STAMP, items.to_string()],
        )
        .unwrap();
        f.insert("t2", "plain", STAMP, "no images");
        let base = "/v1/integrations/t3/threads/t2";
        let detail = f.json(base);
        let one = f.json(&format!("{base}/messages/m"));
        for attachments in [&detail["messages"][0]["attachments"], &one["attachments"]] {
            let list = attachments.as_array().unwrap();
            assert_eq!(list.len(), 2, "{attachments}");
            assert_eq!(list[0]["url"], "/v1/integrations/t3/attachments/t2-img-1");
            assert_eq!(list[0]["mime_type"], "image/png");
            assert_eq!(list[0]["size_bytes"], 68);
            assert!(!list[0]["name"].as_str().unwrap().contains("hiddenvalue"));
            assert_eq!(list[1]["id"], "t2-img-2");
            assert!(list[1]["mime_type"].is_null());
        }
        assert_eq!(detail["messages"][1]["attachments"], serde_json::json!([]));
    }

    #[test]
    fn outputs_page_image_only_and_captioned_replies_with_canonical_attachments() {
        let f = Fixture::new();
        let image = json!({"type":"image","id":"pic_1","mimeType":"image/png",
            "name":"shot KEY=hiddenvalue.png","url":"file:///private.png"});
        let invalid = json!({"type":"image","id":"../bad"});
        let file = json!({"type":"file","id":"doc"});
        for (id, role, payload) in [
            ("z", "user", json!({"attachments":[image]})),
            ("y", "assistant", json!({"attachments":[invalid, file]})),
            (
                "x",
                "assistant",
                json!({"attachments":[file, image, invalid]}),
            ),
            (
                "w",
                "assistant",
                json!({"text":"  ", "attachments":[image]}),
            ),
            (
                "v",
                "assistant",
                json!({"text":"caption", "attachments":[image]}),
            ),
        ] {
            f.db.execute(
                "INSERT INTO orchestration_v2_projection_messages VALUES(?1,'t:1',?2,?3,?4)",
                params![id, role, STAMP, payload.to_string()],
            )
            .unwrap();
        }
        let first = f.json(&format!("{OUTPUTS}?limit=1"));
        let latest = &first["outputs"][0];
        assert_eq!(latest["message_id"], "x");
        assert_eq!(latest["preview"], "");
        assert_eq!(latest["total_chars"], 0);
        assert_eq!(latest["truncated"], false);
        let images = &latest["attachments"];
        assert_eq!(images.as_array().unwrap().len(), 1);
        assert_eq!(images[0]["url"], "/v1/integrations/t3/attachments/pic_1");
        assert!(!images.to_string().contains("hiddenvalue"));
        assert_eq!(
            f.json(&format!("{THREAD}/messages/x"))["attachments"],
            *images
        );
        let cursor = first["next_cursor"].as_str().unwrap();
        let rest = f.json(&format!("{OUTPUTS}?cursor={cursor}"));
        assert_eq!(rest["outputs"].as_array().unwrap().len(), 2);
        assert_eq!(rest["outputs"][0]["message_id"], "w");
        assert_eq!(rest["outputs"][0]["attachments"], *images);
        assert_eq!(rest["outputs"][1]["preview"], "caption");
        assert_eq!(rest["outputs"][1]["attachments"], *images);
        assert!(rest["next_cursor"].is_null());
    }

    #[test]
    fn image_only_history_fits_after_text_budget_and_expansion_keeps_the_image_cap() {
        let f = Fixture::new();
        f.insert("t:1", "a", STAMP, "older text");
        let images: Vec<_> = (0..17)
            .map(|i| json!({"type":"image","id":format!("pic_{i}")}))
            .collect();
        for (id, text) in [("b", ""), ("c", "caption")] {
            f.db.execute(
                "INSERT INTO orchestration_v2_projection_messages VALUES(?1,'t:1','assistant',?2,?3)",
                params![id, STAMP, json!({"text":text,"attachments":images}).to_string()],
            )
            .unwrap();
        }
        let page = f.json(&format!("{THREAD}?max_bytes=3"));
        assert_eq!(page["next_before_id"], "b");
        assert_eq!(page["messages"][0]["content"], "");
        assert_eq!(page["messages"][1]["content"], "cap");
        assert_eq!(page["messages"][1]["truncated"], true);
        let full = f.json(&format!("{THREAD}/messages/c"));
        assert_eq!(full["content"], "caption");
        let images = &full["attachments"];
        assert_eq!(images.as_array().unwrap().len(), 16);
        assert_eq!(images[15]["id"], "pic_15");
        assert_eq!(page["messages"][0]["attachments"], *images);
        assert_eq!(page["messages"][1]["attachments"], *images);
        assert_eq!(f.json(OUTPUTS)["outputs"][0]["attachments"], *images);
    }

    #[test]
    fn outputs_span_old_threads_filter_hidden_rows_and_keep_exact_cursor_order() {
        let f = Fixture::new();
        f.db.execute_batch("
            WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<101)
            INSERT INTO orchestration_v2_projection_threads
                SELECT 'extra'||i,'busy','p',i+1,'{}',NULL,NULL FROM n;
            WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<201)
            INSERT INTO orchestration_v2_projection_messages
                SELECT 'user'||i,'t2','user','2026-02-01T00:00:00Z',json_object('text','ignore') FROM n;
        ").unwrap();
        for thread in ["arch", "gone", "other"] {
            f.insert(thread, thread, STAMP, "hidden");
        }
        f.insert("t:1", "blank", STAMP, " \n\t ");
        for i in 0..8 {
            f.insert("t:1", &format!("m{i}"), STAMP, "reply");
        }
        f.insert("t2", "a", "2026-01-01T00:00:00.123457Z", "newest");
        let first = f.json("/v1/integrations/t3/outputs?limit=2");
        assert_eq!(first["outputs"][0]["message_id"], "a");
        assert_eq!(
            first["outputs"][1],
            json!({"thread_id":"t:1","thread_title":"Old","message_id":"m7",
            "preview":"reply","created_at_ms":1767225600123_i64,"truncated":false,"total_chars":5})
        );
        f.insert("t2", "later", "2026-01-02T00:00:00Z", "new arrival");
        f.db.execute(
            "DELETE FROM orchestration_v2_projection_messages WHERE message_id='m7'",
            [],
        )
        .unwrap();
        let cursor = first["next_cursor"].as_str().unwrap();
        let last = f.json(&format!("{OUTPUTS}?cursor={cursor}&limit=7"));
        let ids: Vec<_> = last["outputs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["message_id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["m6", "m5", "m4", "m3", "m2", "m1", "m0"]);
        assert_eq!(last["next_cursor"], Value::Null);
    }

    #[test]
    fn detail_cursors_advance_independently_across_ties() {
        let f = Fixture::new();
        for id in ["a", "b", "c", "d"] {
            f.insert("t:1", id, STAMP, id);
            f.db.execute(
                "INSERT INTO orchestration_v2_projection_turn_items VALUES
                    (?1,'t:1',7,'reasoning','completed',?2,json_object('text',?1))",
                params![id, STAMP],
            )
            .unwrap();
        }
        f.insert("t2", "elsewhere", STAMP, "private");
        let first = f.json(&format!("{THREAD}?limit=2"));
        assert_eq!(first["messages"][0]["message_id"], "c");
        assert_eq!(first["messages"][1]["message_id"], "d");
        assert_eq!(first["traces"][0]["id"], "c");
        assert_eq!(first["next_before_id"], "c");
        assert_eq!(first["next_before_seq"], 7);
        assert_eq!(first["next_before_trace_id"], "c");
        let older = f.json(&format!(
            "{THREAD}?limit=2&before_id=c&before_seq=7&before_trace_id=c"
        ));
        for (i, id) in ["a", "b"].iter().enumerate() {
            assert_eq!(older["messages"][i]["content"], *id);
            assert_eq!(older["traces"][i]["id"], *id);
        }
        assert!(older["next_before_id"].is_null() && older["next_before_seq"].is_null());
        assert_eq!(
            f.json(&format!("{THREAD}?before_id=c"))["traces"],
            json!([])
        );
        let traces = f.json(&format!("{THREAD}?before_seq=8&limit=1"));
        assert_eq!(traces["messages"], json!([]));
        assert_eq!(traces["traces"][0]["id"], "d");
        assert_eq!(
            f.request(&format!("{THREAD}?before_id=elsewhere")).status,
            409
        );
        assert_eq!(
            f.request(&format!("{THREAD}/messages/elsewhere")).status,
            404
        );
        assert_eq!(
            f.request("/v1/integrations/t3/threads/arch/messages/a")
                .status,
            404
        );
    }

    #[test]
    fn previews_expand_by_id_and_report_utf8_boundaries_and_redaction() {
        let f = Fixture::new();
        let preview = "\u{754c}".repeat(PREVIEW_CHARS);
        let exact = "\u{1f333}".repeat(DETAIL_CHARS);
        let long = format!("{exact}x");
        let beyond = format!("{}\u{1f333}", "a".repeat(FULL_BYTES - 1));
        f.insert("t:1", "a", STAMP, &preview);
        f.insert("t:1", "b", STAMP, &exact);
        f.insert("t:1", "c:1", STAMP, &long);
        f.insert("t:1", "d", STAMP, &beyond);
        let outputs = f.json(OUTPUTS);
        let items = &outputs["outputs"];
        assert_eq!(items[3]["truncated"], false);
        assert_eq!(items[3]["preview"], preview);
        assert_eq!(items[1]["truncated"], true);
        assert_eq!(items[1]["total_chars"], DETAIL_CHARS + 1);
        assert_eq!(items[1]["preview"], "\u{1f333}".repeat(PREVIEW_CHARS));
        let preview_page = f.json(THREAD);
        assert_eq!(preview_page["messages"][2]["content"], long);
        assert_eq!(preview_page["messages"][2]["truncated"], false);
        assert_eq!(preview_page["messages"][3]["truncated"], true);
        assert_eq!(
            preview_page["messages"][3]["content"],
            "a".repeat(DEFAULT_CHARS)
        );
        let small = f.json(&format!("{THREAD}?before_id=d&max_bytes=7"));
        assert_eq!(small["messages"][0]["content"], "\u{1f333}");
        assert_eq!(small["next_before_id"], "c:1");
        let detail = f.json(&format!("{THREAD}?max_chars={DETAIL_CHARS}"));
        assert_eq!(detail["messages"][1]["truncated"], false);
        assert_eq!(detail["messages"][2]["truncated"], true);
        assert_eq!(detail["messages"][2]["content"], exact);
        let expanded = f.json("/v1/integrations/t3/threads/t%3A1/messages/c%3A1");
        assert_eq!(expanded["content"], long);
        assert_eq!(expanded["truncated"], false);
        assert_eq!(
            small["messages"][0]["content_revision"],
            expanded["content_revision"]
        );
        assert_eq!(
            detail["messages"][2]["content_revision"],
            expanded["content_revision"]
        );
        let capped = f.json(&format!("{THREAD}/messages/d"));
        assert_eq!(capped["truncated"], true);
        assert_eq!(capped["total_chars"], FULL_BYTES);
        assert_eq!(capped["content"].as_str().unwrap().len(), FULL_BYTES - 1);
        assert_eq!(
            capped["content_revision"],
            blake3::hash(beyond.as_bytes()).to_hex().to_string()
        );
        assert_eq!(
            preview_page["messages"][3]["content_revision"],
            capped["content_revision"]
        );
        f.insert(
            "t:1",
            "secret",
            STAMP,
            "Bearer example-secret-token-1234567890",
        );
        let full = f.json(&format!("{THREAD}/messages/secret"));
        assert!(
            full["content"]
                .as_str()
                .unwrap()
                .contains(fw_core::secrets::REDACTED)
        );
        assert!(!full["content"].as_str().unwrap().contains("example-secret"));
        assert_eq!(
            full["content_revision"],
            blake3::hash(full["content"].as_str().unwrap().as_bytes())
                .to_hex()
                .to_string()
        );
        assert_eq!(f.json(OUTPUTS)["outputs"][0]["preview"], full["content"]);
    }

    #[test]
    fn message_revision_changes_on_equal_length_edit_beyond_both_caps() {
        let f = Fixture::new();
        let prefix = "a".repeat(FULL_BYTES);
        f.insert("t:1", "m", STAMP, &format!("{prefix}x"));
        let before = f.json(&format!("{THREAD}?max_chars=4"));
        let first = f.json(&format!("{THREAD}/messages/m"));
        f.db.execute(
            "UPDATE orchestration_v2_projection_messages SET payload_json=json_object('text',?1) WHERE message_id='m'",
            [format!("{prefix}y")],
        ).unwrap();
        let after = f.json(&format!("{THREAD}?max_chars=4"));
        let second = f.json(&format!("{THREAD}/messages/m"));
        assert_eq!(first["content"], second["content"]);
        assert_eq!(first["total_chars"], second["total_chars"]);
        assert_eq!(
            before["messages"][0]["content"],
            after["messages"][0]["content"]
        );
        assert_eq!(
            before["messages"][0]["content_revision"],
            first["content_revision"]
        );
        assert_eq!(
            after["messages"][0]["content_revision"],
            second["content_revision"]
        );
        assert_ne!(first["content_revision"], second["content_revision"]);
    }

    #[test]
    fn default_page_keeps_long_replies_streaming_state_and_completed_children() {
        let f = Fixture::new();
        // Longer than the old 768-character preview and the old 12 KiB page budget.
        let long = "x".repeat(20_000);
        f.insert("t:1", "long", STAMP, &long);
        f.db.execute(
            "INSERT INTO orchestration_v2_projection_messages VALUES('live','t:1','assistant',?1,\
             json_object('text','partial','streaming',json('true')))",
            [STAMP],
        )
        .unwrap();
        f.db.execute_batch(
            "INSERT INTO orchestration_v2_projection_subagents VALUES
             ('done','t:1','completed',5,json_object('title','Finished','model','sol',
               'startedAt','2026-02-01T00:00:00Z'),'child-done','2026-02-01T00:05:00Z'),
             ('run','t:1','running',1,json_object('title','Active'),'child-run',NULL);",
        )
        .unwrap();
        let page = f.json(THREAD);
        let [live, whole] = &page["messages"].as_array().unwrap()[..] else {
            panic!("{page}")
        };
        assert_eq!(live["message_id"], "live");
        assert_eq!(live["streaming"], true);
        assert_eq!(whole["content"], long);
        assert_eq!(whole["truncated"], false);
        assert_eq!(whole["streaming"], false);
        let single = f.json(&format!("{THREAD}/messages/live"));
        assert_eq!(single["streaming"], true);
        // Active children sort first. Finished ones remain with their timing fields.
        let [active, finished] = &page["subagents"].as_array().unwrap()[..] else {
            panic!("{page}")
        };
        assert_eq!(active["id"], "run");
        assert_eq!(active["completed_at"], Value::Null);
        assert_eq!(active["started_at"], Value::Null);
        assert_eq!(finished["id"], "done");
        assert_eq!(finished["status"], "completed");
        assert_eq!(finished["child_thread_id"], "child-done");
        assert_eq!(finished["model"], "sol");
        assert_eq!(finished["started_at"], "2026-02-01T00:00:00Z");
        assert_eq!(finished["completed_at"], "2026-02-01T00:05:00Z");
        assert_eq!(page["subagents_total"], 2);
        assert_eq!(page["subagents_truncated"], false);
    }

    #[test]
    fn subthreads_default_to_running_and_newest_and_page_to_the_oldest() {
        const CHILDREN: usize = 101;
        let f = Fixture::new();
        f.db.execute(
            "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<?1)
             INSERT INTO orchestration_v2_projection_subagents
                 SELECT printf('s%03d',i),'t:1','completed',i,json_object('title','Child'),
                        printf('c%03d',i),'2026-02-01T00:05:00Z' FROM n",
            [CHILDREN as i64],
        )
        .unwrap();
        // The oldest child still runs, so it leads the newest 20.
        f.db.execute_batch(
            "UPDATE orchestration_v2_projection_subagents SET completed_at=NULL WHERE subagent_id='s001'",
        )
        .unwrap();
        let ids = |page: &Value| -> Vec<String> {
            let rows = page["subagents"].as_array().unwrap();
            rows.iter().map(|row| row["id"].as_str().unwrap().to_owned()).collect()
        };
        let mut page = f.json(THREAD);
        let mut seen = ids(&page);
        assert_eq!(seen.len(), 21);
        assert_eq!(seen[..2], ["s001", "s101"]);
        assert_eq!(page["subagents_total"], CHILDREN);
        assert_eq!(page["subagents_truncated"], true);
        assert_eq!(page["subthread_total"], CHILDREN);
        assert_eq!(page["subthread_running"], 1);
        while let Some(cursor) = page["subthreads_next_cursor"].as_str() {
            assert_eq!(page["subthreads_has_more"], true);
            page = f.json(&format!(
                "{THREAD}?limit=1&subthreads_limit=30&subthreads_cursor={cursor}"
            ));
            seen.extend(ids(&page));
        }
        assert_eq!(page["subthreads_has_more"], false);
        assert_eq!(seen.len(), CHILDREN);
        assert_eq!(seen.last().unwrap(), "s002");
        for query in ["subthreads_limit=0", "subthreads_limit=101", "subthreads_cursor=zz"] {
            assert_eq!(f.request(&format!("{THREAD}?{query}")).status, 400, "{query}");
        }
    }

    #[test]
    fn default_pages_continue_past_both_legacy_caps_and_accept_long_imported_ids() {
        let f = Fixture::new();
        f.db.execute_batch("
            WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<51)
            INSERT INTO orchestration_v2_projection_messages
                SELECT printf('m%02d',i),'t:1','assistant','2026-02-01T00:00:00Z',json_object('text','answer') FROM n;
            WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<31)
            INSERT INTO orchestration_v2_projection_turn_items
                SELECT printf('s%02d',i),'t:1',i,'reasoning','completed',i,'{}' FROM n;
        ").unwrap();
        let first = f.json(THREAD);
        assert_eq!(first["messages"].as_array().unwrap().len(), 10);
        assert_eq!(first["next_before_id"], "m42");
        assert_eq!(first["traces"].as_array().unwrap().len(), 30);
        assert_eq!(first["next_before_seq"], 2);
        let budget = f.json(&format!("{THREAD}?max_bytes=12"));
        assert_eq!(budget["messages"].as_array().unwrap().len(), 2);
        assert_eq!(budget["next_before_id"], "m50");
        let first = f.json(&format!("{THREAD}?limit=50"));
        assert_eq!(first["messages"].as_array().unwrap().len(), 50);
        assert_eq!(first["traces"].as_array().unwrap().len(), 31);
        assert_eq!(first["next_before_id"], "m02");
        assert!(first["next_before_seq"].is_null());
        let last = f.json(&format!("{THREAD}?before_id=m02&before_seq=2"));
        assert_eq!(last["messages"].as_array().unwrap().len(), 1);
        assert_eq!(last["messages"][0]["message_id"], "m01");
        assert_eq!(last["traces"].as_array().unwrap().len(), 1);
        assert_eq!(last["traces"][0]["id"], "s01");
        let imported = format!("import%3A{}", "x".repeat(300));
        f.insert("t:1", &imported, STAMP, "imported");
        let path = format!("{THREAD}/messages/{}", imported.replace('%', "%25"));
        assert_eq!(f.json(&path)["content"], "imported");
        let all = f.json(&format!("{OUTPUTS}?limit=100"));
        assert_eq!(all["outputs"].as_array().unwrap().len(), 52);
        assert!(all["next_cursor"].is_null());
    }

    #[test]
    fn auth_precedes_query_validation_and_new_routes_are_read_only() {
        let st = t3_quota_status(NOW);
        let p = providers();
        let snap = Snapshot {
            status: &st.into(),
            providers: &p,
        };
        let token = bearer();
        let hdr = auth(&format!("Bearer {TOKEN}"));
        {
            let base = "/v1/integrations/t3";
            for suffix in ["outputs", "threads/abc", "threads/abc/messages/m1"] {
                let path = format!("{base}/{suffix}");
                for tok in [None, Some(&token)] {
                    assert_eq!(
                        route_at(&get(&format!("{path}?bad"), ""), &snap, tok, at(NOW)).status,
                        401
                    );
                }
                assert_eq!(
                    route_at(&post(&path, &hdr, b"{}"), &snap, Some(&token), at(NOW)).status,
                    405
                );
            }
        }
        for suffix in [
            "outputs?limit=0",
            "outputs?limit=101",
            "outputs?limit=1&limit=2",
            "outputs?cursor=ff",
            "outputs?cursor=nothex",
            "outputs?offset=1",
            "outputs?before_id=a",
            "threads/a?before_seq=-1",
            "threads/a?limit=101",
            "threads/a?before_id=..",
            "threads/a?before_trace_id=b",
            "threads/a?cursor=aa",
            "threads/a/messages/a%2Fb",
            "threads/a/messages/m?limit=1",
            "threads/a/messages/..",
            "threads/a/messages/",
        ] {
            let raw = get(&format!("/v1/integrations/t3/{suffix}"), &hdr);
            assert_eq!(
                route_at(&raw, &snap, Some(&token), at(NOW)).status,
                400,
                "{suffix}"
            );
        }
    }
}
