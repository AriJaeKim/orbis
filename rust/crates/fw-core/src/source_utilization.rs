#![forbid(unsafe_code)]

//! Deterministic Compute & Provider Source Utilization Evaluator.
//!
//! Evaluates probed states across all configured Fleet Watch compute and
//! provider sources (cloud providers, local GPU/Bonsai, Colab T4, remote
//! Linux/laptop hosts) so callers can surface whether each source is active,
//! warm-idle, stopped, capped, unreachable, or unknown.
//!
//! Classification is fail-closed: missing fields stay `Unknown` (never coerced
//! to `0` active jobs or `WarmIdle`), invalid utilization percentages normalize
//! to `None` (never `0.0`), and clock skew produces `idle_secs: None` without
//! underflow.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fmt;

/// Maximum length in ASCII bytes for `FleetSourceUtilization::compact_summary`.
pub const MAX_COMPACT_SUMMARY_LEN: usize = 120;

/// Category of a configured compute or provider source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    CloudProvider,
    LocalGpu,
    ColabRuntime,
    RemoteMachine,
}

/// Live utilization state of a single source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceLiveState {
    Active,
    WarmIdle,
    Stopped,
    Unreachable,
    Capped,
    Unknown,
}

/// Raw probe observation for one configured source.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceProbe {
    pub id: String,
    pub label: String,
    pub kind: SourceKind,
    pub reachable: Option<bool>,
    pub running: Option<bool>,
    pub active_jobs: Option<u32>,
    pub utilization_pct: Option<f64>,
    pub last_used_epoch_s: Option<u64>,
    pub capped: bool,
}

/// Normalized status report for one source.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceStatusReport {
    pub id: String,
    pub label: String,
    pub kind: SourceKind,
    pub state: SourceLiveState,
    pub active_jobs: Option<u32>,
    pub utilization_pct: Option<f64>,
    pub idle_secs: Option<u64>,
}

/// Fleet-wide utilization summary across all configured sources.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FleetSourceUtilization {
    pub total_sources: usize,
    pub active_sources: usize,
    pub idle_or_stopped_sources: usize,
    pub unreachable_sources: Vec<String>,
    pub underutilized_sources: Vec<String>,
    pub sources: Vec<SourceStatusReport>,
    pub compact_summary: String,
}

/// Validation errors returned when evaluating source probes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceUtilizationError {
    EmptyId,
    DuplicateId(String),
}

impl fmt::Display for SourceUtilizationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyId => f.write_str("source probe id must not be empty"),
            Self::DuplicateId(id) => write!(f, "duplicate source probe id: {id}"),
        }
    }
}

impl std::error::Error for SourceUtilizationError {}

/// Normalizes a raw utilization percentage.
///
/// `NaN`, infinite, and negative values are rejected and normalized to `None`
/// (never coerced to `0.0`). `-0.0` is canonicalized to `0.0`.
pub fn normalize_utilization_pct(utilization_pct: Option<f64>) -> Option<f64> {
    utilization_pct.and_then(|v| {
        if v.is_finite() && v >= 0.0 {
            Some(if v == 0.0 { 0.0 } else { v })
        } else {
            None
        }
    })
}

/// Classifies a single `SourceProbe` into its fail-closed `SourceLiveState`.
pub fn classify_source_state(probe: &SourceProbe) -> SourceLiveState {
    if probe.reachable == Some(false) {
        return SourceLiveState::Unreachable;
    }
    if probe.capped {
        return SourceLiveState::Capped;
    }
    if probe.running == Some(false) {
        return SourceLiveState::Stopped;
    }
    if probe.active_jobs.is_some_and(|jobs| jobs > 0) {
        return SourceLiveState::Active;
    }
    if probe.reachable == Some(true)
        && probe.running == Some(true)
        && probe.active_jobs == Some(0)
    {
        return SourceLiveState::WarmIdle;
    }
    SourceLiveState::Unknown
}

