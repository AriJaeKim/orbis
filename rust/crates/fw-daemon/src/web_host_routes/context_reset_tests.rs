#[test]
fn context_actions_archived_orbit_prompts_respect_both_clear_boundaries() {
    for handoff in [None, Some("Latest answer")] {
        let (root, store) = saved_chat("codex", "gpt-6.3-astra");
        append_thread_prompt_message(&store, "chat", "user", "Original notes", fixed_now())
            .unwrap();
        append_thread_prompt_message(&store, "chat", "assistant", "Latest answer", fixed_now())
            .unwrap();
        let plan = store
            .get_thread("chat")
            .unwrap()
            .manual_clear(handoff, fixed_now())
            .unwrap();
        store.commit_auto_clear(plan).unwrap();
        store
            .patch_thread(
                "chat",
                crate::threads::ThreadPatch {
                    archived: Some(true),
                    ..Default::default()
                },
            )
            .unwrap();

        let reopened = ThreadStore::open(&root).unwrap();
        let thread = reopened.get_thread("chat").unwrap();
        assert!(thread.archived);
        // Orbit supplies visible rows without recording or logging the prompt.
        let body = json!({"thread_id":"chat", "provider":"auto", "prompt":"Continue",
            "history":[{"role":"user","content":"Original notes"},
                       {"role":"assistant","content":"Latest answer"}]});
        let history = prompt_history(reopened, body);
        assert_eq!(history.len(), usize::from(handoff.is_some()));
        if handoff.is_some() {
            assert_eq!(
                history[0].content,
                thread.verified_history().unwrap().0[0].content
            );
            assert!(history[0].verified_handoff && history[0].generated_snapshot);
        }
    }
}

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
