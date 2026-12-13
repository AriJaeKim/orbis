use super::ANCHOR_HEX;
use crate::collab::py_strip;
use crate::sources::resolve_skill_root;
use crate::tools::team_gate;
use serde_json::{Map, Value, json};
use std::path::Path;

const HEADERS_KEY: &str = "headers";
pub(super) const HEADERS_SWITCH: &str = "enabled";
pub(super) const FETCH_SWITCH: &str = "fetch_enabled";
const HEADERS_OFF: &str = "headers_off";
const FETCH_OFF: &str = "fetch_off";
const INVALID_CONFIG: &str = "invalid_config";
const CONFIG_UNREADABLE: &str = "config_unreadable";
const OFF_REASON: &str = "collab_off";
const STORE_OFF_MODE: &str = "off";
const STORE_MODES: [&str; 3] = ["off", "markdown", "indexed"];
const STORE_KEYS: [&str; 3] = ["mode", "rotation", "index_dir"];

/// collab_store.HEADER_LIMITS, in its order, with each default, floor and optional ceiling.
const LIMITS: [(&str, i64, i64, Option<i64>); 9] = [
    ("page_size", 50, 1, None),
    ("page_size_max", 500, 1, None),
    ("preview_chars", 80, 0, None),
    ("preview_max", 500, 1, None),
    ("anchor_chars", 12, 1, Some(ANCHOR_HEX as i64)),
    ("field_chars", 200, 1, None),
    ("query_chars", 200, 1, None),
    ("fetch_max", 20, 1, None),
    ("fetch_chars", 100_000, 1, None),
];

// ── settings ─────────────────────────────────────────────────────────────────

/// collab_store.HeaderSettings: the two switches and the limits.
#[derive(Debug, Clone)]
pub struct HeaderSettings {
    pub enabled: bool,
    pub fetch_enabled: bool,
    limits: [i64; 9],
    source: &'static str,
    error: Option<&'static str>,
    problems: Vec<String>,
}

impl Default for HeaderSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            fetch_enabled: true,
            limits: LIMITS.map(|(_, default, _, _)| default),
            source: "default",
            error: None,
            problems: Vec::new(),
        }
    }
}

impl HeaderSettings {
    fn off(error: &'static str, problems: Vec<String>) -> Self {
        Self {
            enabled: false,
            fetch_enabled: false,
            source: "config",
            error: Some(error),
            problems,
            ..Self::default()
        }
    }

    pub fn limit(&self, key: &str) -> i64 {
        LIMITS
            .iter()
            .position(|(k, ..)| *k == key)
            .map(|i| self.limits[i])
            .expect("known header limit")
    }

    pub(super) fn usize_limit(&self, key: &str) -> usize {
        usize::try_from(self.limit(key)).unwrap_or(usize::MAX)
    }

    pub(super) fn on(&self, switch: &str) -> bool {
        if switch == HEADERS_SWITCH {
            self.enabled
        } else {
            self.fetch_enabled
        }
    }

    /// HeaderSettings.status(): switches, limits, source, error, problems.
    pub fn status(&self) -> Value {
        let mut doc = Map::new();
        doc.insert(HEADERS_SWITCH.into(), json!(self.enabled));
        doc.insert(FETCH_SWITCH.into(), json!(self.fetch_enabled));
        for (i, (key, ..)) in LIMITS.iter().enumerate() {
            doc.insert((*key).into(), json!(self.limits[i]));
        }
        doc.insert("source".into(), json!(self.source));
        doc.insert("error".into(), json!(self.error));
        doc.insert("problems".into(), json!(self.problems));
        Value::Object(doc)
    }

