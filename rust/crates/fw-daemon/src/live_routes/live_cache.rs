//! Wire representations of one `/v1/live` snapshot. Each is hashed and compressed at most once.
use crate::http::{Head, Response, error, etag, none_match, tagged_bytes};
use crate::web_host_routes::{Coding, negotiate};
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex, PoisonError};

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
    bytes: Vec<u8>,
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
    summary: Vec<u8>,
    summary_tag: String,
    variants: Mutex<Vec<(Key, Arc<Variant>)>>,
}

impl LiveBody {
    pub(super) fn new(payload: Map<String, Value>) -> Self {
        let mut summary = summarize(&payload);
        // A 304 says the retained summary is still current, so the build time is not part of it.
        let content = serde_json::to_vec(&summary).expect("serializable JSON response");
        summary["generated_at"] = payload.get("generated_at").cloned().unwrap_or(Value::Null);
        let stable =
            serde_json::to_vec(&stable_content(&payload)).expect("serializable JSON response");
        Self {
            content_tag: etag(&stable),
            full: serde_json::to_vec(&Value::Object(payload)).expect("serializable JSON response"),
            summary: serde_json::to_vec(&summary).expect("serializable JSON response"),
            summary_tag: format!("W/{}", etag(&content)),
            variants: Mutex::default(),
        }
    }

    /// Replace the parts that depend only on the daemon status.
    pub(super) fn with_status(&self, status: &Value, pre_reset_burn: Value) -> Option<Self> {
        let mut payload: Map<String, Value> = serde_json::from_slice(&self.full).ok()?;
        payload.insert("status".into(), crate::http::sanitize(status));
        payload.insert("pre_reset_burn".into(), pre_reset_burn);
        Some(Self::new(payload))
    }

    /// Encode what clients of the previous snapshot asked for, before anyone waits for it.
    pub(super) fn prepare_like(&self, previous: &Self) {
        let keys: Vec<Key> = lock(&previous.variants).iter().map(|(key, _)| *key).collect();
        for key in keys {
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
        let identity = match view {
            View::Summary => self.summary.clone(),
            View::Full => {
                let mut body = self.full.clone();
                let end = body.pop();
                debug_assert_eq!(end, Some(b'}'));
                body.extend_from_slice(format!(r#","tls_group":"{group}"}}"#).as_bytes());
                body
            }
        };
        let encoded = coding.and_then(|c| Some((c.compress(&identity).ok()?, c)));
        let (bytes, coding) = match encoded {
            Some((bytes, coding)) => (bytes, Some(coding)),
            None => (identity, None),
        };
        let tag = match view {
            View::Summary => self.summary_tag.clone(),
            View::Full => self.full_tag(group),
        };
        let variant = Arc::new(Variant { bytes, coding, tag });
        if variants.len() < MAX_VARIANTS {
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

    pub(super) fn respond(&self, head: &Head<'_>, view: View) -> Response {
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
                return tagged_bytes(head, &[], None, &tag, "no-store");
            }
        }
        let variant = self.variant((view, group, coding));
        let coding = variant.coding.map(Coding::name);
        tagged_bytes(head, &variant.bytes, coding, &variant.tag, "no-store")
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The full payload without what changes on every build of an unchanged fleet.
fn stable_content(payload: &Map<String, Value>) -> Value {
    let mut content = payload.clone();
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
fn summarize(payload: &Map<String, Value>) -> Value {
    let get = |key: &str| payload.get(key).unwrap_or(&Value::Null);
    let pick = |key: &str, fields: &[&str]| match get(key) {
        Value::Object(all) => fields
            .iter()
            .map(|field| ((*field).to_owned(), all.get(*field).cloned().unwrap_or(Value::Null)))
            .collect::<Map<_, _>>()
            .into(),
        // Unknown stays unknown.
        _ => Value::Null,
    };
    let services: Map<String, Value> = get("services")
        .as_object()
        .into_iter()
        .flatten()
        .map(|(name, service)| (name.clone(), json!({"up": service["up"]})))
        .collect();
    json!({
        "schema_version": get("schema_version"),
        "view": "summary",
        "mode": get("mode"),
        "status": get("status"),
        "active_prompts": get("active_prompts"),
        "pre_reset_burn": get("pre_reset_burn"),
        "services": services,
        "gate_queue": pick("gate_queue", &["available", "counts"]),
        "team_gate": get("team_gate"),
        "fleet": {
            "ok": get("fleet")["ok"],
            "nodes": get("fleet")["nodes"].as_array().map(Vec::len),
        },
        "rag": pick("rag", &["healthy", "files_indexed", "chunks", "updated_at"]),
        "fw_schedules": pick("fw_schedules", &["available", "executes", "counts"]),
        "open_prs": pick("open_prs", &["ok", "count"]),
        "merged_prs": pick("merged_prs", &["count"]),
    })
}
