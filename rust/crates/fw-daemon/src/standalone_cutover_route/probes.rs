fn audit_schedules(
    schedules_path: Option<&Path>,
    heartbeat_fresh: Option<bool>,
) -> SchedulesProbeOutcome {
    let Some(path) = schedules_path else {
        return SchedulesProbeOutcome {
            probe: DaemonSchedulesProbe {
                daemon_reachable: heartbeat_fresh,
                native_scheduler_enabled: None,
                legacy_t3_schedule_count: None,
                native_migrated_count: None,
                verified_schedule_count: None,
                unmigrated_schedule_ids: Vec::new(),
                unverified_schedule_ids: Vec::new(),
            },
            audit: SchedulesAudit {
                status: CheckStatus::Unknown.as_str(),
                file_present: None,
                total_schedules: None,
                active_schedules: None,
                migrated_active_schedules: None,
                unmigrated_active_schedules: None,
                unmigrated_schedule_ids: Vec::new(),
                detected_t3_markers: Vec::new(),
                error: Some(ERR_SCHEDULES_PATH_UNKNOWN.to_owned()),
            },
            extra_blocker: None,
        };
    };

    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return SchedulesProbeOutcome {
                probe: DaemonSchedulesProbe {
                    daemon_reachable: heartbeat_fresh,
                    native_scheduler_enabled: None,
                    legacy_t3_schedule_count: None,
                    native_migrated_count: None,
                    verified_schedule_count: None,
                    unmigrated_schedule_ids: Vec::new(),
                    unverified_schedule_ids: Vec::new(),
                },
                audit: SchedulesAudit {
                    status: CheckStatus::Unknown.as_str(),
                    file_present: Some(false),
                    total_schedules: None,
                    active_schedules: None,
                    migrated_active_schedules: None,
                    unmigrated_active_schedules: None,
                    unmigrated_schedule_ids: Vec::new(),
                    detected_t3_markers: Vec::new(),
                    error: Some(ERR_SCHEDULES_MISSING.to_owned()),
                },
                extra_blocker: None,
            };
        }
        Err(_) => {
            return SchedulesProbeOutcome {
                probe: DaemonSchedulesProbe {
                    daemon_reachable: heartbeat_fresh,
                    native_scheduler_enabled: None,
                    legacy_t3_schedule_count: None,
                    native_migrated_count: None,
                    verified_schedule_count: None,
                    unmigrated_schedule_ids: Vec::new(),
                    unverified_schedule_ids: Vec::new(),
                },
                audit: SchedulesAudit {
                    status: CheckStatus::Unknown.as_str(),
                    file_present: None,
                    total_schedules: None,
                    active_schedules: None,
                    migrated_active_schedules: None,
                    unmigrated_active_schedules: None,
                    unmigrated_schedule_ids: Vec::new(),
                    detected_t3_markers: Vec::new(),
                    error: Some(ERR_SCHEDULES_UNREADABLE.to_owned()),
                },
                extra_blocker: None,
            };
        }
    };

    if is_reparse_or_symlink(&meta) || !meta.is_file() {
        return schedules_failed_file(
            heartbeat_fresh,
            Some(true),
            ERR_SCHEDULES_REDIRECTED,
            "schedules.json is a symlink, reparse point, or non-regular file",
        );
    }
    if meta.len() > MAX_SCHEDULES_AUDIT_BYTES as u64 {
        return schedules_failed_file(
            heartbeat_fresh,
            Some(true),
            ERR_SCHEDULES_TOO_LARGE,
            "schedules.json exceeds maximum audit size",
        );
    }

    let Ok(mut file) = File::open(path) else {
        return schedules_failed_file(
            heartbeat_fresh,
            Some(true),
            ERR_SCHEDULES_UNREADABLE,
            "schedules.json could not be opened for audit",
        );
    };
    let mut bytes = Vec::new();
    if (&mut file)
        .take(MAX_SCHEDULES_AUDIT_BYTES as u64 + ONE_BYTE)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return schedules_failed_file(
            heartbeat_fresh,
            Some(true),
            ERR_SCHEDULES_UNREADABLE,
            "schedules.json could not be read for audit",
        );
    }
    if bytes.len() > MAX_SCHEDULES_AUDIT_BYTES {
        return schedules_failed_file(
            heartbeat_fresh,
            Some(true),
            ERR_SCHEDULES_TOO_LARGE,
            "schedules.json exceeds maximum audit size",
        );
    }

    let parsed = match parse_strict(
        &bytes,
        Limits {
            max_bytes: MAX_SCHEDULES_AUDIT_BYTES,
            max_depth: MAX_SCHEDULES_JSON_DEPTH,
        },
    ) {
        Ok(Value::Object(obj)) => obj,
        _ => {
            return schedules_failed_file(
                heartbeat_fresh,
                Some(true),
                ERR_SCHEDULES_MALFORMED,
                "schedules.json is not a valid JSON object",
            );
        }
    };

    let Some(items) = parsed.get("items").and_then(Value::as_array) else {
        return schedules_failed_file(
            heartbeat_fresh,
            Some(true),
            ERR_SCHEDULES_MALFORMED,
            "schedules.json is missing an items array",
        );
    };

    let mut total_schedules = ZERO_COUNT;
    let mut active_schedules = ZERO_COUNT;
    let mut unmigrated_ids = Vec::new();
    let mut detected_markers = BTreeSet::new();

    for (index, item) in items.iter().take(MAX_AUDITED_SCHEDULES).enumerate() {
        let Some(obj) = item.as_object() else {
            return schedules_failed_file(
                heartbeat_fresh,
                Some(true),
                ERR_SCHEDULES_MALFORMED,
                "schedules.json contains a non-object schedule entry",
            );
        };
        total_schedules += 1;

        let is_active = obj
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|s| s.eq_ignore_ascii_case("active"));
        if !is_active {
            continue;
        }
        active_schedules += 1;

        let prompt = obj
            .get("prompt")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let markers = find_t3_markers(prompt);
        if !markers.is_empty() {
            for marker in markers {
                detected_markers.insert(marker.to_owned());
            }
            let raw_id = obj
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
                .map(redact_string)
                .unwrap_or_else(|| format!("schedule-{index}"));
            unmigrated_ids.push(raw_id);
        }
    }

    let unmigrated_active = unmigrated_ids.len();
    let migrated_active = active_schedules.saturating_sub(unmigrated_active);

    let probe = DaemonSchedulesProbe {
        daemon_reachable: heartbeat_fresh,
        native_scheduler_enabled: Some(true),
        legacy_t3_schedule_count: Some(active_schedules),
        native_migrated_count: Some(migrated_active),
        verified_schedule_count: Some(migrated_active),
        unmigrated_schedule_ids: unmigrated_ids.clone(),
        unverified_schedule_ids: Vec::new(),
    };

    let status = if unmigrated_active > ZERO_COUNT || heartbeat_fresh == Some(false) {
        CheckStatus::Fail.as_str()
    } else if heartbeat_fresh.is_none() {
        CheckStatus::Unknown.as_str()
    } else {
        CheckStatus::Pass.as_str()
    };

    SchedulesProbeOutcome {
        probe,
        audit: SchedulesAudit {
            status,
            file_present: Some(true),
            total_schedules: Some(total_schedules),
            active_schedules: Some(active_schedules),
            migrated_active_schedules: Some(migrated_active),
            unmigrated_active_schedules: Some(unmigrated_active),
            unmigrated_schedule_ids: unmigrated_ids,
            detected_t3_markers: detected_markers.into_iter().collect(),
            error: None,
        },
        extra_blocker: None,
    }
}

