//! Zero-DOM streaming JSONL line parser for Claude Code assistant usage rows.
//!
//! Unused fields (including large `message.content` arrays and tool outputs) are
//! consumed via `serde::de::IgnoredAny` so syntax validation stays identical to
//! `serde_json::Value` without allocating a DOM tree.
use chrono::DateTime;
use memchr::memmem::Finder;
use serde::de::{self, DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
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

fn parse_arb_number(raw: &str) -> Option<f64> {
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

enum LineKey {
    Type,
    Message,
    Timestamp,
    RequestId,
    Uuid,
    Other,
}

impl<'de> Deserialize<'de> for LineKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct KeyVisitor;
        impl Visitor<'_> for KeyVisitor {
            type Value = LineKey;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object key")
            }
            fn visit_str<E: de::Error>(self, value: &str) -> Result<LineKey, E> {
                Ok(match value {
                    "type" => LineKey::Type,
                    "message" => LineKey::Message,
                    "timestamp" => LineKey::Timestamp,
                    "requestId" => LineKey::RequestId,
                    "uuid" => LineKey::Uuid,
                    _ => LineKey::Other,
                })
            }
        }
        deserializer.deserialize_identifier(KeyVisitor)
    }
}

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

enum MessageKey {
    Id,
    Model,
    Usage,
    Other,
}

impl<'de> Deserialize<'de> for MessageKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct KeyVisitor;
        impl Visitor<'_> for KeyVisitor {
            type Value = MessageKey;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a message JSON object key")
            }
            fn visit_str<E: de::Error>(self, value: &str) -> Result<MessageKey, E> {
                Ok(match value {
                    "id" => MessageKey::Id,
                    "model" => MessageKey::Model,
                    "usage" => MessageKey::Usage,
                    _ => MessageKey::Other,
                })
            }
        }
        deserializer.deserialize_identifier(KeyVisitor)
    }
}

impl<'de> Deserialize<'de> for ParsedMessage {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct MessageVisitor;
        impl<'de> Visitor<'de> for MessageVisitor {
            type Value = ParsedMessage;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a transcript message object")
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
        deserializer.deserialize_map(MessageVisitor)
    }
}

struct IsAssistant(bool);

