//! Wire representations of one `/v1/live` snapshot. Each is hashed and compressed at most once.
use crate::http::{
    Head, Response, WireResponse, error, etag, etag_json, none_match, tagged_headers, tagged_shared,
};
use crate::web_host_routes::{Coding, negotiate};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex, PoisonError, atomic::{AtomicBool, Ordering}};

/// Two views, three codings and a few TLS groups. More than this is not worth keeping.
const MAX_VARIANTS: usize = 8;
/// Readings that differ on every build and say nothing about fleet state.
const VOLATILE_READINGS: [&str; 2] = ["latency_ms", "as_of_utc"];
/// Running durations count in whole steps, so a retained snapshot is at most one step behind.
const DURATION_READINGS: [&str; 3] = ["age_s", "elapsed_s", "uptime_s"];
const DURATION_STEP_SECS: f64 = 60.0;
/// Load gauges count in coarse steps. Their exact figures jitter on every probe.
const LOAD_STEP_PCT: f64 = 10.0;
/// Where the dashboard changes a load gauge's tone. One view rounds RAM before comparing it with
/// 90, hence 89.5. Crossing any of these must change the tag, or a 304 would hide the alert.
const LOAD_ALERT_PCT: [f64; 6] = [78.0, 80.0, 85.0, 89.5, 90.0, 95.0];
/// Colab pacing figures that move with the clock alone. Near the end of a month the daily target
/// changes several times a second. `days_remaining` stays and moves every 0.01 day, so a retained
/// copy is at most 15 minutes behind. Spend, balance, pace level and the dispatch decision stay too.
const COLAB_CLOCK_READINGS: [&str; 7] = [
    "month_elapsed_pct",
    "day_elapsed_pct",
    "gap_pts",
    "daily_target_cu",
    "daily_used_cu",
    "daily_used_pct",
    "recommended_action",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum View {
    Full,
    Summary,
}

/// Parsed `/v1/live` query. `demo` is only accepted while demo data is being served.
#[derive(Debug, Clone, Copy)]
pub(super) struct LiveQuery {
    pub(super) refresh: bool,
    pub(super) view: View,
}

impl LiveQuery {
    pub(super) fn parse(query: Option<&str>) -> Result<Self, Response> {
        let mut parsed = Self {
            refresh: false,
            view: View::Full,
        };
        for pair in query.unwrap_or_default().split('&') {
            match pair.split_once('=') {
                Some(("view", "full")) => parsed.view = View::Full,
                Some(("view", "summary")) => parsed.view = View::Summary,
                Some(("view", _)) => return Err(error(400, "invalid_view")),
                Some(("refresh", _)) => {
                    parsed.refresh = super::live_handler::parse_refresh_query(Some(pair))?;
                }
                _ => {
                    super::live_handler::parse_refresh_query(Some(pair))?;
                }
            }
        }
        Ok(parsed)
    }
}

/// View, TLS key-exchange group (full view only) and content coding.
type Key = (View, &'static str, Option<Coding>);

#[derive(Debug)]
struct Variant {
    bytes: Arc<[u8]>,
    /// The coding actually applied: none when the encoder failed.
    coding: Option<Coding>,
    tag: String,
}

/// One published snapshot. The full body is a JSON object without `tls_group`,
/// which belongs to the connection rather than to the snapshot.
#[derive(Debug)]
pub(super) struct LiveBody {
    pub(super) full: Vec<u8>,
    /// Names the full view's content. Clients combine it with their `tls_group`.
    content_tag: String,
    /// Shared with the uncompressed summary variant.
    summary: Arc<[u8]>,
    summary_tag: String,
    shedding: Arc<AtomicBool>,
    variants: Mutex<Vec<(Key, Arc<Variant>)>>,
}

impl LiveBody {
    pub(super) fn new(payload: Map<String, Value>, shedding: Arc<AtomicBool>) -> Self {
        let full = serde_json::to_vec(&payload).expect("serializable JSON response");
        // A 304 says the retained summary is still current, so the build time is not part of it:
        // the tag is taken first and `generated_at` is then appended to the same bytes.
        let mut summary =
            serde_json::to_vec(&summarize(&payload)).expect("serializable JSON response");
        let summary_tag = format!("W/{}", etag(&summary));
        let end = summary.pop();
        debug_assert_eq!(end, Some(b'}'));
        summary.extend_from_slice(br#","generated_at":"#);
        serde_json::to_writer(&mut summary, payload.get("generated_at").unwrap_or(&Value::Null))
            .expect("serializable JSON response");
        summary.push(b'}');
        // Consumes the payload, so this comes last.
        let content_tag =
            etag_json(&stable_content(payload)).expect("serializable JSON response");
        Self {
            content_tag,
            full,
            summary: summary.into(),
            summary_tag,
            shedding,
            variants: Mutex::default(),
        }
    }

    /// Replace the parts that depend only on the daemon status.
    pub(super) fn with_status(&self, status: &Value, pre_reset_burn: Value) -> Option<Self> {
        let mut payload: Map<String, Value> = serde_json::from_slice(&self.full).ok()?;
        payload.insert("status".into(), crate::http::sanitize(status));
        payload.insert("pre_reset_burn".into(), pre_reset_burn);
        Some(Self::new(payload, self.shedding.clone()))
    }

    pub(super) fn trim_if_held(&self) {
        if let Ok(mut variants) = self.variants.try_lock()
            && self.shedding.load(Ordering::Acquire)
        {
            let removed = std::mem::take(&mut *variants);
            drop(variants);
            drop(removed);
        }
    }

    /// Encode what clients of the previous snapshot asked for, before anyone waits for it.
    pub(super) fn prepare_like(&self, previous: &Self) {
        if self.shedding.load(Ordering::Acquire) {
            return;
        }
        let keys: Vec<Key> = lock(&previous.variants).iter().map(|(key, _)| *key).collect();
        for key in keys {
            if self.shedding.load(Ordering::Acquire) {
                break;
            }
            self.variant(key);
        }
    }

    fn variant(&self, key: Key) -> Arc<Variant> {
        // Held while encoding, so that concurrent polls share one compression.
        let mut variants = lock(&self.variants);
        if let Some((_, found)) = variants.iter().find(|(k, _)| *k == key) {
            return Arc::clone(found);
        }
        let (view, group, coding) = key;
        let identity: Arc<[u8]> = match view {
            View::Summary => Arc::clone(&self.summary),
            // The stored object with its closing brace replaced, in one allocation.
            View::Full => {
                let (end, open) = self.full.split_last().expect("a JSON object");
                debug_assert_eq!(*end, b'}');
                let group = format!(r#","tls_group":"{group}"}}"#);
                open.iter().chain(group.as_bytes()).copied().collect()
            }
        };
        let encoded = coding.and_then(|c| Some((c.compress(&identity).ok()?, c)));
        let (bytes, coding) = match encoded {
            Some((bytes, coding)) => (Arc::from(bytes), Some(coding)),
            None => (identity, None),
        };
        let tag = match view {
            View::Summary => self.summary_tag.clone(),
            View::Full => self.full_tag(group),
        };
        let variant = Arc::new(Variant { bytes, coding, tag });
        if variants.len() < MAX_VARIANTS && !self.shedding.load(Ordering::Acquire) {
            variants.push((key, Arc::clone(&variant)));
        }
        variant
    }

    /// Weak, because snapshots that differ only in volatile readings share it.
    fn full_tag(&self, group: &str) -> String {
        format!(
            "W/{}",
            etag(format!("{}{group}", self.content_tag).as_bytes())
        )
    }

    pub(super) fn respond(&self, head: &Head<'_>, view: View) -> WireResponse {
        let (len, group) = match view {
            View::Full => (self.full.len(), head.tls_group),
            View::Summary => (self.summary.len(), ""),
        };
        let coding = (head.method != "HEAD")
            .then(|| negotiate(head.accept_encoding.as_deref(), len))
            .flatten();
        // Weak tags cover every coding. Skip the encoder for unchanged content.
        if let Some(known) = head.if_none_match {
            let tag = match view {
                View::Full => self.full_tag(group),
                View::Summary => self.summary_tag.clone(),
            };
            if none_match(known, &tag) {
                return tagged_headers(head, 0, None, &tag, "no-store").into();
            }
        }
        let variant = self.variant((view, group, coding));
        let coding = variant.coding.map(Coding::name);
        tagged_shared(head, &variant.bytes, coding, &variant.tag, "no-store")
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The full payload without what changes on every build of an unchanged fleet.
fn stable_content(mut content: Map<String, Value>) -> Value {
    content.remove("generated_at");
    content.remove("refresh");
    if let Some(hardware) = content.get_mut("hardware") {
        for name in ["used_gb", "avail_gb", "commit_used_gb"] {
            if let Some(ram) = hardware.get_mut("ram").and_then(Value::as_object_mut) {
                ram.remove(name);
            }
        }
        for gauge in [
            "/cpu_pct",
            "/cpu/used_pct",
            "/ram/used_pct",
            "/ram/commit_pct",
        ] {
            if let Some(value) = hardware.pointer_mut(gauge) {
                coarsen_load(value);
            }
        }
    }
    if let Some(sensors) = content
        .get_mut("sensor_envelopes")
        .and_then(Value::as_object_mut)
    {
        for key in ["cpu", "ram", "disk", "gpu"] {
            if let Some(env) = sensors.get_mut(key).and_then(Value::as_object_mut) {
                env.remove("observed_at_ms");
                env.remove("age_ms");
                if let Some(val) = env.get_mut("value") {
                    coarsen_load(val);
                }
            }
        }
    }
    let mut content = Value::Object(content);
    for pacing in ["/colab", "/providers/colab"] {
        if let Some(pacing) = content.pointer_mut(pacing).and_then(Value::as_object_mut)
            && pacing.get("days_remaining").is_some_and(Value::is_number)
        {
            pacing.retain(|name, _| !COLAB_CLOCK_READINGS.contains(&name.as_str()));
        }
    }
    drop_volatile(&mut content);
    content
}

fn drop_volatile(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.retain(|name, _| !VOLATILE_READINGS.contains(&name.as_str()));
            for (name, value) in map {
                if DURATION_READINGS.contains(&name.as_str()) {
                    coarsen(value, DURATION_STEP_SECS);
                } else {
                    drop_volatile(value);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(drop_volatile),
        _ => {}
    }
}

/// Unknown stays unknown.
fn coarsen(value: &mut Value, step: f64) {
    if let Some(reading) = value.as_f64() {
        *value = json!((reading / step).floor());
    }
}

/// The coarse step and alert band of a load gauge, read to one decimal as the dashboard does.
fn coarsen_load(value: &mut Value) {
    if let Some(reading) = value.as_f64() {
        let reading = (reading * 10.0).round() / 10.0;
        let band = LOAD_ALERT_PCT.iter().filter(|edge| reading >= **edge).count();
        *value = json!([(reading / LOAD_STEP_PCT).floor(), band]);
    }
}

/// What a phone needs to draw its overview. Lists become counts, and values that differ on every
/// probe (latency, CPU, RAM) are left out so that an idle fleet keeps the same tag.
/// Whole sections are borrowed from the payload. Field order is the wire order.
#[derive(Serialize)]
struct Summary<'a> {
    schema_version: &'a Value,
    view: &'static str,
    mode: &'a Value,
    status: &'a Value,
    active_prompts: &'a Value,
    pre_reset_burn: &'a Value,
    services: Map<String, Value>,
    gate_queue: Value,
    team_gate: &'a Value,
    fleet: Value,
    rag: Value,
    fw_schedules: Value,
    open_prs: Value,
    merged_prs: Value,
}

fn section<'a>(payload: &'a Map<String, Value>, key: &str) -> &'a Value {
    payload.get(key).unwrap_or(&Value::Null)
}

fn summarize(payload: &Map<String, Value>) -> Summary<'_> {
    let get = |key: &str| section(payload, key);
    let pick = |key: &str, fields: &[&str]| match get(key) {
        Value::Object(all) => fields
            .iter()
            .map(|field| ((*field).to_owned(), all.get(*field).cloned().unwrap_or(Value::Null)))
            .collect::<Map<_, _>>()
            .into(),
        // Unknown stays unknown.
        _ => Value::Null,
    };
    let services: Map<String, Value> = section(payload, "services")
        .as_object()
        .into_iter()
        .flatten()
        .map(|(name, service)| (name.clone(), json!({"up": service["up"]})))
        .collect();
    Summary {
        schema_version: section(payload, "schema_version"),
        view: "summary",
        mode: section(payload, "mode"),
        status: section(payload, "status"),
        active_prompts: section(payload, "active_prompts"),
        pre_reset_burn: section(payload, "pre_reset_burn"),
        services,
        gate_queue: pick("gate_queue", &["available", "counts"]),
        team_gate: section(payload, "team_gate"),
        fleet: json!({
            "ok": get("fleet")["ok"],
            "nodes": get("fleet")["nodes"].as_array().map(Vec::len),
        }),
        rag: pick("rag", &["healthy", "files_indexed", "chunks", "updated_at"]),
        fw_schedules: pick("fw_schedules", &["available", "executes", "counts"]),
        open_prs: pick("open_prs", &["ok", "count"]),
        merged_prs: pick("merged_prs", &["count"]),
    }
}

/// Pins the exact bytes and tags that clients already hold.
#[test]
fn a_snapshot_keeps_its_exact_bytes_and_tags() {
    let payload = serde_json::from_str::<Map<String, Value>>(
        r#"{"schema_version":1,"generated_at":"2027-01-02T03:04:05Z","mode":"local","refresh":true,
        "status":{"pct":41.5,"age_s":125,"latency_ms":7},"active_prompts":[{"id":"a"}],
        "hardware":{"cpu_pct":12.25,"ram":{"used_gb":9.5,"used_pct":81.0}},
        "services":{"rag":{"up":true,"latency_ms":3}},"gate_queue":{"available":true,"rows":[1]},
        "fleet":{"ok":true,"nodes":[{},{}]},"merged_prs":{"count":2,"items":[]}}"#,
    )
    .unwrap();
    let full = serde_json::to_vec(&payload).unwrap();
    let body = LiveBody::new(payload, Arc::default());
    assert_eq!(body.full, full);

    let stable = concat!(
        r#"{"schema_version":1,"view":"summary","mode":"local","status":{"pct":41.5,"age_s":125,"#,
        r#""latency_ms":7},"active_prompts":[{"id":"a"}],"pre_reset_burn":null,"#,
        r#""services":{"rag":{"up":true}},"gate_queue":{"available":true,"counts":null},"team_gate":null,"#,
        r#""fleet":{"ok":true,"nodes":2},"rag":null,"fw_schedules":null,"open_prs":null,"#,
        r#""merged_prs":{"count":2}}"#,
    );
    let summary = format!(
        r#"{},"generated_at":"2027-01-02T03:04:05Z"}}"#,
        stable.strip_suffix('}').unwrap()
    );
    assert_eq!(std::str::from_utf8(&body.summary[..]).unwrap(), summary);
    assert_eq!(body.summary_tag, format!("W/{}", etag(stable.as_bytes())));

    // Removing a member moves the last one into its place, which is part of the hashed bytes.
    let content = concat!(
        r#"{"schema_version":1,"merged_prs":{"count":2,"items":[]},"mode":"local","fleet":{"ok":true,"#,
        r#""nodes":[{},{}]},"status":{"pct":41.5,"age_s":2.0},"active_prompts":[{"id":"a"}],"#,
        r#""hardware":{"cpu_pct":[1.0,0],"ram":{"used_pct":[8.0,2]}},"services":{"rag":{"up":true}},"#,
        r#""gate_queue":{"available":true,"rows":[1]}}"#,
    );
    assert_eq!(body.content_tag, etag(content.as_bytes()));

    let (gzip_key, plain_key) = ((View::Full, "x25519", Some(Coding::Gzip)), (View::Full, "x25519", None));
    let mut tagged = full[..full.len() - 1].to_vec();
    tagged.extend_from_slice(br#","tls_group":"x25519"}"#);
    assert_eq!(body.variant(plain_key).bytes[..], tagged[..]);
    assert_eq!(body.variant(gzip_key).bytes[..], Coding::Gzip.compress(&tagged).unwrap()[..]);
    let plain_summary = body.variant((View::Summary, "", None));
    assert!(Arc::ptr_eq(&plain_summary.bytes, &body.summary), "no copy of the stored summary");
}

#[cfg(test)]
mod pressure_tests {
    use super::*;
    use crate::live_routes::{
        LiveServices,
        services::{SnapshotRequest, build_live_snapshot_fingerprint},
    };
    use crate::resource_telemetry::ResourceTelemetry;

    fn setup() -> (LiveServices, ResourceTelemetry, Arc<LiveBody>) {
        let live = LiveServices::new();
        let telemetry = ResourceTelemetry::with_host_sample_for_test(85., 100.);
        telemetry.pressure.bind_live(live.live_trim());
        let payload = Map::from_iter([("status".into(), json!("x".repeat(2048)))]);
        let body = Arc::new(LiveBody::new(payload, live.shedding.clone()));
        let fp =
            build_live_snapshot_fingerprint(None, None, None, None, None, None, None, None, None);
        let mut guard = live.cache();
        let SnapshotRequest::Produce(build) = guard.build(&fp, &Value::Null, &Value::Null) else {
            unreachable!()
        };
        guard.publish(build, &body);
        drop(guard);
        (live, telemetry, body)
    }

    const KEY: Key = (View::Full, "test", Some(Coding::Gzip));

    #[test]
    fn w24_live_trim_strict_ram_only_retains_inflight_bytes_and_tags() {
        let (live, t, body) = setup();
        let reader = body.variant(KEY);
        let summary = body.variant((View::Summary, "", None));
        assert_eq!(lock(&body.variants).len(), 2);
        t.set_host_sample_for_test(85.01, 1.);
        assert!(lock(&body.variants).is_empty());
        assert!(Arc::ptr_eq(
            &body,
            &live.cache().entry.as_ref().unwrap().body
        ));
        assert_eq!(Arc::strong_count(&reader), 1);
        assert_eq!(reader.bytes, body.variant(KEY).bytes);
        assert_eq!(reader.tag, body.variant(KEY).tag);
        assert_eq!(summary.bytes.as_ref(), &body.summary[..]);
        assert!(lock(&body.variants).is_empty());
    }

    #[test]
    fn w24_live_trim_busy_cache_and_variant_retry_without_requests() {
        let (live, t, body) = setup();
        body.variant(KEY);
        let cache = live.cache();
        t.set_host_sample_for_test(90., 10.);
        drop(cache);
        let variants = lock(&body.variants);
        t.set_host_sample_for_test(90., 10.);
        assert_eq!(variants.len(), 1);
        drop(variants);
        t.set_host_sample_for_test(90., 10.);
        assert!(lock(&body.variants).is_empty());
        let weak = Arc::downgrade(&live.snapshot_cache);
        drop(live);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn w24_live_trim_skip_prepare_and_refill_only_on_demand() {
        let (live, t, body) = setup();
        let previous = LiveBody::new(
            Map::from_iter([("mode".into(), json!("test"))]),
            Arc::default(),
        );
        previous.variant(KEY);
        t.set_host_sample_for_test(90., 10.);
        body.prepare_like(&previous);
        assert!(lock(&body.variants).is_empty());
        let at = std::time::Instant::now();
        for _ in 0..2 {
            t.sample_at_for_test(Some(82.), None, at);
        }
        t.set_host_sample_for_test(82.1, None);
        t.set_host_sample_for_test(82., 100.);
        body.variant(KEY);
        assert!(lock(&body.variants).is_empty());
        t.set_host_sample_for_test(82., 100.);
        assert!(!live.shedding.load(Ordering::Acquire));
        assert!(lock(&body.variants).is_empty());
        body.variant(KEY);
        assert_eq!(lock(&body.variants).len(), 1);
    }

    #[test]
    fn w24_live_trim_conditional_response_never_needs_variant_lock() {
        let (_live, t, body) = setup();
        t.set_host_sample_for_test(86., 10.);
        let headers = format!("If-None-Match: {}\r\n", body.summary_tag);
        let req = crate::live_routes::tests::http_get("/v1/live", &headers);
        let head = fw_http_proto::parse_head(&req).unwrap();
        let _busy = lock(&body.variants);
        assert_eq!(body.respond(&head, View::Summary).into_owned().status, 304);
    }
}

#[test]
fn retained_variants_share_the_same_allocation_across_hot_reads() {
    let mut payload = Map::new();
    payload.insert("status".into(), json!({"messages": "warm ".repeat(2048)}));
    let body = LiveBody::new(payload, Arc::default());
    for view in [View::Full, View::Summary] {
        for coding in ["identity", "gzip", "zstd"] {
            let raw = format!("GET /v1/live HTTP/1.1\r\nHost: localhost\r\nAccept-Encoding: {coding}\r\n\r\n");
            let mut head = fw_http_proto::parse_head(raw.as_bytes()).unwrap();
            let WireResponse::Shared { headers, body: first } = body.respond(&head, view) else {
                panic!("expected cached bytes");
            };
            assert_eq!(headers.header("Content-Encoding"), (coding != "identity").then_some(coding));
            let second = body.respond(&head, view);
            assert_eq!(first.as_ptr(), second.body().as_ptr());
            // The uncompressed summary is also the stored one, so it has one more holder.
            let holders = 3 + usize::from(coding == "identity" && first.as_ptr() == body.summary.as_ptr());
            assert_eq!(Arc::strong_count(&first), holders);
            head.if_none_match = headers.header("ETag");
            assert!(body.respond(&head, view).body().is_empty());
            head.if_none_match = None;
            head.method = "HEAD";
            assert!(body.respond(&head, view).body().is_empty());
            assert_eq!(Arc::strong_count(&first), holders);
        }
    }
    assert_eq!(lock(&body.variants).len(), 6);
}