fn schedules_failed_file(
    heartbeat_fresh: Option<bool>,
    file_present: Option<bool>,
    code: &'static str,
    message: &'static str,
) -> SchedulesProbeOutcome {
    SchedulesProbeOutcome {
        probe: DaemonSchedulesProbe {
            daemon_reachable: heartbeat_fresh,
            native_scheduler_enabled: Some(false),
            legacy_t3_schedule_count: None,
            native_migrated_count: None,
            verified_schedule_count: None,
            unmigrated_schedule_ids: Vec::new(),
            unverified_schedule_ids: Vec::new(),
        },
        audit: SchedulesAudit {
            status: CheckStatus::Fail.as_str(),
            file_present,
            total_schedules: None,
            active_schedules: None,
            migrated_active_schedules: None,
            unmigrated_active_schedules: None,
            unmigrated_schedule_ids: Vec::new(),
            detected_t3_markers: Vec::new(),
            error: Some(code.to_owned()),
        },
        extra_blocker: Some(BlockerItem {
            check: CheckId::DaemonSchedules.as_str().to_owned(),
            code: code.to_owned(),
            kind: BlockerKind::FailedCheck.as_str().to_owned(),
            subject: Some(SCHEDULES_FILE_NAME.to_owned()),
            message: message.to_owned(),
        }),
    }
}

