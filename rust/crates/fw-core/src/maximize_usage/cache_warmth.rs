//! Lever 4: cache warmth batching.
use super::*;

// ---------------------------------------------------------------------------
// Lever 4: cache_warmth_batching
// ---------------------------------------------------------------------------

pub(super) fn evaluate_cache_warmth_batching(
    snapshot: &MaximizeSnapshot,
    config: &MaximizeUsageConfig,
) -> LeverEvaluation {
    let cfg = &config.cache_warmth_batching;
    if !cfg.enabled {
        return disabled_eval(LeverId::CacheWarmthBatching, "Cache warmth batching");
    }
    if let Err(reason) = validate_clock_and_age(snapshot.now_epoch_s, config.max_telemetry_age_s) {
        return unknown_eval(
            LeverId::CacheWarmthBatching,
            reason,
            "Cache warmth batching is unknown because clock or telemetry age settings are invalid."
                .to_owned(),
        );
    }
    if !cache_config_is_valid(cfg) {
        return unknown_eval(
            LeverId::CacheWarmthBatching,
            "invalid_config",
            "Cache warmth batching is unknown because its TTL or weight config is invalid."
                .to_owned(),
        );
    }

    let Some(ctx) = snapshot.cache_warmth.as_ref() else {
        return unknown_eval(
            LeverId::CacheWarmthBatching,
            "cache_context_missing",
            "Cache warmth batching is unknown because no last-repo/prefix timestamp was supplied."
                .to_owned(),
        );
    };

    let last_repo = non_empty_trimmed(ctx.last_repo.as_deref());
    let identity = ctx.confirmed_identity.as_ref().filter(|identity| {
        [
            &identity.provider_route,
            &identity.model,
            &identity.stable_prompt_prefix,
        ]
        .into_iter()
        .all(|part| !part.trim().is_empty())
    });
    let last_prefix = identity
        .map(|identity| identity.stable_prompt_prefix.clone())
        .or_else(|| non_empty_trimmed(ctx.last_prefix_key.as_deref()));
    if last_repo.is_none() && last_prefix.is_none() {
        return unknown_eval(
            LeverId::CacheWarmthBatching,
            "cache_identity_missing",
            "Cache warmth batching is unknown because both last_repo and last_prefix_key are missing."
                .to_owned(),
        );
    }
    let Some(last_at) = ctx.last_activity_at.filter(|t| t.is_finite()) else {
        return unknown_eval(
            LeverId::CacheWarmthBatching,
            "cache_timestamp_missing",
            "Cache warmth batching is unknown because last_activity_at is missing or invalid."
                .to_owned(),
        );
    };
    if last_at > snapshot.now_epoch_s {
        return unknown_eval(
            LeverId::CacheWarmthBatching,
            "future_cache_timestamp",
            "Cache warmth batching is unknown because last_activity_at is in the future."
                .to_owned(),
        );
    }

    let raw_age_s = snapshot.now_epoch_s - last_at;
    let raw_remaining_s = (cfg.cache_ttl_s - raw_age_s).max(0.0);
    let age_s = round_1(raw_age_s);
    let ttl_remaining_s = round_1(raw_remaining_s);
    let target_label = last_repo
        .as_deref()
        .or(last_prefix.as_deref())
        .unwrap_or("current prefix");

    let next_repo = non_empty_trimmed(ctx.next_repo.as_deref());
    let next_prefix = non_empty_trimmed(ctx.next_prefix_key.as_deref());

    let within_ttl = raw_age_s < cfg.cache_ttl_s;
    if let Some(identity) = identity.filter(|_| within_ttl) {
        let matching_task_ids: Vec<String> = snapshot
            .queued_tasks
            .iter()
            .filter(|task| {
                !task.id.trim().is_empty() && task.cache_identity.as_ref() == Some(identity)
            })
            .map(|task| task.id.trim().to_owned())
            .collect();

        if !matching_task_ids.is_empty() {
            let avoids_context_switch = matches!((&last_repo, &next_repo), (Some(a), Some(b)) if !a.eq_ignore_ascii_case(b))
                || matches!((&last_prefix, &next_prefix), (Some(a), Some(b)) if a != b);
            let expiring_soon = raw_remaining_s <= cfg.expiring_soon_threshold_s;
            let (state, reason) = if expiring_soon {
                (CacheWarmthState::ExpiringSoon, "warm_cache_expiring_soon")
            } else {
                (CacheWarmthState::Warm, "warm_cache_identity_batch_ready")
            };
            let switch_note = if avoids_context_switch {
                " before switching context"
            } else {
                ""
            };
            return LeverEvaluation {
                lever: LeverId::CacheWarmthBatching,
                enabled: true,
                status: LeverStatus::Actionable,
                reason: Some(reason.to_owned()),
                guidance: format!(
                    "Batch queued tasks ({}){switch_note} to reuse the confirmed prompt cache for '{target_label}' ({ttl_remaining_s:.0}s remaining, ~{:.0}% token weight).",
                    matching_task_ids.join(", "),
                    cfg.warm_hit_weight_pct,
                ),
                action: LeverAction::CacheWarmthBatch {
                    state,
                    repo: last_repo,
                    prefix_key: last_prefix,
                    age_s,
                    ttl_remaining_s,
                    warm_hit_weight_pct: Some(round_1(cfg.warm_hit_weight_pct)),
                    avoids_context_switch,
                    matching_task_ids,
                },
            };
        }
    }

    let best_group = largest_repo_batch(&snapshot.queued_tasks);

    let (status, reason, guidance, repo, matching_task_ids) =
        if let Some((batch_repo, task_ids)) = best_group {
            let guidance = format!(
                "Group queued '{batch_repo}' tasks ({}) into one back-to-back batch.",
                task_ids.join(", "),
            );
            (
                LeverStatus::Actionable,
                "group_same_repo_batch",
                guidance,
                Some(batch_repo),
                task_ids,
            )
        } else {
            let guidance = if within_ttl {
                "No queued task matches a confirmed prompt cache."
            } else {
                "The prompt cache TTL has expired."
            };
            (
                LeverStatus::NoActionNeeded,
                "no_cache_batch_queued",
                guidance.to_owned(),
                last_repo,
                Vec::new(),
            )
        };

    LeverEvaluation {
        lever: LeverId::CacheWarmthBatching,
        enabled: true,
        status,
        reason: Some(reason.to_owned()),
        guidance,
        action: LeverAction::CacheWarmthBatch {
            state: if within_ttl {
                CacheWarmthState::Unconfirmed
            } else {
                CacheWarmthState::Cold
            },
            repo,
            prefix_key: last_prefix,
            age_s,
            ttl_remaining_s,
            warm_hit_weight_pct: None,
            avoids_context_switch: false,
            matching_task_ids,
        },
    }
}

