use super::{AnalyticsError, Connection, JST_OFFSET_SECS, ScorecardQuery, day_range_to_utc_ms};
use crate::analytics_sqlite::OpKind;

#[derive(Clone, Copy)]
pub(super) enum Window { Utc, Jst }

impl Window {
    pub(super) fn bounds(self, first: i32, last: i32) -> Result<(i64, i64), AnalyticsError> {
        let (start, end) = day_range_to_utc_ms(first, last).ok_or(AnalyticsError::InvalidInput)?;
        let offset_ms = match self {
            Self::Utc => 0,
            Self::Jst => i64::from(JST_OFFSET_SECS) * 1_000,
        };
        Ok((start - offset_ms, end - offset_ms))
    }

    /// Each projection uses the daily metric order followed by coverage and histograms.
    /// A read-only request can precede the writer's first schema upgrade.
    pub(super) fn metrics(
        self, conn: &Connection, q: &ScorecardQuery, bounds: [i64; 2],
    ) -> Result<(String, [i64; 2]), AnalyticsError> {
        let legacy = conn.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))? == 0;
        match self {
            Self::Utc => {
                let coverage = if legacy {
                    "pr_merged+pr_abandoned,pr_merged,ci_runs_total,ci_runs_total"
                } else {
                    "incomplete_cost,missing_rework,missing_flakes,missing_delay"
                };
                Ok((format!("SELECT repo_id,wave_id,model_id,task_class_id,
                    pr_merged,pr_abandoned,tokens_in,tokens_cached,tokens_write,tokens_out,tokens_reason,
                    cost_micro_usd,cache_save_micro_usd,unpriced_tokens,reviews_total,reviews_first_accept,
                    reviews_revise,rework_commits_72h,ci_runs_total,ci_rerun_pass_same_sha,ci_flake_delay_ms,
                    {coverage},ci_flake_hist_blob,cycle_hist_blob,review_hist_blob
                    FROM rollup_1d WHERE day_utc BETWEEN ?1 AND ?2"),
                    [i64::from(q.start_day), i64::from(q.end_day)]))
            }
            Self::Jst => Ok((digest_rows(legacy), bounds)),
        }
    }
}

/// UTC daily usage cannot be split at 15:00 UTC. Only timestamped facts and
/// model-call hours participate. The digest does not render histograms.
fn digest_rows(legacy: bool) -> String {
    let coverage = if legacy {
        "outcome=1,ci_runs_total,ci_runs_total"
    } else {
        "(outcome=1 AND NOT rework_measured),ci_runs_total*(1-flakes_measured),ci_runs_total*(1-delay_measured)"
    };
    let model_call = OpKind::ModelCall as i64;
    let mut sql = format!("SELECT repo_id,wave_id,author_model_id,task_class_id,
        outcome=1,outcome=2,tokens_processed,0,0,0,0,cost_micro_usd,0,
        CASE WHEN cost_complete THEN 0 ELSE MAX(tokens_processed,0) END,
        0,0,0,rework_commits_72h,ci_runs_total,ci_reruns_passed,ci_flake_delay_ms,
        NOT cost_complete,{coverage},NULL,NULL,NULL
        FROM pr_outcomes WHERE closed_ms BETWEEN ?1 AND ?2
        UNION ALL
        SELECT repo_id,0,model_id,task_class_id,
        0,0,tokens_in,tokens_cached,tokens_write,tokens_out,0,cost_micro_usd,cache_save_micro_usd,
        CASE WHEN priced_complete THEN 0 ELSE tokens_in+tokens_cached+tokens_write+tokens_out END,
        0,0,0,0,0,0,0,NOT priced_complete,0,0,0,NULL,NULL,NULL
        FROM rollup_1h WHERE bucket_ms BETWEEN ?1 AND ?2 AND op_kind={model_call}");
    if !legacy {
        sql.push_str(" UNION ALL
            SELECT repo_id,0,author_model_id,task_class_id,
            0,0,0,0,0,0,0,0,0,0,first_pass_eligible,first_pass_eligible AND verdict=1,verdict=2,
            0,0,0,0,0,0,0,0,NULL,NULL,NULL
            FROM review_outcomes WHERE ts_ms BETWEEN ?1 AND ?2 AND verdict<>0");
    }
    sql
}
