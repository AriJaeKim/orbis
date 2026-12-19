use super::*;

const ATOM_URL: &str = "https://github.com/dextune.atom";

fn primed_feed(fw: &Path) -> (FakeFetch, DateTime<Utc>) {
    let fetch = FakeFetch::default();
    fetch.set(ATOM_URL, Ok(ATOM));
    let (_, out) = tick(fw, &fetch, now());
    assert!(out.is_empty());
    let updated = ATOM.replace("PushEvent/2", "PushEvent/3");
    fetch.set(ATOM_URL, Ok(&updated));
    (fetch, now() + chrono::Duration::hours(1))
}

#[test]
fn failed_delivery_survives_feed_eviction_and_retries_before_next_poll() {
    let (_tmp, fw) = setup(live_like());
    let (fetch, at) = primed_feed(&fw);
    let report = run_tick(&fw, &fetch, &no_env, &mut |_| false, at);
    assert_eq!(report.failed, 1);
    fetch.set(ATOM_URL, Ok(ATOM));
    let (retry, out) = tick(&fw, &fetch, at + chrono::Duration::minutes(1));
    assert_eq!(retry.fetched, 0);
    assert_eq!(retry.delivered, 1);
    assert_eq!(out[0].1["id"], "tag:github.com,2008:PushEvent/3");
    assert_eq!(out[0].0, DEFAULT_TARGET_THREAD);
    assert!(
        tick(&fw, &fetch, at + chrono::Duration::hours(1))
            .1
            .is_empty()
    );
}

#[test]
fn read_back_full_history_without_losing_oldest_keys_or_unknown_fields() {
    let (_tmp, fw) = setup(live_like());
    let mut cfg = load(&fw).unwrap().unwrap();
    let mut account = cfg.accounts.remove(0);
    account.seen_status_ids = Some((0..MAX_SEEN_IDS).map(|i| format!("{i:020}")).collect());
    account.seen_feed_ids = Some(
        (0..MAX_SEEN_IDS)
            .map(|i| format!("github_atom:tag:github.com,2008:PushEvent/{i}"))
            .collect(),
    );
    for i in 0..MAX_ACCOUNTS {
        account.handle = format!("demo{i}");
        cfg.accounts.push(account.clone());
    }
    save(&fw, &cfg).unwrap();
    let size = fs::metadata(fw.join(CONFIG_FILE)).unwrap().len();
    assert!(size > 512 * 1024);
    let reloaded = load(&fw).unwrap().unwrap();
    assert_eq!(reloaded.extra["routing"]["keep"], "me");
    assert_eq!(reloaded.accounts.len(), MAX_ACCOUNTS);
    for entry in reloaded.accounts {
        assert_eq!(entry.seen_feed_ids, account.seen_feed_ids);
        assert_eq!(entry.seen_status_ids, account.seen_status_ids);
    }
}

#[test]
fn unrepresentable_history_never_replaces_last_readable_config() {
    let (_tmp, fw) = setup(live_like());
    let mut cfg = load(&fw).unwrap().unwrap();
    let prior = fs::read(fw.join(CONFIG_FILE)).unwrap();
    cfg.extra.insert(
        "unknown".into(),
        Value::String("x".repeat(MAX_CONFIG_BYTES)),
    );
    assert!(save(&fw, &cfg).is_err());
    assert_eq!(fs::read(fw.join(CONFIG_FILE)).unwrap(), prior);
}

fn poll_to_inbox(fw: &Path, fetch: &FakeFetch, at: DateTime<Utc>, inbox: &WakeInbox) -> TickReport {
    run_tick(fw, fetch, &no_env, &mut |p| p.submit(inbox), at)
}

