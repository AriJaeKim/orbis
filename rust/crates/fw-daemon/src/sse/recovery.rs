use super::*;

/// A validated daemon status snapshot retained for display during recovery.
#[derive(Debug)]
pub struct RecoveredStatus {
    pub snapshot: Value,
    pub stale: bool,
    // Cold-start GETs can confirm ESTOP before the first telemetry sample.
    updated_at: Option<DateTime<FixedOffset>>,
}

/// Consumer-side state for a decoded SSE stream and its status fallback.
///
/// The caller dispatches the requested GET using the stream's bearer token and
/// reports its completion once, including transport failure or cancellation.
#[derive(Debug, Default)]
pub struct SseStatusRecovery {
    reading: Option<RecoveredStatus>,
    fetch_pending: bool,
    refetch_untimestamped: bool,
    estop_unconfirmed: bool,
    pending_marker_at: Option<DateTime<FixedOffset>>,
}

impl SseStatusRecovery {
    pub fn reading(&self) -> Option<&RecoveredStatus> {
        self.reading.as_ref()
    }

    /// Returns the path for an authenticated unconditional GET when a new fetch is needed.
    pub fn on_event(&mut self, event: LiveEvent) -> Option<&'static str> {
        let (snapshot, updated_at) = match event {
            LiveEvent::LocalReadingUpdated {
                snapshot,
                updated_at,
            } => (snapshot, updated_at),
            LiveEvent::Heartbeat { .. } => {
                if self.estop_unconfirmed && !self.fetch_pending {
                    self.fetch_pending = true;
                    return Some("/v1/status");
                }
                return None;
            }
            _ => return None,
        };

        if is_truncated_status(&snapshot) {
            if snapshot["reason"] == "estop_changed" {
                self.estop_unconfirmed = true;
                if let Some(current) = &mut self.reading {
                    current.stale = true;
                    // A pause can be shown immediately. Only a full refetch can confirm release.
                    if snapshot["estop"]["active"] == true {
                        current.snapshot["estop"] = snapshot["estop"].clone();
                    } else if current.snapshot["estop"]["active"] == false {
                        current.snapshot.as_object_mut().unwrap().remove("estop");
                    }
                }
            }
            if let Some(marker_at) = Self::parse_timestamp(&snapshot, updated_at.as_deref()) {
                self.pending_marker_at = Some(
                    self.pending_marker_at
                        .map_or(marker_at, |t| t.max(marker_at)),
                );
            } else if self.fetch_pending {
                // ESTOP transitions have no telemetry timestamp to compare against the GET.
                self.refetch_untimestamped = true;
            }
            if self.fetch_pending {
                return None;
            }
            self.fetch_pending = true;
            return Some("/v1/status");
        }

