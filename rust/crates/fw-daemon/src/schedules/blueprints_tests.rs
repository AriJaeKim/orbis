use super::*;
use crate::schedules::{ScheduleCadence, ScheduleStatus, ScheduleStore};

fn values(entries: &[(&str, Value)]) -> Map<String, Value> {
    entries.iter().map(|(k, v)| ((*k).to_owned(), v.clone())).collect()
}

fn custom(prompt: &str) -> Blueprint {
    serde_json::from_value(json!({
        "key": "mine", "title": "Mine",
        "fields": [{"name": "a", "label": "A", "type": "text"}, {"name": "b", "label": "B", "type": "text"}],
        "schedule": {"name": "n", "prompt": prompt, "cadence": {"kind": "interval", "interval_secs": 900}}
    }))
    .unwrap()
}

#[test]
fn builtins_are_valid_and_create_paused_schedules() {
    let store = ScheduleStore::in_memory();
    for blueprint in builtins() {
        validate(&blueprint).unwrap();
        assert!(!serde_json::to_string(&blueprint).unwrap().to_lowercase().contains("colab"));
        let slots: Map<String, Value> = blueprint
            .fields
            .iter()
            .filter(|field| field.default.is_none())
            .map(|field| (field.name.clone(), json!("sample")))
            .collect();
        let body = render(&blueprint, &slots, None, None).unwrap();
        let record = store.submit(body, 1_700_000_000_000).unwrap();
        assert_eq!(record.status, ScheduleStatus::Paused, "{}", blueprint.key);
    }
}

#[test]
fn substitution_is_single_pass_and_exact() {
    let blueprint = custom("{{a}}|{{b}}|{{ a }}|{{{a}}|{x}");
    validate(&blueprint).unwrap();
    let slots = values(&[("a", json!("{{b}}")), ("b", json!("two"))]);
    let body = render(&blueprint, &slots, None, None).unwrap();
    assert_eq!(body.schedule.prompt, "{{b}}|two|{{ a }}|{{{b}}|{x}");
}

#[test]
fn undeclared_slots_and_leading_punctuation_keys_are_rejected() {
    assert!(validate(&custom("{{{missing}}}")).is_err());
    for key in ["-lead", "_lead"] {
        let mut blueprint = custom("{{a}}");
        blueprint.key = key.into();
        assert!(validate(&blueprint).is_err(), "{key}");
    }
}

#[test]
fn time_and_weekdays_render_for_cron() {
    let blueprint = builtins().into_iter().find(|b| b.key == "morning-review-digest").unwrap();
    let slots = values(&[
        ("time", json!("07:05")),
        ("days", json!(["fri", "mon"])),
        ("provider", json!("p")),
        ("model", json!("m")),
    ]);
    let body = render(&blueprint, &slots, None, None).unwrap();
    assert_eq!(body.schedule.cadence, ScheduleCadence::Cron { expression: "5 7 * * 1,5".into() });
}

#[test]
fn slot_errors_name_each_field() {
    let blueprint = builtins().into_iter().find(|b| b.key == "morning-review-digest").unwrap();
    let slots = values(&[
        ("time", json!("24:00")),
        ("days", json!([])),
        ("provider", json!("x".repeat(501))),
        ("extra", json!("y")),
    ]);
    let Err(BlueprintError::Fields(errors)) = render(&blueprint, &slots, None, None) else {
        panic!("expected field errors");
    };
    let names: Vec<_> = errors.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["extra", "time", "days", "provider", "model"]);
}

#[test]
fn custom_store_round_trips_and_protects_builtins() {
    let dir = std::env::temp_dir().join(format!("fw-blueprints-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    #[cfg(target_os = "macos")]
    let dir = std::fs::canonicalize(&dir).unwrap();
    let store = Custom::new(&dir);
    store.create(custom("{{a}}")).unwrap();
    assert_eq!(store.create(custom("{{a}}")), Err(BlueprintError::Exists));
    store.replace("mine", custom("{{b}}")).unwrap();
    assert_eq!(store.find("mine").unwrap(), custom("{{b}}"));
    assert_eq!(store.delete("queue-gate-tick"), Err(BlueprintError::Builtin));
    store.delete("mine").unwrap();
    assert_eq!(store.delete("mine"), Err(BlueprintError::NotFound));
    assert_eq!(validate(&custom("{{missing}}")), Err(BlueprintError::Invalid));
    let _ = std::fs::remove_dir_all(&dir);
}
