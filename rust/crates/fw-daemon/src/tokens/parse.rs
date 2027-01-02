//! Zero-DOM streaming JSONL line parser for Claude Code assistant usage rows.
//!
//! Unknown fields on the outer `Line` and `Message` structs are skipped via
//! `serde::de::IgnoredAny` (matching `#[derive(Deserialize)]` on `struct`), while
//! values inside `type`, `timestamp`, `requestId`, `uuid`, `id`, `model`, and
//! `usage` (including unknown `usage` entries) validate strings, surrogate escapes,
//! `$serde_json::private::Number` sentinels, and nesting identically to `serde_json::Value`
//! with zero DOM heap allocation.
use chrono::DateTime;
use memchr::memmem::Finder;
use serde::de::{self, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Number, Value};
use std::{fmt, num::NonZeroU128, sync::LazyLock};

pub(super) const BOM: &[u8] = b"\xef\xbb\xbf";

/// Model family weights (`usage_ledger.WEIGHTS`); the first family named in the
/// lowercased model id applies, any other model counts 1.0.
const WEIGHTS: [(&str, f64); 4] = [
    ("haiku", 0.2),
    ("sonnet", 0.6),
    ("opus", 1.0),
    ("fable", 1.0),
];

const INPUT_FACTOR: f64 = 1.0;
const OUTPUT_FACTOR: f64 = 5.0;
const CACHE_CREATE_FACTOR: f64 = 1.25;
const CACHE_READ_FACTOR: f64 = 0.1;
// With workspace `serde_json/arbitrary_precision`, floats and huge integers
// arrive in `deserialize_any` as a single-entry map under this sentinel key.
const ARBITRARY_NUMBER_KEY: &str = "$serde_json::private::Number";

fn is_valid_json_number(raw: &str) -> bool {
    let b = raw.as_bytes();
    let mut i = 0;
    if b.get(i) == Some(&b'-') {
        i += 1;
    }
    match b.get(i) {
        Some(&b'0') => i += 1,
        Some(c) if c.is_ascii_digit() => {
            i += 1;
            while b.get(i).is_some_and(u8::is_ascii_digit) {
                i += 1;
            }
        }
        _ => return false,
    }
    if b.get(i) == Some(&b'.') {
        i += 1;
        if !b.get(i).is_some_and(u8::is_ascii_digit) {
            return false;
        }
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
    }
    if matches!(b.get(i), Some(&b'e' | &b'E')) {
        i += 1;
        if matches!(b.get(i), Some(&b'+' | &b'-')) {
            i += 1;
        }
        if !b.get(i).is_some_and(u8::is_ascii_digit) {
            return false;
        }
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
    }
    i == b.len()
}

fn parse_arb_number(raw: &str) -> Option<f64> {
    if !is_valid_json_number(raw) {
        return None;
    }
    let n = raw.parse::<f64>().ok()?;
    n.is_finite().then_some(n)
}

pub(super) static ASSISTANT: LazyLock<Finder<'static>> =
    LazyLock::new(|| Finder::new(b"\"assistant\""));
pub(super) static USAGE: LazyLock<Finder<'static>> = LazyLock::new(|| Finder::new(b"\"usage\""));

/// One assistant usage row. `NaN` in `at` or `weighted` means the row exists but
/// cannot be counted.
#[derive(Clone, Copy, Debug)]
pub(super) struct Record {
    pub(super) id: Option<NonZeroU128>,
    pub(super) at: f64,
    pub(super) weighted: f64,
}

impl Record {
    pub(super) fn at_opt(self) -> Option<f64> {
        (!self.at.is_nan()).then_some(self.at)
    }

    pub(super) fn weighted_opt(self) -> Option<f64> {
        (!self.weighted.is_nan()).then_some(self.weighted)
    }
}

/// Compact 128-bit digest of a message ID so cached transcripts retain no heap strings.
pub(super) fn id_key(id: &str) -> NonZeroU128 {
    let digest = blake3::hash(id.as_bytes());
    let raw = u128::from_le_bytes(digest.as_bytes()[..16].try_into().expect("16-byte prefix"));
    NonZeroU128::new(raw).unwrap_or(NonZeroU128::MIN)
}

