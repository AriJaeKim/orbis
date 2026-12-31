#[test]
fn blackboard_tools_dispatch_with_keyset_and_surface_conflict() {
    let cursor = json!({"updated_ms":20,"seq":7});
    let post = json!({"topic":"a+b","author":"sam","kind":"note","body":"hello",
        "ttl_ms":60000,"idempotency_key":"retry"});
    let ack = json!({"topic":"a+b","reader":"r & s","cursor":cursor});
    let page = json!({"items":[],"next_cursor":cursor,"has_more":false});
    let encoded = concat!(
        "GET /v1/blackboard?topic=a%2Bb&reader=r%20%26%20s",
        "&cursor=%7B%22updated_ms%22%3A20%2C%22seq%22%3A7%7D&limit=1"
    );
    let (skill, worker) = spawn_daemon(vec![
        exchange("POST /v1/blackboard", post.clone(), 200, json!({"id":7})),
        exchange(encoded, Value::Null, 200, page.clone()),
        exchange(
            "POST /v1/blackboard/ack",
            ack.clone(),
            200,
            json!({"cursor":cursor}),
        ),
        exchange(
            "POST /v1/blackboard",
            post.clone(),
            409,
            json!({"error":{"code":"idempotency_conflict"}}),
        ),
    ]);
    assert_eq!(
        assert_ok(skill.call("blackboard_post", post.clone()))["id"],
        7
    );
    let read = json!({"topic":"a+b","reader":"r & s","cursor":cursor,"limit":1});
    assert_eq!(assert_ok(skill.call("blackboard_read", read)), page);
    assert_eq!(
        assert_ok(skill.call("blackboard_ack", ack))["cursor"],
        cursor
    );
    let conflict = skill.call("blackboard_post", post);
    assert!(conflict.is_error);
    assert_eq!(conflict.payload["reason"], "idempotency_conflict");
    assert_eq!(conflict.payload["http_status"], 409);
    worker.join().unwrap();
}

#[test]
fn blackboard_tools_reject_invalid_arguments_before_connecting() {
    let skill = SkillDir::new();
    for (name, args) in [
        (
            "blackboard_post",
            json!({"topic":"a","kind":"x","author":"y","body":"hi","idempotency_key":""}),
        ),
        ("blackboard_read", json!({"topic":"a","cursor":{"seq":1}})),
        (
            "blackboard_ack",
            json!({"topic":"a","reader":"r","cursor":{"seq":1,"updated_ms":-1}}),
        ),
    ] {
        assert!(
            call_tool(name, args.as_object().unwrap(), &skill.0, None, 0.0).is_err(),
            "{name}"
        );
    }
}
