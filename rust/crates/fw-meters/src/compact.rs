//! Opt-in compact snapshot encoding for normalized meters.
//!
//! The default `Serialize` output of [`Meter`] is unchanged. This encoding is a
//! separate, lossless projection for size-sensitive transports:
//!
//! - no insignificant whitespace, short keys, and a fixed key order;
//! - integral floats are written without a fractional part (`1800000000`, not
//!   `1800000000.0`); every other float uses the shortest round-trip form;
//! - every slot of a limit kind is always present, so a reader never infers a
//!   value from a missing key: `null` means the provider reported no active
//!   window, and `"unknown"` means the reading is missing, invalid, or failed;
//! - an unknown reading is never written as `0`.
//!
//! Layout of one meter:
//! `{"p":<provider>,"t":<observed_at>,"k":"sub","5h":<w>,"wk":<w>}`,
//! `{"p":..,"t":..,"k":"api","rq":<w>,"tk":<w>[,"in":<w>,"out":<w>]}`,
//! `{"p":..,"t":..,"k":"none"}`, or `{"p":..,"m":"unknown","e":<reason>}`,
//! where `<w>` is `[usage_percent,reset_at]`, `null`, or `"unknown"`.
//! A snapshot is `{"v":<version>,"m":[<meter>,...]}`.
use serde::ser::{SerializeMap, SerializeSeq};
use serde::{Serialize, Serializer};
use serde_json::Value;

use crate::meter::{Meter, MeterError, MeterLimits, Provider, Window, valid_epoch};

/// Version of the compact layout, emitted once per snapshot.
pub const COMPACT_SNAPSHOT_VERSION: u64 = 1;

/// The marker for a reading that is missing, invalid, or failed.
pub const UNKNOWN: &str = "unknown";

const MAX_PERCENT: f64 = 100.0;
// Largest integer an IEEE-754 double represents exactly (2^53).
const MAX_EXACT_INTEGER: f64 = 9_007_199_254_740_992.0;

impl Meter {
    /// Compact, lossless JSON value for this meter. See the module docs.
    pub fn to_compact_value(&self) -> Value {
        to_value(&CompactMeter::new(self.provider, Ok(self)))
    }

    /// The compact encoding rendered without insignificant whitespace.
    pub fn to_compact_json(&self) -> String {
        to_json(&CompactMeter::new(self.provider, Ok(self)))
    }
}

/// Compact snapshot of several providers' poll results, in caller order.
/// Failed polls stay in the snapshot as explicit unknown readings.
pub fn compact_snapshot_value(readings: &[(Provider, Result<Meter, MeterError>)]) -> Value {
    to_value(&Snapshot(readings))
}

/// [`compact_snapshot_value`] rendered without insignificant whitespace.
pub fn compact_snapshot_json(readings: &[(Provider, Result<Meter, MeterError>)]) -> String {
    to_json(&Snapshot(readings))
}

// The encoders below never fail: every map key is a string and every number is
// finite, so the fallbacks only keep the API infallible.
fn to_value(value: &impl Serialize) -> Value {
    serde_json::to_value(value).unwrap_or_else(|_| Value::from(UNKNOWN))
}

fn to_json(value: &impl Serialize) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| format!("\"{UNKNOWN}\""))
}

struct Snapshot<'a>(&'a [(Provider, Result<Meter, MeterError>)]);

impl Serialize for Snapshot<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(2))?;
        map.serialize_entry("v", &COMPACT_SNAPSHOT_VERSION)?;
        map.serialize_entry("m", &Meters(self.0))?;
        map.end()
    }
}

struct Meters<'a>(&'a [(Provider, Result<Meter, MeterError>)]);

impl Serialize for Meters<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
        for (provider, result) in self.0 {
            seq.serialize_element(&CompactMeter::new(
                *provider,
                result.as_ref().map_err(|e| *e),
            ))?;
        }
        seq.end()
    }
}

