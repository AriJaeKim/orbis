//! Opt-in publisher for `daemon/slot_refill.json`, the observation read by the
//! `fw-hooks` `auto_refill` PreToolUse advisory.
//!
//! The scheduler drops its raw view in `daemon/slot_refill_input.json` (an
//! explicit `observed_at` or `measured_at` sample timestamp in Unix seconds or
//! RFC3339 plus `snapshot` and `candidates`). Each tick this module validates
//! the sample timestamp, bounds, redacts and normalizes the payload, carries
//! the validated `observed_at`, and atomically replaces `slot_refill.json`.
//! Missing, stale, future-skewed or invalid input removes the published file so
//! the hook goes silent instead of acting on old data. Unknown RAM is published
//! as `null`, never `0`.
use crate::{
    clock::epoch_now,
    storage::{atomic, read, regular, remove_if_present, verify_dir_no_reparse},
};
use fw_core::{
    secrets::looks_like_raw_secret,
    slot_refill::{RefillCandidate, SlotSnapshot},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::{self, Read},
    path::Path,
    time::UNIX_EPOCH,
};

pub(crate) const CONFIG_KEY: &str = "slot_refill";
pub(crate) const INPUT_FILE: &str = "slot_refill_input.json";
pub(crate) const OUTPUT_FILE: &str = "slot_refill.json";
/// Matches the hook's 60 s freshness window: older input is never republished.
const MAX_INPUT_AGE_S: f64 = 60.0;
/// Tolerated sample timestamp lead over `now` (clock skew); anything later is rejected.
const MAX_FUTURE_SKEW_S: f64 = 2.0;
const MAX_INPUT_BYTES: usize = 64 * 1024;
pub(crate) const MAX_CANDIDATES: usize = 64;
const MAX_MAP_ENTRIES: usize = 32;
const MAX_KEYS: usize = 256;
const MAX_LABEL_BYTES: usize = 64;
const MAX_KEY_BYTES: usize = 256;

/// Whether `<skill>/config.json` has `"slot_refill": {"enabled": true}`.
/// Anything else (missing, malformed, non-boolean) is off.
pub(crate) fn enabled_in_config(config: &Value) -> bool {
    config[CONFIG_KEY]["enabled"].as_bool() == Some(true)
}

pub(crate) fn load_enabled(skill_dir: &Path) -> bool {
    enabled_in_config(&load_config(skill_dir))
}

pub(crate) fn load_config(skill_dir: &Path) -> Value {
    let limits = fw_core::json::Limits::default();
    verify_dir_no_reparse(skill_dir)
        .and_then(|()| read(&skill_dir.join("config.json"), limits.max_bytes))
        .ok()
        .and_then(|b| fw_core::json::parse_strict(&b, limits).ok())
        .unwrap_or_default()
}

#[derive(Deserialize)]
struct Input {
    snapshot: SlotSnapshot,
    candidates: Vec<RefillCandidate>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Published,
    /// Input absent, stale or unusable; any earlier output was removed.
    Cleared,
}

fn public_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= MAX_LABEL_BYTES
        && label.as_bytes()[0].is_ascii_alphanumeric()
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        && !looks_like_raw_secret(label, false)
}

/// Case- and separator-normalized resource key, so `C:\Repo\WT` and
/// `c:/repo/wt/` conflict. None for empty, oversized, control-char or secret-like keys.
/// Secret patterns are case-sensitive, so the original key is checked as well as
/// the lowercased one.
pub(crate) fn normalize_conflict_key(key: &str) -> Option<String> {
    let original = key.trim();
    let norm = original.replace('\\', "/").to_lowercase();
    let norm = norm.trim_end_matches('/');
    (!norm.is_empty()
        && norm.len() <= MAX_KEY_BYTES
        && !norm.chars().any(char::is_control)
        && !looks_like_raw_secret(original, false)
        && !looks_like_raw_secret(norm, false))
    .then(|| norm.to_owned())
}

fn labelled<V>(map: BTreeMap<String, V>) -> Option<BTreeMap<String, V>> {
    if map.len() > MAX_MAP_ENTRIES {
        return None;
    }
    // Dropping an entry only omits an unknown count/gate, which the planner
    // treats as unavailable, so this stays conservative.
    Some(map.into_iter().filter(|(k, _)| public_label(k)).collect())
}