        if let Some(reading) = Self::validate(snapshot, updated_at.as_deref()) {
            let carries_estop = reading.snapshot["estop"]["active"].is_boolean();
            self.apply(reading);
            if self.estop_unconfirmed && carries_estop && !self.fetch_pending {
                self.fetch_pending = true;
                return Some("/v1/status");
            }
        }
        None
    }

    /// Completes the pending unconditional GET. Pass `None` on transport failure.
    ///
    /// Refetch when behind a marker or an untimestamped change overlapped the GET.
    pub fn finish_fetch(&mut self, response: Option<&Response>) -> Option<&'static str> {
        if !std::mem::take(&mut self.fetch_pending) {
            return None;
        }
        let pending_marker_at = self.pending_marker_at.take();
        let fetched = response
            .filter(|response| response.status == 200)
            .and_then(|response| serde_json::from_slice::<Value>(&response.body).ok())
            .filter(|body| body["schema_version"].as_u64() == Some(u64::from(http::SCHEMA_VERSION)))
            .and_then(|mut body| {
                let mut snapshot = body["status"].take();
                if snapshot.is_null() {
                    let active = body["estop"]["active"].as_bool()?;
                    return Some(RecoveredStatus {
                        snapshot: serde_json::json!({"estop": {"active": active}}),
                        stale: false,
                        updated_at: None,
                    });
                }
                let fields = snapshot.as_object_mut()?;
                fields.remove("estop");
                if let Some(active) = body["estop"]["active"].as_bool() {
                    fields.insert("estop".into(), serde_json::json!({"active": active}));
                    if fields.get("updated_at").is_none_or(Value::is_null)
                        && !is_truncated_status(&snapshot)
                    {
                        return Some(RecoveredStatus { snapshot, stale: false, updated_at: None });
                    }
                }
                Self::validate(snapshot, None)
            });

        let failed = fetched.is_none();
        if let Some(reading) = fetched {
            if self.estop_unconfirmed && !self.refetch_untimestamped
                && reading.snapshot["estop"]["active"].is_boolean()
            {
                self.estop_unconfirmed = false;
            }
            self.apply(reading);
        }
        let refetch = std::mem::take(&mut self.refetch_untimestamped);
        if !failed || refetch {
            self.pending_marker_at = pending_marker_at
                .filter(|marker| self.reading.as_ref().is_none_or(|r| r.updated_at < Some(*marker)));
        }
        self.fetch_pending = refetch || self.pending_marker_at.is_some();
        if let Some(reading) = &mut self.reading {
            reading.stale = failed || self.fetch_pending || self.estop_unconfirmed;
        }
        self.fetch_pending.then_some("/v1/status")
    }

    pub(super) fn parse_timestamp(
        snapshot: &Value,
        event_timestamp: Option<&str>,
    ) -> Option<DateTime<FixedOffset>> {
        let timestamp = snapshot["updated_at"].as_str().or(event_timestamp)?;
        DateTime::parse_from_rfc3339(timestamp).ok()
    }

    fn validate(snapshot: Value, event_timestamp: Option<&str>) -> Option<RecoveredStatus> {
        if !snapshot.is_object() || is_truncated_status(&snapshot) {
            return None;
        }
        let updated_at = Self::parse_timestamp(&snapshot, event_timestamp)?;
        Some(RecoveredStatus {
            snapshot,
            stale: false,
            updated_at: Some(updated_at),
        })
    }

    fn apply(&mut self, mut reading: RecoveredStatus) {
        if self.estop_unconfirmed && reading.snapshot["estop"]["active"] == false {
            reading.snapshot.as_object_mut().unwrap().remove("estop");
        }
        if let Some(current) = &mut self.reading {
            // The sentinel changes independently of telemetry ordering.
            if reading.updated_at < current.updated_at {
                if let Some(estop) = reading.snapshot.get_mut("estop") {
                    current.snapshot["estop"] = estop.take();
                }
                return;
            }
            if reading.snapshot.get("estop").is_none()
                && let Some(estop) = current.snapshot.get_mut("estop")
            {
                reading.snapshot["estop"] = estop.take();
            }
        }
        reading.stale |= self.estop_unconfirmed;
        self.reading = Some(reading);
    }
}

pub(super) fn is_truncated_status(snapshot: &Value) -> bool {
    snapshot["truncated"].as_bool() == Some(true)
}

#[cfg(test)]
mod status_recovery_tests {
    use super::*;
    use serde_json::json;

    const FIRST: &str = "2026-12-07T06:30:00-08:00";
    const SECOND: &str = "2026-12-07T14:30:01Z";
    const THIRD: &str = "2026-12-07T14:30:01.500Z";

    fn status(updated_at: &str, weekly_pct: u8) -> Value {
        json!({"updated_at": updated_at, "weekly_pct": weekly_pct})
    }

    fn inline(snapshot: Value) -> LiveEvent {
        LiveEvent::LocalReadingUpdated {
            updated_at: snapshot["updated_at"].as_str().map(str::to_owned),
            snapshot,
        }
    }