fn contains_ascii_icase(haystack: &str, needle: &[u8]) -> bool {
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

pub(super) fn model_weight(model: Option<&str>) -> f64 {
    let Some(model) = model else {
        return 1.0;
    };
    if model.is_ascii() {
        return WEIGHTS
            .iter()
            .find(|(family, _)| contains_ascii_icase(model, family.as_bytes()))
            .map_or(1.0, |(_, weight)| *weight);
    }
    let lower = model.to_lowercase();
    WEIGHTS
        .iter()
        .find(|(family, _)| lower.contains(family))
        .map_or(1.0, |(_, weight)| *weight)
}

pub(super) fn parse_line(raw: &[u8]) -> Option<Record> {
    if ASSISTANT.find(raw).is_none() || USAGE.find(raw).is_none() {
        return None;
    }
    let raw = raw.strip_prefix(BOM).unwrap_or(raw);
    // Only a JSON object is a transcript row.
    if raw.trim_ascii_start().first() != Some(&b'{') {
        return None;
    }
    let line: ParsedLine = serde_json::from_slice(raw).ok()?;
    if line.is_assistant != Some(true) {
        return None;
    }
    let message = line.message?;
    let at = line.timestamp?;
    let base = match message.usage {
        UsageField::Falsy => return None,
        UsageField::Valid(sum) => Some(sum),
        UsageField::InvalidTruthy => None,
    };
    let id = message.id.or(line.request_id).or(line.uuid);
    let weighted = base.map_or(f64::NAN, |n| n * message.weight);
    Some(Record { id, at, weighted })
}

struct ParsedLine {
    is_assistant: Option<bool>,
    message: Option<ParsedMessage>,
    timestamp: Option<f64>,
    request_id: Option<NonZeroU128>,
    uuid: Option<NonZeroU128>,
}

struct ParsedMessage {
    id: Option<NonZeroU128>,
    weight: f64,
    usage: UsageField,
}

macro_rules! json_key_enum {
    ($name:ident { $($variant:ident => $pat:pat),+ $(,)? }) => {
        enum $name { $($variant,)+ Other }
        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                struct V;
                impl Visitor<'_> for V {
                    type Value = $name;
                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        f.write_str("a JSON object key")
                    }
                    fn visit_str<E: de::Error>(self, value: &str) -> Result<$name, E> {
                        Ok(match value { $($pat => $name::$variant,)+ _ => $name::Other })
                    }
                }
                deserializer.deserialize_identifier(V)
            }
        }
    };
}

json_key_enum!(LineKey {
    Type => "type",
    Message => "message",
    Timestamp => "timestamp",
    RequestId => "requestId",
    Uuid => "uuid",
});

json_key_enum!(MessageKey {
    Id => "id",
    Model => "model",
    Usage => "usage",
});

json_key_enum!(UsageKey {
    Input => "input_tokens",
    Output => "output_tokens",
    CacheCreate => "cache_creation_input_tokens",
    CacheRead => "cache_read_input_tokens",
    ArbitraryNumber => ARBITRARY_NUMBER_KEY,
});

