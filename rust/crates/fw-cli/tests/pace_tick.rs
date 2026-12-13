#![cfg(feature = "host-auth")]
#[path = "../../fw-daemon/tests/support/pace_tick.rs"]
mod pace_tick;

#[test]
fn pace_reads_daemon_balance_input() {
    pace_tick::with_tick(|root, now| {
        let result = fw_cli::pace::run_pace(
            root,
            chrono::DateTime::from_timestamp(now, 0)
                .unwrap()
                .fixed_offset(),
        );
        let rows = &result.json_output["providers"];
        assert_eq!(rows[0]["known"], false);
        assert!(rows[0]["used_pct"].is_null());
        assert_eq!(rows[1]["used_pct"], 19.62);
        assert_eq!(rows[2]["used_pct"], 37.0);
        assert_eq!(rows[2]["even_pct"], 49.8);
    });
}
