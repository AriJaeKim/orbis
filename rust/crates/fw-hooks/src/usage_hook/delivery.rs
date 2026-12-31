//! Keep instructions separate from ordinary text through fitting and delivery.
use super::*;
use crate::turn_budget::{self, Budget, Source};

fn directive(line: &str, tag: &str) -> bool {
    line.split(|c: char| !c.is_ascii_alphanumeric())
        .any(|s| s.eq_ignore_ascii_case(tag))
}

pub(super) fn critical(line: &str) -> bool {
    hard(line) || directive(line, "WARN") || directive(line, "WARNING")
}

pub(super) fn hard(line: &str) -> bool {
    let upper = line.to_ascii_uppercase();
    upper.split(|c: char| !c.is_ascii_alphanumeric()).any(|s| {
        matches!(
            s,
            "ESTOP" | "HOLD" | "STOP" | "CRITICAL" | "SAFETY" | "TASKSTOP" | "HARDSTOP" | "HARDCAP"
        )
    }) || upper.contains("HARD CAP")
        || upper.contains("HARD-CAP")
        || upper.contains("HARD_CAP")
}

pub(super) fn warning(line: &str) -> bool {
    let line = line.strip_prefix("stale: ").unwrap_or(line);
    let line = line.strip_prefix("usage daemon error: ").unwrap_or(line);
    line.split(|c: char| !c.is_ascii_alphanumeric())
        .find(|s| !s.is_empty() && !matches!(*s, "USAGE" | "SESSION" | "WEEKLY" | "PACE"))
        .is_some_and(|s| s.eq_ignore_ascii_case("warn") || s.eq_ignore_ascii_case("warning"))
}

pub(super) fn emergency(hard_stop: bool) -> &'static str {
    if hard_stop {
        "ESTOP / HOLD: check daemon/status.json and daemon/events.jsonl."
    } else {
        "WARN: check daemon/status.json and daemon/events.jsonl."
    }
}

fn percent_after(line: &str, label: &str) -> Option<f64> {
    let field = line.split_once(label)?.1.split('|').next()?;
    let before = field.split_once('%')?.0;
    before
        .rsplit(|c: char| !c.is_ascii_digit() && c != '.')
        .next()?
        .parse()
        .ok()
}

pub(super) fn pace(st: &Map<String, Value>, stale: bool) -> Option<(String, bool)> {
    let raw = st
        .get("pace_line")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let level = st.get("level").and_then(Value::as_str).unwrap_or_default();
    let pct = |key: &str, labels: &[&str]| {
        number(st.get(key), Some(0.0))
            .or_else(|| labels.iter().find_map(|label| percent_after(raw, label)))
            .filter(|x| x.is_finite() && *x >= 0.0)
    };
    let week = pct("weekly_pct", &["weekly ~", "weekly ", "wk "]);
    let session = pct("session_pct", &["session (5h)", "5h ", "session "]);
    let elapsed = pct("weekly_elapsed_pct", &["even-pace ceiling ", "even "]);
    let escalation = critical(raw)
        || critical(level)
        || st.get("estop") == Some(&Value::Bool(true))
        || st.get("hold") == Some(&Value::Bool(true));
    let prefix = if stale { "stale: " } else { "" };
    if escalation {
        let tag = if st.get("estop") == Some(&Value::Bool(true)) {
            "ESTOP"
        } else if st.get("hold") == Some(&Value::Bool(true)) {
            "HOLD"
        } else {
            level
        };
        let details = if raw.is_empty() {
            let action = if tag.eq_ignore_ascii_case("HOLD") {
                "launch no new work until reset"
            } else if tag.eq_ignore_ascii_case("WARN") || tag.eq_ignore_ascii_case("WARNING") {
                "check quota and slow down"
            } else {
                "stop work and check quota before resuming"
            };
            format!("{tag}: {action}")
        } else if critical(tag) && !directive(raw, tag) {
            format!("{tag}: {raw}")
        } else {
            raw.to_owned()
        };
        return Some((format!("{prefix}{details}"), true));
    }
    if raw.is_empty() && session.is_none() && week.is_none() {
        return None;
    }
    let text = if session.is_none() && week.is_none()
        || (raw.contains('%') && raw.len() <= 48 && !raw.contains(['\n', '\r']))
    {
        raw.split_whitespace().collect::<Vec<_>>().join(" ")
    } else {
        let show = |x: Option<f64>| x.map_or_else(|| "?".into(), |p| format!("{p:.1}%"));
        let mut line = format!("PACE 5h {} wk {}", show(session), show(week));
        if let Some(e) = elapsed {
            line.push_str(&format!(" even {e:.1}%"));
        } else if raw.contains("OVER") {
            line.push_str(" OVER");
        } else if raw.contains("UNDER") {
            line.push_str(" UNDER");
        }
        line
    };
    Some((inject::cap_utf8(&format!("{prefix}{text}"), 64), false))
}