impl<'de> Deserialize<'de> for IsAssistant {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct KindVisitor;
        impl<'de> Visitor<'de> for KindVisitor {
            type Value = IsAssistant;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<IsAssistant, E> {
                Ok(IsAssistant(v == "assistant"))
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<IsAssistant, E> {
                Ok(IsAssistant(false))
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<IsAssistant, E> {
                Ok(IsAssistant(false))
            }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<IsAssistant, E> {
                Ok(IsAssistant(false))
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<IsAssistant, E> {
                Ok(IsAssistant(false))
            }
            fn visit_unit<E: de::Error>(self) -> Result<IsAssistant, E> {
                Ok(IsAssistant(false))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<IsAssistant, A::Error> {
                skip_seq(seq)?;
                Ok(IsAssistant(false))
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<IsAssistant, A::Error> {
                skip_map(map)?;
                Ok(IsAssistant(false))
            }
        }
        deserializer.deserialize_any(KindVisitor)
    }
}

struct ModelWeightField(f64);

impl<'de> Deserialize<'de> for ModelWeightField {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ModelVisitor;
        impl<'de> Visitor<'de> for ModelVisitor {
            type Value = ModelWeightField;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<ModelWeightField, E> {
                Ok(ModelWeightField(model_weight(Some(v))))
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<ModelWeightField, E> {
                Ok(ModelWeightField(1.0))
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<ModelWeightField, E> {
                Ok(ModelWeightField(1.0))
            }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<ModelWeightField, E> {
                Ok(ModelWeightField(1.0))
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<ModelWeightField, E> {
                Ok(ModelWeightField(1.0))
            }
            fn visit_unit<E: de::Error>(self) -> Result<ModelWeightField, E> {
                Ok(ModelWeightField(1.0))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<ModelWeightField, A::Error> {
                skip_seq(seq)?;
                Ok(ModelWeightField(1.0))
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<ModelWeightField, A::Error> {
                skip_map(map)?;
                Ok(ModelWeightField(1.0))
            }
        }
        deserializer.deserialize_any(ModelVisitor)
    }
}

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
                    let raw = map.next_value::<String>()?;
                    if map.next_key::<IgnoredAny>()?.is_some() {
                        return Err(de::Error::custom("unexpected trailing field in number"));
                    }
                    let truthy = parse_arb_number(&raw).is_some_and(|x| x != 0.0);
                    return Ok(TimestampField(truthy.then_some(f64::NAN)));
                }
                let _ = map.next_value::<IgnoredAny>()?;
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
                    let raw = map.next_value::<String>()?;
                    if map.next_key::<IgnoredAny>()?.is_some() {
                        return Err(de::Error::custom("unexpected trailing field in number"));
                    }
                    let truthy = parse_arb_number(&raw).is_some_and(|x| x != 0.0);
                    return Ok(IdField(truthy.then(|| id_key(&raw))));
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

enum UsageKey {
    Input,
    Output,
    CacheCreate,
    CacheRead,
    ArbitraryNumber,
    Other,
}

impl<'de> Deserialize<'de> for UsageKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct KeyVisitor;
        impl Visitor<'_> for KeyVisitor {
            type Value = UsageKey;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a usage JSON object key")
            }
            fn visit_str<E: de::Error>(self, value: &str) -> Result<UsageKey, E> {
                Ok(match value {
                    "input_tokens" => UsageKey::Input,
                    "output_tokens" => UsageKey::Output,
                    "cache_creation_input_tokens" => UsageKey::CacheCreate,
                    "cache_read_input_tokens" => UsageKey::CacheRead,
                    ARBITRARY_NUMBER_KEY => UsageKey::ArbitraryNumber,
                    _ => UsageKey::Other,
                })
            }
        }
        deserializer.deserialize_identifier(KeyVisitor)
    }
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
            fn visit_unit<E: de::Error>(self) -> Result<TokenSlot, E> {
                Ok(TokenSlot::AbsentOrNull)
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<TokenSlot, E> {
                Ok(TokenSlot::Number(v as f64))
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<TokenSlot, E> {
                let f = v as f64;
                Ok(if f >= 0.0 {
                    TokenSlot::Number(f)
                } else {
                    TokenSlot::Invalid
                })
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<TokenSlot, E> {
                Ok(if v.is_finite() && v >= 0.0 {
                    TokenSlot::Number(v)
                } else {
                    TokenSlot::Invalid
                })
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<TokenSlot, E> {
                Ok(TokenSlot::Invalid)
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<TokenSlot, E> {
                Ok(TokenSlot::Invalid)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<TokenSlot, A::Error> {
                skip_seq(seq)?;
                Ok(TokenSlot::Invalid)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<TokenSlot, A::Error> {
                let Some(first_key) = map.next_key::<String>()? else {
                    return Ok(TokenSlot::Invalid);
                };
                if first_key == ARBITRARY_NUMBER_KEY {
                    let raw = map.next_value::<String>()?;
                    if map.next_key::<IgnoredAny>()?.is_some() {
                        return Err(de::Error::custom("unexpected trailing field in number"));
                    }
                    return Ok(match parse_arb_number(&raw) {
                        Some(f) if f >= 0.0 => TokenSlot::Number(f),
                        _ => TokenSlot::Invalid,
                    });
                }
                let _ = map.next_value::<IgnoredAny>()?;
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
            fn visit_unit<E: de::Error>(self) -> Result<UsageField, E> {
                Ok(UsageField::Falsy)
            }
            fn visit_bool<E: de::Error>(self, v: bool) -> Result<UsageField, E> {
                Ok(if v {
                    UsageField::InvalidTruthy
                } else {
                    UsageField::Falsy
                })
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<UsageField, E> {
                Ok(if v != 0 {
                    UsageField::InvalidTruthy
                } else {
                    UsageField::Falsy
                })
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<UsageField, E> {
                Ok(if v != 0 {
                    UsageField::InvalidTruthy
                } else {
                    UsageField::Falsy
                })
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<UsageField, E> {
                Ok(if v != 0.0 {
                    UsageField::InvalidTruthy
                } else {
                    UsageField::Falsy
                })
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<UsageField, E> {
                Ok(if !v.is_empty() {
                    UsageField::InvalidTruthy
                } else {
                    UsageField::Falsy
                })
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<UsageField, A::Error> {
                Ok(if skip_seq(seq)? {
                    UsageField::InvalidTruthy
                } else {
                    UsageField::Falsy
                })
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<UsageField, A::Error> {
                let mut non_empty = false;
                let mut slots = [TokenSlot::AbsentOrNull; 4];
                while let Some(key) = map.next_key::<UsageKey>()? {
                    if !non_empty && matches!(key, UsageKey::ArbitraryNumber) {
                        let raw = map.next_value::<String>()?;
                        if map.next_key::<IgnoredAny>()?.is_some() {
                            return Err(de::Error::custom("unexpected trailing field in number"));
                        }
                        return Ok(if parse_arb_number(&raw).is_some_and(|x| x != 0.0) {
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
                            let _ = map.next_value::<IgnoredAny>()?;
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

fn skip_seq<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<bool, A::Error> {
    let mut non_empty = false;
    while seq.next_element_seed(IgnoredSeed)?.is_some() {
        non_empty = true;
    }
    Ok(non_empty)
}

fn skip_map<'de, A: MapAccess<'de>>(mut map: A) -> Result<bool, A::Error> {
    let mut non_empty = false;
    while map.next_key_seed(IgnoredSeed)?.is_some() {
        let _ = map.next_value_seed(IgnoredSeed)?;
        non_empty = true;
    }
    Ok(non_empty)
}

struct IgnoredSeed;

impl<'de> DeserializeSeed<'de> for IgnoredSeed {
    type Value = IgnoredAny;
    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<IgnoredAny, D::Error> {
        deserializer.deserialize_ignored_any(IgnoredAny)
    }
}
