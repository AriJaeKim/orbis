//! Health report evaluation, table renderer, and RFC 8259 JSON renderer.

use super::probes::{
    bytes_to_mb, eval_connected_providers, eval_daemon_rss, eval_idle_cpu, eval_rag_index,
    eval_schedule_store, eval_tailscale_serve, normalize_non_negative_f64,
    normalize_providers, sanitize_cell,
};
use super::*;
use std::fmt::Write as _;

/// Structured health report produced for `fw-daemon --doctor`.
#[derive(Debug, Clone, PartialEq)]
pub struct HeadlessDoctorReport {
    pub schema: &'static str,
    pub overall: OverallHealth,
    pub summary: ReportSummary,
    pub targets: HeadlessDoctorTargets,
    pub metrics: HeadlessDoctorMetrics,
    pub checks: Vec<CheckResult>,
}

impl HeadlessDoctorReport {
    /// Evaluates a probe snapshot against [`HeadlessDoctorTargets::default`].
    pub fn evaluate(probe: &HeadlessDoctorProbe) -> Self {
        Self::evaluate_with_targets(probe, HeadlessDoctorTargets::default())
    }

    /// Evaluates a probe snapshot against explicit target thresholds.
    pub fn evaluate_with_targets(
        probe: &HeadlessDoctorProbe,
        targets: HeadlessDoctorTargets,
    ) -> Self {
        let targets = targets.sanitized();
        let daemon_rss_bytes = probe.daemon_rss_bytes;
        let daemon_rss_mb = daemon_rss_bytes.map(bytes_to_mb);
        let idle_cpu_pct = normalize_non_negative_f64(probe.idle_cpu_pct);
        let tailscale_serve = probe.tailscale_serve.normalized();
        let connected_providers = probe
            .connected_providers
            .as_deref()
            .map(normalize_providers);
        let schedule_store = probe.schedule_store.normalized();
        let rag_index = probe.rag_index;

        let checks = vec![
            eval_daemon_rss(daemon_rss_bytes, targets.rss_target_bytes),
            eval_idle_cpu(idle_cpu_pct, targets.idle_cpu_target_pct),
            eval_tailscale_serve(&tailscale_serve),
            eval_connected_providers(connected_providers.as_deref()),
            eval_schedule_store(&schedule_store),
            eval_rag_index(rag_index, targets.rag_index_max_bytes),
        ];

        let mut summary = ReportSummary::default();
        for check in &checks {
            match check.status {
                CheckStatus::Pass => summary.pass += 1,
                CheckStatus::Warn => summary.warn += 1,
                CheckStatus::Fail => summary.fail += 1,
                CheckStatus::Unknown => summary.unknown += 1,
            }
        }

        let overall = if summary.fail > 0 {
            OverallHealth::Unhealthy
        } else if summary.unknown == summary.total() {
            OverallHealth::Unknown
        } else if summary.warn > 0 || summary.unknown > 0 {
            OverallHealth::Degraded
        } else {
            OverallHealth::Healthy
        };

        Self {
            schema: SCHEMA_VERSION,
            overall,
            summary,
            targets,
            metrics: HeadlessDoctorMetrics {
                daemon_rss_bytes,
                daemon_rss_mb,
                idle_cpu_pct,
                tailscale_serve,
                connected_providers,
                schedule_store,
                rag_index,
            },
            checks,
        }
    }

    /// Looks up a single evaluated check by its [`CheckId`].
    pub fn check(&self, id: CheckId) -> Option<&CheckResult> {
        self.checks.iter().find(|check| check.id == id)
    }

    /// Returns `true` only when every check passed with zero warnings, failures, or unknowns.
    pub const fn is_healthy(&self) -> bool {
        matches!(self.overall, OverallHealth::Healthy)
    }

    /// Returns `true` when at least one check failed.
    pub const fn has_failures(&self) -> bool {
        self.summary.fail > 0
    }

    /// Returns `true` when at least one probe was unread (`unknown`).
    pub const fn has_unknowns(&self) -> bool {
        self.summary.unknown > 0
    }

    /// Renders the health report as a deterministic, aligned plain-text table.
    pub fn render_table(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "Fleet Watch Headless Doctor ({})", self.schema);
        let _ = writeln!(
            out,
            "Overall: {} ({} pass, {} warn, {} fail, {} unknown)",
            self.overall.as_upper(),
            self.summary.pass,
            self.summary.warn,
            self.summary.fail,
            self.summary.unknown,
        );
        out.push('\n');

