//! Probe evaluation, normalization, and formatting helpers for headless doctor.

use super::*;

pub(super) fn eval_daemon_rss(rss_bytes: Option<u64>, target_bytes: u64) -> CheckResult {
    let target_mb = bytes_to_mb(target_bytes);
    let target = format!("<= {target_mb:.2} MB");
    match rss_bytes {
        None => CheckResult {
            id: CheckId::DaemonRss,
            status: CheckStatus::Unknown,
            observed: UNKNOWN_LABEL.to_owned(),
            target,
            detail: "fw-daemon RSS probe unread".to_owned(),
        },
        Some(bytes) => {
            let observed_mb = bytes_to_mb(bytes);
            let observed = format!("{observed_mb:.2} MB");
            if bytes <= target_bytes {
                CheckResult {
                    id: CheckId::DaemonRss,
                    status: CheckStatus::Pass,
                    observed,
                    target,
                    detail: format!("within {target_mb:.2} MB smart-glasses target"),
                }
            } else {
                let over = bytes - target_bytes;
                CheckResult {
                    id: CheckId::DaemonRss,
                    status: CheckStatus::Fail,
                    observed,
                    target,
                    detail: format!(
                        "exceeds {target_mb:.2} MB smart-glasses target by {}",
                        format_size_bytes(over)
                    ),
                }
            }
        }
    }
}

pub(super) fn eval_idle_cpu(idle_cpu_pct: Option<f64>, target_pct: f64) -> CheckResult {
    let target = format!("<= {target_pct:.2}%");
    match idle_cpu_pct {
        None => CheckResult {
            id: CheckId::IdleCpu,
            status: CheckStatus::Unknown,
            observed: UNKNOWN_LABEL.to_owned(),
            target,
            detail: "idle CPU probe unread".to_owned(),
        },
        Some(pct) => {
            let mut observed = format!("{pct:.2}%");
            if pct > target_pct && observed == format!("{target_pct:.2}%") {
                observed = format!("{pct:.4}%");
            }
            if pct <= target_pct {
                CheckResult {
                    id: CheckId::IdleCpu,
                    status: CheckStatus::Pass,
                    observed,
                    target,
                    detail: format!("within {target_pct:.2}% idle CPU target"),
                }
            } else {
                CheckResult {
                    id: CheckId::IdleCpu,
                    status: CheckStatus::Fail,
                    observed,
                    target,
                    detail: format!("exceeds {target_pct:.2}% idle CPU target"),
                }
            }
        }
    }
}

pub(super) fn eval_tailscale_serve(probe: &TailscaleServeProbe) -> CheckResult {
    let target = "active".to_owned();
    match probe {
        TailscaleServeProbe::Unknown => CheckResult {
            id: CheckId::TailscaleServe,
            status: CheckStatus::Unknown,
            observed: UNKNOWN_LABEL.to_owned(),
            target,
            detail: "Tailscale Serve probe unread".to_owned(),
        },
        TailscaleServeProbe::Active { endpoint } => CheckResult {
            id: CheckId::TailscaleServe,
            status: CheckStatus::Pass,
            observed: match endpoint {
                Some(ep) => format!("active ({ep})"),
                None => "active".to_owned(),
            },
            target,
            detail: "Tailscale Serve active".to_owned(),
        },
        TailscaleServeProbe::Disabled => CheckResult {
            id: CheckId::TailscaleServe,
            status: CheckStatus::Warn,
            observed: "disabled".to_owned(),
            target,
            detail: "Tailscale Serve disabled (loopback-only)".to_owned(),
        },
        TailscaleServeProbe::Unreachable { reason } => CheckResult {
            id: CheckId::TailscaleServe,
            status: CheckStatus::Fail,
            observed: "unreachable".to_owned(),
            target,
            detail: match reason {
                Some(r) => format!("Tailscale Serve unreachable: {r}"),
                None => "Tailscale Serve unreachable".to_owned(),
            },
        },
    }
}

pub(super) fn eval_connected_providers(providers: Option<&[String]>) -> CheckResult {
    let target = ">= 1 connected".to_owned();
    match providers {
        None => CheckResult {
            id: CheckId::ConnectedProviders,
            status: CheckStatus::Unknown,
            observed: UNKNOWN_LABEL.to_owned(),
            target,
            detail: "connected providers probe unread".to_owned(),
        },
        Some([]) => CheckResult {
            id: CheckId::ConnectedProviders,
            status: CheckStatus::Warn,
            observed: "0".to_owned(),
            target,
            detail: "no connected providers observed".to_owned(),
        },
        Some(list) => {
            let preview = if list.len() <= MAX_INLINE_PROVIDERS {
                list.join(", ")
            } else {
                let shown = list[..MAX_INLINE_PROVIDERS].join(", ");
                let remaining = list.len() - MAX_INLINE_PROVIDERS;
                format!("{shown}, +{remaining} more")
            };
            let noun = if list.len() == 1 {
                "provider"
            } else {
                "providers"
            };
            CheckResult {
                id: CheckId::ConnectedProviders,
                status: CheckStatus::Pass,
                observed: format!("{} ({preview})", list.len()),
                target,
                detail: format!("{} connected {noun}", list.len()),
            }
        }
    }
}

