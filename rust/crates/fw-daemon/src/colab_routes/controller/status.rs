use super::*;

#[derive(Clone, Debug)]
struct TogglesColabSettings {
    limit: u8,
    runtime_cap: Option<f64>,
    daily_cu_cap: Option<f64>,
    daily_cu_cap_explicit: bool,
    always_active: bool,
}

#[derive(Clone, Debug)]
struct ProfileReading {
    runtime: RuntimeInfo,
    tier: GpuTier,
    profile_name: &'static str,
    priority: u8,
    state: ColabRuntimeState,
    model: Option<String>,
    settled_cu: f64,
    cap_cu: Option<f64>,
    idle_timeout_s: Option<u64>,
    modified: SystemTime,
}

pub(crate) fn read_strict_json_object(
    path: &Path,
) -> io::Result<Option<(Map<String, Value>, SystemTime)>> {
    verify_parent_no_reparse(path)?;
    if !regular_exists_no_follow(path)? {
        return Ok(None);
    }
    let meta = fs::symlink_metadata(path)?;
    let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    let bytes = storage_read(path, MAX_COLAB_STATE_FILE_BYTES)?;
    let limits = Limits {
        max_bytes: MAX_COLAB_STATE_FILE_BYTES,
        ..Limits::default()
    };
    let value = parse_strict(&bytes, limits)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid json"))?;
    let obj = value
        .as_object()
        .cloned()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "expected json object"))?;
    Ok(Some((obj, modified)))
}

fn parse_runtime_state_str(raw: &str) -> ColabRuntimeState {
    match raw.trim().to_ascii_lowercase().as_str() {
        "ready" | "running" => ColabRuntimeState::Running,
        "starting" => ColabRuntimeState::Starting,
        "stopped" | "stopping" | "cleared" => ColabRuntimeState::Stopped,
        _ => ColabRuntimeState::Unknown,
    }
}

fn parse_nonneg_finite(val: &Value) -> Option<f64> {
    val.as_f64().filter(|v| v.is_finite() && *v >= 0.0)
}

// A runner-side cap is an independent admission check, never a fallback
// configuration source. A legacy personal-live file cannot authorize a start.
pub(super) fn warm_runner_cap(home: &Path, fw_dir: &Path) -> Option<f64> {
    if fw_dir != home.join(".fleet-watch") {
        return None;
    }
    verify_file_no_reparse(&fw_dir.join(COLAB_WARM_SCRIPT_REL)).ok()?;
    ToggleStore::new(home.join("Documents/Skills/usage-ledger/daemon"))
        .load()
        .ok()?
        .provider_pacing
        .get("colab")?
        .daily_cu_cap
}

impl LocalColabController {
    // Only a complete scan with no profile records can establish a first start.
    // The public status alone cannot distinguish missing spend from a failed read.
    pub(super) fn scan_status_unlocked(&self) -> (ColabStatus, Option<f64>) {
        let toggles = self
            .toggle_store()
            .ok()
            .and_then(|store| store.load().ok())
            .map(|state| {
                let (always_active, cap) = colab_settings(&state);
                TogglesColabSettings {
                    runtime_cap: state
                        .provider_pacing
                        .get("colab")
                        .and_then(|p| p.per_runtime_cu_cap),
                    limit: state
                        .provider_pacing
                        .get("colab")
                        .and_then(|p| p.max_concurrent_runtimes)
                        .unwrap_or(1),
                    always_active,
                    daily_cu_cap: Some(cap),
                    daily_cu_cap_explicit: state
                        .provider_pacing
                        .get("colab")
                        .is_some_and(|p| p.daily_cu_cap.is_some()),
                }
            });
        if verify_dir_no_reparse(&self.fw_dir).is_err() {
            return (ColabStatus::unknown(), None);
        }
        let admission_held = self
            .admission_lock_path
            .as_deref()
            .is_some_and(|p| regular_exists_no_follow(p).unwrap_or(false));
        match fs::symlink_metadata(&self.fw_dir) {
            Ok(meta) if !is_reparse_or_symlink(&meta) && meta.is_dir() => {}
            Ok(_) => return (ColabStatus::unknown(), None),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let daily_cu_cap = toggles.as_ref().and_then(|t| t.daily_cu_cap);
                let status = ColabStatus {
                    per_runtime_cu_cap: toggles.as_ref().and_then(|t| t.runtime_cap),
                    lock_held: admission_held,
                    cap_cu: daily_cu_cap,
                    daily_cu_cap,
                    always_active: toggles.as_ref().is_some_and(|t| t.always_active),
                    ..ColabStatus::unknown()
                };
                return (status, None);
            }
            Err(_) => return (ColabStatus::unknown(), None),
        }