        let headers = ["CHECK", "STATUS", "OBSERVED", "TARGET", "DETAIL"];
        let rows: Vec<[String; 5]> = self
            .checks
            .iter()
            .map(|check| {
                [
                    check.id.label().to_owned(),
                    check.status.as_upper().to_owned(),
                    sanitize_cell(&check.observed),
                    sanitize_cell(&check.target),
                    sanitize_cell(&check.detail),
                ]
            })
            .collect();

        let mut widths = [
            headers[0].chars().count(),
            headers[1].chars().count(),
            headers[2].chars().count(),
            headers[3].chars().count(),
        ];
        for row in &rows {
            for (idx, width) in widths.iter_mut().enumerate() {
                *width = (*width).max(row[idx].chars().count());
            }
        }

        let detail_width = rows
            .iter()
            .map(|row| row[4].chars().count())
            .fold(headers[4].chars().count(), usize::max);

        write_table_row(
            &mut out,
            &[headers[0], headers[1], headers[2], headers[3], headers[4]],
            &widths,
        );
        let sep_0 = "-".repeat(widths[0]);
        let sep_1 = "-".repeat(widths[1]);
        let sep_2 = "-".repeat(widths[2]);
        let sep_3 = "-".repeat(widths[3]);
        let sep_4 = "-".repeat(detail_width);
        write_table_row(&mut out, &[&sep_0, &sep_1, &sep_2, &sep_3, &sep_4], &widths);

        for row in &rows {
            write_table_row(
                &mut out,
                &[&row[0], &row[1], &row[2], &row[3], &row[4]],
                &widths,
            );
        }