fn cache_config_is_valid(cfg: &CacheWarmthBatchingConfig) -> bool {
    [
        cfg.cache_ttl_s,
        cfg.warm_hit_weight_pct,
        cfg.expiring_soon_threshold_s,
    ]
    .into_iter()
    .all(f64::is_finite)
        && cfg.cache_ttl_s > 0.0
        && (0.0 < cfg.warm_hit_weight_pct && cfg.warm_hit_weight_pct <= 100.0)
        && cfg.expiring_soon_threshold_s >= 0.0
}

/// General batching groups queued work by repo regardless of cache identity: the
/// largest group of two or more, ties broken by repo name.
fn largest_repo_batch(queued_tasks: &[QueuedTask]) -> Option<(String, Vec<String>)> {
    let mut groups: BTreeMap<String, (String, Vec<String>)> = BTreeMap::new();
    for task in queued_tasks {
        if task.id.trim().is_empty() {
            continue;
        }
        if let Some(repo) = non_empty_trimmed(task.repo.as_deref()) {
            let key = repo.to_ascii_lowercase();
            let entry = groups.entry(key).or_insert_with(|| (repo, Vec::new()));
            entry.1.push(task.id.trim().to_owned());
        }
    }
    groups
        .into_iter()
        .filter(|(_, (_, ids))| ids.len() >= 2)
        .max_by(|(k1, (_, ids1)), (k2, (_, ids2))| ids1.len().cmp(&ids2.len()).then(k2.cmp(k1)))
        .map(|(_, pair)| pair)
}