    /// The refusal for a switched-off feature (collab_store.HeadersOff).
    pub(super) fn off_doc(&self, switch: &str) -> Value {
        let reason = if switch == HEADERS_SWITCH {
            HEADERS_OFF
        } else {
            FETCH_OFF
        };
        let error = if self.problems.is_empty() {
            let verb = if switch == HEADERS_SWITCH {
                "headers"
            } else {
                "fetch"
            };
            format!(
                "collab.{HEADERS_KEY}.{switch} is false: `collab.py {verb} --set-enabled on` turns it on"
            )
        } else {
            format!(
                "collab.{HEADERS_KEY} is off until config.json is fixed: {}",
                self.problems.join("; ")
            )
        };
        json!({"ok": false, "reason": reason, "error": error, "headers": self.status()})
    }
}

fn header_keys() -> Vec<&'static str> {
    let mut keys = vec![HEADERS_SWITCH, FETCH_SWITCH];
    keys.extend(LIMITS.iter().map(|(k, ..)| *k));
    keys
}

/// A JSON whole number (not a bool, not a float) as i128.
pub(super) fn json_int(value: &Value) -> Option<i128> {
    let n = value.as_number()?;
    n.as_i64()
        .map(i128::from)
        .or_else(|| n.as_u64().map(i128::from))
}

/// collab_store.headers_problems.
fn headers_problems(col: &Map<String, Value>) -> Vec<String> {
    let Some(hd) = col.get(HEADERS_KEY).filter(|v| !v.is_null()) else {
        return Vec::new();
    };
    let keys = header_keys();
    let known = keys.join(", ");
    let Some(hd) = hd.as_object() else {
        return vec![format!(
            "collab.{HEADERS_KEY} must be an object (keys: {known})"
        )];
    };
    let mut unknown: Vec<&String> = hd.keys().filter(|k| !keys.contains(&k.as_str())).collect();
    unknown.sort();
    let mut out: Vec<String> = unknown
        .into_iter()
        .map(|k| format!("collab.{HEADERS_KEY}.{k} is not a known key (known: {known})"))
        .collect();
    for switch in [HEADERS_SWITCH, FETCH_SWITCH] {
        if hd.get(switch).is_some_and(|v| !v.is_boolean()) {
            out.push(format!(
                "collab.{HEADERS_KEY}.{switch} must be true or false"
            ));
        }
    }
    for (key, _, floor, ceiling) in LIMITS {
        let Some(v) = hd.get(key) else { continue };
        let ok = json_int(v)
            .is_some_and(|n| n >= i128::from(floor) && ceiling.is_none_or(|c| n <= i128::from(c)));
        if !ok {
            let top = ceiling.map(|c| format!(" to {c}")).unwrap_or_default();
            out.push(format!(
                "collab.{HEADERS_KEY}.{key} must be a whole number from {floor}{top}"
            ));
        }
    }
    if out.is_empty() {
        let lim = |key: &str| {
            hd.get(key).and_then(json_int).unwrap_or_else(|| {
                i128::from(LIMITS.iter().find(|(k, ..)| *k == key).map_or(0, |l| l.1))
            })
        };
        for (low, high) in [
            ("page_size", "page_size_max"),
            ("preview_chars", "preview_max"),
        ] {
            if lim(low) > lim(high) {
                out.push(format!("collab.{HEADERS_KEY}.{low} must not exceed {high}"));
            }
        }
    }
    out
}

fn settings_from_block(col: Option<&Map<String, Value>>) -> HeaderSettings {
    let Some(col) = col else {
        return HeaderSettings::default();
    };
    let Some(hd) = col.get(HEADERS_KEY).filter(|v| !v.is_null()) else {
        return HeaderSettings::default();
    };
    let problems = headers_problems(col);
    if !problems.is_empty() {
        return HeaderSettings::off(INVALID_CONFIG, problems);
    }
    let hd = hd.as_object().expect("checked by headers_problems");
    let mut hs = HeaderSettings {
        source: "config",
        ..HeaderSettings::default()
    };
    hs.enabled = hd
        .get(HEADERS_SWITCH)
        .and_then(Value::as_bool)
        .unwrap_or(true);
    hs.fetch_enabled = hd
        .get(FETCH_SWITCH)
        .and_then(Value::as_bool)
        .unwrap_or(true);
    for (i, (key, ..)) in LIMITS.iter().enumerate() {
        if let Some(n) = hd.get(*key).and_then(json_int) {
            hs.limits[i] = i64::try_from(n).unwrap_or(i64::MAX);
        }
    }
    hs
}