        out
    }

    /// Renders the health report as deterministic, pretty-printed RFC 8259 JSON.
    ///
    /// Every unread probe metric is serialized explicitly as `"unknown"` (never `0`).
    pub fn render_json(&self) -> String {
        let mut out = String::new();
        out.push_str("{\n");

        out.push_str("  \"schema\": ");
        push_json_string(&mut out, self.schema);
        out.push_str(",\n");

        out.push_str("  \"overall\": ");
        push_json_string(&mut out, self.overall.as_str());
        out.push_str(",\n");

        out.push_str("  \"summary\": {\n");
        let _ = writeln!(out, "    \"pass\": {},", self.summary.pass);
        let _ = writeln!(out, "    \"warn\": {},", self.summary.warn);
        let _ = writeln!(out, "    \"fail\": {},", self.summary.fail);
        let _ = writeln!(out, "    \"unknown\": {}", self.summary.unknown);
        out.push_str("  },\n");

        out.push_str("  \"targets\": {\n");
        let _ = writeln!(
            out,
            "    \"daemon_rss_bytes\": {},",
            self.targets.rss_target_bytes
        );
        out.push_str("    \"daemon_rss_mb\": ");
        push_json_f64(&mut out, self.targets.rss_target_mb());
        out.push_str(",\n");
        out.push_str("    \"idle_cpu_pct\": ");
        push_json_f64(&mut out, self.targets.idle_cpu_target_pct);
        out.push_str(",\n");
        out.push_str("    \"rag_index_max_bytes\": ");
        match self.targets.rag_index_max_bytes {
            Some(bytes) => {
                let _ = write!(out, "{bytes}");
            }
            None => out.push_str("null"),
        }
        out.push_str("\n  },\n");

        out.push_str("  \"metrics\": {\n");
        out.push_str("    \"daemon_rss_bytes\": ");
        push_json_opt_u64_or_unknown(&mut out, self.metrics.daemon_rss_bytes);
        out.push_str(",\n");

        out.push_str("    \"daemon_rss_mb\": ");
        push_json_opt_f64_or_unknown(&mut out, self.metrics.daemon_rss_mb);
        out.push_str(",\n");

        out.push_str("    \"idle_cpu_pct\": ");
        push_json_opt_f64_or_unknown(&mut out, self.metrics.idle_cpu_pct);
        out.push_str(",\n");

        out.push_str("    \"tailscale_serve\": {\n");
        out.push_str("      \"state\": ");
        push_json_string(&mut out, self.metrics.tailscale_serve.state_str());
        match &self.metrics.tailscale_serve {
            TailscaleServeProbe::Active { endpoint } => {
                out.push_str(",\n      \"endpoint\": ");
                match endpoint {
                    Some(ep) => push_json_string(&mut out, ep),
                    None => push_json_string(&mut out, UNKNOWN_LABEL),
                }
            }
            TailscaleServeProbe::Unreachable { reason: Some(r) } => {
                out.push_str(",\n      \"reason\": ");
                push_json_string(&mut out, r);
            }
            TailscaleServeProbe::Unknown
            | TailscaleServeProbe::Disabled
            | TailscaleServeProbe::Unreachable { reason: None } => {}
        }
        out.push_str("\n    },\n");

        out.push_str("    \"connected_providers\": {\n");
        match &self.metrics.connected_providers {
            Some(providers) => {
                let _ = writeln!(out, "      \"count\": {},", providers.len());
                out.push_str("      \"providers\": [");
                for (idx, provider) in providers.iter().enumerate() {
                    if idx > 0 {
                        out.push_str(", ");
                    }
                    push_json_string(&mut out, provider);
                }
                out.push_str("]\n");
            }
            None => {
                out.push_str("      \"count\": ");
                push_json_string(&mut out, UNKNOWN_LABEL);
                out.push_str(",\n      \"providers\": ");
                push_json_string(&mut out, UNKNOWN_LABEL);
                out.push('\n');
            }
        }
        out.push_str("    },\n");

        out.push_str("    \"schedule_store\": {\n");
        out.push_str("      \"state\": ");
        push_json_string(&mut out, self.metrics.schedule_store.state_str());
        out.push_str(",\n      \"job_count\": ");
        match self.metrics.schedule_store.job_count() {
            Some(count) => {
                let _ = write!(out, "{count}");
            }
            None => push_json_string(&mut out, UNKNOWN_LABEL),
        }
        if let ScheduleStoreProbe::Corrupt { reason: Some(r) } = &self.metrics.schedule_store {
            out.push_str(",\n      \"reason\": ");
            push_json_string(&mut out, r);
        }
        out.push_str("\n    },\n");

        out.push_str("    \"rag_index\": {\n");
        out.push_str("      \"size_bytes\": ");
        push_json_opt_u64_or_unknown(&mut out, self.metrics.rag_index.size_bytes);
        out.push_str(",\n      \"file_count\": ");
        push_json_opt_u64_or_unknown(&mut out, self.metrics.rag_index.file_count);
        out.push_str(",\n      \"chunk_count\": ");
        push_json_opt_u64_or_unknown(&mut out, self.metrics.rag_index.chunk_count);
        out.push_str("\n    }\n");
        out.push_str("  },\n");

        out.push_str("  \"checks\": [\n");
        for (idx, check) in self.checks.iter().enumerate() {
            out.push_str("    {\n");
            out.push_str("      \"id\": ");
            push_json_string(&mut out, check.id.as_str());
            out.push_str(",\n      \"label\": ");
            push_json_string(&mut out, check.id.label());
            out.push_str(",\n      \"status\": ");
            push_json_string(&mut out, check.status.as_str());
            out.push_str(",\n      \"observed\": ");
            push_json_string(&mut out, &check.observed);
            out.push_str(",\n      \"target\": ");
            push_json_string(&mut out, &check.target);
            out.push_str(",\n      \"detail\": ");
            push_json_string(&mut out, &check.detail);
            out.push_str("\n    }");
            if idx + 1 < self.checks.len() {
                out.push(',');
            }
            out.push('\n');
        }
        out.push_str("  ]\n");
        out.push_str("}\n");
        out
    }
}

impl fmt::Display for HeadlessDoctorReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.render_table())
    }
}

fn write_table_row(out: &mut String, cols: &[&str; 5], widths: &[usize; 4]) {
    for idx in 0..4 {
        out.push_str(cols[idx]);
        let pad = widths[idx].saturating_sub(cols[idx].chars().count());
        for _ in 0..pad {
            out.push(' ');
        }
        out.push_str("  ");
    }
    out.push_str(cols[4]);
    out.push('\n');
}

fn push_json_opt_u64_or_unknown(out: &mut String, value: Option<u64>) {
    match value {
        Some(n) => {
            let _ = write!(out, "{n}");
        }
        None => push_json_string(out, UNKNOWN_LABEL),
    }
}

fn push_json_opt_f64_or_unknown(out: &mut String, value: Option<f64>) {
    match value.filter(|v| v.is_finite()) {
        Some(v) => push_json_f64(out, v),
        None => push_json_string(out, UNKNOWN_LABEL),
    }
}

fn push_json_f64(out: &mut String, value: f64) {
    let canonical = if value == 0.0 { 0.0 } else { value };
    let mut rendered = format!("{canonical}");
    if !rendered.contains('.') {
        rendered.push_str(".0");
    }
    out.push_str(&rendered);
}

pub(super) fn push_json_string(out: &mut String, value: &str) {
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}
