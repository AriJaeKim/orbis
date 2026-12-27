//! Opt-in projection of the existing redacted CI response. No extra GitHub calls.
use crate::ci_heal;
use fw_core::output_compactor::{CompactorConfig, compact_output_with};
use serde_json::{Value, json};

const MAX_DIAGNOSTIC_BYTES: usize = 2 * 1024;
// Leave room for the daemon schema version or the MCP availability flag.
const ENVELOPE_BYTES: usize = 64;

/// Spend the remaining budget only after reserving every run's classification and errors.
/// Measure serialized JSON including escaping, not just the UTF-8 size of each excerpt.
pub(crate) fn diagnostic_view(full: Value) -> Value {
    let runs = full["runs"]
        .as_array()
        .expect("ci_logs always returns runs");
    let mut view = json!({
        "id": full["id"], "source": full["source"], "view": "diagnostic",
        "expand": "Repeat ci_logs with the same id and view=full. Use run_id for a single run.",
        "omitted_runs": full.get("omitted_runs").and_then(Value::as_u64).unwrap_or(0),
        "omissions": "Raw logs omitted. Previews may be filtered, collapsed or clipped.",
        "runs": [],
    });
    let mut previews = Vec::new();
    let mut summaries = Vec::new();
    for run in runs {
        if run.get("error").is_some() {
            summaries.push(json!({"run_id":run["run_id"], "error":run["error"]}));
            continue;
        }
        let class = &run["classification"];
        let log = run["log"].as_str().unwrap_or_default();
        // Classifier locations refer to the sanitized tail, not the original workflow file.
        let lines: Vec<usize> = class["sanitized_excerpt"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| s.as_str()?.rsplit_once("matched_line=")?.1.parse().ok())
            .collect();
        previews.push((Some(summaries.len()), log));
        summaries.push(json!({
            "run_id":run["run_id"], "class":class["class"], "action":class["action"],
            "rule":class["matched_rule"], "sanitized_tail_lines":lines,
            "log_bytes":log.len(), "truncated":run["truncated"],
            "scan_truncated":class["truncated"], "filtered_lines":class["redacted_injection_lines"],
        }));
    }
    view["runs"] = Value::Array(summaries);
    if let Some(checks) = full["checks"].as_str() {
        view["action"] = json!("inspect_checks");
        view["checks_bytes"] = json!(checks.len());
        view["truncated"] = full["truncated"].clone();
        previews.push((None, checks));
    }
    let budget = MAX_DIAGNOSTIC_BYTES - ENVELOPE_BYTES;
    // Three fixed-vocabulary classifications fit today. Preserve the cap if the
    // upstream run limit or classification format grows.
    while view.to_string().len() > budget {
        if view["runs"].as_array_mut().and_then(Vec::pop).is_none() {
            return json!({"view":"diagnostic", "expand":view["expand"], "omissions":"metadata exceeds budget"});
        }
        view["omitted_runs"] = json!(view["omitted_runs"].as_u64().unwrap_or_default() + 1);
    }
    let count = view["runs"].as_array().unwrap().len();
    previews.retain(|(index, _)| index.is_none_or(|i| i < count));
    let remaining = budget.saturating_sub(view.to_string().len());
    let per_preview = remaining / previews.len().max(1);
    // Both targets are nonempty objects, so insertion includes a comma and key.
    let value_budget = per_preview.saturating_sub(r#","untrusted_preview":"#.len());
    for (index, log) in previews {
        // A checks table has no job/step prefix. Retain its first two columns.
        let cleaned = if index.is_none() {
            ci_heal::sanitize_untrusted_log(&log.replace('\t', " "))
        } else {
            ci_heal::sanitize_untrusted_log(log)
        };
        let excerpt = compact_output_with(
            &cleaned.lines.join("\n"),
            CompactorConfig {
                max_bytes: Some(value_budget.saturating_sub(2)),
                ..Default::default()
            },
        );
        let mut preview = excerpt.text;
        while !preview.is_empty() {
            let size = serde_json::to_string(&preview).expect("serialize preview string").len();
            if size <= value_budget {
                break;
            }
            // Shrink proportionally and round down to a UTF-8 boundary.
            let mut cut = preview.len() * value_budget / size;
            while !preview.is_char_boundary(cut) {
                cut -= 1;
            }
            preview.truncate(cut);
        }
        if !preview.is_empty() {
            let target = match index {
                Some(i) => &mut view["runs"][i],
                None => &mut view,
            };
            target["untrusted_preview"] = Value::String(preview);
        }
    }
    view
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ci_logs_diagnostic_budgets_all_runs_before_escaped_previews() {
        let log = format!(
            "{}{}",
            "test result: FAILED\n".repeat(5),
            format!("{}\n", "C:\\\u{96ea}\\\"".repeat(80)).repeat(20)
        );
        let runs: Vec<_> = (1..=super::super::MAX_RUNS_PER_REQUEST).map(|id| json!({
            "run_id":id, "log":log, "classification":ci_heal::classify_log(&log), "truncated":true
        })).collect();
        let view = diagnostic_view(
            json!({"id":"pr_1","source":"run_log_failed","runs":runs,"omitted_runs":4}),
        );
        assert!(view.to_string().len() <= MAX_DIAGNOSTIC_BYTES - ENVELOPE_BYTES);
        assert_eq!(view["omitted_runs"], 4);
        assert_eq!(view["runs"].as_array().unwrap().len(), runs.len());
        for run in view["runs"].as_array().unwrap() {
            assert_eq!(run["class"], "test_failure");
            assert_eq!(run["action"], "repair_attempt");
            assert_eq!(run["sanitized_tail_lines"], json!([1, 2, 3, 4, 5]));
            assert_eq!(run["truncated"], true);
            assert!(run["untrusted_preview"].as_str().is_some_and(|s| !s.is_empty()));
            assert!(run.get("log").is_none());
        }
    }
}