    fn response(snapshot: &Value) -> Response {
        Response {
            status: 200,
            headers: Vec::new(),
            body: serde_json::to_vec(&json!({
                "schema_version": http::SCHEMA_VERSION,
                "status": snapshot,
            }))
            .unwrap(),
        }
    }

    fn estop_marker() -> LiveEvent {
        inline(json!({"truncated": true, "reason": "estop_changed"}))
    }

    fn estop_response(active: bool) -> Response {
        let mut response = response(&status(FIRST, 11));
        let mut body: Value = serde_json::from_slice(&response.body).unwrap();
        body["estop"] = json!({"active": active});
        response.body = serde_json::to_vec(&body).unwrap();
        response
    }

    #[test]
    fn estop_cold_start_confirms_only_boolean_status_and_survives_first_poll() {
        for active in [true, false] {
            let mut recovery = SseStatusRecovery::default();
            let mut cold = response(&json!({"weekly_pct": null}));
            let mut body: Value = serde_json::from_slice(&cold.body).unwrap();
            for invalid in [Value::Null, json!("false"), json!(1)] {
                body["estop"] = json!({"active": invalid});
                cold.body = serde_json::to_vec(&body).unwrap();
                recovery.on_event(estop_marker());
                recovery.finish_fetch(Some(&cold));
                assert!(recovery.reading().is_none());
            }
            body["estop"] = json!({"active": active});
            cold.body = serde_json::to_vec(&body).unwrap();
            recovery.on_event(estop_marker());
            assert_eq!(recovery.finish_fetch(Some(&cold)), None);
            let reading = recovery.reading().unwrap();
            assert!(!reading.stale);
            assert_eq!(reading.snapshot["estop"]["active"], active);
            assert!(reading.updated_at.is_none());
            recovery.on_event(inline(status(FIRST, 11)));
            let reading = recovery.reading().unwrap();
            assert!(!reading.stale);
            assert_eq!(reading.snapshot["estop"]["active"], active);
            assert_eq!(reading.snapshot["weekly_pct"], 11);
        }
    }

    #[test]
    fn estop_cold_start_accepts_explicit_null_timestamp() {
        let mut recovery = SseStatusRecovery::default();
        let mut cold = estop_response(true);
        let mut body: Value = serde_json::from_slice(&cold.body).unwrap();
        body["status"]["updated_at"] = Value::Null;
        cold.body = serde_json::to_vec(&body).unwrap();
        recovery.on_event(estop_marker());
        recovery.finish_fetch(Some(&cold));
        let reading = recovery.reading().unwrap();
        assert!(!reading.stale && reading.updated_at.is_none());
        assert_eq!(reading.snapshot["estop"]["active"], true);
    }

    #[test]
    fn estop_local_delete_then_external_reengage_between_polls() {
        let tmp = crate::storage::tests::TempDir::new("estop-reversal");
        let dir = tmp.path();
        let bus = EventBus::new();
        let mut stream = bus.subscribe(None).unwrap();
        let mut recovery = SseStatusRecovery::default();
        let mut confirm = |active| {
            let Some(RecvOutcome::Event(event)) = stream.try_recv() else { panic!("missing marker") };
            assert_eq!(recovery.on_event(event.event), Some("/v1/status"));
            recovery.finish_fetch(Some(&estop_response(crate::estop::active(dir))));
            assert_eq!(recovery.reading().unwrap().snapshot["estop"]["active"], active);
        };
        crate::estop::engage(dir, None, chrono::Utc::now()).unwrap();
        crate::estop::poll(dir, &bus);
        confirm(true);
        crate::estop::clear(dir).unwrap();
        crate::estop::notify(&bus.clone(), false);
        confirm(false);
        crate::estop::engage(dir, None, chrono::Utc::now()).unwrap();
        crate::estop::poll(dir, &bus);
        confirm(true);
        crate::estop::clear(dir).unwrap();
        crate::estop::publish_reading(dir, &bus, status(SECOND, 12));
        confirm(false);
        let Some(RecvOutcome::Event(event)) = stream.try_recv() else { panic!("missing reading") };
        let LiveEvent::LocalReadingUpdated { snapshot, .. } = &event.event else { panic!("wrong event") };
        assert_eq!(snapshot["estop"], json!({"active": false}));
        recovery.on_event(event.event);
        assert_eq!(recovery.reading().unwrap().snapshot["estop"]["active"], false);
    }