        let mut any_corrupt = toggles.is_none();
        let mut total_settled_cu = 0.0_f64;
        let mut total_daily_settled_cu = 0.0_f64;
        let mut saw_cu_ledger = false;
        let mut saw_daily_ledger = false;
        let mut missing_daily_ledger = false;
        let today_utc = chrono::Utc::now().date_naive();
        let mut latest_error = None;
        let mut readings: Vec<ProfileReading> = Vec::new();

        for spec in COLAB_PROFILE_SPECS {
            let dir = self.fw_dir.join(spec.dir_name);
            match fs::symlink_metadata(&dir) {
                Ok(meta) => {
                    if is_reparse_or_symlink(&meta) || !meta.is_dir() {
                        any_corrupt = true;
                        continue;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => {
                    any_corrupt = true;
                    continue;
                }
            }

            let error = dir.join("last-error.txt");
            if regular_exists_no_follow(&error).unwrap_or(false)
                && let Ok(bytes) = storage_read(&error, COLAB_OUTPUT_CAPTURE_LIMIT)
                && let Some(detail) = sanitize_colab_error_detail(&String::from_utf8_lossy(&bytes))
                && let Ok(time) = fs::symlink_metadata(error).and_then(|m| m.modified())
                && latest_error.as_ref().is_none_or(|(prev, _)| time > *prev)
            {
                latest_error = Some((time, detail));
            }
            let budget = match read_strict_json_object(&dir.join("budget.json")) {
                Ok(v) => v,
                Err(_) => {
                    any_corrupt = true;
                    continue;
                }
            };
            // The warm server treats a key marker without a ledger as damage.
            // Use metadata only. An uncertain marker lookup also blocks admission.
            if budget.is_none()
                && regular_exists_no_follow(&dir.join("api_key.txt")).unwrap_or(true)
            {
                any_corrupt = true;
                continue;
            }
            let last_result = match read_strict_json_object(&dir.join("last-result.json")) {
                Ok(v) => v,
                Err(_) => {
                    any_corrupt = true;
                    continue;
                }
            };
            let status_file = match read_strict_json_object(&dir.join("status.json")) {
                Ok(v) => v,
                Err(_) => {
                    any_corrupt = true;
                    continue;
                }
            };

            if budget.is_none() && last_result.is_none() && status_file.is_none() {
                continue;
            }

            let mut profile_corrupt = false;
            let mut latest_mtime = SystemTime::UNIX_EPOCH;

            let mut budget_spent: Option<f64> = None;
            let mut budget_daily_spent: Option<f64> = None;
            let mut budget_active = false;
            let mut budget_mtime = SystemTime::UNIX_EPOCH;
            if let Some((ref map, mtime)) = budget {
                latest_mtime = latest_mtime.max(mtime);
                budget_mtime = mtime;
                if !map.keys().all(|key| {
                    matches!(
                        key.as_str(),
                        "spent" | "active" | "daily_date" | "daily_spent"
                    )
                }) {
                    any_corrupt = true;
                    continue;
                }
                match map.get("spent").and_then(parse_nonneg_finite) {
                    Some(spent) => budget_spent = Some(spent),
                    None => profile_corrupt = true,
                }
                let parsed_daily_date = match map.get("daily_date") {
                    None => None,
                    Some(Value::String(s)) => {
                        match chrono::NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d") {
                            Ok(d) if d <= today_utc => Some(d),
                            _ => {
                                profile_corrupt = true;
                                None
                            }
                        }
                    }
                    Some(_) => {
                        profile_corrupt = true;
                        None
                    }
                };
                let parsed_daily_spent = match map.get("daily_spent") {
                    None => None,
                    Some(v) => match parse_nonneg_finite(v) {
                        Some(n) => Some(n),
                        None => {
                            profile_corrupt = true;
                            None
                        }
                    },
                };
                if !profile_corrupt {
                    budget_daily_spent = match (parsed_daily_date, parsed_daily_spent) {
                        (Some(date), Some(_)) if date < today_utc => Some(0.0),
                        (Some(_), Some(spent)) => Some(spent),
                        _ => None,
                    };
                }
                match map.get("active") {
                    Some(Value::Null) => {}
                    Some(Value::Object(_)) => budget_active = true,
                    _ => profile_corrupt = true,
                }
            }

            struct ParsedStatusDoc {
                state: ColabRuntimeState,
                model: Option<String>,
                settled_cu: Option<f64>,
                cap_cu: Option<f64>,
                idle_timeout_s: Option<u64>,
                mtime: SystemTime,
            }

            let parse_status_doc = |doc: &Option<(Map<String, Value>, SystemTime)>,
                                    corrupt: &mut bool,
                                    mtime_acc: &mut SystemTime|
             -> Option<ParsedStatusDoc> {
                let (map, mtime) = doc.as_ref()?;
                *mtime_acc = (*mtime_acc).max(*mtime);
                let state = match map.get("status") {
                    Some(Value::String(s)) => parse_runtime_state_str(s),
                    None => ColabRuntimeState::Unknown,
                    Some(_) => {
                        *corrupt = true;
                        ColabRuntimeState::Unknown
                    }
                };
                let model = match map.get("model") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_owned()),
                    Some(_) => {
                        *corrupt = true;
                        None
                    }
                };
                let settled_cu = match map.get("settled_cu") {
                    None | Some(Value::Null) => None,
                    Some(v) => match parse_nonneg_finite(v) {
                        Some(n) => Some(n),
                        None => {
                            *corrupt = true;
                            None
                        }
                    },
                };
                let cap_cu = match map.get("cap_cu") {
                    None | Some(Value::Null) => None,
                    Some(v) => match parse_nonneg_finite(v).filter(|c| *c > 0.0) {
                        Some(n) => Some(n),
                        None => {
                            *corrupt = true;
                            None
                        }
                    },
                };
                let idle_timeout_s = match map.get("idle_timeout_s") {
                    None | Some(Value::Null) => None,
                    Some(v) => match v.as_u64() {
                        Some(n) => Some(n),
                        None => {
                            *corrupt = true;
                            None
                        }
                    },
                };
                Some(ParsedStatusDoc {
                    state,
                    model,
                    settled_cu,
                    cap_cu,
                    idle_timeout_s,
                    mtime: *mtime,
                })
            };

