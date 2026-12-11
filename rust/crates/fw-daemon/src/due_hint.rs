// Portions derived from pingdotgg/t3code (https://github.com/pingdotgg/t3code)
// under the MIT License — Copyright (c) 2026 T3 Tools Inc. See NOTICE.

use std::sync::Mutex;

/// Backstop for any write path that forgets to invalidate, and bounds how long
/// an idle hint stays trusted without a fresh store scan (10 minutes).
pub const DUE_HINT_MAX_AGE_MS: i64 = 10 * 60 * 1_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HintEntry {
    due_at_ms: i64,
    checked_at_ms: i64,
}

#[derive(Debug, Default)]
struct DueHintState {
    version: u64,
    hint: Option<HintEntry>,
}

/// Remembers when a scheduler or poller next has due work so idle ticks can
/// skip locking/cloning state or hitting SQL/disk.
///
/// Call [`DueHint::invalidate`] after every write that can move work earlier;
/// [`DueHint::record`] commits a hint only if no invalidation happened since
/// the caller captured [`DueHint::version`].
#[derive(Debug, Default)]
pub struct DueHint {
    state: Mutex<DueHintState>,
}

impl DueHint {
    pub fn new() -> Self {
        Self::default()
    }

    /// Invalidate any cached due hint and advance the version counter.
    pub fn invalidate(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.version = guard.version.wrapping_add(1);
        guard.hint = None;
    }

    /// Snapshot the current invalidation version before scanning the store.
    pub fn version(&self) -> u64 {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.version
    }

    /// Return `true` if a fresh hint proves no work is due at `now_ms`.
    /// Fails open (`false`) if no hint is recorded, `now_ms` has reached or
    /// passed `due_at_ms`, the hint is older than [`DUE_HINT_MAX_AGE_MS`], or
    /// the wall clock moved backward past `checked_at_ms`.
    pub fn is_idle(&self, now_ms: i64) -> bool {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = guard.hint else {
            return false;
        };
        if entry.due_at_ms <= now_ms {
            return false;
        }
        if now_ms < entry.checked_at_ms {
            return false;
        }
        now_ms.saturating_sub(entry.checked_at_ms) < DUE_HINT_MAX_AGE_MS
    }

    /// Record the earliest next due timestamp (or `None` when no active work
    /// exists, stored as `i64::MAX`) if no invalidation occurred since
    /// `read_version`.
    pub fn record(&self, read_version: u64, due_at_ms: Option<i64>, now_ms: i64) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.version == read_version {
            guard.hint = Some(HintEntry {
                due_at_ms: due_at_ms.unwrap_or(i64::MAX),
                checked_at_ms: now_ms,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{DUE_HINT_MAX_AGE_MS, DueHint};

    #[test]
    fn fresh_hint_is_not_idle_until_recorded() {
        let hint = DueHint::new();
        assert!(!hint.is_idle(1_000));
    }

    #[test]
    fn record_marks_idle_until_due_at_ms() {
        let hint = DueHint::new();
        let ver = hint.version();
        hint.record(ver, Some(5_000), 1_000);
        assert!(hint.is_idle(1_000));
        assert!(hint.is_idle(4_999));
        assert!(!hint.is_idle(5_000));
        assert!(!hint.is_idle(5_001));
    }

    #[test]
    fn record_none_means_idle_until_max_age_or_invalidate() {
        let hint = DueHint::new();
        let ver = hint.version();
        hint.record(ver, None, 1_000);
        assert!(hint.is_idle(1_000 + DUE_HINT_MAX_AGE_MS - 1));
        assert!(!hint.is_idle(1_000 + DUE_HINT_MAX_AGE_MS));
    }

    #[test]
    fn invalidate_clears_hint_and_rejects_stale_record() {
        let hint = DueHint::new();
        let stale_ver = hint.version();
        hint.invalidate();
        assert_ne!(hint.version(), stale_ver);
        hint.record(stale_ver, Some(999_999), 1_000);
        assert!(!hint.is_idle(1_000));

        let fresh_ver = hint.version();
        hint.record(fresh_ver, Some(999_999), 1_000);
        assert!(hint.is_idle(1_000));
        hint.invalidate();
        assert!(!hint.is_idle(1_000));
    }

    #[test]
    fn backward_clock_jump_fails_open() {
        let hint = DueHint::new();
        let ver = hint.version();
        hint.record(ver, Some(50_000), 10_000);
        assert!(hint.is_idle(10_000));
        assert!(!hint.is_idle(9_999));
    }
}
