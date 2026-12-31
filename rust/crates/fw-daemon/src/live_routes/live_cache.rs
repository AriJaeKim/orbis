//! Wire representations of one `/v1/live` snapshot. Each is hashed and compressed at most once.
use crate::http::{Head, Response, error, etag, none_match, tagged_bytes};
use crate::web_host_routes::{Coding, negotiate};
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex, PoisonError};

/// Two views, three codings and a few TLS groups. More than this is not worth keeping.
const MAX_VARIANTS: usize = 8;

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
        Self {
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
            View::Full => etag(&bytes),
        };
        let variant = Arc::new(Variant { bytes, coding, tag });
        if variants.len() < MAX_VARIANTS {
            variants.push((key, Arc::clone(&variant)));
        }
        variant
    }

    pub(super) fn respond(&self, head: &Head<'_>, view: View) -> Response {
        let (len, group) = match view {
            View::Full => (self.full.len(), head.tls_group),
            View::Summary => (self.summary.len(), ""),
        };
        let coding = (head.method != "HEAD")
            .then(|| negotiate(head.accept_encoding.as_deref(), len))
            .flatten();
        // Weak tags cover every coding. Skip the encoder for an unchanged summary.
        if view == View::Summary
            && head.if_none_match.is_some_and(|h| none_match(h, &self.summary_tag))
        {
            return tagged_bytes(head, &[], None, &self.summary_tag, "no-store");
        }
        let variant = self.variant((view, group, coding));
        let coding = variant.coding.map(Coding::name);
        tagged_bytes(head, &variant.bytes, coding, &variant.tag, "no-store")
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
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
