use super::pace_tick;

#[test]
fn pace_status_reads_daemon_balance_input() {
    pace_tick::with_tick(|root, now| {
        let result =
            fw_mcp::tools::pace_status::handle_call(root, &Default::default(), now as f64).unwrap();
        let lines = &result.payload["lines"];
        assert!(
            lines[0]
                .as_str()
                .unwrap()
                .starts_with("claude: unknown (stale")
        );
        assert!(lines[1].as_str().unwrap().starts_with("gemini: wk 19.6%"));
        assert!(
            lines[2]
                .as_str()
                .unwrap()
                .starts_with("codex: wk 37% (max 38%) | even 49.8%")
        );
        assert!(
            lines[2]
                .as_str()
                .unwrap()
                .contains("five_hour=not_applicable")
        );
    });
}