struct DaemonProbeOutcome {
    ui_probe: UiConnectivityProbe,
    audit: DaemonReadinessAudit,
    heartbeat_fresh: Option<bool>,
    extra_blocker: Option<BlockerItem>,
}

fn probe_daemon_readiness(
    snap: &Snapshot,
    paths: &StandaloneCutoverPaths,
    now: DateTime<Utc>,
) -> DaemonProbeOutcome {
    let (is_ready, reason, age) = readiness(snap.status, now, DEFAULT_MAX_HEARTBEAT_AGE_SECS);
    let heartbeat_fresh = if is_ready && reason == HEARTBEAT_REASON_OK {
        Some(true)
    } else if matches!(
        reason,
        HEARTBEAT_REASON_MISSING_STATUS | HEARTBEAT_REASON_MISSING_STAMP
    ) {
        None
    } else {
        Some(false)
    };

    let (web_ui_present, web_ui_path, web_ui_blocker) = match &paths.web_ui_index_path {
        Some(path) => {
            let redacted = redact_path(path, paths.home_dir.as_deref());
            if regular_file_exists_no_follow(path) {
                (Some(true), Some(redacted), None)
            } else {
                (
                    Some(false),
                    Some(redacted.clone()),
                    Some(BlockerItem {
                        check: CheckId::UiConnectivity.as_str().to_owned(),
                        code: "web_ui_file_missing".to_owned(),
                        kind: BlockerKind::FailedCheck.as_str().to_owned(),
                        subject: Some("desktop".to_owned()),
                        message: redact_string(&format!(
                            "configured web UI file is missing or not a regular file: {redacted}"
                        )),
                    }),
                )
            }
        }
        None => (None, None, None),
    };

    let connected_to_daemon = match (heartbeat_fresh, web_ui_present) {
        (Some(true), Some(true)) => Some(true),
        (Some(false), _) | (_, Some(false)) => Some(false),
        _ => None,
    };

    let last_heartbeat_age_secs = age.and_then(|secs| {
        if secs < -HEARTBEAT_FUTURE_TOLERANCE_SECS {
            None
        } else {
            Some(secs.max(0.0).floor() as u64)
        }
    });

    let active_sessions = if connected_to_daemon == Some(true) {
        Some(ACTIVE_API_SESSION_COUNT)
    } else {
        None
    };

    let ui_probe = UiConnectivityProbe {
        desktop: Some(UiClientProbe {
            connected_to_daemon,
            still_bound_to_t3: Some(false),
            active_sessions,
            last_heartbeat_age_secs,
        }),
        phone: None,
    };

    let status = match (heartbeat_fresh, web_ui_present) {
        (Some(true), Some(true)) => CheckStatus::Pass.as_str(),
        (Some(false), _) | (_, Some(false)) => CheckStatus::Fail.as_str(),
        _ => CheckStatus::Unknown.as_str(),
    };

    DaemonProbeOutcome {
        ui_probe,
        audit: DaemonReadinessAudit {
            status,
            heartbeat_fresh,
            heartbeat_reason: reason.to_owned(),
            heartbeat_age_secs: age,
            max_heartbeat_age_secs: DEFAULT_MAX_HEARTBEAT_AGE_SECS,
            web_ui_present,
            web_ui_path,
        },
        heartbeat_fresh,
        extra_blocker: web_ui_blocker,
    }
}
