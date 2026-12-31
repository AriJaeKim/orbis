//! Retry delays shared by every durable queue.

/// Delay before retry number `attempt`, counted from 1. Doubles from `base_ms`
/// and saturates at `max_ms`.
#[must_use]
pub fn exponential_backoff_ms(attempt: u32, base_ms: u64, max_ms: u64) -> i64 {
    let factor = 1u64
        .checked_shl(attempt.saturating_sub(1))
        .unwrap_or(u64::MAX);
    i64::try_from(base_ms.saturating_mul(factor).min(max_ms)).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doubles_from_the_base_and_saturates_at_the_cap() {
        let delays: Vec<i64> = (0..=7)
            .map(|attempt| exponential_backoff_ms(attempt, 15_000, 300_000))
            .collect();
        assert_eq!(
            delays,
            [15_000, 15_000, 30_000, 60_000, 120_000, 240_000, 300_000, 300_000]
        );
        assert_eq!(exponential_backoff_ms(u32::MAX, 15_000, 300_000), 300_000);
        assert_eq!(exponential_backoff_ms(64, 1, u64::MAX), i64::MAX);
        assert_eq!(exponential_backoff_ms(3, 0, 300_000), 0);
    }
}
