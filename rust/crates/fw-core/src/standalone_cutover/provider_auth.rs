use std::collections::{BTreeMap, BTreeSet};

use super::validation::{
    blocker, format_optional_bool, is_valid_path_text, normalize_identifier,
    references_t3_userdata, status_from_blockers,
};
use super::{
    BlockerKind, CheckId, CheckReport, CheckStatus, CutoverBlocker, CutoverPolicy,
    ProviderAuthProbe, UNKNOWN_VALUE,
};

pub(super) fn evaluate_provider_auth(
    probes: &[ProviderAuthProbe],
    policy: &CutoverPolicy,
) -> CheckReport {
    let mut blockers = Vec::new();
    let mut metrics = BTreeMap::new();

    let required_providers = collect_required_providers(policy, &mut blockers);
    let (probe_map, duplicate_probed) = index_provider_probes(probes, &mut blockers);

    let mut all_providers = required_providers.clone();
    for key in probe_map.keys() {
        all_providers.insert(key.clone());
    }

    let mut passed_providers = 0usize;
    let mut unknown_providers = 0usize;

    for provider_id in &all_providers {
        if duplicate_probed.contains(provider_id) {
            record_unprobed_provider_metrics(&mut metrics, provider_id, CheckStatus::Fail);
            continue;
        }

        let Some(probe) = probe_map.get(provider_id) else {
            unknown_providers += 1;
            blockers.push(blocker(
                CheckId::ProviderAuth,
                "provider_probe_missing",
                BlockerKind::UnknownProbe,
                Some(provider_id.clone()),
                format!(
                    "native auth probe for required provider '{provider_id}' is unknown (not collected)"
                ),
            ));
            record_unprobed_provider_metrics(&mut metrics, provider_id, CheckStatus::Unknown);
            continue;
        };

        match evaluate_single_provider(provider_id, probe, &mut metrics, &mut blockers) {
            CheckStatus::Pass => passed_providers += 1,
            CheckStatus::Unknown => unknown_providers += 1,
            CheckStatus::Fail => {}
        }
    }

    metrics.insert(
        "required_providers".to_string(),
        required_providers.len().to_string(),
    );
    metrics.insert(
        "evaluated_providers".to_string(),
        all_providers.len().to_string(),
    );
    metrics.insert(
        "verified_providers".to_string(),
        if unknown_providers > 0 || !duplicate_probed.is_empty() {
            UNKNOWN_VALUE.to_string()
        } else {
            passed_providers.to_string()
        },
    );
    metrics.insert(
        "unknown_providers".to_string(),
        unknown_providers.to_string(),
    );

    let status = status_from_blockers(&blockers);
    let summary = match status {
        CheckStatus::Pass => format!(
            "all {} providers verified with native auth independent of .t3/userdata",
            all_providers.len()
        ),
        CheckStatus::Fail => format!(
            "native provider auth independence blocked ({} blocker(s))",
            blockers.len()
        ),
        CheckStatus::Unknown => format!(
            "native provider auth independence unknown ({unknown_providers} provider probe(s) unread)"
        ),
    };

    CheckReport {
        id: CheckId::ProviderAuth,
        status,
        summary,
        metrics,
        blockers,
    }
}

fn collect_required_providers(
    policy: &CutoverPolicy,
    blockers: &mut Vec<CutoverBlocker>,
) -> BTreeSet<String> {
    let mut required_providers = BTreeSet::new();
    if policy.required_providers.is_empty() {
        blockers.push(blocker(
            CheckId::ProviderAuth,
            "empty_required_providers",
            BlockerKind::InvalidInput,
            None,
            "cutover policy must require at least one native provider".to_string(),
        ));
    } else {
        for raw in &policy.required_providers {
            match normalize_identifier(raw) {
                Some(norm) => {
                    if !required_providers.insert(norm.clone()) {
                        let msg = format!("duplicate required provider '{norm}' in cutover policy");
                        blockers.push(blocker(
                            CheckId::ProviderAuth,
                            "duplicate_required_provider",
                            BlockerKind::InvalidInput,
                            Some(norm),
                            msg,
                        ));
                    }
                }
                None => blockers.push(blocker(
                    CheckId::ProviderAuth,
                    "invalid_required_provider",
                    BlockerKind::InvalidInput,
                    None,
                    "cutover policy contains an empty or control-char provider id".to_string(),
                )),
            }
        }
    }
    required_providers
}

fn index_provider_probes<'a>(
    probes: &'a [ProviderAuthProbe],
    blockers: &mut Vec<CutoverBlocker>,
) -> (BTreeMap<String, &'a ProviderAuthProbe>, BTreeSet<String>) {
    let mut probe_map: BTreeMap<String, &'a ProviderAuthProbe> = BTreeMap::new();
    let mut duplicate_probed: BTreeSet<String> = BTreeSet::new();
    for probe in probes {
        match normalize_identifier(&probe.provider_id) {
            Some(norm) => {
                if probe_map.insert(norm.clone(), probe).is_some() {
                    duplicate_probed.insert(norm);
                }
            }
            None => blockers.push(blocker(
                CheckId::ProviderAuth,
                "invalid_provider_id",
                BlockerKind::InvalidInput,
                None,
                "provider auth probe has an empty, whitespace, or control-char provider_id"
                    .to_string(),
            )),
        }
    }
    for dup in &duplicate_probed {
        blockers.push(blocker(
            CheckId::ProviderAuth,
            "duplicate_provider_probe",
            BlockerKind::InvalidInput,
            Some(dup.clone()),
            format!("duplicate provider auth probes received for '{dup}'"),
        ));
    }
    (probe_map, duplicate_probed)
}

