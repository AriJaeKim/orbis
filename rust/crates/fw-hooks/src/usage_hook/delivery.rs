//! Keep instructions separate from ordinary text through fitting and delivery.
use super::*;
use crate::turn_budget::{self, Budget, Source};

pub(super) fn critical(line: &str) -> bool {
    let upper = line.to_ascii_uppercase();
    upper.split(|c: char| !c.is_ascii_alphanumeric()).any(|s| {
        matches!(
            s,
            "ESTOP"
                | "HOLD"
                | "STOP"
                | "CRITICAL"
                | "SAFETY"
                | "TASKSTOP"
                | "WARN"
                | "WARNING"
                | "HARDSTOP"
                | "HARDCAP"
        )
    }) || upper.contains("HARD CAP")
        || upper.contains("HARD-CAP")
        || upper.contains("HARD_CAP")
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
            .filter(|x| (0.0..=100.0).contains(x))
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
        } else if critical(tag) && !raw.to_ascii_uppercase().contains(&tag.to_ascii_uppercase()) {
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
    /// True only for a complete, flushed delivery. A partial advisory must not
    /// advance an event cursor or suppress the full text on the next attempt.
    pub fn deliver(
        &mut self,
        skill: &Path,
        cfg: &InjectConfig,
        alerts: &[String],
        nominal: Option<&str>,
        other: &str,
    ) -> bool {
        let event = self.event["hook_event_name"]
            .as_str()
            .unwrap_or("UserPromptSubmit");
        let mut budget = match event {
            "SessionStart" => Budget::open(skill, self.event, Source::Start),
            "UserPromptSubmit" => Budget::open(skill, self.event, Source::Usage),
            _ => None,
        };
        let mut protected = alerts.join("\n");
        if let Some(b) = &mut budget {
            b.protect(encode(self.wire, event, cfg.compact, &protected).len());
        }
        let limit = if event == "PostToolUse" {
            usize::MAX
        } else {
            turn_budget::usage_limit(budget.as_ref())
        };
        let encode = |text: &str| encode(self.wire, event, cfg.compact, text);
        if let Some(pace) = nominal {
            let combined = if protected.is_empty() {
                pace.to_owned()
            } else {
                format!("{protected}\n{pace}")
            };
            if encode(&combined).len() <= limit {
                protected = combined;
            }
        }
        let (line, complete) = if encode(&protected).len() > limit {
            // A single malformed record can exceed even the entire protocol.
            // Keep the stop effective and leave the cursor unacknowledged.
            (encode("ESTOP / HOLD: stop work. Check daemon/status.json and daemon/events.jsonl for full safety notices."), false)
        } else if !other.is_empty() {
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
            let (line, full) =
                turn_budget::fit_suffix(&spilled, max, limit, |suffix| encode(&join(suffix)));
            (line, full && spilled == other)
        } else {
            (encode(&protected), true)
        };
        turn_budget::write_usage(budget, &mut self.writer, &line) && complete
    }
}