    #[test]
    fn estop_shared_directory_changes_reach_sibling_event_bus() {
        let tmp = crate::storage::tests::TempDir::new("estop-sibling");
        let dir = tmp.path();
        let bus = EventBus::new();
        let mut stream = bus.subscribe(None).unwrap();
        let mut recovery = SseStatusRecovery::default();
        for active in [true, false] {
            // A sibling changes the file without publishing to this bus.
            if active {
                crate::estop::engage(dir, Some("private".into()), chrono::Utc::now()).unwrap();
            } else {
                crate::estop::clear(dir).unwrap();
            }
            crate::estop::poll(dir, &bus);
            let Some(RecvOutcome::Event(event)) = stream.try_recv() else { panic!("missing marker") };
            assert_eq!(recovery.on_event(event.event), Some("/v1/status"));
            recovery.finish_fetch(Some(&estop_response(crate::estop::active(dir))));
            let reading = recovery.reading().unwrap();
            assert!(!reading.stale);
            assert_eq!(reading.snapshot["estop"]["active"], active);
            crate::estop::poll(dir, &bus);
            assert!(stream.try_recv().is_none());
        }
    }

    #[test]
    fn estop_failed_release_confirmation_retries_on_subsequent_heartbeat_snapshot() {
        let mut recovery = SseStatusRecovery::default();
        assert_eq!(recovery.on_event(estop_marker()), Some("/v1/status"));
        assert_eq!(recovery.finish_fetch(Some(&estop_response(true))), None);
        let initial = recovery.reading().unwrap();
        assert!(!initial.stale);
        assert_eq!(initial.snapshot["estop"]["active"], true);

        // DELETE emits an estop_changed marker, and the confirmation GET fails once.
        let delete_marker = inline(json!({
            "truncated": true, "reason": "estop_changed", "estop": {"active": false}
        }));
        assert_eq!(recovery.on_event(delete_marker), Some("/v1/status"));
        assert_eq!(recovery.finish_fetch(None), None);
        let after_fail = recovery.reading().unwrap();
        assert!(after_fail.stale);
        assert_eq!(after_fail.snapshot["estop"]["active"], true);

        // An ordinary periodic reading carrying active:false stays fail-closed until
        // confirmed, and re-triggers a confirmation GET rather than staying stale forever.
        let mut heartbeat_snapshot = status(SECOND, 22);
        heartbeat_snapshot["estop"] = json!({"active": false});
        assert_eq!(recovery.on_event(inline(heartbeat_snapshot)), Some("/v1/status"));
        let during_retry = recovery.reading().unwrap();
        assert!(during_retry.stale);
        assert_eq!(during_retry.snapshot["estop"]["active"], true);
        assert_eq!(during_retry.snapshot["weekly_pct"], 22);

        // If that retry also fails, an SSE Heartbeat event also re-triggers confirmation.
        assert_eq!(recovery.finish_fetch(None), None);
        assert_eq!(
            recovery.on_event(LiveEvent::Heartbeat {
                timestamp: THIRD.into(),
            }),
            Some("/v1/status")
        );
        assert_eq!(recovery.finish_fetch(Some(&estop_response(false))), None);
        let confirmed = recovery.reading().unwrap();
        assert!(!confirmed.stale);
        assert_eq!(confirmed.snapshot["estop"]["active"], false);
    }