fn record_unprobed_provider_metrics(
    metrics: &mut BTreeMap<String, String>,
    provider_id: &str,
    status: CheckStatus,
) {
    metrics.insert(
        format!("provider.{provider_id}.status"),
        status.as_str().to_string(),
    );
    metrics.insert(
        format!("provider.{provider_id}.native_auth_ok"),
        UNKNOWN_VALUE.to_string(),
    );
    metrics.insert(
        format!("provider.{provider_id}.t3_independent"),
        UNKNOWN_VALUE.to_string(),
    );
    metrics.insert(
        format!("provider.{provider_id}.auth_source_path"),
        UNKNOWN_VALUE.to_string(),
    );
}

fn evaluate_single_provider(
    provider_id: &str,
    probe: &ProviderAuthProbe,
    metrics: &mut BTreeMap<String, String>,
    blockers: &mut Vec<CutoverBlocker>,
) -> CheckStatus {
    let mut provider_blockers = Vec::new();
    let mut t3_dependency_detected = false;
    let mut invalid_path_detected = false;
    let mut valid_clean_auth_path = false;

    match probe.native_auth_ok {
        Some(true) => {}
        Some(false) => provider_blockers.push(blocker(
            CheckId::ProviderAuth,
            "provider_native_auth_failed",
            BlockerKind::FailedCheck,
            Some(provider_id.to_string()),
            format!("provider '{provider_id}' failed native authentication"),
        )),
        None => provider_blockers.push(blocker(
            CheckId::ProviderAuth,
            "provider_native_auth_unknown",
            BlockerKind::UnknownProbe,
            Some(provider_id.to_string()),
            format!("provider '{provider_id}' native authentication status is unknown"),
        )),
    }

    let auth_path_metric = match &probe.auth_source_path {
        Some(path) => {
            if !is_valid_path_text(path) {
                invalid_path_detected = true;
                provider_blockers.push(blocker(
                    CheckId::ProviderAuth,
                    "provider_auth_path_invalid",
                    BlockerKind::InvalidInput,
                    Some(provider_id.to_string()),
                    format!(
                        "provider '{provider_id}' reported an empty or control-char auth_source_path"
                    ),
                ));
                UNKNOWN_VALUE.to_string()
            } else {
                let trimmed = path.trim();
                if references_t3_userdata(trimmed) {
                    t3_dependency_detected = true;
                    provider_blockers.push(blocker(
                        CheckId::ProviderAuth,
                        "provider_auth_depends_on_t3_userdata",
                        BlockerKind::FailedCheck,
                        Some(provider_id.to_string()),
                        format!(
                            "provider '{provider_id}' auth_source_path still depends on .t3/userdata: {trimmed}"
                        ),
                    ));
                } else {
                    valid_clean_auth_path = true;
                }
                trimmed.to_string()
            }
        }
        None => UNKNOWN_VALUE.to_string(),
    };

    for inspected in &probe.inspected_paths {
        if !is_valid_path_text(inspected) {
            invalid_path_detected = true;
            provider_blockers.push(blocker(
                CheckId::ProviderAuth,
                "provider_inspected_path_invalid",
                BlockerKind::InvalidInput,
                Some(provider_id.to_string()),
                format!(
                    "provider '{provider_id}' reported an empty or control-char inspected path"
                ),
            ));
        } else {
            let trimmed = inspected.trim();
            if references_t3_userdata(trimmed) {
                t3_dependency_detected = true;
                provider_blockers.push(blocker(
                    CheckId::ProviderAuth,
                    "provider_inspected_path_depends_on_t3_userdata",
                    BlockerKind::FailedCheck,
                    Some(provider_id.to_string()),
                    format!(
                        "provider '{provider_id}' still references .t3/userdata at {trimmed}"
                    ),
                ));
            }
        }
    }

    if probe.uses_t3_userdata == Some(true) {
        t3_dependency_detected = true;
        provider_blockers.push(blocker(
            CheckId::ProviderAuth,
            "provider_uses_t3_userdata",
            BlockerKind::FailedCheck,
            Some(provider_id.to_string()),
            format!("provider '{provider_id}' is still flagged as depending on .t3/userdata"),
        ));
    }

    let t3_independent_metric = if t3_dependency_detected {
        "false"
    } else if invalid_path_detected {
        UNKNOWN_VALUE
    } else if probe.uses_t3_userdata == Some(false) || valid_clean_auth_path {
        "true"
    } else {
        provider_blockers.push(blocker(
            CheckId::ProviderAuth,
            "provider_t3_independence_unknown",
            BlockerKind::UnknownProbe,
            Some(provider_id.to_string()),
            format!("provider '{provider_id}' independence from .t3/userdata is unknown"),
        ));
        UNKNOWN_VALUE
    };

    let provider_status = status_from_blockers(&provider_blockers);
    metrics.insert(
        format!("provider.{provider_id}.status"),
        provider_status.as_str().to_string(),
    );
    metrics.insert(
        format!("provider.{provider_id}.native_auth_ok"),
        format_optional_bool(probe.native_auth_ok).to_string(),
    );
    metrics.insert(
        format!("provider.{provider_id}.t3_independent"),
        t3_independent_metric.to_string(),
    );
    metrics.insert(
        format!("provider.{provider_id}.auth_source_path"),
        auth_path_metric,
    );

    blockers.extend(provider_blockers);
    provider_status
}