impl<'de> Deserialize<'de> for ParsedLine {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct LineVisitor;
        impl<'de> Visitor<'de> for LineVisitor {
            type Value = ParsedLine;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a transcript JSON object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<ParsedLine, A::Error> {
                let mut is_assistant = None;
                let mut seen_message = false;
                let mut message = None;
                let mut timestamp = None;
                let mut request_id = None;
                let mut uuid = None;
                while let Some(key) = map.next_key::<LineKey>()? {
                    match key {
                        LineKey::Type => {
                            if is_assistant.is_some() {
                                return Err(de::Error::duplicate_field("type"));
                            }
                            is_assistant = Some(map.next_value::<IsAssistant>()?.0);
                        }
                        LineKey::Message => {
                            if is_assistant == Some(false) {
                                let _ = map.next_value::<IgnoredAny>()?;
                                continue;
                            }
                            if seen_message {
                                return Err(de::Error::duplicate_field("message"));
                            }
                            seen_message = true;
                            message = map.next_value::<Option<ParsedMessage>>()?;
                        }
                        LineKey::Timestamp => {
                            if timestamp.is_some() {
                                return Err(de::Error::duplicate_field("timestamp"));
                            }
                            timestamp = Some(map.next_value::<TimestampField>()?.0);
                        }
                        LineKey::RequestId => {
                            if request_id.is_some() {
                                return Err(de::Error::duplicate_field("requestId"));
                            }
                            request_id = Some(map.next_value::<IdField>()?.0);
                        }
                        LineKey::Uuid => {
                            if uuid.is_some() {
                                return Err(de::Error::duplicate_field("uuid"));
                            }
                            uuid = Some(map.next_value::<IdField>()?.0);
                        }
                        LineKey::Other => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(ParsedLine {
                    is_assistant,
                    message,
                    timestamp: timestamp.flatten(),
                    request_id: request_id.flatten(),
                    uuid: uuid.flatten(),
                })
            }
        }
        deserializer.deserialize_map(LineVisitor)
    }
}

impl<'de> Deserialize<'de> for ParsedMessage {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct MessageVisitor;
        impl<'de> Visitor<'de> for MessageVisitor {
            type Value = ParsedMessage;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("struct ParsedMessage")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<ParsedMessage, A::Error> {
                let id = seq.next_element::<IdField>()?.and_then(|field| field.0);
                let weight = seq
                    .next_element::<ModelWeightField>()?
                    .map_or(1.0, |field| field.0);
                let usage = seq
                    .next_element::<UsageField>()?
                    .unwrap_or(UsageField::Falsy);
                if seq.next_element::<IgnoredAny>()?.is_some() {
                    return Err(de::Error::invalid_length(4, &self));
                }
                Ok(ParsedMessage { id, weight, usage })
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<ParsedMessage, A::Error> {
                let mut id = None;
                let mut weight = None;
                let mut usage = None;
                while let Some(key) = map.next_key::<MessageKey>()? {
                    match key {
                        MessageKey::Id => {
                            if id.is_some() {
                                return Err(de::Error::duplicate_field("id"));
                            }
                            id = Some(map.next_value::<IdField>()?.0);
                        }
                        MessageKey::Model => {
                            if weight.is_some() {
                                return Err(de::Error::duplicate_field("model"));
                            }
                            weight = Some(map.next_value::<ModelWeightField>()?.0);
                        }
                        MessageKey::Usage => {
                            if usage.is_some() {
                                return Err(de::Error::duplicate_field("usage"));
                            }
                            usage = Some(map.next_value::<UsageField>()?);
                        }
                        MessageKey::Other => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(ParsedMessage {
                    id: id.flatten(),
                    weight: weight.unwrap_or(1.0),
                    usage: usage.unwrap_or(UsageField::Falsy),
                })
            }
        }
        const FIELDS: &[&str] = &["id", "model", "usage"];
        deserializer.deserialize_struct("ParsedMessage", FIELDS, MessageVisitor)
    }
}

struct IsAssistant(bool);

macro_rules! impl_str_or_default_field {
    ($ty:ident, $default:expr, |$v:ident| $on_str:expr) => {
        impl<'de> Deserialize<'de> for $ty {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                struct V;
                impl<'de> Visitor<'de> for V {
                    type Value = $ty;
                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        f.write_str("any JSON value")
                    }
                    fn visit_str<E: de::Error>(self, $v: &str) -> Result<$ty, E> {
                        Ok($ty($on_str))
                    }
                    fn visit_bool<E: de::Error>(self, _: bool) -> Result<$ty, E> {
                        Ok($ty($default))
                    }
                    fn visit_i64<E: de::Error>(self, _: i64) -> Result<$ty, E> {
                        Ok($ty($default))
                    }
                    fn visit_u64<E: de::Error>(self, _: u64) -> Result<$ty, E> {
                        Ok($ty($default))
                    }
                    fn visit_f64<E: de::Error>(self, _: f64) -> Result<$ty, E> {
                        Ok($ty($default))
                    }
                    fn visit_unit<E: de::Error>(self) -> Result<$ty, E> {
                        Ok($ty($default))
                    }
                    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<$ty, A::Error> {
                        skip_seq(seq)?;
                        Ok($ty($default))
                    }
                    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<$ty, A::Error> {
                        let _ = skip_value_map(map)?;
                        Ok($ty($default))
                    }
                }
                deserializer.deserialize_any(V)
            }
        }
    };
}

struct ModelWeightField(f64);

impl_str_or_default_field!(IsAssistant, false, |v| v == "assistant");
impl_str_or_default_field!(ModelWeightField, 1.0, |v| model_weight(Some(v)));

struct TimestampField(Option<f64>);

impl<'de> Deserialize<'de> for TimestampField {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct TsVisitor;
        impl<'de> Visitor<'de> for TsVisitor {
            type Value = TimestampField;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<TimestampField, E> {
                if v.is_empty() {
                    return Ok(TimestampField(None));
                }
                let at = DateTime::parse_from_rfc3339(v.trim())
                    .map(|t| t.timestamp_millis() as f64 / 1000.0)
                    .unwrap_or(f64::NAN);
                Ok(TimestampField(Some(at)))
            }
            fn visit_bool<E: de::Error>(self, v: bool) -> Result<TimestampField, E> {
                Ok(TimestampField(v.then_some(f64::NAN)))
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<TimestampField, E> {
                Ok(TimestampField((v != 0).then_some(f64::NAN)))
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<TimestampField, E> {
                Ok(TimestampField((v != 0).then_some(f64::NAN)))
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<TimestampField, E> {
                Ok(TimestampField((v != 0.0).then_some(f64::NAN)))
            }
            fn visit_unit<E: de::Error>(self) -> Result<TimestampField, E> {
                Ok(TimestampField(None))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<TimestampField, A::Error> {
                Ok(TimestampField(skip_seq(seq)?.then_some(f64::NAN)))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<TimestampField, A::Error> {
                let Some(first_key) = map.next_key::<String>()? else {
                    return Ok(TimestampField(None));
                };
                if first_key == ARBITRARY_NUMBER_KEY {
                    let truthy = read_arb_number(&mut map)?.is_some_and(|x| x != 0.0);
                    return Ok(TimestampField(truthy.then_some(f64::NAN)));
                }
                let _ = map.next_value::<SkipJson>()?;
                let _ = skip_map(map)?;
                Ok(TimestampField(Some(f64::NAN)))
            }
        }
        deserializer.deserialize_any(TsVisitor)
    }
}

struct IdField(Option<NonZeroU128>);

impl<'de> Deserialize<'de> for IdField {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct IdVisitor;
        impl<'de> Visitor<'de> for IdVisitor {
            type Value = IdField;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<IdField, E> {
                Ok(IdField((!v.is_empty()).then(|| id_key(v))))
            }
            fn visit_bool<E: de::Error>(self, v: bool) -> Result<IdField, E> {
                Ok(IdField(v.then(|| id_key("true"))))
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<IdField, E> {
                Ok(IdField((v != 0).then(|| id_key(&v.to_string()))))
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<IdField, E> {
                Ok(IdField((v != 0).then(|| id_key(&v.to_string()))))
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<IdField, E> {
                if v == 0.0 {
                    return Ok(IdField(None));
                }
                let text = Number::from_f64(v)
                    .map(|n| n.to_string())
                    .unwrap_or_default();
                Ok(IdField(Some(id_key(&text))))
            }
            fn visit_unit<E: de::Error>(self) -> Result<IdField, E> {
                Ok(IdField(None))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<IdField, A::Error> {
                let mut items = Vec::new();
                while let Some(v) = seq.next_element::<Value>()? {
                    items.push(v);
                }
                if items.is_empty() {
                    return Ok(IdField(None));
                }
                Ok(IdField(Some(id_key(&Value::Array(items).to_string()))))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<IdField, A::Error> {
                let Some(first_key) = map.next_key::<String>()? else {
                    return Ok(IdField(None));
                };
                if first_key == ARBITRARY_NUMBER_KEY {
                    let (raw, num) = read_arb_number_raw(&mut map)?;
                    return Ok(IdField(num.is_some_and(|x| x != 0.0).then(|| id_key(&raw))));
                }
                let first_val = map.next_value::<Value>()?;
                let mut entries = Map::new();
                entries.insert(first_key, first_val);
                while let Some((k, v)) = map.next_entry::<String, Value>()? {
                    entries.insert(k, v);
                }
                Ok(IdField(Some(id_key(&Value::Object(entries).to_string()))))
            }
        }
        deserializer.deserialize_any(IdVisitor)
    }
}

enum UsageField {
    Falsy,
    InvalidTruthy,
    Valid(f64),
}

#[derive(Clone, Copy)]
enum TokenSlot {
    AbsentOrNull,
    Number(f64),
    Invalid,
}

impl<'de> Deserialize<'de> for TokenSlot {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct SlotVisitor;
        impl<'de> Visitor<'de> for SlotVisitor {
            type Value = TokenSlot;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_unit<E: de::Error>(self) -> Result<TokenSlot, E> { Ok(TokenSlot::AbsentOrNull) }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<TokenSlot, E> { Ok(TokenSlot::Number(v as f64)) }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<TokenSlot, E> {
                let f = v as f64;
                Ok(if f >= 0.0 { TokenSlot::Number(f) } else { TokenSlot::Invalid })
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<TokenSlot, E> {
                Ok(if v.is_finite() && v >= 0.0 { TokenSlot::Number(v) } else { TokenSlot::Invalid })
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<TokenSlot, E> { Ok(TokenSlot::Invalid) }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<TokenSlot, E> { Ok(TokenSlot::Invalid) }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<TokenSlot, A::Error> {
                skip_seq(seq)?;
                Ok(TokenSlot::Invalid)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<TokenSlot, A::Error> {
                let Some(first_key) = map.next_key::<String>()? else {
                    return Ok(TokenSlot::Invalid);
                };
                if first_key == ARBITRARY_NUMBER_KEY {
                    return Ok(match read_arb_number(&mut map)? {
                        Some(f) if f >= 0.0 => TokenSlot::Number(f),
                        _ => TokenSlot::Invalid,
                    });
                }
                let _ = map.next_value::<SkipJson>()?;
                let _ = skip_map(map)?;
                Ok(TokenSlot::Invalid)
            }
        }
        deserializer.deserialize_any(SlotVisitor)
    }
}

impl<'de> Deserialize<'de> for UsageField {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct UsageVisitor;
        impl<'de> Visitor<'de> for UsageVisitor {
            type Value = UsageField;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_unit<E: de::Error>(self) -> Result<UsageField, E> { Ok(UsageField::Falsy) }
            fn visit_bool<E: de::Error>(self, v: bool) -> Result<UsageField, E> {
                Ok(if v { UsageField::InvalidTruthy } else { UsageField::Falsy })
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<UsageField, E> {
                Ok(if v != 0 { UsageField::InvalidTruthy } else { UsageField::Falsy })
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<UsageField, E> {
                Ok(if v != 0 { UsageField::InvalidTruthy } else { UsageField::Falsy })
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<UsageField, E> {
                Ok(if v != 0.0 { UsageField::InvalidTruthy } else { UsageField::Falsy })
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<UsageField, E> {
                Ok(if !v.is_empty() { UsageField::InvalidTruthy } else { UsageField::Falsy })
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<UsageField, A::Error> {
                Ok(if skip_seq(seq)? { UsageField::InvalidTruthy } else { UsageField::Falsy })
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<UsageField, A::Error> {
                let mut non_empty = false;
                let mut slots = [TokenSlot::AbsentOrNull; 4];
                while let Some(key) = map.next_key::<UsageKey>()? {
                    if !non_empty && matches!(key, UsageKey::ArbitraryNumber) {
                        return Ok(if read_arb_number(&mut map)?.is_some_and(|x| x != 0.0) {
                            UsageField::InvalidTruthy
                        } else {
                            UsageField::Falsy
                        });
                    }
                    non_empty = true;
                    // Overwrite on duplicate keys to match `serde_json::Map` (last value wins).
                    match key {
                        UsageKey::Input => slots[0] = map.next_value::<TokenSlot>()?,
                        UsageKey::Output => slots[1] = map.next_value::<TokenSlot>()?,
                        UsageKey::CacheCreate => slots[2] = map.next_value::<TokenSlot>()?,
                        UsageKey::CacheRead => slots[3] = map.next_value::<TokenSlot>()?,
                        UsageKey::ArbitraryNumber | UsageKey::Other => {
                            let _ = map.next_value::<SkipJson>()?;
                        }
                    }
                }
                if !non_empty {
                    return Ok(UsageField::Falsy);
                }
                let factors = [
                    INPUT_FACTOR,
                    OUTPUT_FACTOR,
                    CACHE_CREATE_FACTOR,
                    CACHE_READ_FACTOR,
                ];
                let mut sum = 0.0;
                let mut seen_counter = false;
                for (slot, factor) in slots.into_iter().zip(factors) {
                    match slot {
                        TokenSlot::AbsentOrNull => {}
                        TokenSlot::Number(n) => {
                            sum += factor * n;
                            seen_counter = true;
                        }
                        TokenSlot::Invalid => return Ok(UsageField::InvalidTruthy),
                    }
                }
                Ok(if seen_counter && sum.is_finite() {
                    UsageField::Valid(sum)
                } else {
                    UsageField::InvalidTruthy
                })
            }
        }
        deserializer.deserialize_any(UsageVisitor)
    }
}

fn read_arb_number_raw<'de, A: MapAccess<'de>>(
    map: &mut A,
) -> Result<(String, Option<f64>), A::Error> {
    let raw = map.next_value::<String>()?;
    if !is_valid_json_number(&raw) {
        return Err(de::Error::custom("invalid JSON number"));
    }
    if map.next_key::<SkipKey>()?.is_some() {
        return Err(de::Error::custom("unexpected trailing field in number"));
    }
    let num = parse_arb_number(&raw);
    Ok((raw, num))
}

fn read_arb_number<'de, A: MapAccess<'de>>(map: &mut A) -> Result<Option<f64>, A::Error> {
    Ok(read_arb_number_raw(map)?.1)
}

fn skip_seq<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<bool, A::Error> {
    let mut non_empty = false;
    while seq.next_element::<SkipJson>()?.is_some() {
        non_empty = true;
    }
    Ok(non_empty)
}

fn skip_map<'de, A: MapAccess<'de>>(mut map: A) -> Result<bool, A::Error> {
    let mut non_empty = false;
    while map.next_key::<SkipKey>()?.is_some() {
        let _ = map.next_value::<SkipJson>()?;
        non_empty = true;
    }
    Ok(non_empty)
}

fn skip_value_map<'de, A: MapAccess<'de>>(mut map: A) -> Result<bool, A::Error> {
    let Some(SkipKey(is_arb)) = map.next_key::<SkipKey>()? else {
        return Ok(false);
    };
    if is_arb {
        let _ = map.next_value::<ArbNumberStr>()?;
        if map.next_key::<SkipKey>()?.is_some() {
            return Err(de::Error::custom("unexpected trailing field in number"));
        }
    } else {
        let _ = map.next_value::<SkipJson>()?;
        let _ = skip_map(map)?;
    }
    Ok(true)
}

/// Validates a JSON map key string without allocating, flagging `ARBITRARY_NUMBER_KEY`.
struct SkipKey(bool);

impl<'de> Deserialize<'de> for SkipKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl Visitor<'_> for V {
            type Value = SkipKey;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON string key")
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<SkipKey, E> {
                Ok(SkipKey(v == ARBITRARY_NUMBER_KEY))
            }
        }
        deserializer.deserialize_str(V)
    }
}

struct ArbNumberStr;

impl<'de> Deserialize<'de> for ArbNumberStr {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl Visitor<'_> for V {
            type Value = ArbNumberStr;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON number string")
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<ArbNumberStr, E> {
                is_valid_json_number(v)
                    .then_some(ArbNumberStr)
                    .ok_or_else(|| E::custom("invalid JSON number"))
            }
        }
        deserializer.deserialize_str(V)
    }
}

/// Validates JSON value syntax (including `\uXXXX` surrogate escapes, `$serde_json::private::Number`
/// sentinels, and container nesting) with zero heap allocation.
struct SkipJson;

impl<'de> Deserialize<'de> for SkipJson {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = SkipJson;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any valid JSON value")
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<SkipJson, E> { Ok(SkipJson) }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<SkipJson, E> { Ok(SkipJson) }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<SkipJson, E> { Ok(SkipJson) }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<SkipJson, E> { Ok(SkipJson) }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<SkipJson, E> { Ok(SkipJson) }
            fn visit_unit<E: de::Error>(self) -> Result<SkipJson, E> { Ok(SkipJson) }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<SkipJson, A::Error> {
                skip_seq(seq).map(|_| SkipJson)
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<SkipJson, A::Error> {
                skip_value_map(map).map(|_| SkipJson)
            }
        }
        deserializer.deserialize_any(V)
    }
}