            let parsed_status =
                parse_status_doc(&status_file, &mut profile_corrupt, &mut latest_mtime);
            let parsed_last =
                parse_status_doc(&last_result, &mut profile_corrupt, &mut latest_mtime);

            let profile_settled_cu = budget_spent
                .or_else(|| parsed_status.as_ref().and_then(|s| s.settled_cu))
                .or_else(|| parsed_last.as_ref().and_then(|s| s.settled_cu));
            let Some(settled_cu) = profile_settled_cu else {
                any_corrupt = true;
                continue;
            };
            if profile_corrupt {
                any_corrupt = true;
                continue;
            }

            let sum = total_settled_cu + settled_cu;
            if !sum.is_finite() {
                any_corrupt = true;
                continue;
            }
            total_settled_cu = sum;
            saw_cu_ledger = true;
            if let Some(daily) = budget_daily_spent {
                let daily_sum = total_daily_settled_cu + daily;
                if !daily_sum.is_finite() {
                    any_corrupt = true;
                    continue;
                }
                total_daily_settled_cu = daily_sum;
                saw_daily_ledger = true;
            } else {
                missing_daily_ledger = true;
            }

            let state = if let Some(ref doc) = parsed_status {
                doc.state
            } else if budget_active
                && parsed_last
                    .as_ref()
                    .is_none_or(|doc| budget_mtime >= doc.mtime)
            {
                ColabRuntimeState::Running
            } else if let Some(ref doc) = parsed_last {
                doc.state
            } else {
                ColabRuntimeState::Stopped
            };

