fn codex_windows(entry: &Map<String, Value>, now: DateTime<Utc>) -> Vec<Value> {
    let mut windows = Vec::new();
    let has_five_hour_alias = entry.get("five_hour").is_some_and(Value::is_object);
    let weekly_key = if entry.get("weekly").is_some_and(Value::is_object) {
        Some("weekly")
    } else if entry.get("seven_day").is_some_and(Value::is_object) {
        Some("seven_day")
    } else {
        None
    };

    if let Some(raw) = entry.get("five_hour")
        && let Some(window) = build_window(raw, "five_hour", "session", "5-hour window", now)
    {
        windows.push(window);
    }
    if let Some(wkey) = weekly_key
        && let Some(raw) = entry.get(wkey)
        && let Some(window) = build_window(raw, "weekly", "weekly", "7-day window", now)
    {
        windows.push(window);
    }

    // Include `primary` / `secondary` slots that were not already represented via the
    // canonical `five_hour` / `weekly` aliases so Codex windows are never duplicated.
    for (slot, fallback_label) in [
        ("primary", "Primary window"),
        ("secondary", "Secondary window"),
    ] {
        let Some(raw) = entry.get(slot).filter(|v| v.is_object()) else {
            continue;
        };
        let window_min = raw.get("window_min").and_then(Value::as_u64);
        if window_min == Some(FIVE_HOUR_MIN) && has_five_hour_alias {
            continue;
        }
        if window_min == Some(WEEKLY_MIN) && weekly_key.is_some() {
            continue;
        }
        let (id, default_kind, default_label) = match window_min {
            Some(FIVE_HOUR_MIN) => ("five_hour", "session", "5-hour window"),
            Some(WEEKLY_MIN) => ("weekly", "weekly", "7-day window"),
            _ => (slot, "other", fallback_label),
        };
        if let Some(window) = build_window(raw, id, default_kind, default_label, now) {
            windows.push(window);
        }
    }
    windows
}

fn gemini_windows(entry: &Map<String, Value>, now: DateTime<Utc>) -> Vec<Value> {
    let mut windows = Vec::new();
    let has_slots = entry.get("primary").is_some_and(Value::is_object)
        || entry.get("secondary").is_some_and(Value::is_object);
    if has_slots {
        for (slot, default_kind, default_label) in [
            ("primary", "session", "5-hour window"),
            ("secondary", "weekly", "7-day window"),
        ] {
            if let Some(raw) = entry.get(slot)
                && let Some(window) = build_window(raw, slot, default_kind, default_label, now)
            {
                windows.push(window);
            }
        }
    } else {
        for (key, kind, label) in [
            ("five_hour", "session", "5-hour window"),
            ("seven_day", "weekly", "7-day window"),
            ("weekly", "weekly", "7-day window"),
        ] {
            if let Some(raw) = entry.get(key)
                && let Some(window) = build_window(raw, key, kind, label, now)
            {
                windows.push(window);
            }
        }
    }
    windows
}

/// Project a daemon status snapshot into the T3 Code HTTP quota-source `version: 1`
/// JSON document at wall-clock time `now`.
pub fn project_quota(
    status: &Value,
    config: &T3QuotaConfig,
    now: DateTime<Utc>,
    max_age_override: Option<f64>,
) -> Value {
    let empty = || json!({"version": T3_QUOTA_VERSION, "accounts": []});
    let Some(status_obj) = status.as_object() else {
        return empty();
    };
    if status_obj.get("demo") == Some(&Value::Bool(true))
        || status_obj
            .get("source")
            .and_then(Value::as_str)
            .is_some_and(|s| s.eq_ignore_ascii_case("demo"))
    {
        return empty();
    }

    let interval_s = status_interval_s(status_obj);
    let container_max_age =
        max_age_override.unwrap_or_else(|| READY_DEFAULT_MAX_AGE_S.max(3.0 * interval_s));
    if let Some(updated_raw) = status_obj.get("updated_at").filter(|v| !v.is_null()) {
        let Some(updated_dt) = parse_timestamp_utc(updated_raw) else {
            return empty();
        };
        if !is_fresh_stamp(now, updated_dt, container_max_age) {
            return empty();
        }
    }

    let Some(meters_obj) = status_obj.get("meters").and_then(Value::as_object) else {
        return empty();
    };

    let mut accounts = Vec::new();
    for provider in PROVIDERS {
        let Some(entry) = meters_obj.get(provider).and_then(Value::as_object) else {
            continue;
        };
        if !entry_is_fresh(provider, entry, interval_s, now, max_age_override) {
            continue;
        }
        let windows = match provider {
            "claude" => claude_windows(entry, now),
            "codex" => codex_windows(entry, now),
            "gemini" => gemini_windows(entry, now),
            _ => Vec::new(),
        };
        if windows.is_empty() {
            continue;
        }
        let mut account = Map::new();
        account.insert("id".to_owned(), json!(provider));
        account.insert("label".to_owned(), json!(provider_label(provider)));
        let instance_id = config.provider_instance_id(provider);
        if !instance_id.is_empty() {
            account.insert("providerInstanceId".to_owned(), json!(instance_id));
        }
        account.insert("windows".to_owned(), Value::Array(windows));
        accounts.push(Value::Object(account));
    }

    json!({
        "version": T3_QUOTA_VERSION,
        "accounts": accounts,
    })
}
