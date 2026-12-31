use super::frame::{put_varint, varint};
use super::{CODEC_SCALAR_BITMASK, Frame, ObpError, SCALAR_TICK, TELEMETRY};

/// Mask bits 0..5 follow declaration order. Five 33-bit zigzag differences
/// and one 17-bit difference cost at most 25 + 3 bytes, plus mask and header.
///
/// On /v1/sync/stream, SCALARS bits 0..2 track remaining session tokens,
/// remaining weekly tokens and seconds to reset. Full readings establish
/// the base. Their pace_line, weekly_pct, session_pct and weekly_elapsed_pct
/// are display hints only. Clients must recompute them from counters, time
/// and available calibration or hide them after a tick. Use entity mode
/// for exact server summaries, including changes that produce no tick.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ScalarTick {
    pub tokens: i32,
    pub quota_remaining: i32,
    pub reset_seconds: i32,
    pub pace_per_minute: i32,
    pub queued: i32,
    pub active: u16,
}

impl ScalarTick {
    fn values(self) -> [i64; 6] {
        [
            self.tokens.into(),
            self.quota_remaining.into(),
            self.reset_seconds.into(),
            self.pace_per_minute.into(),
            self.queued.into(),
            self.active.into(),
        ]
    }
}

/// Encode a complete telemetry frame. No allocation or wire bytes for an unchanged tick.
pub fn encode_delta(prev: ScalarTick, next: ScalarTick) -> Option<Vec<u8>> {
    if prev == next {
        return None;
    }
    let mut body = Vec::with_capacity(29);
    body.push(0);
    for (bit, (a, b)) in prev.values().into_iter().zip(next.values()).enumerate() {
        let delta = b - a;
        if delta != 0 {
            body[0] |= 1 << bit;
            put_varint(&mut body, ((delta << 1) ^ (delta >> 63)) as u64);
        }
    }
    Some(
        Frame::encode(SCALAR_TICK, CODEC_SCALAR_BITMASK, TELEMETRY, &body)
            .expect("fixed telemetry header and payload at most 29 bytes"),
    )
}

pub fn decode_delta(prev: ScalarTick, wire: &[u8]) -> Result<ScalarTick, ObpError> {
    let frame = Frame::decode(wire)?;
    let (&mask, mut rest) = frame.payload.split_first().ok_or(ObpError::InvalidTick)?;
    if frame.kind != SCALAR_TICK || frame.domain != TELEMETRY || !(1..=63).contains(&mask) {
        return Err(ObpError::InvalidTick);
    }
    let mut values = prev.values();
    for (bit, value) in values.iter_mut().enumerate() {
        if mask & (1 << bit) != 0 {
            let n = varint(&mut rest)?;
            if n == 0 || n > 2 * u64::from(u32::MAX) {
                return Err(ObpError::InvalidTick);
            }
            *value += ((n >> 1) as i64) ^ -((n & 1) as i64);
        }
    }
    if !rest.is_empty() {
        return Err(ObpError::InvalidTick);
    }
    let invalid = |_| ObpError::InvalidTick;
    Ok(ScalarTick {
        tokens: values[0].try_into().map_err(invalid)?,
        quota_remaining: values[1].try_into().map_err(invalid)?,
        reset_seconds: values[2].try_into().map_err(invalid)?,
        pace_per_minute: values[3].try_into().map_err(invalid)?,
        queued: values[4].try_into().map_err(invalid)?,
        active: values[5].try_into().map_err(invalid)?,
    })
}