/// Validate and sanitize the raw input. None means "do not publish".
fn sanitize(input: Input) -> Option<(SlotSnapshot, Vec<RefillCandidate>)> {
    let Input {
        mut snapshot,
        candidates,
    } = input;
    if candidates.len() > MAX_CANDIDATES
        || snapshot.active_conflict_keys.len() > MAX_KEYS
        || snapshot.burn_mode_providers.len() > MAX_MAP_ENTRIES
    {
        return None;
    }
    snapshot.active_slots_per_pool = labelled(snapshot.active_slots_per_pool)?;
    snapshot.active_slots_per_host = labelled(snapshot.active_slots_per_host)?;
    snapshot.provider_gates = labelled(snapshot.provider_gates)?;
    snapshot
        .burn_mode_providers
        .retain(|provider| public_label(provider));
    // An unusable active key could hide a real conflict: fail closed.
    snapshot.active_conflict_keys = snapshot
        .active_conflict_keys
        .iter()
        .map(|key| normalize_conflict_key(key))
        .collect::<Option<_>>()?;
    snapshot.current_ram_pct = snapshot
        .current_ram_pct
        .filter(|pct| pct.is_finite() && (0.0..=100.0).contains(pct));
    let candidates = candidates
        .into_iter()
        .filter(|c| {
            public_label(&c.task_id) && public_label(&c.required_pool) && public_label(&c.provider)
        })
        .filter_map(|mut c| {
            if let Some(key) = &c.conflict_key {
                c.conflict_key = Some(normalize_conflict_key(key)?);
            }
            Some(c)
        })
        .collect();
    Some((snapshot, candidates))
}

/// Wrong-typed RAM (string, bool, object, ...) becomes unknown instead of
/// failing the whole observation.
fn sanitize_ram_type(value: &mut Value) {
    if let Some(ram) = value
        .get_mut("snapshot")
        .and_then(|snapshot| snapshot.get_mut("current_ram_pct"))
        .filter(|ram| !ram.is_number())
    {
        *ram = Value::Null;
    }
}

fn mtime_s(meta: &fs::Metadata) -> Option<f64> {
    Some(
        meta.modified()
            .ok()?
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_secs_f64(),
    )
}

fn parse_timestamp_s(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64().filter(|ts| ts.is_finite() && *ts > 0.0),
        Value::String(s) => {
            let dt = chrono::DateTime::parse_from_rfc3339(s.trim()).ok()?;
            let secs = dt.timestamp() as f64 + f64::from(dt.timestamp_subsec_nanos()) / 1e9;
            (secs.is_finite() && secs > 0.0).then_some(secs)
        }
        _ => None,
    }
}

/// Explicit measurement timestamp from the input payload (`observed_at` and/or
/// `measured_at`). Rejects missing or unparseable values and never falls back to
/// file mtime. When both fields are present, both must parse and the older one
/// governs freshness.
fn sample_timestamp_s(value: &Value) -> Option<f64> {
    let obj = value.as_object()?;
    let observed = match obj.get("observed_at") {
        Some(v) => Some(parse_timestamp_s(v)?),
        None => None,
    };
    let measured = match obj.get("measured_at") {
        Some(v) => Some(parse_timestamp_s(v)?),
        None => None,
    };
    match (observed, measured) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(t), None) | (None, Some(t)) => Some(t),
        (None, None) => None,
    }
}