/// The collab.store setting, as far as this read-only server needs it: on, or off with its status.
#[derive(Debug, Clone)]
pub(super) enum StoreSetting {
    On,
    Off { index_dir: Value, rotation: Value },
}

fn store_problem(st: &Value) -> bool {
    match st {
        Value::String(s) => !STORE_MODES.contains(&s.as_str()),
        Value::Object(m) => {
            m.keys().any(|k| !STORE_KEYS.contains(&k.as_str()))
                || m.get("mode")
                    .is_some_and(|v| !v.as_str().is_some_and(|s| STORE_MODES.contains(&s)))
                || m.get("rotation")
                    .is_some_and(|v| !v.is_null() && !v.is_boolean())
                || m.get("index_dir").is_some_and(|v| match v {
                    Value::Null => false,
                    Value::String(s) => {
                        let s = py_strip(s);
                        s.is_empty() || !Path::new(s).is_absolute()
                    }
                    _ => true,
                })
        }
        _ => true,
    }
}

fn store_from_block(col: Option<&Map<String, Value>>) -> StoreSetting {
    let Some(st) = col.and_then(|c| c.get("store")).filter(|v| !v.is_null()) else {
        return StoreSetting::On;
    };
    if store_problem(st) {
        return StoreSetting::On; // an invalid setting falls back to plain Markdown: on
    }
    match st {
        Value::String(s) if s == STORE_OFF_MODE => StoreSetting::Off {
            index_dir: Value::Null,
            rotation: Value::Null,
        },
        Value::Object(m) if m.get("mode").and_then(Value::as_str) == Some(STORE_OFF_MODE) => {
            StoreSetting::Off {
                index_dir: m
                    .get("index_dir")
                    .and_then(Value::as_str)
                    .map_or(Value::Null, |s| json!(py_strip(s))),
                rotation: m.get("rotation").cloned().unwrap_or(Value::Null),
            }
        }
        _ => StoreSetting::On,
    }
}

/// Both settings from `<skill_dir>/config.json` (read on every call).
pub(super) fn load_settings(skill_dir: &Path) -> (HeaderSettings, StoreSetting) {
    let (cfg, errors) = team_gate::load_config(skill_dir);
    let missing_dir = resolve_skill_root(skill_dir).is_none() && !skill_dir.exists();
    if !errors.is_empty() && !missing_dir {
        let problems = vec![format!("config.json can not be read ({CONFIG_UNREADABLE})")];
        return (
            HeaderSettings::off(CONFIG_UNREADABLE, problems),
            StoreSetting::On,
        );
    }
    let col = cfg.get("collab").and_then(Value::as_object);
    (settings_from_block(col), store_from_block(col))
}

pub(super) fn posix(path: &Path) -> String {
    let shown = path.display().to_string();
    if cfg!(windows) {
        shown.replace('\\', "/")
    } else {
        shown
    }
}

pub(super) fn store_off_doc(
    tool: &str,
    channel: &Path,
    index_dir: &Value,
    rotation: &Value,
) -> Value {
    json!({
        "ok": false,
        "reason": OFF_REASON,
        "error": format!(
            "collab store is off for {} (config.json collab.store); {tool} skipped, nothing read or written",
            posix(channel)
        ),
        "store": {
            "mode": STORE_OFF_MODE, "configured": true, "setting": STORE_OFF_MODE, "source": "config",
            "backend": null, "state": STORE_OFF_MODE, "reason": OFF_REASON, "index": null,
            "index_dir": index_dir, "rotation": rotation
        }
    })
}