enum CompactMeter<'a> {
    Known(&'a Meter),
    Unknown(Provider, MeterError),
}

impl<'a> CompactMeter<'a> {
    fn new(provider: Provider, result: Result<&'a Meter, MeterError>) -> Self {
        match result {
            Ok(meter) if meter.provider == provider && valid_epoch(meter.observed_at) => {
                Self::Known(meter)
            }
            Ok(_) => Self::Unknown(provider, MeterError::InvalidData),
            Err(error) => Self::Unknown(provider, error),
        }
    }
}

impl Serialize for CompactMeter<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        let meter = match *self {
            Self::Unknown(provider, error) => {
                map.serialize_entry("p", &provider)?;
                map.serialize_entry("m", UNKNOWN)?;
                map.serialize_entry("e", error_code(error))?;
                return map.end();
            }
            Self::Known(meter) => meter,
        };
        map.serialize_entry("p", &meter.provider)?;
        map.serialize_entry("t", &Number(meter.observed_at))?;
        match &meter.limits {
            MeterLimits::Subscription { five_hour, weekly } => {
                map.serialize_entry("k", "sub")?;
                map.serialize_entry("5h", &Slot(*five_hour))?;
                map.serialize_entry("wk", &Slot(*weekly))?;
            }
            MeterLimits::Api {
                requests,
                tokens,
                input_tokens,
                output_tokens,
            } => {
                map.serialize_entry("k", "api")?;
                map.serialize_entry("rq", &Slot(*requests))?;
                map.serialize_entry("tk", &Slot(*tokens))?;
                // Split dimensions exist only where the provider defines them;
                // a stray value elsewhere is still kept rather than dropped.
                let split = meter.provider == Provider::AnthropicCompatible;
                if split || input_tokens.is_some() {
                    map.serialize_entry("in", &Slot(*input_tokens))?;
                }
                if split || output_tokens.is_some() {
                    map.serialize_entry("out", &Slot(*output_tokens))?;
                }
            }
            MeterLimits::Unmetered => map.serialize_entry("k", "none")?,
        }
        map.end()
    }
}

/// Numeric pair shared by compact snapshots and daemon quota transports.
/// Invalid readings have no pair. Callers retain their own missing-slot policy.
pub fn compact_window(w: &Window) -> Option<[f64; 2]> {
    ((0.0..=MAX_PERCENT).contains(&w.usage_percent) && valid_epoch(w.reset_at))
        .then_some([w.usage_percent + 0.0, w.reset_at])
}

struct Slot(Option<Window>);

impl Serialize for Slot {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            None => serializer.serialize_none(),
            Some(w) => {
                let Some([percent, reset]) = compact_window(&w) else {
                    return serializer.serialize_str(UNKNOWN);
                };
                let mut seq = serializer.serialize_seq(Some(2))?;
                seq.serialize_element(&Number(percent))?;
                seq.serialize_element(&Number(reset))?;
                seq.end()
            }
        }
    }
}

/// A float written in its shortest exact form; non-finite becomes `"unknown"`.
struct Number(f64);

impl Serialize for Number {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let n = self.0;
        if !n.is_finite() {
            serializer.serialize_str(UNKNOWN)
        } else if n.fract() == 0.0 && n.abs() <= MAX_EXACT_INTEGER {
            serializer.serialize_i64(n as i64)
        } else {
            serializer.serialize_f64(n)
        }
    }
}

fn error_code(error: MeterError) -> &'static str {
    match error {
        MeterError::Unavailable => "unavailable",
        MeterError::InvalidData => "invalid_data",
        MeterError::InvalidClock => "invalid_clock",
        MeterError::NotSlashCommand => "not_slash_command",
        MeterError::Stale => "stale",
        MeterError::Timeout => "timeout",
    }
}

#[cfg(test)]
#[path = "compact_tests.rs"]
mod tests;