/// Evaluates all source probes at `now_epoch_s` and returns a deterministic
/// `FleetSourceUtilization` report.
pub fn evaluate_fleet_utilization(
    probes: &[SourceProbe],
    now_epoch_s: u64,
) -> Result<FleetSourceUtilization, SourceUtilizationError> {
    let mut seen_ids = HashSet::with_capacity(probes.len());
    let mut sources = Vec::with_capacity(probes.len());

    for probe in probes {
        if probe.id.trim().is_empty() {
            return Err(SourceUtilizationError::EmptyId);
        }
        if !seen_ids.insert(probe.id.as_str()) {
            return Err(SourceUtilizationError::DuplicateId(probe.id.clone()));
        }

        let state = classify_source_state(probe);
        let utilization_pct = normalize_utilization_pct(probe.utilization_pct);
        let idle_secs = probe
            .last_used_epoch_s
            .and_then(|last_used| now_epoch_s.checked_sub(last_used));

        sources.push(SourceStatusReport {
            id: probe.id.clone(),
            label: probe.label.clone(),
            kind: probe.kind,
            state,
            active_jobs: probe.active_jobs,
            utilization_pct,
            idle_secs,
        });
    }

    sources.sort_by(|a, b| a.id.cmp(&b.id));

    let total_sources = sources.len();
    let mut active_sources = 0usize;
    let mut idle_or_stopped_sources = 0usize;
    let mut capped_sources = 0usize;
    let mut unknown_sources = 0usize;
    let mut unreachable_sources = Vec::new();

    for report in &sources {
        match report.state {
            SourceLiveState::Active => active_sources += 1,
            SourceLiveState::WarmIdle | SourceLiveState::Stopped => idle_or_stopped_sources += 1,
            SourceLiveState::Unreachable => unreachable_sources.push(report.id.clone()),
            SourceLiveState::Capped => capped_sources += 1,
            SourceLiveState::Unknown => unknown_sources += 1,
        }
    }

    let underutilized_sources = if active_sources > 0 {
        sources
            .iter()
            .filter(|r| matches!(r.state, SourceLiveState::WarmIdle | SourceLiveState::Stopped))
            .map(|r| r.id.clone())
            .collect()
    } else {
        Vec::new()
    };

    let compact_summary = build_compact_summary(
        total_sources,
        active_sources,
        idle_or_stopped_sources,
        capped_sources,
        unknown_sources,
        &unreachable_sources,
        &underutilized_sources,
    );

    Ok(FleetSourceUtilization {
        total_sources,
        active_sources,
        idle_or_stopped_sources,
        unreachable_sources,
        underutilized_sources,
        sources,
        compact_summary,
    })
}

fn sanitize_ascii(input: &str) -> String {
    input
        .chars()
        .map(|c| {
            if c.is_ascii() && !c.is_ascii_control() {
                c
            } else {
                '?'
            }
        })
        .collect()
}

fn truncate_ascii(text: String, max_len: usize) -> String {
    if text.len() <= max_len {
        return text;
    }
    if max_len <= 3 {
        return text.chars().take(max_len).collect();
    }
    let mut out = text[..max_len - 3].to_string();
    out.push_str("...");
    out
}