            let model = parsed_status
                .as_ref()
                .and_then(|s| s.model.clone())
                .or_else(|| parsed_last.as_ref().and_then(|s| s.model.clone()));
            let cap_cu = parsed_status
                .as_ref()
                .and_then(|s| s.cap_cu)
                .or_else(|| parsed_last.as_ref().and_then(|s| s.cap_cu));
            let idle_timeout_s = parsed_status
                .as_ref()
                .and_then(|s| s.idle_timeout_s)
                .or_else(|| parsed_last.as_ref().and_then(|s| s.idle_timeout_s));

            let active = budget
                .as_ref()
                .and_then(|(doc, _)| doc.get("active"))
                .and_then(Value::as_object);
            let doc = status_file
                .as_ref()
                .or(last_result.as_ref())
                .map(|(doc, _)| doc);
            let field = |key: &str| active.and_then(|a| a.get(key));
            let label = |key: &str| {
                field(key)
                    .and_then(Value::as_str)
                    .filter(|v| validate_project_name(v))
                    .map(str::to_owned)
            };
            let lease_id = label("lease_id");
            let managed = lease_id.is_some();
            let pinned = spec.profile_name == "t4-qwen4-abliterated"
                || field("pinned").is_some_and(|v| v.as_bool() != Some(false))
                || doc
                    .and_then(|d| d.get("pinned"))
                    .is_some_and(|v| v.as_bool() != Some(false));
            let verified = !budget_active
                && state == ColabRuntimeState::Stopped
                && doc.is_some_and(|d| {
                    d.get("teardown_verified") == Some(&Value::Bool(true))
                        && d.get("target_assignments").and_then(Value::as_u64) == Some(0)
                        && d.get("target_cu_per_hour").and_then(Value::as_f64) == Some(0.0)
                });
            let fresh = status_file.as_ref().is_some_and(|(d, mtime)| {
                mtime.elapsed().is_ok_and(|age| age.as_secs() < 90)
                    && d.get("lease_id").and_then(Value::as_str) == lease_id.as_deref()
            });
            let bad_receipt = doc.is_some_and(|d| d.contains_key("teardown_verified")) && !verified;
            let state = if (managed && !fresh)
                || (budget_active && state == ColabRuntimeState::Stopped)
                || bad_receipt
            {
                ColabRuntimeState::Unknown
            } else {
                state
            };
            let positive = |key: &str| field(key).and_then(parse_nonneg_finite).filter(|n| *n > 0.);
            let runtime = RuntimeInfo {
                runtime_id: spec.profile_name.into(),
                tier: spec.tier,
                status: state,
                endpoint_url: (spec.priority == 0).then(|| probe::endpoint(spec.tier).to_owned()),
                endpoint_health: if managed && fresh && state == ColabRuntimeState::Running {
                    "ready"
                } else {
                    "unknown"
                }
                .into(),
                pinned,
                lease_id,
                job: label("job"),
                busy: fresh.then(|| doc?.get("busy")?.as_bool()).flatten(),
                idle_timeout_s,
                settled_cu,
                committed_cu: positive("committed_cu"),
                cu_per_hour: if verified {
                    Some(0.)
                } else if fresh {
                    positive("cu_per_hour")
                } else {
                    None
                },
                teardown_verified: verified,
            };
            readings.push(ProfileReading {
                runtime,
                tier: spec.tier,
                profile_name: spec.profile_name,
                priority: spec.priority,
                state,
                model,
                settled_cu,
                cap_cu,
                idle_timeout_s,
                modified: latest_mtime,
            });
        }

        let selected = readings
            .iter()
            .filter(|r| {
                matches!(
                    r.state,
                    ColabRuntimeState::Running | ColabRuntimeState::Starting
                )
            })
            .max_by(|a, b| {
                a.modified
                    .cmp(&b.modified)
                    .then_with(|| b.priority.cmp(&a.priority))
            })
            .or_else(|| {
                readings.iter().max_by(|a, b| {
                    a.modified
                        .cmp(&b.modified)
                        .then_with(|| b.priority.cmp(&a.priority))
                })
            });

        let daily_cu_cap = toggles.as_ref().and_then(|t| t.daily_cu_cap);
        let always_active = toggles.as_ref().is_some_and(|t| t.always_active);
        let cap_cu = match toggles.as_ref() {
            Some(t) if t.daily_cu_cap_explicit => t.daily_cu_cap,
            Some(t) => selected.and_then(|r| r.cap_cu).or(t.daily_cu_cap),
            None => None,
        };

        let settled_cu = if any_corrupt || !saw_cu_ledger {
            None
        } else {
            Some(total_settled_cu)
        };
        let daily_settled_cu = if any_corrupt || !saw_daily_ledger || missing_daily_ledger {
            None
        } else {
            Some(total_daily_settled_cu)
        };

        let status = if any_corrupt {
            ColabRuntimeState::Unknown
        } else {
            selected.map_or(ColabRuntimeState::Unknown, |r| r.state)
        };

        let _ = selected.map(|r| (r.profile_name, r.settled_cu));

        let fleet = RuntimeFleet::collect(
            toggles.as_ref().map_or(1, |t| t.limit),
            readings.iter().map(|r| r.runtime.clone()).collect(),
            !any_corrupt
                && saw_cu_ledger
                && readings
                    .iter()
                    .all(|r| r.state != ColabRuntimeState::Unknown),
        );
        let first_start_cap = toggles
            .as_ref()
            .filter(|t| !any_corrupt && !saw_cu_ledger && t.daily_cu_cap_explicit)
            .and_then(|t| t.daily_cu_cap);
        let status = ColabStatus {
            fleet: Some(fleet),
            status,
            gpu_tier: selected.map(|r| r.tier),
            model: selected.and_then(|r| r.model.clone()),
            settled_cu,
            daily_settled_cu,
            cap_cu,
            daily_cu_cap,
            idle_timeout_s: selected.and_then(|r| r.idle_timeout_s),
            always_active,
            per_runtime_cu_cap: toggles.as_ref().and_then(|t| t.runtime_cap),
            lock_held: admission_held
                || regular_exists_no_follow(&self.fw_dir.join(".colab-run-unverified"))
                    .unwrap_or(false),
            last_error: match status {
                ColabRuntimeState::Running | ColabRuntimeState::Starting => None,
                _ => latest_error.map(|(_, detail)| detail),
            },
        };
        (status, first_start_cap)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warm_runner_requires_its_profile_root_script_and_canonical_cap() {
        let home = crate::storage::tests::temp_root("colab-runner-cap");
        let fw = home.join(".fleet-watch");
        let primary = home.join("Documents/Skills/usage-ledger/daemon/toggles.json");
        let legacy = fw.join("personal-live/toggles.json");
        let script = fw.join(COLAB_WARM_SCRIPT_REL);
        for path in [&primary, &legacy, &script] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
        }
        fs::write(
            &legacy,
            r#"{"provider_pacing":{"colab":{"daily_cu_cap":10}}}"#,
        )
        .unwrap();
        assert_eq!(warm_runner_cap(&home, &fw), None);
        fs::write(&script, "# fixture only").unwrap();
        assert_eq!(warm_runner_cap(&home, &fw), None);
        fs::write(
            &primary,
            r#"{"provider_pacing":{"colab":{"daily_cu_cap":20}}}"#,
        )
        .unwrap();
        assert_eq!(warm_runner_cap(&home, &fw), Some(20.0));
        assert_eq!(warm_runner_cap(&home, &home), None);
        fs::write(&primary, "{broken").unwrap();
        assert_eq!(warm_runner_cap(&home, &fw), None);
        let _ = fs::remove_dir_all(&home);
    }
}