    #[test]
    fn estop_failed_fetch_never_revives_a_previous_release() {
        for marker in [estop_marker(), inline(json!({
            "truncated": true, "reason": "estop_changed", "estop": {"active": true}
        }))] {
            let mut recovery = SseStatusRecovery::default();
            recovery.on_event(estop_marker());
            recovery.finish_fetch(Some(&estop_response(false)));
            assert_eq!(recovery.reading().unwrap().snapshot["estop"]["active"], false);
            recovery.on_event(marker);
            recovery.finish_fetch(None);
            recovery.on_event(inline(status(SECOND, 22)));
            let latest = recovery.reading().unwrap();
            assert!(latest.stale);
            assert_ne!(latest.snapshot["estop"]["active"], false);
            assert_eq!(latest.snapshot["weekly_pct"], 22);
            recovery.on_event(estop_marker());
            recovery.finish_fetch(Some(&response(&status(THIRD, 23))));
            assert!(recovery.reading().unwrap().stale);
            recovery.on_event(estop_marker());
            recovery.finish_fetch(Some(&estop_response(true)));
            assert!(!recovery.reading().unwrap().stale);
            assert_eq!(recovery.reading().unwrap().snapshot["estop"]["active"], true);
        }
    }

    #[test]
    fn estop_survives_newer_inline_telemetry() {
        let mut recovery = SseStatusRecovery::default();
        assert_eq!(recovery.on_event(estop_marker()), Some("/v1/status"));
        recovery.on_event(inline(status(SECOND, 12)));
        assert_eq!(recovery.finish_fetch(Some(&estop_response(true))), None);
        assert_eq!(recovery.reading().unwrap().snapshot["weekly_pct"], 12);
        recovery.on_event(inline(status(THIRD, 13)));
        assert_eq!(
            recovery.reading().unwrap().snapshot["estop"]["active"],
            true
        );
    }

    #[test]
    fn estop_overlapping_changes_request_one_followup_even_on_failure() {
        for first in [Some(estop_response(true)), None] {
            let mut recovery = SseStatusRecovery::default();
            recovery.on_event(inline(status(FIRST, 11)));
            assert_eq!(recovery.on_event(estop_marker()), Some("/v1/status"));
            assert_eq!(recovery.on_event(estop_marker()), None);
            assert_eq!(recovery.finish_fetch(first.as_ref()), Some("/v1/status"));
            let prior = recovery.reading().unwrap();
            assert!(prior.stale);
            if first.is_some() {
                assert_eq!(prior.snapshot["estop"]["active"], true);
            }
            assert_eq!(recovery.finish_fetch(Some(&estop_response(false))), None);
            let latest = recovery.reading().unwrap();
            assert!(!latest.stale);
            assert_eq!(latest.snapshot["estop"]["active"], false);
        }
    }

    fn oversized_status_at(updated_at: &str, weekly_pct: u8) -> (Value, LiveEvent) {
        let mut full = status(updated_at, weekly_pct);
        full["details"] = json!("a".repeat(MAX_EVENT_PAYLOAD_BYTES));
        let marker = EventBus::new().publish(inline(full.clone()));
        (full, marker.event)
    }

    fn oversized_status() -> (Value, LiveEvent) {
        oversized_status_at(SECOND, 12)
    }

    #[test]
    fn ten_markers_share_one_fetch_and_never_replace_visible_status() {
        let mut recovery = SseStatusRecovery::default();
        let previous = status(FIRST, 11);
        recovery.on_event(inline(previous.clone()));
        let (full, marker) = oversized_status();
        assert_eq!(recovery.on_event(marker.clone()), Some("/v1/status"));
        for _ in 0..10 {
            assert_eq!(recovery.on_event(marker.clone()), None);
            assert_eq!(recovery.reading().unwrap().snapshot, previous);
        }
        recovery.finish_fetch(Some(&response(&full)));
        let reading = recovery.reading().unwrap();
        assert_eq!(reading.snapshot, full);
        assert!(!reading.stale);
    }