fn build_compact_summary(
    total_sources: usize,
    active_sources: usize,
    idle_or_stopped_sources: usize,
    capped_sources: usize,
    unknown_sources: usize,
    unreachable_sources: &[String],
    underutilized_sources: &[String],
) -> String {
    if total_sources == 0 {
        return "0 sources".to_string();
    }

    let mut parts = Vec::new();
    parts.push(format!("{active_sources}/{total_sources} active"));
    if idle_or_stopped_sources > 0 {
        parts.push(format!("{idle_or_stopped_sources} idle/stop"));
    }
    if !unreachable_sources.is_empty() {
        parts.push(format!("{} unreach", unreachable_sources.len()));
    }
    if capped_sources > 0 {
        parts.push(format!("{capped_sources} capped"));
    }
    if unknown_sources > 0 {
        parts.push(format!("{unknown_sources} unknown"));
    }

    let mut summary = parts.join(", ");

    if !underutilized_sources.is_empty() {
        let joined: Vec<String> = underutilized_sources
            .iter()
            .map(|id| sanitize_ascii(id))
            .collect();
        let candidate = format!("{summary} | underused: {}", joined.join(","));
        if candidate.len() <= MAX_COMPACT_SUMMARY_LEN {
            summary = candidate;
        } else if summary.len() + 14 < MAX_COMPACT_SUMMARY_LEN {
            summary = truncate_ascii(candidate, MAX_COMPACT_SUMMARY_LEN);
        }
    }

    if !unreachable_sources.is_empty() && summary.len() < MAX_COMPACT_SUMMARY_LEN {
        let joined: Vec<String> = unreachable_sources
            .iter()
            .map(|id| sanitize_ascii(id))
            .collect();
        let candidate = format!("{summary} | down: {}", joined.join(","));
        if candidate.len() <= MAX_COMPACT_SUMMARY_LEN {
            summary = candidate;
        } else if summary.len() + 10 < MAX_COMPACT_SUMMARY_LEN {
            summary = truncate_ascii(candidate, MAX_COMPACT_SUMMARY_LEN);
        }
    }

    truncate_ascii(sanitize_ascii(&summary), MAX_COMPACT_SUMMARY_LEN)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_probe(id: &str, label: &str, kind: SourceKind) -> SourceProbe {
        SourceProbe {
            id: id.to_string(),
            label: label.to_string(),
            kind,
            reachable: None,
            running: None,
            active_jobs: None,
            utilization_pct: None,
            last_used_epoch_s: None,
            capped: false,
        }
    }

    #[test]
    fn classifies_all_six_states_and_sorts_deterministically() {
        let probes = vec![
            base_probe("z-unknown", "Unknown Host", SourceKind::RemoteMachine),
            SourceProbe {
                reachable: Some(true),
                running: Some(true),
                active_jobs: Some(0),
                utilization_pct: Some(100.0),
                last_used_epoch_s: Some(950),
                capped: true,
                ..base_probe("m-capped", "Claude Cloud", SourceKind::CloudProvider)
            },
            SourceProbe {
                reachable: Some(false),
                running: Some(true),
                active_jobs: Some(2),
                utilization_pct: Some(50.0),
                last_used_epoch_s: Some(900),
                capped: true,
                ..base_probe("d-unreach", "Linux Server", SourceKind::RemoteMachine)
            },
            SourceProbe {
                reachable: Some(true),
                running: Some(false),
                active_jobs: Some(0),
                utilization_pct: Some(0.0),
                last_used_epoch_s: Some(500),
                ..base_probe("c-stopped", "Colab T4", SourceKind::ColabRuntime)
            },
            SourceProbe {
                reachable: Some(true),
                running: Some(true),
                active_jobs: Some(0),
                utilization_pct: Some(2.5),
                last_used_epoch_s: Some(980),
                ..base_probe("b-warm", "Bonsai Local GPU", SourceKind::LocalGpu)
            },
            SourceProbe {
                reachable: Some(true),
                running: Some(true),
                active_jobs: Some(3),
                utilization_pct: Some(74.0),
                last_used_epoch_s: Some(1000),
                ..base_probe("a-active", "Gemini Cloud", SourceKind::CloudProvider)
            },
        ];

        let report = evaluate_fleet_utilization(&probes, 1_000).expect("valid probes");
        assert_eq!(report.total_sources, 6);
        assert_eq!(report.active_sources, 1);
        assert_eq!(report.idle_or_stopped_sources, 2);
        assert_eq!(report.unreachable_sources, vec!["d-unreach".to_string()]);
        assert_eq!(
            report.underutilized_sources,
            vec!["b-warm".to_string(), "c-stopped".to_string()]
        );

        let ids_and_states: Vec<(&str, SourceLiveState)> = report
            .sources
            .iter()
            .map(|s| (s.id.as_str(), s.state))
            .collect();
        assert_eq!(
            ids_and_states,
            vec![
                ("a-active", SourceLiveState::Active),
                ("b-warm", SourceLiveState::WarmIdle),
                ("c-stopped", SourceLiveState::Stopped),
                ("d-unreach", SourceLiveState::Unreachable),
                ("m-capped", SourceLiveState::Capped),
                ("z-unknown", SourceLiveState::Unknown),
            ]
        );
        assert_eq!(report.sources[0].idle_secs, Some(0));
        assert_eq!(report.sources[1].idle_secs, Some(20));
        assert_eq!(report.sources[2].idle_secs, Some(500));
        assert_eq!(report.sources[5].idle_secs, None);
        assert!(report.compact_summary.is_ascii());
        assert!(report.compact_summary.len() <= MAX_COMPACT_SUMMARY_LEN);
    }

    #[test]
    fn detects_underutilization_when_cloud_active_and_local_gpu_or_colab_idle_or_stopped() {
        let probes = vec![
            SourceProbe {
                reachable: Some(true),
                running: Some(true),
                active_jobs: Some(4),
                utilization_pct: Some(65.0),
                last_used_epoch_s: Some(1_990),
                ..base_probe("cloud-openai", "OpenAI", SourceKind::CloudProvider)
            },
            SourceProbe {
                reachable: Some(true),
                running: Some(true),
                active_jobs: Some(0),
                utilization_pct: Some(0.0),
                last_used_epoch_s: Some(1_500),
                ..base_probe("local-bonsai", "Bonsai 27B", SourceKind::LocalGpu)
            },
            SourceProbe {
                reachable: Some(true),
                running: Some(false),
                last_used_epoch_s: Some(1_000),
                ..base_probe("colab-t4", "Colab T4", SourceKind::ColabRuntime)
            },
        ];

        let report = evaluate_fleet_utilization(&probes, 2_000).expect("valid probes");
        assert_eq!(report.active_sources, 1);
        assert_eq!(report.idle_or_stopped_sources, 2);
        assert_eq!(
            report.underutilized_sources,
            vec!["colab-t4".to_string(), "local-bonsai".to_string()]
        );
        assert!(report.compact_summary.contains("underused:"));
    }

    #[test]
    fn does_not_flag_underutilized_when_no_source_is_active() {
        let probes = vec![
            SourceProbe {
                reachable: Some(true),
                running: Some(true),
                active_jobs: Some(0),
                utilization_pct: Some(0.0),
                last_used_epoch_s: Some(1_500),
                ..base_probe("local-bonsai", "Bonsai 27B", SourceKind::LocalGpu)
            },
            SourceProbe {
                reachable: Some(true),
                running: Some(false),
                active_jobs: Some(0),
                ..base_probe("colab-t4", "Colab T4", SourceKind::ColabRuntime)
            },
        ];

        let report = evaluate_fleet_utilization(&probes, 2_000).expect("valid probes");
        assert_eq!(report.active_sources, 0);
        assert_eq!(report.idle_or_stopped_sources, 2);
        assert!(report.underutilized_sources.is_empty());
    }

    #[test]
    fn surfaces_unreachable_remote_linux_server() {
        let probes = vec![
            SourceProbe {
                reachable: Some(false),
                last_used_epoch_s: Some(1_200),
                ..base_probe(
                    "linux-srv-01",
                    "Remote Linux Build Box",
                    SourceKind::RemoteMachine,
                )
            },
            SourceProbe {
                reachable: Some(true),
                running: Some(true),
                active_jobs: Some(1),
                utilization_pct: Some(20.0),
                last_used_epoch_s: Some(1_995),
                ..base_probe("cloud-claude", "Claude", SourceKind::CloudProvider)
            },
        ];

        let report = evaluate_fleet_utilization(&probes, 2_000).expect("valid probes");
        assert_eq!(report.unreachable_sources, vec!["linux-srv-01".to_string()]);
        assert!(report.underutilized_sources.is_empty());
        let linux = report
            .sources
            .iter()
            .find(|s| s.id == "linux-srv-01")
            .expect("linux report present");
        assert_eq!(linux.state, SourceLiveState::Unreachable);
        assert_eq!(linux.active_jobs, None);
        assert!(report.compact_summary.contains("down: linux-srv-01"));
    }

    #[test]
    fn fail_closed_on_missing_fields_invalid_utilization_and_clock_skew() {
        let probes = vec![
            SourceProbe {
                reachable: Some(true),
                running: Some(true),
                utilization_pct: Some(f64::NAN),
                last_used_epoch_s: Some(5_000),
                ..base_probe("missing-jobs", "No Jobs Field", SourceKind::LocalGpu)
            },
            SourceProbe {
                running: Some(true),
                active_jobs: Some(0),
                utilization_pct: Some(f64::INFINITY),
                last_used_epoch_s: Some(1_000),
                ..base_probe(
                    "missing-reachable",
                    "No Reachable Field",
                    SourceKind::RemoteMachine,
                )
            },
            SourceProbe {
                reachable: Some(true),
                active_jobs: Some(0),
                utilization_pct: Some(-5.0),
                last_used_epoch_s: Some(1_000),
                ..base_probe(
                    "missing-running",
                    "No Running Field",
                    SourceKind::ColabRuntime,
                )
            },
            SourceProbe {
                active_jobs: Some(2),
                utilization_pct: Some(f64::NEG_INFINITY),
                last_used_epoch_s: Some(2_001),
                ..base_probe(
                    "neg-inf-active",
                    "Active With Neg Inf Util",
                    SourceKind::CloudProvider,
                )
            },
        ];

        let report = evaluate_fleet_utilization(&probes, 2_000).expect("valid probes");

        let missing_jobs = report
            .sources
            .iter()
            .find(|s| s.id == "missing-jobs")
            .unwrap();
        assert_eq!(missing_jobs.state, SourceLiveState::Unknown);
        assert_eq!(missing_jobs.active_jobs, None);
        assert_eq!(missing_jobs.utilization_pct, None);
        assert_eq!(missing_jobs.idle_secs, None);

        let missing_reachable = report
            .sources
            .iter()
            .find(|s| s.id == "missing-reachable")
            .unwrap();
        assert_eq!(missing_reachable.state, SourceLiveState::Unknown);
        assert_eq!(missing_reachable.utilization_pct, None);

        let missing_running = report
            .sources
            .iter()
            .find(|s| s.id == "missing-running")
            .unwrap();
        assert_eq!(missing_running.state, SourceLiveState::Unknown);
        assert_eq!(missing_running.utilization_pct, None);

        let active = report
            .sources
            .iter()
            .find(|s| s.id == "neg-inf-active")
            .unwrap();
        assert_eq!(active.state, SourceLiveState::Active);
        assert_eq!(active.utilization_pct, None);
        assert_eq!(active.idle_secs, None);
    }

    #[test]
    fn rejects_empty_and_duplicate_ids() {
        let empty = vec![SourceProbe {
            reachable: Some(true),
            running: Some(true),
            active_jobs: Some(0),
            ..base_probe("   ", "Blank", SourceKind::LocalGpu)
        }];
        assert_eq!(
            evaluate_fleet_utilization(&empty, 1_000),
            Err(SourceUtilizationError::EmptyId)
        );

        let dup = vec![
            SourceProbe {
                reachable: Some(true),
                running: Some(true),
                active_jobs: Some(1),
                ..base_probe("bonsai", "Bonsai 1", SourceKind::LocalGpu)
            },
            SourceProbe {
                reachable: Some(true),
                running: Some(true),
                active_jobs: Some(0),
                ..base_probe("bonsai", "Bonsai 2", SourceKind::LocalGpu)
            },
        ];
        assert_eq!(
            evaluate_fleet_utilization(&dup, 1_000),
            Err(SourceUtilizationError::DuplicateId("bonsai".to_string()))
        );
    }

    #[test]
    fn compact_summary_stays_ascii_and_within_120_chars_for_large_fleets() {
        let mut probes = vec![SourceProbe {
            reachable: Some(true),
            running: Some(true),
            active_jobs: Some(5),
            utilization_pct: Some(80.0),
            last_used_epoch_s: Some(1_000),
            ..base_probe("cloud-primary", "Primary Cloud", SourceKind::CloudProvider)
        }];

        for i in 0..20 {
            probes.push(SourceProbe {
                reachable: Some(true),
                running: Some(true),
                active_jobs: Some(0),
                utilization_pct: Some(0.0),
                last_used_epoch_s: Some(900),
                ..base_probe(
                    &format!("underutilized-source-node-{i:02}-café"),
                    "Idle Node",
                    SourceKind::RemoteMachine,
                )
            });
            probes.push(SourceProbe {
                reachable: Some(false),
                running: Some(false),
                ..base_probe(
                    &format!("unreachable-remote-host-{i:02}-🔥"),
                    "Down Node",
                    SourceKind::RemoteMachine,
                )
            });
        }

        let report = evaluate_fleet_utilization(&probes, 1_000).expect("valid probes");
        assert!(report.compact_summary.is_ascii());
        assert!(
            report.compact_summary.len() <= MAX_COMPACT_SUMMARY_LEN,
            "summary too long ({} chars): {}",
            report.compact_summary.len(),
            report.compact_summary
        );
    }

    #[test]
    fn json_round_trip_preserves_report_and_probe() {
        let input = SourceProbe {
            reachable: Some(true),
            running: Some(true),
            active_jobs: Some(2),
            utilization_pct: Some(42.5),
            last_used_epoch_s: Some(950),
            ..base_probe("colab-t4", "Colab T4 Runtime", SourceKind::ColabRuntime)
        };
        let probe_json = serde_json::to_string(&input).expect("serialize probe");
        let probe_back: SourceProbe =
            serde_json::from_str(&probe_json).expect("deserialize probe");
        assert_eq!(probe_back, input);

        let report = evaluate_fleet_utilization(&[input], 1_000).expect("valid probes");
        let report_json = serde_json::to_string(&report).expect("serialize report");
        let report_back: FleetSourceUtilization =
            serde_json::from_str(&report_json).expect("deserialize report");
        assert_eq!(report_back, report);
    }

    #[test]
    fn empty_fleet_returns_clean_zero_report() {
        let report = evaluate_fleet_utilization(&[], 1_000).expect("empty fleet valid");
        assert_eq!(report.total_sources, 0);
        assert_eq!(report.active_sources, 0);
        assert_eq!(report.idle_or_stopped_sources, 0);
        assert!(report.unreachable_sources.is_empty());
        assert!(report.underutilized_sources.is_empty());
        assert!(report.sources.is_empty());
        assert_eq!(report.compact_summary, "0 sources");
    }
}
