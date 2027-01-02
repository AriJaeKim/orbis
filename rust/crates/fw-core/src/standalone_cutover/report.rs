use super::{CheckId, CheckReport, CutoverBlocker, CutoverVerdict};

/// Full fail-closed readiness report for standalone zero-T3 cutover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StandaloneCutoverReport {
    pub schema_version: u32,
    pub verdict: CutoverVerdict,
    pub can_disable_t3: bool,
    pub checks: Vec<CheckReport>,
    pub blockers: Vec<CutoverBlocker>,
    pub unknown_probe_count: usize,
    pub failed_check_count: usize,
    pub passed_check_count: usize,
}

impl StandaloneCutoverReport {
    /// Returns `true` only when every prerequisite passed with zero blockers
    /// and zero unread probes.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.can_disable_t3
            && self.verdict == CutoverVerdict::Ready
            && self.blockers.is_empty()
            && self.unknown_probe_count == 0
            && self.failed_check_count == 0
            && self.passed_check_count == self.checks.len()
    }

    /// Looks up one prerequisite check report by [`CheckId`].
    #[must_use]
    pub fn check(&self, id: CheckId) -> Option<&CheckReport> {
        self.checks.iter().find(|check| check.id == id)
    }

    /// Returns all blockers belonging to the given [`CheckId`].
    #[must_use]
    pub fn blockers_for(&self, id: CheckId) -> Vec<&CutoverBlocker> {
        self.blockers
            .iter()
            .filter(|blocker| blocker.check == id)
            .collect()
    }

    /// Renders a deterministic, human-readable readiness checklist.
    #[must_use]
    pub fn render_checklist(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "Standalone Zero-T3 Cutover: verdict={} can_disable_t3={} passed={}/{} failed={} unknown_probes={}\n",
            self.verdict,
            self.can_disable_t3,
            self.passed_check_count,
            self.checks.len(),
            self.failed_check_count,
            self.unknown_probe_count
        ));
        for check in &self.checks {
            out.push_str(&format!(
                "- [{}] {}: {}\n",
                check.status, check.id, check.summary
            ));
            for (key, value) in &check.metrics {
                out.push_str(&format!("    {key}={value}\n"));
            }
            for blocker in &check.blockers {
                match &blocker.subject {
                    Some(subject) => out.push_str(&format!(
                        "    blocker[{}|{}|{}]: {}\n",
                        blocker.kind, blocker.code, subject, blocker.message
                    )),
                    None => out.push_str(&format!(
                        "    blocker[{}|{}]: {}\n",
                        blocker.kind, blocker.code, blocker.message
                    )),
                }
            }
        }
        out
    }

    /// Serializes this report to deterministic JSON using pure `std` Rust.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut out = String::new();
        out.push('{');
        out.push_str(&format!("\"schema_version\":{},", self.schema_version));
        out.push_str("\"verdict\":");
        push_json_str(&mut out, self.verdict.as_str());
        out.push_str(&format!(",\"can_disable_t3\":{},", self.can_disable_t3));
        out.push_str(&format!(
            "\"unknown_probe_count\":{},\"failed_check_count\":{},\"passed_check_count\":{},",
            self.unknown_probe_count, self.failed_check_count, self.passed_check_count
        ));
        out.push_str("\"checks\":[");
        for (idx, check) in self.checks.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            out.push('{');
            out.push_str("\"id\":");
            push_json_str(&mut out, check.id.as_str());
            out.push_str(",\"status\":");
            push_json_str(&mut out, check.status.as_str());
            out.push_str(",\"summary\":");
            push_json_str(&mut out, &check.summary);
            out.push_str(",\"metrics\":{");
            for (m_idx, (k, v)) in check.metrics.iter().enumerate() {
                if m_idx > 0 {
                    out.push(',');
                }
                push_json_str(&mut out, k);
                out.push(':');
                push_json_str(&mut out, v);
            }
            out.push_str("},\"blockers\":[");
            push_blockers_json(&mut out, &check.blockers);
            out.push_str("]}");
        }
        out.push_str("],\"blockers\":[");
        push_blockers_json(&mut out, &self.blockers);
        out.push_str("]}");
        out
    }
}

fn push_blockers_json(out: &mut String, blockers: &[CutoverBlocker]) {
    for (idx, b) in blockers.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push('{');
        out.push_str("\"check\":");
        push_json_str(out, b.check.as_str());
        out.push_str(",\"code\":");
        push_json_str(out, b.code);
        out.push_str(",\"kind\":");
        push_json_str(out, b.kind.as_str());
        out.push_str(",\"subject\":");
        match &b.subject {
            Some(subject) => push_json_str(out, subject),
            None => out.push_str("null"),
        }
        out.push_str(",\"message\":");
        push_json_str(out, &b.message);
        out.push('}');
    }
}

fn push_json_str(out: &mut String, text: &str) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}
