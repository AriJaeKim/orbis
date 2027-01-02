mod blackboard_routes_tests {
    use super::*;
    use crate::collab_blackboard::BlackboardStore;
    use std::io::{BufRead, BufReader};
    use std::path::Path;

    const BOARD: &str = "/v1/blackboard";
    const ACK: &str = "/v1/blackboard/ack";

    fn start(dir: &Path) -> LoopbackServer {
        LoopbackServer::bind(0, Some(bearer()))
            .unwrap()
            .with_modular_choices(ModularChoicesStore::new(dir))
    }

    fn write(server: &LoopbackServer, path: &str, value: &Value, expected: u16) -> Value {
        let request = post(path, &schedule_auth(), value.to_string().as_bytes());
        let (status, reply) = schedule_socket_exchange(server, &request);
        assert_eq!(status, expected, "{reply}");
        reply
    }

    fn page(server: &LoopbackServer, query: &str) -> Value {
        let request = get(
            &format!("{BOARD}?topic=build%2Btest&{query}"),
            &schedule_auth(),
        );
        let (status, reply) = schedule_socket_exchange(server, &request);
        assert_eq!(status, 200, "{reply}");
        reply
    }

    fn sample() -> Value {
        json!({"topic":"build+test","author":"sam","kind":"note","body":"first note",
               "ttl_ms":600000,"idempotency_key":"build-1"})
    }

    #[test]
    fn rejects_positional_posts_acks_and_cursors() {
        let dir = crate::storage::tests::TempDir::new("blackboard-shapes");
        let server = start(dir.path());
        write(
            &server,
            BOARD,
            &json!(["build+test", "sam", "note", "first", null, null]),
            400,
        );
        write(&server, BOARD, &sample(), 200);
        let cursor = &page(&server, "limit=1")["next_cursor"];
        write(&server, ACK, &json!(["build+test", "r", cursor]), 400);
        let ack = json!({"topic":"build+test","reader":"r","cursor":[cursor["updated_ms"],cursor["seq"]]});
        write(&server, ACK, &ack, 400);
        assert_eq!(
            page(&server, "reader=r")["items"].as_array().unwrap().len(),
            1
        );
    }

    #[test]
    fn explicit_cursor_still_validates_reader() {
        let dir = crate::storage::tests::TempDir::new("blackboard-reader");
        let server = start(dir.path());
        let cursor = "cursor=%7B%22updated_ms%22%3A0%2C%22seq%22%3A0%7D";
        page(&server, &format!("{cursor}&reader=r"));
        for reader in [
            "",
            &"r".repeat(crate::collab_blackboard::MAX_AUTHOR_BYTES + 1),
        ] {
            let path = format!("{BOARD}?topic=build%2Btest&reader={reader}&{cursor}");
            let (status, reply) = schedule_socket_exchange(&server, &get(&path, &schedule_auth()));
            assert_eq!(status, 400);
            assert_eq!(reply["error"]["code"], "invalid_reader");
        }
    }

    #[test]
    fn restart_keyset_retry_monotonic_ack_and_live_sse() {
        let dir = crate::storage::tests::TempDir::new("blackboard-http");
        let post = sample();
        let first = {
            let server = start(dir.path());
            let entry = write(&server, BOARD, &post, 200);
            let path = BlackboardStore::for_state_dir(dir.path())
                .db_path()
                .to_owned();
            let conn = rusqlite::Connection::open(path).unwrap();
            let mode: String = conn
                .pragma_query_value(None, "journal_mode", |r| r.get(0))
                .unwrap();
            assert_eq!(mode, "wal");
            entry
        };
        let server = start(dir.path());
        let initial = page(&server, "limit=1");
        assert_eq!(initial["items"][0]["entry"], first);
        assert_eq!(initial["has_more"], false);
        let cursor = &initial["next_cursor"];
        assert_eq!(write(&server, BOARD, &post, 200), first);
        for key in ["topic", "author", "kind", "body", "ttl_ms"] {
            let mut changed = post.clone();
            changed[key] = if key == "ttl_ms" {
                json!(12345)
            } else {
                json!("different")
            };
            assert_eq!(
                write(&server, BOARD, &changed, 409)["error"]["code"],
                "idempotency_conflict"
            );
        }
        assert_eq!(
            BlackboardStore::for_state_dir(dir.path())
                .raw_count()
                .unwrap(),
            1
        );
        assert_eq!(server.event_bus().latest_id(), 0);
        let ack = |cursor: &Value| json!({"topic":"build+test","reader":"r","cursor":cursor});
        assert_eq!(write(&server, ACK, &ack(cursor), 200)["cursor"], *cursor);
        assert_eq!(page(&server, "reader=r")["items"], json!([]));

        let mut stream = TcpStream::connect(server.local_addr().unwrap()).unwrap();
        stream
            .set_read_timeout(Some(SCHEDULE_SOCKET_TIMEOUT))
            .unwrap();
        stream
            .write_all(&get("/v1/events/stream", &schedule_auth()))
            .unwrap();
        assert!(
            server
                .serve_one(&Snapshot {
                    status: &status().into(),
                    providers: &providers()
                })
                .unwrap()
        );
        let mut stream = BufReader::new(stream);
        let mut line = String::new();
        stream.read_line(&mut line).unwrap();
        assert!(line.starts_with("HTTP/1.1 200"), "{line}");
        let mut second = post.clone();
        second["body"] = json!("follow up");
        second["idempotency_key"] = json!("build-2");
        let entry = write(&server, BOARD, &second, 200);
        assert_eq!(write(&server, BOARD, &second, 200), entry);
        assert_eq!(server.event_bus().latest_id(), 1);
        for _ in 0..32 {
            line.clear();
            assert_ne!(stream.read_line(&mut line).unwrap(), 0);
            if line.trim() == "event: blackboard_posted" {
                break;
            }
        }
        assert_eq!(line.trim(), "event: blackboard_posted");
        line.clear();
        stream.read_line(&mut line).unwrap();
        let event: Value = serde_json::from_str(line.strip_prefix("data: ").unwrap()).unwrap();
        assert_eq!(event["topic"], post["topic"]);
        assert_eq!(event["id"], entry["id"]);
        assert_eq!(event["transport"]["domain"], "blackboard");
        assert!(event.get("body").is_none() && event.get("idempotency_key").is_none());
        server.event_bus().close();

        let one = page(&server, "limit=1");
        assert_eq!(one["has_more"], true);
        assert_eq!(one["next_cursor"], *cursor);
        let encoded = format!(
            "%7B%22updated_ms%22%3A{}%2C%22seq%22%3A{}%7D",
            cursor["updated_ms"], cursor["seq"]
        );
        let two = page(&server, &format!("after_cursor={encoded}&limit=1"));
        assert_eq!(two["items"][0]["entry"], entry);
        assert_eq!(two["has_more"], false);
        assert_eq!(two, page(&server, "reader=r"));
        assert_eq!(two, page(&server, &format!("cursor={encoded}")));
        let next = &two["next_cursor"];
        write(&server, ACK, &ack(next), 200);
        write(&server, ACK, &ack(next), 200);
        write(&server, ACK, &ack(cursor), 400);
        let mut wrong_topic = ack(next);
        wrong_topic["topic"] = json!("other");
        write(&server, ACK, &wrong_topic, 400);
        drop(server);
        let resumed = page(&start(dir.path()), "reader=r");
        assert_eq!(resumed["next_cursor"], *next);
        assert_eq!(resumed["items"], json!([]));
    }

    #[test]
    fn byte_limited_page_resumes_after_the_last_returned_item() {
        let dir = crate::storage::tests::TempDir::new("blackboard-page");
        let server = start(dir.path());
        let mut input = sample();
        input.as_object_mut().unwrap().remove("idempotency_key");
        input["body"] = json!("x".repeat(crate::collab_blackboard::MAX_BODY_BYTES));
        for author in 0..13 {
            input["author"] = json!(format!("author-{author}"));
            write(&server, BOARD, &input, 200);
        }
        let first = page(&server, "limit=500");
        let count = first["items"].as_array().unwrap().len();
        assert!((1..13).contains(&count));
        assert_eq!(first["has_more"], true);
        assert_eq!(first["next_cursor"], first["items"][count - 1]["cursor"]);
        let ack = json!({"topic":"build+test","reader":"r","cursor":first["next_cursor"]});
        write(&server, ACK, &ack, 200);
        let rest = page(&server, "reader=r");
        assert_eq!(
            rest["items"][0]["entry"]["author"],
            format!("author-{count}")
        );
        assert_eq!(count + rest["items"].as_array().unwrap().len(), 13);
        assert_eq!(rest["has_more"], false);
    }

    #[test]
    fn rejects_invalid_queries_and_requires_authentication() {
        let dir = crate::storage::tests::TempDir::new("blackboard-validation");
        let server = start(dir.path());
        for request in [get(BOARD, ""), post(BOARD, "", b"{}"), post(ACK, "", b"{}")] {
            assert_eq!(schedule_socket_exchange(&server, &request).0, 401);
        }
        assert_eq!(
            schedule_socket_exchange(&server, &get(ACK, &schedule_auth())).0,
            405
        );
        for query in [
            "",
            "topic=a&limit=0",
            "topic=a&limit=501",
            "topic=a&offset=5",
            "topic=a&topic=b",
            "topic=a&cursor=invalid",
            "topic=a&cursor=%5B0%2C0%5D",
            "topic=a&after_cursor=%5B0%2C0%5D",
            "topic=a&reader=",
        ] {
            assert_eq!(
                schedule_socket_exchange(
                    &server,
                    &get(&format!("{BOARD}?{query}"), &schedule_auth())
                )
                .0,
                400,
                "{query}"
            );
        }
        let mut post = sample();
        post["idempotency_key"] = json!("");
        write(&server, BOARD, &post, 400);
        post.as_object_mut().unwrap().remove("idempotency_key");
        write(&server, BOARD, &post, 200);
        assert_eq!(server.event_bus().latest_id(), 1);
    }
}