pub(super) fn eval_schedule_store(probe: &ScheduleStoreProbe) -> CheckResult {
    let target = "intact".to_owned();
    match probe {
        ScheduleStoreProbe::Unknown => CheckResult {
            id: CheckId::ScheduleStore,
            status: CheckStatus::Unknown,
            observed: UNKNOWN_LABEL.to_owned(),
            target,
            detail: "schedule store probe unread".to_owned(),
        },
        ScheduleStoreProbe::Intact { job_count } => {
            let observed = match job_count {
                Some(1) => "intact (1 job)".to_owned(),
                Some(n) => format!("intact ({n} jobs)"),
                None => format!("intact (jobs: {UNKNOWN_LABEL})"),
            };
            CheckResult {
                id: CheckId::ScheduleStore,
                status: CheckStatus::Pass,
                observed,
                target,
                detail: "schedule store verified intact".to_owned(),
            }
        }
        ScheduleStoreProbe::Missing => CheckResult {
            id: CheckId::ScheduleStore,
            status: CheckStatus::Warn,
            observed: "missing".to_owned(),
            target,
            detail: "schedule store file not initialized".to_owned(),
        },
        ScheduleStoreProbe::Corrupt { reason } => CheckResult {
            id: CheckId::ScheduleStore,
            status: CheckStatus::Fail,
            observed: "corrupt".to_owned(),
            target,
            detail: match reason {
                Some(r) => format!("schedule store integrity failed: {r}"),
                None => "schedule store integrity check failed".to_owned(),
            },
        },
    }
}

pub(super) fn eval_rag_index(probe: RagIndexProbe, max_bytes: Option<u64>) -> CheckResult {
    let target = match max_bytes {
        Some(limit) => format!("<= {}", format_size_bytes(limit)),
        None => "observed".to_owned(),
    };
    let counts_suffix = format_rag_counts(probe.file_count, probe.chunk_count);

    match probe.size_bytes {
        None => {
            let observed = match counts_suffix {
                Some(counts) => format!("{UNKNOWN_LABEL} ({counts})"),
                None => UNKNOWN_LABEL.to_owned(),
            };
            CheckResult {
                id: CheckId::RagIndex,
                status: CheckStatus::Unknown,
                observed,
                target,
                detail: "RAG index size probe unread".to_owned(),
            }
        }
        Some(bytes) => {
            let size_text = format_size_bytes(bytes);
            let observed = match counts_suffix {
                Some(counts) => format!("{size_text} ({counts})"),
                None => size_text,
            };
            match max_bytes {
                Some(limit) if bytes > limit => CheckResult {
                    id: CheckId::RagIndex,
                    status: CheckStatus::Warn,
                    observed,
                    target,
                    detail: format!(
                        "RAG index exceeds advisory {} budget by {}",
                        format_size_bytes(limit),
                        format_size_bytes(bytes - limit)
                    ),
                },
                Some(limit) => CheckResult {
                    id: CheckId::RagIndex,
                    status: CheckStatus::Pass,
                    observed,
                    target,
                    detail: format!(
                        "RAG index within advisory {} budget",
                        format_size_bytes(limit)
                    ),
                },
                None => CheckResult {
                    id: CheckId::RagIndex,
                    status: CheckStatus::Pass,
                    observed,
                    target,
                    detail: "RAG index size observed".to_owned(),
                },
            }
        }
    }
}

pub(super) fn format_rag_counts(file_count: Option<u64>, chunk_count: Option<u64>) -> Option<String> {
    if file_count.is_none() && chunk_count.is_none() {
        return None;
    }
    let files = match file_count {
        Some(n) => n.to_string(),
        None => UNKNOWN_LABEL.to_owned(),
    };
    let chunks = match chunk_count {
        Some(n) => n.to_string(),
        None => UNKNOWN_LABEL.to_owned(),
    };
    Some(format!("files: {files}, chunks: {chunks}"))
}

pub(super) fn normalize_non_negative_f64(value: Option<f64>) -> Option<f64> {
    value.and_then(|v| {
        if v.is_finite() && v >= 0.0 {
            Some(if v == 0.0 { 0.0 } else { v })
        } else {
            None
        }
    })
}

pub(super) fn normalize_providers(raw: &[String]) -> Vec<String> {
    let mut unique = BTreeSet::new();
    for entry in raw {
        if let Some(clean) = sanitize_optional_text(Some(entry.as_str())) {
            unique.insert(clean);
        }
    }
    unique.into_iter().collect()
}

pub(super) fn sanitize_optional_text(raw: Option<&str>) -> Option<String> {
    let text = raw?;
    let clean = sanitize_cell(text);
    if clean.is_empty() { None } else { Some(clean) }
}

/// Replaces control characters (including CR/LF/TAB/ESC) with spaces and trims.
pub(super) fn sanitize_cell(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_space = false;
    for ch in text.chars() {
        if ch.is_control() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = ch == ' ';
        }
    }
    out.trim().to_owned()
}

pub(super) fn bytes_to_mb(bytes: u64) -> f64 {
    bytes as f64 / BYTES_PER_MB as f64
}

pub(super) fn format_size_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    const GIB: u64 = 1024 * MIB;
    const TIB: u64 = 1024 * GIB;

    if bytes < KIB {
        format!("{bytes} B")
    } else if bytes < MIB {
        format!("{:.2} KB", bytes as f64 / KIB as f64)
    } else if bytes < GIB {
        format!("{:.2} MB", bytes as f64 / MIB as f64)
    } else if bytes < TIB {
        format!("{:.2} GB", bytes as f64 / GIB as f64)
    } else {
        format!("{:.2} TB", bytes as f64 / TIB as f64)
    }
}