/// The input and its validated measurement timestamp (Unix seconds, never later
/// than `now`). Bytes and integrity metadata come from one open handle so a
/// swapped or half-written file is rejected, while freshness is checked solely
/// against the explicit sample timestamp inside the payload.
fn fresh_input(dir: &Path, now: f64) -> Option<(Input, f64)> {
    if !now.is_finite() || now <= 0.0 {
        return None;
    }
    let (file, meta) = regular(&dir.join(INPUT_FILE), OpenOptions::new().read(true)).ok()?;
    let modified = mtime_s(&meta)?;
    let expected_len = meta.len();
    let mut bytes = Vec::new();
    (&file)
        .take(MAX_INPUT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    // A write during the read would mix old and new content.
    let after = file.metadata().ok()?;
    if bytes.len() > MAX_INPUT_BYTES
        || bytes.len() as u64 != expected_len
        || after.len() != expected_len
        || mtime_s(&after)? != modified
    {
        return None;
    }
    let mut value = fw_core::json::parse_strict(
        &bytes,
        fw_core::json::Limits {
            max_bytes: MAX_INPUT_BYTES,
            ..fw_core::json::Limits::default()
        },
    )
    .ok()?;
    let observed_at = sample_timestamp_s(&value)?;
    if now - observed_at > MAX_INPUT_AGE_S || observed_at - now > MAX_FUTURE_SKEW_S {
        return None;
    }
    sanitize_ram_type(&mut value);
    Some((serde_json::from_value(value).ok()?, observed_at.min(now)))
}

/// One publish attempt for the daemon directory. `now` is Unix seconds.
pub(crate) fn publish_at(dir: &Path, now: f64) -> io::Result<Outcome> {
    let out = dir.join(OUTPUT_FILE);
    let Some((snapshot, candidates, observed_at)) =
        fresh_input(dir, now).and_then(|(input, observed_at)| {
            let (snapshot, candidates) = sanitize(input)?;
            Some((snapshot, candidates, observed_at))
        })
    else {
        remove_if_present(&out)?;
        return Ok(Outcome::Cleared);
    };
    // The source observation's time, so freshness cannot outlive the source.
    let doc = json!({
        "observed_at": observed_at.floor() as u64,
        "snapshot": snapshot,
        "candidates": candidates,
    });
    atomic(&out, &serde_json::to_vec(&doc)?, None)?;
    Ok(Outcome::Published)
}

pub(crate) fn publish(dir: &Path) -> io::Result<Outcome> {
    publish_at(dir, epoch_now())
}

/// Remove any published observation (feature off, or startup with it disabled).
pub(crate) fn clear(dir: &Path) -> io::Result<()> {
    remove_if_present(&dir.join(OUTPUT_FILE))
}

/// One daemon tick. `slot_refill.enabled` is re-read from `<skill>/config.json`
/// (`dir` is `<skill>/daemon`) so turning it off takes effect without a restart
/// and removes the published file.
pub(crate) fn tick(dir: &Path) -> io::Result<Outcome> {
    if dir.parent().is_some_and(load_enabled) {
        publish(dir)
    } else {
        clear(dir)?;
        Ok(Outcome::Cleared)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::temp_root;
    use fw_core::slot_refill::{SlotRefillPolicy, plan_refills};

    fn input_at(ram: Value, observed_at: Value) -> Value {
        json!({
            "observed_at": observed_at,
            "snapshot": {
                "active_slots_per_pool": {"writers": 1},
                "active_slots_per_host": {},
                "current_ram_pct": ram,
                "active_heavy_local": 0,
                "provider_gates": {"codex": "allow"},
                "burn_mode_providers": ["codex"],
                "active_conflict_keys": ["C:\\Work\\Tree\\"]
            },
            "candidates": [
                {"task_id": "build-1", "priority": 1, "required_pool": "writers",
                 "provider": "codex", "is_heavy_local": false, "remote_eligible": false,
                 "conflict_key": "c:/work/tree"},
                {"task_id": "build-2", "priority": 0, "required_pool": "writers",
                 "provider": "codex", "is_heavy_local": false, "remote_eligible": false,
                 "conflict_key": "D:\\Other"},
                {"task_id": "../secret", "priority": 9, "required_pool": "writers",
                 "provider": "codex", "is_heavy_local": false, "remote_eligible": false,
                 "conflict_key": null}
            ]
        })
    }

    fn input(ram: Value) -> Value {
        input_at(ram, json!(epoch_now()))
    }

    fn setup(ram: Value) -> std::path::PathBuf {
        let dir = temp_root("fw-slot-refill-pub");
        fs::write(dir.join(INPUT_FILE), input(ram).to_string()).unwrap();
        dir
    }

    fn published(dir: &Path) -> Value {
        serde_json::from_slice(&fs::read(dir.join(OUTPUT_FILE)).unwrap()).unwrap()
    }

    #[test]
    fn disabled_by_default() {
        for config in [
            json!({}),
            json!({"slot_refill": {}}),
            json!({"slot_refill": {"enabled": "true"}}),
            json!({"slot_refill": {"enabled": false}}),
        ] {
            assert!(!enabled_in_config(&config), "{config}");
        }
        assert!(enabled_in_config(
            &json!({"slot_refill": {"enabled": true}})
        ));
        let skill = temp_root("fw-slot-refill-cfg");
        assert!(!load_enabled(&skill));
        fs::write(skill.join("config.json"), "{not json").unwrap();
        assert!(!load_enabled(&skill));
        fs::write(
            skill.join("config.json"),
            r#"{"slot_refill":{"enabled":true}}"#,
        )
        .unwrap();
        assert!(load_enabled(&skill));
    }

    #[test]
    fn disabled_runtime_writes_nothing() {
        // The runtime only calls `publish` when enabled; with no opt-in it never runs.
        let skill = temp_root("fw-slot-refill-off");
        let daemon = skill.join("daemon");
        fs::create_dir_all(&daemon).unwrap();
        fs::write(daemon.join(INPUT_FILE), input(json!(40.0)).to_string()).unwrap();
        fs::write(skill.join("config.json"), "{}").unwrap();
        let options = crate::runtime::Options::for_daemon_dir(&daemon).unwrap();
        assert!(!options.slot_refill);
        assert!(!daemon.join(OUTPUT_FILE).exists());
    }

    #[test]
    fn publishes_normalized_redacted_snapshot() {
        let dir = temp_root("fw-slot-refill-pub");
        let now = epoch_now();
        let measured = now - 12.0;
        fs::write(
            dir.join(INPUT_FILE),
            input_at(json!(42.5), json!(measured)).to_string(),
        )
        .unwrap();
        assert_eq!(publish_at(&dir, now).unwrap(), Outcome::Published);
        let doc = published(&dir);
        assert_eq!(doc["observed_at"].as_u64(), Some(measured.floor() as u64));
        assert_eq!(doc["snapshot"]["current_ram_pct"], json!(42.5));
        assert_eq!(
            doc["snapshot"]["active_conflict_keys"],
            json!(["c:/work/tree"])
        );
        let ids: Vec<_> = doc["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["task_id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["build-1", "build-2"]); // unsafe label dropped
        assert_eq!(doc["candidates"][1]["conflict_key"], json!("d:/other"));
        // Case-normalized keys make build-1 conflict with the active key.
        let parsed: Input = serde_json::from_value(doc).unwrap();
        let policy = SlotRefillPolicy {
            enabled: true,
            burn_mode_floor: 3,
            ..SlotRefillPolicy::default()
        };
        let plan = plan_refills(&policy, &parsed.snapshot, &parsed.candidates);
        assert_eq!(plan.assignments.len(), 1);
        assert_eq!(plan.assignments[0].task_id, "build-2");
    }

    #[test]
    fn unknown_or_invalid_ram_publishes_null_never_zero() {
        for ram in [Value::Null, json!(-1.0), json!(101.0)] {
            let dir = setup(ram);
            publish_at(&dir, epoch_now()).unwrap();
            assert_eq!(published(&dir)["snapshot"]["current_ram_pct"], Value::Null);
        }
        let dir = setup(Value::Null);
        let mut raw = input(Value::Null);
        raw["snapshot"]
            .as_object_mut()
            .unwrap()
            .remove("current_ram_pct");
        fs::write(dir.join(INPUT_FILE), raw.to_string()).unwrap();
        publish_at(&dir, epoch_now()).unwrap();
        assert_eq!(published(&dir)["snapshot"]["current_ram_pct"], Value::Null);
    }

    #[test]
    fn stale_missing_or_invalid_input_clears_output() {
        let dir = setup(json!(10.0));
        let now = epoch_now();
        publish_at(&dir, now).unwrap();
        assert!(dir.join(OUTPUT_FILE).exists());
        // Input older than the freshness window.
        assert_eq!(publish_at(&dir, now + 120.0).unwrap(), Outcome::Cleared);
        assert!(!dir.join(OUTPUT_FILE).exists());
        // Unusable active conflict key fails closed.
        let mut raw = input(json!(10.0));
        raw["snapshot"]["active_conflict_keys"] = json!([""]);
        fs::write(dir.join(INPUT_FILE), raw.to_string()).unwrap();
        assert_eq!(publish_at(&dir, epoch_now()).unwrap(), Outcome::Cleared);
        // Malformed and missing input.
        fs::write(dir.join(INPUT_FILE), "nope").unwrap();
        assert_eq!(publish_at(&dir, epoch_now()).unwrap(), Outcome::Cleared);
        fs::remove_file(dir.join(INPUT_FILE)).unwrap();
        assert_eq!(publish_at(&dir, epoch_now()).unwrap(), Outcome::Cleared);
    }

    #[test]
    fn secret_patterns_are_checked_on_the_original_case() {
        // Lowercasing defeats these case-sensitive patterns, so the raw key must be checked.
        // Construct synthetic fixtures with concat! so the source file never
        // carries a literal provider credential pattern.
        for secret in [
            concat!("AIza", "SyA1b2C3d4E5f6G7h8I9j0"),
            concat!("AKIA", "ABCDEFGHIJKLMNOP"),
            concat!("eyJhbGciOiJIUzI1.", "eyJzdWIiOiIxMjM0"),
        ] {
            assert!(
                !looks_like_raw_secret(&secret.to_lowercase(), false),
                "{secret}"
            );
            assert_eq!(normalize_conflict_key(secret), None, "{secret}");
            assert_eq!(normalize_conflict_key(&format!("c:/work/ {secret}")), None);
            // Candidate with a secret-like key is dropped; none leaks to the output.
            let dir = setup(json!(10.0));
            let mut raw = input(json!(10.0));
            raw["candidates"][1]["conflict_key"] = json!(secret);
            fs::write(dir.join(INPUT_FILE), raw.to_string()).unwrap();
            publish_at(&dir, epoch_now()).unwrap();
            let text = fs::read_to_string(dir.join(OUTPUT_FILE)).unwrap();
            assert!(
                !text.to_lowercase().contains(&secret.to_lowercase()),
                "{text}"
            );
            assert_eq!(published(&dir)["candidates"].as_array().unwrap().len(), 1);
            // An active key that looks secret fails closed.
            let mut raw = input(json!(10.0));
            raw["snapshot"]["active_conflict_keys"] = json!([secret]);
            fs::write(dir.join(INPUT_FILE), raw.to_string()).unwrap();
            assert_eq!(publish_at(&dir, epoch_now()).unwrap(), Outcome::Cleared);
        }
        assert_eq!(
            normalize_conflict_key("C:\\Repo\\WT\\").as_deref(),
            Some("c:/repo/wt")
        );
    }

    #[test]
    fn observed_at_is_the_sample_timestamp_and_invalid_samples_are_rejected() {
        let dir = temp_root("fw-slot-refill-sample-age");
        let now = epoch_now();
        let sample_ts = (now - 30.0).floor();
        fs::write(
            dir.join(INPUT_FILE),
            input_at(json!(10.0), json!(sample_ts)).to_string(),
        )
        .unwrap();
        assert_eq!(publish_at(&dir, now).unwrap(), Outcome::Published);
        let observed = published(&dir)["observed_at"].as_u64().unwrap();
        assert_eq!(observed, sample_ts as u64);

        // Rewriting the file later with a fresh mtime must NOT extend observed_at.
        let later = now + 10.0;
        fs::write(
            dir.join(INPUT_FILE),
            input_at(json!(10.0), json!(sample_ts)).to_string(),
        )
        .unwrap();
        assert_eq!(publish_at(&dir, later).unwrap(), Outcome::Published);
        assert_eq!(
            published(&dir)["observed_at"].as_u64(),
            Some(sample_ts as u64)
        );

        // Within allowed clock skew: clamped to now, never future-dated.
        fs::write(
            dir.join(INPUT_FILE),
            input_at(json!(10.0), json!(now + 1.0)).to_string(),
        )
        .unwrap();
        assert_eq!(publish_at(&dir, now).unwrap(), Outcome::Published);
        assert_eq!(
            published(&dir)["observed_at"].as_u64(),
            Some(now.floor() as u64)
        );

        // Future beyond allowed skew (>2s): rejected and cleared.
        for future in [now + 2.5, now + 3600.0] {
            fs::write(
                dir.join(INPUT_FILE),
                input_at(json!(10.0), json!(future)).to_string(),
            )
            .unwrap();
            assert_eq!(publish_at(&dir, now).unwrap(), Outcome::Cleared);
            assert!(!dir.join(OUTPUT_FILE).exists());
        }

        // Rewritten 180-second-old sample (fresh file mtime, stale sample timestamp): rejected.
        fs::write(
            dir.join(INPUT_FILE),
            input_at(json!(10.0), json!(now - 180.0)).to_string(),
        )
        .unwrap();
        assert_eq!(publish_at(&dir, now).unwrap(), Outcome::Cleared);
        assert!(!dir.join(OUTPUT_FILE).exists());

        // Missing observation timestamp: rejected (never falls back to file mtime).
        let mut missing = input_at(json!(10.0), json!(now));
        missing.as_object_mut().unwrap().remove("observed_at");
        fs::write(dir.join(INPUT_FILE), missing.to_string()).unwrap();
        assert_eq!(publish_at(&dir, now).unwrap(), Outcome::Cleared);
        assert!(!dir.join(OUTPUT_FILE).exists());

        // Unparseable / non-positive timestamps: rejected.
        for bad in [
            Value::Null,
            json!(true),
            json!(""),
            json!("not-a-timestamp"),
            json!("2026-12-07T12:00:00"),
            json!(0),
            json!(-10.0),
            json!([]),
        ] {
            fs::write(
                dir.join(INPUT_FILE),
                input_at(json!(10.0), bad.clone()).to_string(),
            )
            .unwrap();
            assert_eq!(publish_at(&dir, now).unwrap(), Outcome::Cleared, "{bad}");
        }

        // RFC3339 measured_at is accepted and carried into observed_at.
        let rfc_ts = chrono::DateTime::from_timestamp((now - 15.0).floor() as i64, 0)
            .unwrap()
            .to_rfc3339();
        let mut measured = input_at(json!(10.0), json!(now));
        let obj = measured.as_object_mut().unwrap();
        obj.remove("observed_at");
        obj.insert("measured_at".into(), json!(rfc_ts));
        fs::write(dir.join(INPUT_FILE), measured.to_string()).unwrap();
        assert_eq!(publish_at(&dir, now).unwrap(), Outcome::Published);
        assert_eq!(
            published(&dir)["observed_at"].as_u64(),
            Some((now - 15.0).floor() as u64)
        );

        // When both observed_at and measured_at are present, the older one governs.
        let mut both = input_at(json!(10.0), json!(now));
        both.as_object_mut()
            .unwrap()
            .insert("measured_at".into(), json!(now - 180.0));
        fs::write(dir.join(INPUT_FILE), both.to_string()).unwrap();
        assert_eq!(publish_at(&dir, now).unwrap(), Outcome::Cleared);
    }

    #[test]
    fn fresh_input_reads_timestamp_and_bytes_from_one_handle() {
        let dir = setup(json!(10.0));
        let (parsed, observed) = fresh_input(&dir, epoch_now()).unwrap();
        assert_eq!(parsed.snapshot.current_ram_pct, Some(10.0));
        assert!(observed <= epoch_now());
        // Oversized input is rejected at the bounded read.
        let big = " ".repeat(MAX_INPUT_BYTES + 1);
        fs::write(dir.join(INPUT_FILE), big).unwrap();
        assert!(fresh_input(&dir, epoch_now()).is_none());
    }

    #[test]
    fn wrong_typed_ram_publishes_null_without_dropping_the_observation() {
        for ram in [json!("42"), json!(true), json!({"pct": 1}), json!([1])] {
            let dir = setup(ram.clone());
            assert_eq!(
                publish_at(&dir, epoch_now()).unwrap(),
                Outcome::Published,
                "{ram}"
            );
            let doc = published(&dir);
            assert_eq!(doc["snapshot"]["current_ram_pct"], Value::Null, "{ram}");
            assert_eq!(doc["candidates"].as_array().unwrap().len(), 2, "{ram}");
        }
    }

    #[test]
    fn tick_rechecks_config_and_clears_when_disabled() {
        let skill = temp_root("fw-slot-refill-tick");
        let daemon = skill.join("daemon");
        fs::create_dir_all(&daemon).unwrap();
        fs::write(daemon.join(INPUT_FILE), input(json!(10.0)).to_string()).unwrap();
        let config = skill.join("config.json");
        fs::write(&config, r#"{"slot_refill":{"enabled":true}}"#).unwrap();
        assert_eq!(tick(&daemon).unwrap(), Outcome::Published);
        assert!(daemon.join(OUTPUT_FILE).exists());
        // Disabled live: the next tick removes the file even though input is fresh.
        fs::write(&config, r#"{"slot_refill":{"enabled":false}}"#).unwrap();
        assert_eq!(tick(&daemon).unwrap(), Outcome::Cleared);
        assert!(!daemon.join(OUTPUT_FILE).exists());
        // Missing or malformed config is off too.
        fs::write(&config, r#"{"slot_refill":{"enabled":true}}"#).unwrap();
        tick(&daemon).unwrap();
        fs::write(&config, "{not json").unwrap();
        assert_eq!(tick(&daemon).unwrap(), Outcome::Cleared);
        assert!(!daemon.join(OUTPUT_FILE).exists());
    }

    #[test]
    fn startup_with_feature_disabled_clears_a_stale_output() {
        let skill = temp_root("fw-slot-refill-startup");
        let daemon = skill.join("daemon");
        fs::create_dir_all(&daemon).unwrap();
        fs::write(skill.join("config.json"), "{}").unwrap();
        fs::write(daemon.join(OUTPUT_FILE), "{}").unwrap();
        let options = crate::runtime::Options::for_daemon_dir(&daemon).unwrap();
        assert!(!options.slot_refill);
        let stop = std::sync::atomic::AtomicBool::new(true);
        crate::runtime::run_with_options(
            &daemon,
            std::time::Duration::from_secs(1),
            &stop,
            || Ok(json!({})),
            &options,
        )
        .unwrap();
        assert!(!daemon.join(OUTPUT_FILE).exists());
        clear(&daemon).unwrap(); // idempotent when absent
    }

    #[test]
    fn disabled_at_startup_then_enabled_live_publishes_through_the_runtime() {
        let skill = temp_root("fw-slot-refill-live-enable");
        let daemon = skill.join("daemon");
        fs::create_dir_all(&daemon).unwrap();
        let config = skill.join("config.json");
        fs::write(&config, r#"{"slot_refill":{"enabled":false}}"#).unwrap();
        fs::write(daemon.join(INPUT_FILE), input(json!(10.0)).to_string()).unwrap();
        let options = crate::runtime::Options::for_daemon_dir(&daemon).unwrap();
        assert!(!options.slot_refill);
        let stop = std::sync::atomic::AtomicBool::new(false);
        let mut polls = 0;
        crate::runtime::run_with_options(
            &daemon,
            std::time::Duration::from_millis(10),
            &stop,
            || {
                polls += 1;
                // Enabled live after startup; the same iteration's tick must publish.
                fs::write(&config, r#"{"slot_refill":{"enabled":true}}"#).unwrap();
                if polls > 1 {
                    stop.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                Ok(json!({}))
            },
            &options,
        )
        .unwrap();
        assert!(daemon.join(OUTPUT_FILE).exists());
        assert!(published(&daemon)["observed_at"].as_u64().is_some());
        let _ = fs::remove_dir_all(&skill);
    }

    #[test]
    fn oversized_input_is_not_published() {
        let dir = setup(json!(10.0));
        let mut raw = input(json!(10.0));
        let one = raw["candidates"][0].clone();
        raw["candidates"] = Value::Array(vec![one; MAX_CANDIDATES + 1]);
        fs::write(dir.join(INPUT_FILE), raw.to_string()).unwrap();
        assert_eq!(publish_at(&dir, epoch_now()).unwrap(), Outcome::Cleared);
    }

    #[test]
    fn end_to_end_hook_parses_published_file() {
        let skill = temp_root("fw-slot-refill-e2e");
        let daemon = skill.join("daemon");
        fs::create_dir_all(&daemon).unwrap();
        fs::write(
            skill.join("config.json"),
            r#"{"slot_refill":{"enabled":true,"burn_mode_floor":3}}"#,
        )
        .unwrap();
        fs::write(daemon.join(INPUT_FILE), input(json!(42.5)).to_string()).unwrap();
        assert!(fw_hooks::auto_refill::advisory(&skill).is_none()); // nothing published yet
        assert!(
            crate::runtime::Options::for_daemon_dir(&daemon)
                .unwrap()
                .slot_refill
        );
        publish(&daemon).unwrap();
        let out = fw_hooks::auto_refill::advisory(&skill).expect("hook parses and advises");
        let ctx = out["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert!(ctx.contains("build-2 → writers (local)"), "{ctx}");
        assert!(!ctx.contains("build-1"), "{ctx}"); // conflicts with the active key
        // Unknown RAM: the hook stays silent because null is not treated as 0.
        fs::write(daemon.join(INPUT_FILE), input(Value::Null).to_string()).unwrap();
        publish(&daemon).unwrap();
        assert!(fw_hooks::auto_refill::advisory(&skill).is_none());
    }

    #[test]
    fn end_to_end_hook_enforces_explicit_sample_age() {
        let skill = temp_root("fw-slot-refill-e2e-age");
        let daemon = skill.join("daemon");
        fs::create_dir_all(&daemon).unwrap();
        fs::write(
            skill.join("config.json"),
            r#"{"slot_refill":{"enabled":true,"burn_mode_floor":3}}"#,
        )
        .unwrap();

        // Fresh sample: candidate outcome preserved, and rewriting does NOT extend observed_at.
        let sample_ts = (epoch_now() - 10.0).floor();
        fs::write(
            daemon.join(INPUT_FILE),
            input_at(json!(42.5), json!(sample_ts)).to_string(),
        )
        .unwrap();
        assert_eq!(publish(&daemon).unwrap(), Outcome::Published);
        assert_eq!(
            published(&daemon)["observed_at"].as_u64(),
            Some(sample_ts as u64)
        );
        let out = fw_hooks::auto_refill::advisory(&skill).expect("fresh sample advises");
        let ctx = out["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert!(ctx.contains("build-2 → writers (local)"), "{ctx}");

        // Rewriting the same input file does not extend its observed_at lifetime.
        fs::write(
            daemon.join(INPUT_FILE),
            input_at(json!(42.5), json!(sample_ts)).to_string(),
        )
        .unwrap();
        assert_eq!(publish(&daemon).unwrap(), Outcome::Published);
        assert_eq!(
            published(&daemon)["observed_at"].as_u64(),
            Some(sample_ts as u64)
        );

        // Rewritten 180-second-old sample (fresh file mtime, stale sample timestamp): zero suggestions.
        fs::write(
            daemon.join(INPUT_FILE),
            input_at(json!(42.5), json!(epoch_now() - 180.0)).to_string(),
        )
        .unwrap();
        assert_eq!(publish(&daemon).unwrap(), Outcome::Cleared);
        assert!(!daemon.join(OUTPUT_FILE).exists());
        assert!(fw_hooks::auto_refill::advisory(&skill).is_none());

        // Missing observation timestamp: zero suggestions.
        let mut missing = input_at(json!(42.5), json!(epoch_now()));
        missing.as_object_mut().unwrap().remove("observed_at");
        fs::write(daemon.join(INPUT_FILE), missing.to_string()).unwrap();
        assert_eq!(publish(&daemon).unwrap(), Outcome::Cleared);
        assert!(fw_hooks::auto_refill::advisory(&skill).is_none());

        // Future timestamp outside allowed clock skew: zero suggestions.
        fs::write(
            daemon.join(INPUT_FILE),
            input_at(json!(42.5), json!(epoch_now() + 10.0)).to_string(),
        )
        .unwrap();
        assert_eq!(publish(&daemon).unwrap(), Outcome::Cleared);
        assert!(fw_hooks::auto_refill::advisory(&skill).is_none());
    }
}
