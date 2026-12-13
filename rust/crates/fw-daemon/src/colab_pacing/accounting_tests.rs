use super::*;
use crate::storage::tests::{RedirectGuard, temp_root};
use serde_json::{Value, json};

fn at(stamp: &str) -> DateTime<Utc> {
    stamp.parse().unwrap()
}

fn held(value: &Value) {
    assert_eq!(value["ok"], false);
    assert_eq!(value["dispatch_recommended"], false);
    assert_eq!(value["pace_level"], "unavailable");
    for key in ["available_headroom_cu", "daily_target_cu", "committed_cu"] {
        assert_eq!(value.get(key), Some(&Value::Null), "{key}");
    }
}

#[test]
fn warm_gpu_ledgers_require_balance_and_count_reservations() {
    let root = temp_root("colab-gpu-balance");
    let daemon = root.join("daemon");
    fs::create_dir(&daemon).unwrap();
    let read = || pacing_for_routes(Some(&root), Some(&daemon), None, at("2026-12-15T12:00:00Z"));
    for gpu in ["h100", "g4"] {
        let dir = root.join(format!("qwen4-colab-{gpu}-warm"));
        fs::create_dir(&dir).unwrap();
        let ledger = dir.join("budget.json");
        let balance = daemon.join("colab_balance.json");
        fs::write(&ledger, r#"{"period":"2026-12","spent":0}"#).unwrap();
        held(&read());
        fs::write(&balance, r#"{"balance_cu":100}"#).unwrap();
        assert_eq!(read()["ok"], true);
        fs::write(
            &ledger,
            r#"{"period":"2026-12","spent":7,"active":{"reserved_cu":3}}"#,
        )
        .unwrap();
        let report = read();
        assert_eq!(report["used_cu"], 7.0);
        assert_eq!(report["committed_cu"], 3.0);
        fs::write(&ledger, "{").unwrap();
        held(&read());
        fs::remove_file(balance).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn missing_empty_corrupt_redirected_and_oversized_are_not_zero() {
    let dir = temp_root("colab-accounting-invalid");
    let path = dir.join("budget.json");
    let now = at("2026-12-15T12:00:00Z");
    let read = |paths: &[PathBuf]| pacing_for_routes(None, Some(&dir), Some(paths), now);
    let check = |value: Value| {
        held(&value);
        assert_eq!(value["balance_source"], "unavailable");
        for key in [
            "used_cu",
            "active_runtimes",
            "daily_used_cu",
            "daily_used_pct",
            "used_pct",
            "remaining_cu",
        ] {
            assert_eq!(value.get(key), Some(&Value::Null), "{key}");
        }
    };
    check(read(&[]));
    let paths = std::slice::from_ref(&path);
    check(read(paths));
    let valid = r#"{"period":"2026-12","spent":0}"#;
    let good = dir.join("good.json");
    fs::write(&good, valid).unwrap();
    for bad in [
        "",
        "{",
        "{}",
        r#"{"spent":0}"#,
        r#"{"period":"2026-13","spent":0}"#,
        r#"{"period":"2026-12","spent":-1}"#,
        r#"{"period":"2026-12","spent":0,"spent":1}"#,
        r#"{"period":"2026-12","spent":0,"daily_date":"2026-12-16"}"#,
        r#"{"period":"2026-12","spent":0,"daily_date":"2026-12-32"}"#,
        r#"{"period":"2026-12","spent":1,"daily_spent":2}"#,
        r#"{"period":"2026-12","spent":0,"active":false}"#,
        &format!("{valid}{}", " ".repeat(65536)),
    ] {
        fs::write(&path, bad).unwrap();
        check(read(paths));
        let mixed = read(&[good.clone(), path.clone()]);
        assert_eq!(mixed["sources_included"].as_array().unwrap().len(), 1);
        assert_eq!(
            mixed["sources_missing_or_unreadable"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        check(mixed);
    }
    let target = dir.join("target");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("budget.json"), valid).unwrap();
    let redirect = RedirectGuard::new(dir.join("link"), &target);
    check(read(&[redirect.0.join("budget.json")]));
    drop(redirect);
    fs::write(&path, valid).unwrap();
    fs::write(dir.join("colab_balance.json"), r#"{"balance_cu":4000}"#).unwrap();
    let zero = read(paths);
    assert_eq!(zero["ok"], true);
    assert_eq!(zero["used_cu"], 0.0);
    assert_eq!(zero["active_runtimes"], 0);
    assert!(zero["daily_used_cu"].is_null());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn utc_day_and_month_rollover_preserve_real_overage() {
    let dir = temp_root("colab-accounting-utc");
    fs::write(dir.join("colab_balance.json"), r#"{"balance_cu":4000}"#).unwrap();
    let paths = [dir.join("budget.json")];
    let read = |t| pacing_for_routes(None, Some(&dir), Some(&paths), at(t));
    // At Dec 30 midnight 2774 settled leaves 200 CU over two days.
    fs::write(
        &paths[0],
        json!({"period_id":"2026-12","spent":2774,"daily_date":"2026-12-30","daily_spent":200})
            .to_string(),
    )
    .unwrap();
    let today = read("2026-12-30T00:00:00Z");
    assert_eq!(today["daily_target_cu"], 100.0);
    assert_eq!(today["daily_used_cu"], 200.0);
    assert_eq!(today["daily_used_pct"], 200.0);
    assert_eq!(read("2026-12-30T23:59:59Z")["daily_used_cu"], 200.0);
    let next = read("2026-12-31T00:00:00Z");
    assert_eq!(next["daily_used_cu"], 0.0);
    assert_eq!(next["daily_used_pct"], 0.0);
    let jan = read("2027-01-01T00:00:00Z");
    held(&jan);
    assert_eq!(jan["sources_out_of_period"].as_array().unwrap().len(), 1);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn balance_top_up_and_broken_balance_do_not_rewrite_the_bank() {
    let dir = temp_root("colab-accounting-balance");
    let paths = [dir.join("budget.json")];
    let balance = dir.join("colab_balance.json");
    fs::write(
        &paths[0],
        json!({"period":"2026-12","spent":74,"active":{"reserved_cu":10}}).to_string(),
    )
    .unwrap();
    let read = || pacing_for_routes(None, Some(&dir), Some(&paths), at("2026-12-15T12:00:00Z"));
    fs::write(&balance, r#"{"balance_cu":4000}"#).unwrap();
    // A valid ledger alone cannot authorize dispatch without daemon storage.
    held(&pacing_for_routes(
        None,
        None,
        Some(&paths),
        at("2026-12-15T12:00:00Z"),
    ));
    let v = read();
    assert_eq!(v["banked_cu"], 2974.0);
    assert_eq!(v["total_cu"], 2974.0);
    assert_eq!(v["available_cu"], 4000.0);
    assert_eq!(v["used_cu"], 74.0);
    assert_eq!(v["available_headroom_cu"], 2890.0);
    fs::write(&balance, r#"{"balance_cu":5}"#).unwrap();
    let low = read();
    assert_eq!(low["available_headroom_cu"], 0.0);
    assert_eq!(low["dispatch_recommended"], false);
    for bad in [
        "{",
        r#"{"balance_cu":-1}"#,
        r#"{"balance_cu":100,"as_of_utc":"2026-11-30T12:00:00Z"}"#,
        &format!(r#"{{"balance_cu":0}}{}"#, " ".repeat(65536)),
    ] {
        fs::write(&balance, bad).unwrap();
        held(&read());
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn unknown_commitments_and_overflow_block_dispatch() {
    let dir = temp_root("colab-accounting-overflow");
    fs::write(dir.join("colab_balance.json"), r#"{"balance_cu":4000}"#).unwrap();
    let paths = [dir.join("a"), dir.join("b")];
    for ledger in [
        json!({"period":"2026-12","spent":1e308}),
        json!({"period":"2026-12","spent":0,"active":{"reserved_cu":1e308}}),
        json!({"period":"2026-12","spent":0,"active":{"id":"l4"}}),
    ] {
        for p in &paths {
            fs::write(p, ledger.to_string()).unwrap();
        }
        let v = pacing_for_routes(None, Some(&dir), Some(&paths), at("2026-12-15T12:00:00Z"));
        held(&v);
        if ledger.get("active").is_some() {
            assert_eq!(v["active_runtimes"], 2);
            assert!(
                !v["sources_unknown_commitment"]
                    .as_array()
                    .unwrap()
                    .is_empty()
            );
        } else {
            assert!(v["used_cu"].is_null());
        }
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn prior_month_active_reservation_and_missing_daily_coverage() {
    let dir = temp_root("colab-accounting-mixed");
    fs::write(dir.join("colab_balance.json"), r#"{"balance_cu":4000}"#).unwrap();
    let paths = [dir.join("one"), dir.join("two")];
    let read = || pacing_for_routes(None, Some(&dir), Some(&paths), at("2027-01-15T00:00:00Z"));
    fs::write(
        &paths[0],
        r#"{"period":"2027-01","spent":1,"daily_date":"2027-01-15","daily_spent":1}"#,
    )
    .unwrap();
    fs::write(
        &paths[1],
        r#"{"period":"2026-12","spent":20,"active":{"reserved_cu":1}}"#,
    )
    .unwrap();
    held(&read());
    fs::write(&paths[1], r#"{"period":"2026-12","spent":20}"#).unwrap();
    let rolled = read();
    assert_eq!(rolled["used_cu"], 1.0);
    assert_eq!(rolled["daily_used_cu"], 1.0);
    assert_eq!(rolled["sources_out_of_period"], json!(["ledger-2"]));
    fs::write(&paths[1], r#"{"period":"2027-01","spent":2}"#).unwrap();
    let partial = read();
    assert_eq!(partial["used_cu"], 3.0);
    assert_eq!(partial["daily_used_cu"], Value::Null);
    assert_eq!(partial["daily_used_pct"], Value::Null);
    fs::remove_dir_all(dir).unwrap();
}
