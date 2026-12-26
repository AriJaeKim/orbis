#[test]
fn context_actions_truncated_browser_snapshot_requires_the_full_verified_boundary() {
    let (store, _) = cleared_chat(false);
    let reply = format!("{} final result", "done ".repeat(270));
    let plan = store
        .get_thread("chat")
        .unwrap()
        .manual_clear(Some(&reply), fixed_now())
        .unwrap();
    store.commit_auto_clear(plan).unwrap();
    let thread = store.get_thread("chat").unwrap();
    let snapshot = &thread.verified_history().unwrap().0[0].content;
    let prefix =
        String::from_utf16(&snapshot.encode_utf16().take(1400).collect::<Vec<_>>()).unwrap();
    assert_ne!(&prefix, snapshot);
    append_thread_prompt_message(&store, "chat", "user", "Continue", fixed_now()).unwrap();
    let history = browser_history(
        store,
        json!([
            {"role":"user","content":"old request"},
            {"role":"assistant","content":prefix},
            {"role":"assistant","content":"unverified tail"}
        ]),
    );
    assert_eq!(history.len(), 1);
    assert_eq!(&history[0].content, snapshot);
    assert!(history[0].content.contains("final result"));
    assert!(history[0].verified_handoff && history[0].generated_snapshot);
}

#[test]
fn context_actions_clean_reset_replaces_stale_browser_history_with_only_new_turns() {
    for with_reply in [false, true] {
        let (store, _) = cleared_chat(false);
        let plan = store
            .get_thread("chat")
            .unwrap()
            .manual_clear(None, fixed_now())
            .unwrap();
        store.commit_auto_clear(plan).unwrap();
        if with_reply {
            append_thread_prompt_message(&store, "chat", "assistant", "New answer", fixed_now())
                .unwrap();
            append_thread_prompt_message(&store, "chat", "user", "Continue", fixed_now()).unwrap();
        }
        let history = browser_history(
            store,
            json!([
                {"role":"user","content":"Original notes"},
                {"role":"assistant","content":"Keep the summary"}
            ]),
        );
        assert_eq!(history.len(), usize::from(with_reply));
        if with_reply {
            assert_eq!(history[0].content, "New answer");
            assert!(!history[0].verified_handoff);
        }
    }
}
