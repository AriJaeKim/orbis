use super::*;

#[test]
fn collab_lines_preserve_body_offsets() {
    for text in ["", "\n", "\n\n", "é", "中\r\n🙂\n", "a\n\nb", "### [N]\r"] {
        assert!(collab_lines(text).eq(text.split_inclusive('\n')));
    }
}
use serde_json::json;

const REPO: &str = "owner/repository";
const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
const NEW_HEAD: &str = "abcdef0123456789abcdef0123456789abcdef01";

fn pr(head: &str, draft: bool, body: &str, mergeable: Mergeability) -> GithubPr {
    GithubPr {
        number: 42,
        head_ref_oid: head.into(),
        is_draft: draft,
        body: Some(body.into()),
        mergeable,
    }
}

#[test]
fn wake_router_bot_loop_window_allows_normal_and_one_way_handoffs() {
    let mut guard = BotLoopGuard::default();
    let start_ms = 1_800_000_000_000;
    for i in 0..MAX_BOT_EXCHANGES_IN_WINDOW * 2 {
        let now_ms = start_ms + i as i64 * MILLIS_PER_SEC;
        assert!(guard.admit("alpha", "beta", now_ms));
        assert!(guard.admit("beta", "gamma", now_ms));
        assert!(guard.admit("gamma", "alpha", now_ms));
    }
    assert!(guard.active_holds(start_ms).is_empty());
}

#[test]
fn wake_router_bot_loop_holds_both_directions_until_window_expires() {
    let mut guard = BotLoopGuard::default();
    let start_ms = 1_800_000_000_000;
    for i in 0..=MAX_BOT_EXCHANGES_IN_WINDOW {
        let (sender, target) = if i % 2 == 0 {
            ("alpha", "beta")
        } else {
            ("beta", "alpha")
        };
        assert!(guard.admit(sender, target, start_ms + i as i64 * MILLIS_PER_SEC));
    }
    let now_ms = start_ms + (MAX_BOT_EXCHANGES_IN_WINDOW as i64 + 1) * MILLIS_PER_SEC;
    assert!(!guard.admit("beta", "alpha", now_ms));
    assert!(!guard.admit("alpha", "beta", now_ms));
    assert!(guard.admit("alpha", "gamma", now_ms));
    let holds = guard.active_holds(now_ms);
    assert_eq!(holds.len(), 1);
    assert_eq!(holds[0].reason, WakeHoldReason::BotLoop);
    assert!(guard.admit("beta", "alpha", holds[0].until_ms));
}

fn guarded_router(dir: &Path) -> Arc<WakeRouter> {
    let config = WakeConfig::from_config(
        &json!({"daemon_wake_router": {
            "enabled": true, "channels": {"team": "channel.md"}, "human_authors": ["operator"],
            "subscribers": {"alpha": {"aliases":["a-bot"], "provider":"codex"}, "beta": {}}
        }}),
        dir,
    )
    .unwrap();
    WakeRouter::open(config, dir).unwrap().unwrap()
}

