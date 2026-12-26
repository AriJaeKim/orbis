//! Bounded diagnostics for the daemon log and recurring stderr warnings.

use crate::ports::{redaction::redact_text, summary::truncate_utf8_str};
use std::{
    fmt::Display,
    sync::Mutex,
    time::{Duration, Instant},
};

// Reserve one byte for the terminating newline.
pub(crate) const MAX_LINE_BYTES: usize = 4096;
const COOLDOWN: Duration = Duration::from_secs(60);

pub(crate) fn log_line(text: &str) -> String {
    let text = redact_text(text);
    let truncated = text.len() >= MAX_LINE_BYTES;
    let prefix = if truncated {
        truncate_utf8_str(&text, MAX_LINE_BYTES - 1 - "...".len())
    } else {
        &text
    };
    let mut line = prefix.replace(
        |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'),
        " ",
    );
    if truncated {
        line.push_str("...");
    }
    line
}

/// One slot per operation, never keyed by error text, paths or request IDs.
#[derive(Debug, Default)]
pub(crate) struct LogThrottle(Mutex<Window>);

#[derive(Debug, Default)]
struct Window {
    last: Option<Instant>,
    suppressed: u64,
}

impl LogThrottle {
    /// A successful observation ends the outage even inside the cooldown.
    pub(crate) fn report(&self, context: impl Display, error: Option<impl Display>) {
        if let Some(line) = self.line_at(Instant::now(), context, error) {
            eprintln!("{line}");
        }
    }

    #[cfg(test)]
    pub(crate) fn suppressed(&self) -> u64 {
        self.0.lock().unwrap().suppressed
    }

    fn line_at(
        &self,
        now: Instant,
        context: impl Display,
        error: Option<impl Display>,
    ) -> Option<String> {
        let mut window = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if error.is_some() {
            if window
                .last
                .is_some_and(|last| now.saturating_duration_since(last) < COOLDOWN)
            {
                window.suppressed = window.suppressed.saturating_add(1);
                return None;
            }
            window.last = Some(now);
        } else {
            window.last = None;
            if window.suppressed == 0 {
                return None;
            }
        }
        let suppressed = std::mem::take(&mut window.suppressed);
        drop(window);
        let message = match error {
            Some(err) => format!("{context}: {err}"),
            None => format!("{context} recovered"),
        };
        Some(if suppressed > 0 {
            log_line(&format!("(suppressed {suppressed}) {message}"))
        } else {
            log_line(&message)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cooldown_counts_changing_details_without_extending_the_window() {
        let log = LogThrottle::default();
        let start = Instant::now();
        assert_eq!(
            log.line_at(start, "poll", Some("busy")).as_deref(),
            Some("poll: busy")
        );
        for n in 1..=100 {
            assert_eq!(log.line_at(start + COOLDOWN / 2, "poll", Some(n)), None);
        }
        assert_eq!(
            log.line_at(start + COOLDOWN, "poll", Some("busy"))
                .as_deref(),
            Some("(suppressed 100) poll: busy")
        );
        assert_eq!(
            log.line_at(start + 2 * COOLDOWN, "poll", Some("busy"))
                .as_deref(),
            Some("poll: busy")
        );
    }

    #[test]
    fn recovery_reports_pending_repeats_once_and_rearms_immediately() {
        let log = LogThrottle::default();
        let now = Instant::now();
        let observe = |error: Option<&str>| log.line_at(now, "refresh", error);
        assert!(observe(None).is_none());
        assert!(observe(Some("bad")).is_some());
        assert!(observe(Some("bad")).is_none());
        assert_eq!(
            observe(None).as_deref(),
            Some("(suppressed 1) refresh recovered")
        );
        assert!(observe(None).is_none());
        assert_eq!(observe(Some("bad")).as_deref(), Some("refresh: bad"));
    }
}
