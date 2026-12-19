#![forbid(unsafe_code)]

//! Quota and hold check applied before a restart continuation is scheduled.
//!
//! Reads only the daemon's own `status.json` and toggle store. It never
//! raises the cap for a burn mode: a continuation is unattended work.

use crate::storage::read;
use serde_json::{Value, json};
use std::{io, path::Path};

/// A continuation is not scheduled at or above this share of any quota window.
pub(super) const CONTINUATION_HARD_CAP_PCT: f64 = 85.0;
const MAX_STATUS_BYTES: usize = 4 * 1024 * 1024;
const QUOTA_WINDOWS: [&str; 5] = ["five_hour", "weekly", "seven_day", "primary", "secondary"];

/// Outcome of the check for one provider.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Gate {
    /// Why the continuation must not be scheduled. `None` allows it.
    pub(super) blocked: Option<&'static str>,
    /// Highest quota reading seen for the provider. `None` means unknown.
    pub(super) quota_pct: Option<f64>,
}

pub(super) const HELD_NOTE: &str = "The daemon stopped during the previous turn. It was not continued because the provider is on hold or at its quota cap.";

fn highest_quota_pct(status: &Value, provider: &str) -> Option<f64> {
    std::iter::once(provider)
        .chain(crate::web_host_routes::provider_name_aliases(provider).iter().copied())
        .flat_map(|name| QUOTA_WINDOWS.iter().map(move |window| (name, *window)))
        .filter_map(|(name, window)| status["meters"][name][window]["pct"].as_f64())
        .filter(|pct| pct.is_finite())
        .reduce(f64::max)
}

pub(super) fn evaluate(state_dir: &Path, provider: &str) -> Gate {
    let provider = provider.trim().to_ascii_lowercase();
    let status = match read(&state_dir.join("status.json"), MAX_STATUS_BYTES) {
        // Present but not a JSON object: the hold state cannot be established either.
        Ok(raw) => match serde_json::from_slice::<Value>(&raw) {
            Ok(status) if status.is_object() => status,
            _ => return Gate { blocked: Some("hold_state_unreadable"), quota_pct: None },
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => Value::Null,
        // Present but unreadable: the hold state cannot be established.
        Err(_) => return Gate { blocked: Some("hold_state_unreadable"), quota_pct: None },
    };
    let Ok(toggles) = crate::toggles::ToggleStore::new(state_dir).load() else {
        return Gate { blocked: Some("hold_state_unreadable"), quota_pct: None };
    };
    let quota_pct = highest_quota_pct(&status, &provider);
    let mut modes = json!({"provider_pacing_modes": status["provider_pacing_modes"]});
    crate::runtime::overlay_persisted_pacing_modes(&mut modes, &Value::Null, Some(&toggles));
    let held = crate::web_host_routes::held_with_modes(
        &status,
        &Value::Null,
        Some(&toggles),
        &provider,
        &modes,
    );
    let blocked = if held {
        Some("provider_hold")
    } else if quota_pct.is_some_and(|pct| pct >= CONTINUATION_HARD_CAP_PCT) {
        Some("quota_cap")
    } else {
        None
    };
    Gate { blocked, quota_pct }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gate(status: Option<Value>, provider: &str) -> Gate {
        let dir = crate::storage::tests::temp_root("continuation-gate");
        if let Some(status) = status {
            std::fs::write(dir.join("status.json"), status.to_string()).unwrap();
        }
        evaluate(&dir, provider)
    }

    #[test]
    fn no_evidence_allows_and_reports_unknown() {
        assert_eq!(gate(None, "claude"), Gate { blocked: None, quota_pct: None });
    }

    #[test]
    fn corrupt_status_file_blocks_instead_of_reading_as_no_hold() {
        for corrupt in [
            &b"{\"meters\":"[..],
            b"",
            b"\xff\xfe",
            b"null",
            b"[]",
            b"123",
            b"\"str\"",
        ] {
            let dir = crate::storage::tests::temp_root("continuation-gate-corrupt");
            std::fs::write(dir.join("status.json"), corrupt).unwrap();
            let expected = Gate { blocked: Some("hold_state_unreadable"), quota_pct: None };
            assert_eq!(evaluate(&dir, "claude"), expected);
        }
    }

    #[test]
    fn cap_is_inclusive_and_reads_aliases() {
        let below = gate(Some(json!({"meters":{"claude":{"weekly":{"pct":84.9}}}})), "claude");
        assert_eq!(below, Gate { blocked: None, quota_pct: Some(84.9) });
        let at = gate(Some(json!({"meters":{"anthropic":{"five_hour":{"pct":85.0}}}})), "Claude");
        assert_eq!(at, Gate { blocked: Some("quota_cap"), quota_pct: Some(85.0) });
        let other = gate(Some(json!({"meters":{"codex":{"weekly":{"pct":99.0}}}})), "claude");
        assert_eq!(other.blocked, None);
    }

    #[test]
    fn burn_mode_does_not_raise_the_cap() {
        let status = json!({
            "provider_pacing_modes": {"codex": "burn"},
            "meters": {"codex": {"weekly": {"pct": 90.0}}}
        });
        assert_eq!(gate(Some(status), "codex").blocked, Some("quota_cap"));
    }

    #[test]
    fn explicit_hold_blocks_below_the_cap() {
        let mode = json!({"provider_pacing_modes":{"gemini":"hold"},"meters":{"gemini":{"weekly":{"pct":1.0}}}});
        assert_eq!(gate(Some(mode), "antigravity").blocked, Some("provider_hold"));
        let meter = json!({"meters":{"claude":{"hold":true}}});
        assert_eq!(gate(Some(meter), "claude").blocked, Some("provider_hold"));
    }
}