#[test]
fn wake_router_collab_guard_recognizes_aliases_and_human_reset() {
    let dir = crate::storage::tests::temp_root("fw-wake-bot-loop");
    let router = guarded_router(&dir);
    let stamp = "2027-01-15 08:00 +0000";
    let now_ms = DateTime::parse_from_str(stamp, "%Y-%m-%d %H:%M %z")
        .unwrap()
        .timestamp_millis();
    let mut log = String::new();
    for i in 0..MAX_BOT_EXCHANGES_IN_WINDOW + 3 {
        let (sender, target) = if i % 2 == 0 {
            ("a-bot", "beta")
        } else {
            ("beta", "alpha")
        };
        log.push_str(&format!(
            "### [{sender}] {stamp} | NOTE message {i}\n\n@{target}\n"
        ));
    }
    let mut state = router.state.lock().unwrap();
    state.update_channel("team", &log, &router.config, now_ms);
    assert_eq!(state.events.len(), MAX_BOT_EXCHANGES_IN_WINDOW + 1);
    assert_eq!(state.bot_loops.active_holds(now_ms).len(), 1);
    log.push_str(&format!(
        "### [operator] {stamp} | NOTE human reply\n\n@alpha\n"
    ));
    log.push_str(&format!("### [a-bot] {stamp} | NOTE resumed\n\n@beta\n"));
    state.update_channel("team", &log, &router.config, now_ms);
    assert!(state.bot_loops.active_holds(now_ms).is_empty());
    assert_eq!(state.events.len(), MAX_BOT_EXCHANGES_IN_WINDOW + 3);
    assert!(state.events[state.events.len() - 2].human_originated);
    assert_eq!(state.events.back().unwrap().recipients, ["beta"]);
    drop(state);
    drop(router);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn wake_router_holds_automated_retries_by_target_and_provider() {
    let dir = crate::storage::tests::temp_root("fw-wake-delivery-hold");
    let router = guarded_router(&dir);
    let now = Instant::now();
    let cooldown = Duration::from_secs(AUTH_BILLING_HOLD_COOLDOWN_SECS);
    let report =
        |provider: &str, http_status, code: Option<&str>| WakeDeliveryFeedback::Failed {
            target: "alpha".into(),
            provider: provider.into(),
            http_status,
            code: code.map(str::to_owned),
        };
    let mut state = router.state.lock().unwrap();
    let log = "### [beta] 2027-01-15 08:00 +0000 | NOTE automated\n\n@alpha\n\n### [operator] 2027-01-15 08:00 +0000 | NOTE human\n\n@alpha\n";
    state.update_channel("team", log, &router.config, 1_800_000_000_000);
    drop(state);
    assert!(
        router
            .delivery_feedback(report("other", Some(HTTP_UNAUTHORIZED), None), now)
            .is_err()
    );
    for (status, code) in [
        (Some(503), None),
        (None, Some("timeout")),
        (Some(429), None),
    ] {
        router
            .delivery_feedback(report("codex", status, code), now)
            .unwrap();
        assert_eq!(
            router.status_at(now, 0)["events"].as_array().unwrap().len(),
            2
        );
    }
    router
        .delivery_feedback(report("codex", Some(HTTP_UNAUTHORIZED), None), now)
        .unwrap();
    let held = router.status_at(now, 0);
    assert_eq!(held["delivery_holds"][0]["reason"], "authentication");
    assert_eq!(held["delivery_holds"][0]["target"], "alpha");
    assert_eq!(held["events"].as_array().unwrap().len(), 1);
    assert_eq!(held["events"][0]["human_originated"], true);
    router
        .delivery_feedback(
            report("codex", None, Some("insufficient_quota")),
            now + cooldown / 2,
        )
        .unwrap();
    assert_eq!(
        router.status_at(now + cooldown, 0)["events"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    router
        .delivery_feedback(
            report("codex", None, Some("credit_balance_too_low")),
            now + cooldown,
        )
        .unwrap();
    assert_eq!(
        router.status_at(now + cooldown, 0)["delivery_holds"][0]["reason"],
        "billing"
    );
    router
        .delivery_feedback(
            WakeDeliveryFeedback::Cleared {
                target: "alpha".into(),
                provider: "codex".into(),
            },
            now + cooldown,
        )
        .unwrap();
    assert_eq!(
        router.status_at(now + cooldown, 0)["delivery_holds"],
        json!([])
    );
    assert_eq!(
        auth_billing_failure(Some(HTTP_FORBIDDEN), None),
        Some(WakeHoldReason::Authentication)
    );
    assert_eq!(
        auth_billing_failure(Some(HTTP_PAYMENT_REQUIRED), None),
        Some(WakeHoldReason::Billing)
    );
    assert_eq!(
        auth_billing_failure(None, Some("invalid_api_key")),
        Some(WakeHoldReason::Authentication)
    );
    drop(router);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn wake_router_tracks_exact_head_regression_draft_and_mergeability() {
    let mut state = State::default();
    let targets = ["review".into(), "review".into()];
    let mut update = |head, draft, body, mergeable| {
        assert!(state.update_prs(REPO, &targets, vec![pr(head, draft, body, mergeable)]));
        state.sequence
    };
    assert_eq!(update(HEAD, true, "", Mergeability::Unknown), 0);
    assert_eq!(
        update(
            HEAD,
            true,
            "Regression: PASS at abcdef0",
            Mergeability::Unknown
        ),
        0
    );
    assert_eq!(
        update(
            HEAD,
            true,
            "- Regression: PASS@0123456",
            Mergeability::Mergeable
        ),
        1
    );
    assert_eq!(
        update(
            HEAD,
            true,
            "- Regression: PASS@0123456",
            Mergeability::Unknown
        ),
        1
    );
    assert_eq!(
        update(
            HEAD,
            true,
            "Regression: PASS at 0123456, FAIL@0123456",
            Mergeability::Conflicting
        ),
        2
    );
    assert_eq!(
        update(
            HEAD,
            false,
            "Regression: FAIL@0123456",
            Mergeability::Conflicting
        ),
        3
    );
    assert_eq!(
        update(
            NEW_HEAD,
            false,
            "Regression: FAIL@0123456",
            Mergeability::Unknown
        ),
        4
    );
    assert_eq!(
        update(
            NEW_HEAD,
            false,
            "Regression: FAIL@0123456",
            Mergeability::Mergeable
        ),
        5
    );
    let report = serde_json::to_value(&state.events).unwrap();
    assert_eq!(report[0]["state"]["regression"], "PASS@head");
    assert_eq!(report[1]["state"]["regression"], "FAIL@head");
    assert_eq!(report[1]["state"]["mergeable"], "CONFLICTING");
    assert_eq!(report[3]["state"]["regression"], "unreported");
    assert_eq!(report[0]["recipients"], json!(["review"]));
}

#[test]
fn wake_router_rejects_incomplete_or_invalid_github_snapshot_without_mutating_state() {
    let mut state = State::default();
    let targets = ["review".into()];
    assert!(state.update_prs(
        REPO,
        &targets,
        vec![pr(HEAD, false, "", Mergeability::Unknown)]
    ));
    let before = serde_json::to_vec(&state).unwrap();
    let saturated = (0..MAX_OPEN_PRS)
        .map(|_| pr(HEAD, false, "", Mergeability::Unknown))
        .collect();
    assert!(!state.update_prs(REPO, &targets, saturated));
    let duplicate = || pr(NEW_HEAD, false, "", Mergeability::Unknown);
    assert!(!state.update_prs(REPO, &targets, vec![duplicate(), duplicate()]));
    assert!(!state.update_prs(
        REPO,
        &targets,
        vec![pr("invalid", false, "", Mergeability::Unknown)]
    ));
    assert_eq!(serde_json::to_vec(&state).unwrap(), before);
}

fn config(dir: &Path) -> WakeConfig {
    WakeConfig::from_config(
        &json!({"daemon_wake_router": {
            "enabled": true,
            "channels": {"team": "channel.md"},
            "subscribers": {"review": {"aliases":["reviewer"]}}
        }}),
        dir,
    )
    .unwrap()
}

#[test]
fn wake_router_cursors_survive_restart_rotation_and_source_failure() {
    let dir = crate::storage::tests::temp_root("fw-wake-cursor");
    let channel = dir.join("channel.md");
    let a = "### [author] 2026-01-01 00:00 +0000 · NOTE — sensitive heading\n\n@reviewer ghp_example_secret\n";
    let b = "### [author] 2026-01-01 00:01 +0000 · HANDOFF — work\n\n@review see channel\n";
    let ignored = "### [reviewer] 2026-01-01 00:02 +0000 · READY — own note\n\n@review\n";
    let quoted =
        "### [author] 2026-01-01 00:03 +0000 · NOTE — quoted evidence\n\n> @reviewer\n";
    std::fs::write(&channel, a).unwrap();
    let router = WakeRouter::open(config(&dir), &dir).unwrap().unwrap();
    router.poll();
    assert_eq!(router.status()["latest_sequence"], 1);
    drop(router);

    let router = WakeRouter::open(config(&dir), &dir).unwrap().unwrap();
    router.poll_with(
        |_| Err(io::Error::other("sensitive read error")),
        |_| unreachable!(),
    );
    assert_eq!(
        router.status()["issues"],
        json!(["channel_unavailable:team"])
    );
    assert_eq!(router.status()["latest_sequence"], 1);
    std::fs::write(&channel, format!("{a}\n{b}\n{ignored}\n{quoted}")).unwrap();
    router.poll();
    std::fs::write(&channel, format!("{b}\n{quoted}")).unwrap();
    router.poll();
    let status = router.status();
    assert_eq!(status["latest_sequence"], 2);
    assert_eq!(status["events"][1]["entry_type"], "HANDOFF");
    assert_eq!(status["events"][1]["recipients"], json!(["review"]));
    assert!(!status.to_string().contains("sensitive"));
    assert!(!status.to_string().contains("ghp_example_secret"));
    drop(router);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn wake_router_bounds_feed_and_reports_discarded_sequences() {
    let dir = crate::storage::tests::temp_root("fw-wake-cap");
    let channel = dir.join("channel.md");
    std::fs::write(&channel, "").unwrap();
    let router = WakeRouter::open(config(&dir), &dir).unwrap().unwrap();
    router.poll();
    let data: String = (0..MAX_EVENTS + 3)
        .map(|i| {
            format!("### [author] 2026-01-01 00:00 +0000 · NOTE — task {i}\n\n@review\n\n")
        })
        .collect();
    std::fs::write(&channel, data).unwrap();
    router.poll();
    let status = router.status();
    assert_eq!(status["events"].as_array().unwrap().len(), MAX_EVENTS);
    assert_eq!(status["discarded_through"], 3);
    assert_eq!(status["events"][0]["sequence"], 4);
    router.poll();
    assert_eq!(router.status(), status);
    drop(router);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn wake_router_rejects_invalid_sources_and_defaults_off() {
    let root = Path::new(".");
    assert!(!WakeConfig::from_config(&json!({}), root).unwrap().enabled);
    for invalid in [
        "--help",
        "github.example/owner/repo",
        "owner/../repo",
        "owner/name?query",
    ] {
        assert!(
            WakeConfig::from_config(
                &json!({"daemon_wake_router": {
                    "enabled": true,
                    "repositories": {(invalid): ["review"]},
                    "subscribers": {"review": {}}
                }}),
                root
            )
            .is_err()
        );
    }
    assert!(WakeConfig::from_config(&json!({"daemon_wake_router": {
        "enabled": true, "channels": {"team": "../channel.md"}, "subscribers": {"review": {}}
    }}), root).is_err());
}

#[cfg(unix)]
#[test]
fn wake_router_rejects_linked_files_and_ancestors() {
    use std::os::unix::fs::symlink;
    let dir = crate::storage::tests::temp_root("fw-wake-links");
    let real = dir.join("real");
    std::fs::create_dir(&real).unwrap();
    let alias = dir.join("alias");
    symlink(&real, &alias).unwrap();
    assert!(WakeRouter::open(config(&alias), &alias).is_err());

    let other = real.join("other.md");
    std::fs::write(&other, "").unwrap();
    symlink(&other, real.join("channel.md")).unwrap();
    assert!(read_channel(&real.join("channel.md")).is_err());
    let router = WakeRouter::open(config(&real), &real).unwrap().unwrap();
    symlink(&other, real.join(STATE_FILE)).unwrap();
    router.poll();
    assert_eq!(
        router.status()["issues"],
        json!(["channel_unavailable:team", "state_write_failed"])
    );
    assert_eq!(std::fs::read(&other).unwrap(), b"");
    assert!(WakeRouter::open(config(&real), &real).is_err());
    drop(router);
    std::fs::remove_dir_all(dir).unwrap();
}
