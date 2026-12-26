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