    #[test]
    fn newer_inline_status_survives_late_fetch() {
        let mut recovery = SseStatusRecovery::default();
        let (full, marker) = oversized_status();
        assert_eq!(recovery.on_event(marker), Some("/v1/status"));
        let newer = status(THIRD, 13);
        recovery.on_event(inline(newer.clone()));
        recovery.finish_fetch(Some(&response(&full)));
        assert_eq!(recovery.reading().unwrap().snapshot, newer);
        assert!(!recovery.reading().unwrap().stale);
    }

    #[test]
    fn newer_marker_during_inflight_fetch_marks_stale_and_requests_refetch() {
        let mut recovery = SseStatusRecovery::default();
        let (snap_a, marker_a) = oversized_status_at(SECOND, 12);
        let (snap_b, marker_b) = oversized_status_at(THIRD, 14);

        assert_eq!(recovery.on_event(marker_a), Some("/v1/status"));
        assert_eq!(recovery.on_event(marker_b), None);

        assert_eq!(
            recovery.finish_fetch(Some(&response(&snap_a))),
            Some("/v1/status")
        );
        let reading = recovery.reading().unwrap();
        assert_eq!(reading.snapshot, snap_a);
        assert!(reading.stale);

        assert_eq!(recovery.finish_fetch(Some(&response(&snap_b))), None);
        let reading = recovery.reading().unwrap();
        assert_eq!(reading.snapshot, snap_b);
        assert!(!reading.stale);
    }

    #[test]
    fn failed_fetch_retains_status_and_allows_retry() {
        let mut recovery = SseStatusRecovery::default();
        let prior = status(FIRST, 11);
        recovery.on_event(inline(prior.clone()));
        let (full, marker) = oversized_status();
        assert_eq!(recovery.on_event(marker.clone()), Some("/v1/status"));
        recovery.finish_fetch(None);
        let reading = recovery.reading().unwrap();
        assert_eq!(reading.snapshot, prior);
        assert!(reading.stale);
        assert_eq!(recovery.on_event(marker), Some("/v1/status"));
        recovery.finish_fetch(Some(&response(&full)));
        assert_eq!(recovery.reading().unwrap().snapshot, full);
        assert!(!recovery.reading().unwrap().stale);
    }

    #[test]
    fn estop_null_status_body_confirms_release_and_updates_reading() {
        let mut recovery = SseStatusRecovery::default();
        assert_eq!(
            recovery.on_event(LiveEvent::LocalReadingUpdated {
                snapshot: json!({"truncated": true, "reason": "estop_changed", "estop": {"active": true}}),
                updated_at: None,
            }),
            Some("/v1/status")
        );
        let null_status_paused = Response {
            status: 200,
            headers: vec![],
            body: serde_json::to_vec(&json!({
                "schema_version": http::SCHEMA_VERSION,
                "status": null,
                "estop": {"active": true}
            }))
            .unwrap(),
        };
        assert_eq!(recovery.finish_fetch(Some(&null_status_paused)), None);
        let reading = recovery.reading().unwrap();
        assert!(!reading.stale);
        assert_eq!(reading.snapshot["estop"]["active"], true);

        assert_eq!(
            recovery.on_event(LiveEvent::LocalReadingUpdated {
                snapshot: json!({"truncated": true, "reason": "estop_changed", "estop": {"active": false}}),
                updated_at: None,
            }),
            Some("/v1/status")
        );
        let null_status_clear = Response {
            status: 200,
            headers: vec![],
            body: serde_json::to_vec(&json!({
                "schema_version": http::SCHEMA_VERSION,
                "status": null,
                "estop": {"active": false}
            }))
            .unwrap(),
        };
        assert_eq!(recovery.finish_fetch(Some(&null_status_clear)), None);
        let reading = recovery.reading().unwrap();
        assert!(!reading.stale);
        assert_eq!(reading.snapshot["estop"]["active"], false);
    }
}