#[test]
fn restart_at_both_commit_boundaries_is_idempotent_even_after_prompt_ack() {
    let (_tmp, fw) = setup(live_like());
    let (fetch, at) = primed_feed(&fw);
    let submit = |inbox: &WakeInbox| poll_to_inbox(&fw, &fetch, at, inbox);
    assert_eq!(submit(&WakeInbox::unavailable()).failed, 1);
    let staged = fs::read(fw.join(CONFIG_FILE)).unwrap();
    assert!(saved(&fw)["pending_wakes"]["id"].is_string());
    let inbox = WakeInbox::open(&fw).unwrap();
    assert_eq!(submit(&inbox).delivered, 1);
    let restored = WakeInbox::open(&fw).unwrap();
    let pending = restored.pending_for_prompt(DEFAULT_TARGET_THREAD);
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].payload["id"], "tag:github.com,2008:PushEvent/3");
    assert_eq!(pending[0].kind, crate::wake_inbox::KIND_ACCOUNT_WATCH_ITEM);
    // Simulate a crash between inbox commit and config cleanup.
    fs::write(fw.join(CONFIG_FILE), &staged).unwrap();
    assert_eq!(submit(&inbox).delivered, 1);
    assert_eq!(inbox.pending_for_prompt(DEFAULT_TARGET_THREAD), pending);
    restored.mark_applied_to_prompt(&HashSet::from([pending[0].sequence]));
    fs::write(fw.join(CONFIG_FILE), staged).unwrap();
    assert_eq!(submit(&inbox).failed, 0);
    let final_state = WakeInbox::open(&fw).unwrap();
    assert!(
        final_state
            .pending_for_prompt(DEFAULT_TARGET_THREAD)
            .is_empty()
    );
    assert_eq!(final_state.poll(None, 0, 10).events.len(), 1);
    assert!(saved(&fw).get("pending_wakes").is_none());
    assert!(
        tick(&fw, &fetch, at + chrono::Duration::hours(1))
            .1
            .is_empty()
    );
}

#[test]
fn malformed_receipt_blocks_only_account_wakes_until_recovery() {
    let (_tmp, fw) = setup(live_like());
    let (fetch, at) = primed_feed(&fw);
    let path = fw.join("account-wake-events.json");
    fs::write(&path, b"bad").unwrap();
    let inbox = WakeInbox::open(&fw).unwrap();
    assert_eq!(poll_to_inbox(&fw, &fetch, at, &inbox).failed, 1);
    assert!(inbox.pending_for_prompt(DEFAULT_TARGET_THREAD).is_empty());
    assert_ne!(
        inbox.push("other", "transient", json!({}), at.to_rfc3339()),
        0
    );
    assert_eq!(fs::read(&path).unwrap(), b"bad");
    fs::remove_file(path).unwrap();
    assert_eq!(poll_to_inbox(&fw, &fetch, at, &inbox).delivered, 1);
    assert_eq!(inbox.pending_for_prompt(DEFAULT_TARGET_THREAD).len(), 1);
}

#[test]
fn patch_replacing_a_source_wins_over_an_in_flight_fetch() {
    struct ReplaceUrl(PathBuf);
    impl Fetch for ReplaceUrl {
        fn get(&self, _: &Url, _: &str, _: Option<&str>) -> Result<Vec<u8>, String> {
            let patch =
                br#"{"handle":"dextune","github_atom_url":"https://github.com/other.atom"}"#;
            let _ = write_patch(&self.0, patch, &no_env, now());
            Ok(ATOM.replace("PushEvent/2", "PushEvent/4").into_bytes())
        }
    }
    let (_tmp, fw) = setup(live_like());
    let (_, at) = primed_feed(&fw);
    let report = run_tick(
        &fw,
        &ReplaceUrl(fw.clone()),
        &no_env,
        &mut |_| panic!("stale item"),
        at,
    );
    assert_eq!(report.fetched, 1);
    assert_eq!(report.delivered, 0);
    let cfg = saved(&fw);
    let account = &cfg["accounts"][0];
    assert_eq!(
        account["source_options"]["github_atom_url"],
        "https://github.com/other.atom"
    );
    assert!(account["last_result"].get("github_atom").is_none());
    assert!(cfg.get("pending_wakes").is_none());
}