pub(super) fn encode(wire: crate::event::Wire, event: &str, compact: bool, text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let doc =
        wire.reply(json!({"hookSpecificOutput":{"hookEventName":event,"additionalContext":text}}));
    // Keep non-ASCII scalars on the wire instead of expanding one emoji
    // into twelve bytes of UTF-16 escape sequences.
    let mut line = if !text.is_ascii() {
        doc.to_string()
    } else if compact {
        to_python_json_compact(&doc)
    } else {
        to_python_json(&doc)
    };
    line.push('\n');
    line
}

pub(super) struct Output<'a> {
    pub event: &'a Value,
    pub wire: crate::event::Wire,
    pub writer: &'a mut dyn Write,
}

impl Output<'_> {
    pub(super) fn event_name(&self) -> &str {
        self.event["hook_event_name"]
            .as_str()
            .unwrap_or("UserPromptSubmit")
    }

    pub(super) fn budget(&self, skill: &Path) -> Option<Budget> {
        match self.event_name() {
            "SessionStart" => Budget::open(skill, self.event, Source::Start),
            "UserPromptSubmit" => Budget::open(skill, self.event, Source::Usage),
            _ => None,
        }
    }

    pub(super) fn limit(&self, budget: Option<&Budget>) -> usize {
        match budget {
            Some(b) => b.limit(),
            None if self.event_name() == "PostToolUse" => inject::TURN_ONE_HOOK_BUDGET_BYTES,
            None => 0,
        }
    }

    /// Return whether nominal pacing fit. None leaves safety and cursor state
    /// pending. Ordinary suffixes are best effort once the writer flushes.
    pub fn deliver(
        &mut self,
        skill: &Path,
        cfg: &InjectConfig,
        budget: Option<Budget>,
        alerts: &[String],
        nominal: Option<&str>,
        other: &str,
    ) -> Option<bool> {
        let limit = self.limit(budget.as_ref());
        let mut protected = alerts.join("\n");
        let event = self.event_name().to_owned();
        let encode = |text: &str| encode(self.wire, &event, cfg.compact, text);
        let emergency = || {
            encode(emergency(
                alerts.iter().any(|line| hard(line) && !warning(line)),
            ))
        };
        let mut pace_sent = false;
        if let Some(pace) = nominal {
            let combined = if protected.is_empty() {
                pace.to_owned()
            } else {
                format!("{protected}\n{pace}")
            };
            if encode(&combined).len() <= limit {
                protected = combined;
                pace_sent = true;
            }
        }
        let oversized = encode(&protected).len() > limit;
        let line = if oversized {
            // Retry status details if the current turn only fits a directive.
            emergency()
        } else if !other.is_empty() && limit > 0 {
            let spilled = crate::output_spill::spill_if_oversized(
                other,
                self.event["session_id"].as_str(),
                "usage_hook",
                &crate::output_spill::HookSpillConfig::load(Some(skill)),
                Some(skill),
            );
            let join = |suffix: &str| {
                if protected.is_empty() {
                    suffix.to_owned()
                } else if suffix.is_empty() {
                    protected.clone()
                } else {
                    format!("{protected}\n{suffix}")
                }
            };
            let max = cfg
                .max_bytes
                .saturating_sub(protected.len() + usize::from(!protected.is_empty()));
            turn_budget::fit_suffix(&spilled, max, limit, |suffix| encode(&join(suffix))).0
        } else {
            encode(&protected)
        };
        let written = match budget {
            Some(b) => b.try_write(&mut self.writer, &line),
            None if event == "PostToolUse" => Some(
                self.writer
                    .write_all(line.as_bytes())
                    .and_then(|()| self.writer.flush())
                    .is_ok(),
            ),
            None => None,
        };
        if written.is_none() && !alerts.is_empty() {
            // No budget transaction was possible. Only emit the severity-matched notice.
            let _ = self
                .writer
                .write_all(emergency().as_bytes())
                .and_then(|()| self.writer.flush());
        }
        (written == Some(true) && !oversized).then_some(pace_sent)
    }
}
