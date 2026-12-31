//! Typed-slot schedule templates: built-ins, the custom store and rendering.
//!
//! Substitution is a single pass over the template: substituted text is never
//! scanned again, so a slot value cannot expand another slot.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::{CreateScheduleBody, CreateScheduleRequest};

const BUILTIN: &str = include_str!("builtin.json");
const FILE_NAME: &str = "schedule-blueprints.json";
const FILE_VERSION: u32 = 1;
const MAX_FILE_BYTES: usize = 1024 * 1024;
const MAX_CUSTOM: usize = 64;
const MAX_FIELDS: usize = 12;
const MAX_TEXT_CHARS: usize = 500;
const WEEKDAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FieldType {
    Text,
    Enum,
    Weekdays,
    Time,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Field {
    pub name: String,
    pub label: String,
    #[serde(rename = "type")]
    pub kind: FieldType,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Blueprint {
    pub key: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub fields: Vec<Field>,
    /// A `POST /v1/schedules` body with `{{name}}` slots in its strings.
    pub schedule: Map<String, Value>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum BlueprintError {
    Invalid,
    NotFound,
    Builtin,
    Exists,
    Full,
    /// `(field, reason)` pairs for `422 blueprint_fields`.
    Fields(Vec<(String, &'static str)>),
    Unavailable,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    version: u32,
    items: Vec<Blueprint>,
}

pub(crate) fn builtins() -> Vec<Blueprint> {
    serde_json::from_str(BUILTIN).expect("built-in blueprints parse")
}

pub(crate) struct Custom {
    path: PathBuf,
}

impl Custom {
    pub(crate) fn new(state_dir: &Path) -> Self {
        Self { path: state_dir.join(FILE_NAME) }
    }

    pub(crate) fn list(&self) -> Result<Vec<Blueprint>, BlueprintError> {
        let io = |_| BlueprintError::Unavailable;
        if !crate::storage::regular_exists_no_follow(&self.path).map_err(io)? {
            return Ok(Vec::new());
        }
        let bytes = crate::storage::read(&self.path, MAX_FILE_BYTES).map_err(io)?;
        let stored: Stored =
            serde_json::from_slice(&bytes).map_err(|_| BlueprintError::Unavailable)?;
        if stored.version != FILE_VERSION || stored.items.len() > MAX_CUSTOM {
            return Err(BlueprintError::Unavailable);
        }
        Ok(stored.items)
    }

    fn update<T>(
        &self,
        change: impl FnOnce(&mut Vec<Blueprint>) -> Result<T, BlueprintError>,
    ) -> Result<T, BlueprintError> {
        let dir = self.path.parent().ok_or(BlueprintError::Unavailable)?;
        crate::storage::ensure_dir_no_reparse(dir).map_err(|_| BlueprintError::Unavailable)?;
        let _lock = fw_core::storage::lock_sidecar(
            &dir.join("schedule-blueprints.lock"),
            fw_core::storage::LOCK_WAIT,
            crate::execution_journal::POLL,
        )
        .map_err(|_| BlueprintError::Unavailable)?;
        let mut items = self.list()?;
        let result = change(&mut items)?;
        let bytes = serde_json::to_vec_pretty(&Stored { version: FILE_VERSION, items })
            .map_err(|_| BlueprintError::Unavailable)?;
        if bytes.len() > MAX_FILE_BYTES {
            return Err(BlueprintError::Full);
        }
        crate::storage::atomic(&self.path, &bytes, None)
            .map_err(|_| BlueprintError::Unavailable)?;
        Ok(result)
    }

    pub(crate) fn create(&self, blueprint: Blueprint) -> Result<Blueprint, BlueprintError> {
        validate(&blueprint)?;
        if is_builtin(&blueprint.key) {
            return Err(BlueprintError::Builtin);
        }
        self.update(|items| {
            if items.iter().any(|item| item.key == blueprint.key) {
                return Err(BlueprintError::Exists);
            }
            if items.len() >= MAX_CUSTOM {
                return Err(BlueprintError::Full);
            }
            items.push(blueprint.clone());
            Ok(blueprint)
        })
    }

    pub(crate) fn replace(
        &self,
        key: &str,
        blueprint: Blueprint,
    ) -> Result<Blueprint, BlueprintError> {
        if is_builtin(key) {
            return Err(BlueprintError::Builtin);
        }
        validate(&blueprint)?;
        if blueprint.key != key {
            return Err(BlueprintError::Invalid);
        }
        self.update(|items| {
            let slot = items
                .iter_mut()
                .find(|item| item.key == key)
                .ok_or(BlueprintError::NotFound)?;
            *slot = blueprint.clone();
            Ok(blueprint)
        })
    }

    pub(crate) fn delete(&self, key: &str) -> Result<(), BlueprintError> {
        if is_builtin(key) {
            return Err(BlueprintError::Builtin);
        }
        self.update(|items| {
            let before = items.len();
            items.retain(|item| item.key != key);
            (items.len() < before).then_some(()).ok_or(BlueprintError::NotFound)
        })
    }

    pub(crate) fn find(&self, key: &str) -> Result<Blueprint, BlueprintError> {
        if let Some(found) = builtins().into_iter().find(|item| item.key == key) {
            return Ok(found);
        }
        self.list()?
            .into_iter()
            .find(|item| item.key == key)
            .ok_or(BlueprintError::NotFound)
    }
}

pub(crate) fn is_builtin(key: &str) -> bool {
    builtins().iter().any(|item| item.key == key)
}

fn slot_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Every `{{name}}` in `template`, in order. `{{` without a slot name is literal.
fn placeholders(template: &str) -> Vec<&str> {
    let mut found = Vec::new();
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        let after = &rest[start + 2..];
        match after.find("}}").filter(|end| slot_name(&after[..*end])) {
            Some(end) => {
                found.push(&after[..end]);
                rest = &after[end + 2..];
            }
            // As in `substitute`, so `{{{name}}` still finds the inner slot.
            None => rest = &rest[start + 1..],
        }
    }
    found
}

fn substitute(template: &str, values: &BTreeMap<&str, &str>) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        let after = &rest[start + 2..];
        let slot = after.find("}}").and_then(|end| {
            values.get(&after[..end]).map(|value| (*value, &after[end + 2..]))
        });
        out.push_str(&rest[..start]);
        match slot {
            Some((value, tail)) => {
                out.push_str(value);
                rest = tail;
            }
            None => {
                // Advance one byte so `{{{name}}` still finds the inner slot.
                out.push('{');
                rest = &rest[start + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn strings<'a>(value: &'a Value, out: &mut Vec<&'a str>) {
    match value {
        Value::String(text) => out.push(text),
        Value::Array(items) => items.iter().for_each(|item| strings(item, out)),
        Value::Object(fields) => fields.values().for_each(|item| strings(item, out)),
        _ => {}
    }
}

pub(crate) fn validate(blueprint: &Blueprint) -> Result<(), BlueprintError> {
    let invalid = Err(BlueprintError::Invalid);
    let key_ok = blueprint.key.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && blueprint.key.len() <= 64
        && blueprint
            .key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
    if !key_ok
        || blueprint.title.trim().is_empty()
        || blueprint.title.chars().count() > super::MAX_NAME_LEN
        || blueprint.description.chars().count() > MAX_TEXT_CHARS
        || blueprint.fields.len() > MAX_FIELDS
    {
        return invalid;
    }
    let mut names = std::collections::BTreeSet::new();
    for field in &blueprint.fields {
        let options_ok = if field.kind == FieldType::Enum {
            !field.options.is_empty()
                && field.options.len() <= 32
                && field.options.iter().all(|option| text_ok(option))
        } else {
            field.options.is_empty()
        };
        if !slot_name(&field.name)
            || !names.insert(field.name.as_str())
            || field.label.trim().is_empty()
            || field.label.chars().count() > super::MAX_NAME_LEN
            || !options_ok
            || field.default.as_ref().is_some_and(|value| parse(field, value).is_err())
        {
            return invalid;
        }
    }
    for required in ["name", "prompt", "cadence"] {
        if !blueprint.schedule.contains_key(required) {
            return invalid;
        }
    }
    let mut texts = Vec::new();
    blueprint.schedule.values().for_each(|value| strings(value, &mut texts));
    if texts.iter().any(|text| placeholders(text).iter().any(|name| !names.contains(name))) {
        return invalid;
    }
    Ok(())
}

fn text_ok(text: &str) -> bool {
    !text.trim().is_empty() && text.chars().count() <= MAX_TEXT_CHARS && !text.contains('\0')
}

/// A validated slot value: how it reads in prose and inside a cron expression.
struct Slot {
    text: String,
    cron: String,
}

fn parse(field: &Field, value: &Value) -> Result<Slot, &'static str> {
    let same = |text: &str| Slot { text: text.into(), cron: text.into() };
    match field.kind {
        FieldType::Text => {
            let text = value.as_str().ok_or("expected_text")?;
            text_ok(text).then(|| same(text)).ok_or("text_length")
        }
        FieldType::Enum => {
            let text = value.as_str().ok_or("expected_text")?;
            field.options.iter().any(|option| option == text).then(|| same(text)).ok_or("not_an_option")
        }
        FieldType::Time => {
            let text = value.as_str().ok_or("expected_time")?;
            let two = |part: &str, max: u8| {
                (part.len() == 2 && part.bytes().all(|b| b.is_ascii_digit()))
                    .then(|| part.parse::<u8>().ok())
                    .flatten()
                    .filter(|n| *n <= max)
            };
            let (hour, minute) = text
                .split_once(':')
                .and_then(|(h, m)| Some((two(h, 23)?, two(m, 59)?)))
                .ok_or("expected_time")?;
            Ok(Slot { text: text.into(), cron: format!("{minute} {hour}") })
        }
        FieldType::Weekdays => {
            let items = value.as_array().ok_or("expected_weekdays")?;
            let mut days = std::collections::BTreeSet::new();
            for item in items {
                let index = item
                    .as_str()
                    .and_then(|day| WEEKDAYS.iter().position(|known| *known == day))
                    .ok_or("expected_weekdays")?;
                if !days.insert(index) {
                    return Err("duplicate_weekday");
                }
            }
            if days.is_empty() {
                return Err("expected_weekdays");
            }
            let cron = days.iter().map(ToString::to_string).collect::<Vec<_>>().join(",");
            let text = days.iter().map(|day| WEEKDAYS[*day]).collect::<Vec<_>>().join(", ");
            Ok(Slot { text, cron })
        }
    }
}

/// Render a blueprint into the body of a normal schedule create. The status
/// defaults to `paused`.
pub(crate) fn render(
    blueprint: &Blueprint,
    values: &Map<String, Value>,
    client_request_id: Option<String>,
    status: Option<super::ScheduleStatus>,
) -> Result<CreateScheduleBody, BlueprintError> {
    let mut errors: Vec<(String, &'static str)> = values
        .keys()
        .filter(|name| !blueprint.fields.iter().any(|field| field.name == **name))
        .take(MAX_FIELDS)
        .map(|name| (name.chars().take(32).collect(), "unknown_field"))
        .collect();
    let mut slots = Vec::new();
    for field in &blueprint.fields {
        match values.get(&field.name).or(field.default.as_ref()) {
            None => errors.push((field.name.clone(), "required")),
            Some(value) => match parse(field, value) {
                Ok(slot) => slots.push((field.name.as_str(), slot)),
                Err(reason) => errors.push((field.name.clone(), reason)),
            },
        }
    }
    if !errors.is_empty() {
        return Err(BlueprintError::Fields(errors));
    }
    let text = slots.iter().map(|(name, slot)| (*name, slot.text.as_str())).collect();
    let cron = slots.iter().map(|(name, slot)| (*name, slot.cron.as_str())).collect();
    let mut schedule = Map::new();
    for (key, value) in &blueprint.schedule {
        let rendered = if key == "cadence" {
            render_cadence(value, &cron)?
        } else {
            match value {
                Value::String(template) => Value::String(substitute(template, &text)),
                other => other.clone(),
            }
        };
        schedule.insert(key.clone(), rendered);
    }
    let status = status.unwrap_or(super::ScheduleStatus::Paused);
    schedule.insert("status".into(), json!(status));
    let schedule: CreateScheduleRequest =
        serde_json::from_value(Value::Object(schedule)).map_err(|_| BlueprintError::Invalid)?;
    Ok(CreateScheduleBody { auto_retire: false, client_request_id, schedule })
}

fn render_cadence(
    cadence: &Value,
    values: &BTreeMap<&str, &str>,
) -> Result<Value, BlueprintError> {
    let mut cadence = cadence.as_object().cloned().ok_or(BlueprintError::Invalid)?;
    if let Some(Value::String(template)) = cadence.get("expression") {
        let rendered = substitute(template, values);
        cadence.insert("expression".into(), rendered.into());
    }
    if let Some(Value::String(template)) = cadence.get("interval_secs") {
        let seconds: u64 =
            substitute(template, values).parse().map_err(|_| BlueprintError::Invalid)?;
        cadence.insert("interval_secs".into(), seconds.into());
    }
    Ok(Value::Object(cadence))
}

#[cfg(test)]
#[path = "blueprints_tests.rs"]
mod tests;
