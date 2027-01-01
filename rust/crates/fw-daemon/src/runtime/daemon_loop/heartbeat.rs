//! One provider poll: refresh the status document, then publish it to its readers.
#![forbid(unsafe_code)]

use super::startup::Site;
use crate::{
    http::{LoopbackServer, Snapshot},
    runner::SessionService,
    runtime::admission::{AdmissionGate, WorkKind},
    slot_refill_publisher::live::{MeterUpdates, poll_observation},
    telemetry_sqlite::Recorder,
    web_host_routes::WebHostConfig,
};
use chrono::Utc;
use serde_json::{Value, json};
use std::{
    io,
    sync::Arc,
    time::{Duration, Instant},
};

/// What stays the same from one poll to the next.
pub(super) struct Heartbeat<'a> {
    pub(super) site: Site<'a>,
    pub(super) interval: Duration,
    pub(super) start_time_s: Option<u64>,
    pub(super) startup_prec: &'a Value,
    pub(super) refill_web: Option<&'a WebHostConfig>,
    /// Set when a refill worker or a schedule executor reads the meters.
    pub(super) meters: Option<&'a MeterUpdates>,
    pub(super) http: Option<&'a Arc<LoopbackServer>>,
    pub(super) sessions: Option<&'a Arc<SessionService>>,
    pub(super) gate: &'a AdmissionGate,
}

/// Timing and validity of one poll.
pub(super) struct Reading {
    started: Instant,
    poll_duration: Duration,
    pub(super) valid: bool,
    /// When the evidence in the status was observed, if it can be used for refill.
    pub(super) observed_at: Option<f64>,
}

impl Heartbeat<'_> {
    pub(super) fn sample(
        &self,
        poll: &mut impl FnMut() -> io::Result<Value>,
        status: &mut Value,
    ) -> Reading {
        let options = self.site.options;
        let started = Instant::now();
        let observed_at = crate::clock::epoch_now();
        let sample = poll();
        let valid = matches!(sample, Ok(Value::Object(_)));
        match sample {
            Ok(Value::Object(mut s)) => {
                s.entry("error").or_insert(Value::Null);
                *status = Value::Object(s);
            }
            Ok(_) => status["error"] = json!("invalid poll snapshot"),
            Err(e) => status["error"] = json!(e.to_string()),
        }
        // Heartbeat updated_at also advances on errors. Never renew refill
        // evidence from a failed poll or from the previous on-disk status.
        let observed_at = poll_observation(status, valid, observed_at);
        if let Some(meters) = self.meters {
            meters.publish(status, observed_at);
        }
        let poll_duration = started.elapsed();
        if let Some(snapshot) = status.as_object_mut() {
            snapshot.remove("cache_warming");
            if !options.shared_state && valid && snapshot["error"].is_null()
                && let Some(web) = self.refill_web
                && let Some(advice) = web.cache_monitor.tick(Instant::now(), || {
                    web.task_routing_toggles.as_ref()?.load().ok()
                })
            {
                snapshot.insert("cache_warming".into(), advice);
            }
        }
        status["pid"] = json!(std::process::id());
        status["start_time_s"] = json!(self.start_time_s);
        status["interval_s"] = json!(self.interval.as_secs_f64());
        status["updated_at"] = json!(Utc::now().to_rfc3339());
        status["environment"] = json!(options.environment.as_str());
        status["context_precedence"] = self.startup_prec.clone();
        Reading { started, poll_duration, valid, observed_at }
    }

    /// Runs after the status was saved, so the recorded duration includes that write.
    pub(super) fn publish(
        &self,
        reading: &Reading,
        status: &Value,
        telemetry: Option<&mut Recorder>,
        to_dispatch: impl FnOnce(&Value),
    ) {
        let Site { dir, options, .. } = self.site;
        if let Some(store) = telemetry {
            store.record_heartbeat(
                reading.started.elapsed(),
                reading.poll_duration,
                !status["error"].is_null(),
            );
        }
        to_dispatch(status);
        if let Some(server) = self.http {
            crate::estop::publish_reading(dir, server.event_bus(), status.clone());
            if !options.shared_state
                && options.usage_limit_recovery
                && let Some(sessions) = self.sessions
                && let Ok(_permit) = self.gate.try_enter(WorkKind::Prompt)
            {
                server.tick_usage_limit_recovery(
                    &Snapshot { status, providers: &options.providers },
                    sessions,
                    Utc::now(),
                );
            }
            server.refresh_token_economics();
        }
    }
}
