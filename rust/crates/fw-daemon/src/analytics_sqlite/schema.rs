use rusqlite::{Connection, TransactionBehavior};

pub(super) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS ci_observations (
 repo_id INTEGER NOT NULL, pr_number INTEGER NOT NULL, head TEXT NOT NULL, failed INTEGER NOT NULL,
 ts_ms INTEGER NOT NULL, PRIMARY KEY(repo_id,pr_number,head,failed)) WITHOUT ROWID, STRICT;
CREATE INDEX IF NOT EXISTS ci_observations_time ON ci_observations(ts_ms);
CREATE TABLE IF NOT EXISTS dim_dict (kind INTEGER NOT NULL CHECK(kind IN (1,2,3,4,5,6)),
 id INTEGER NOT NULL, label TEXT NOT NULL CHECK(length(label)<=128), PRIMARY KEY(kind,id)) WITHOUT ROWID, STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS dim_dict_label ON dim_dict(kind,label);
CREATE TABLE IF NOT EXISTS rollup_watermark (tier TEXT PRIMARY KEY CHECK(tier IN ('5m','1h','1d')),
 last_bucket_ms INTEGER NOT NULL CHECK(last_bucket_ms>=0)) WITHOUT ROWID, STRICT;
CREATE TABLE IF NOT EXISTS rollup_5m (bucket_ms INTEGER NOT NULL, op_kind INTEGER NOT NULL,
 provider_id INTEGER NOT NULL, model_id INTEGER NOT NULL, node_id INTEGER NOT NULL,
 sample_count INTEGER NOT NULL, error_count INTEGER NOT NULL, sum_ms INTEGER NOT NULL,
 max_ms INTEGER NOT NULL, tokens_in INTEGER NOT NULL, tokens_cached INTEGER NOT NULL,
 tokens_write INTEGER NOT NULL, tokens_out INTEGER NOT NULL, cost_micro_usd INTEGER NOT NULL,
 priced_complete INTEGER NOT NULL CHECK(priced_complete IN (0,1)), hist_blob BLOB NOT NULL,
 PRIMARY KEY(bucket_ms,op_kind,provider_id,model_id,node_id)) WITHOUT ROWID, STRICT;
CREATE TABLE IF NOT EXISTS rollup_1h (bucket_ms INTEGER NOT NULL, op_kind INTEGER NOT NULL,
 provider_id INTEGER NOT NULL, model_id INTEGER NOT NULL, repo_id INTEGER NOT NULL,
 task_class_id INTEGER NOT NULL, node_id INTEGER NOT NULL, sample_count INTEGER NOT NULL,
 error_count INTEGER NOT NULL, sum_ms INTEGER NOT NULL, max_ms INTEGER NOT NULL,
 tokens_in INTEGER NOT NULL, tokens_cached INTEGER NOT NULL, tokens_write INTEGER NOT NULL,
 tokens_out INTEGER NOT NULL, cost_micro_usd INTEGER NOT NULL, cache_save_micro_usd INTEGER NOT NULL,
 priced_complete INTEGER NOT NULL CHECK(priced_complete IN (0,1)), hist_blob BLOB NOT NULL,
 PRIMARY KEY(bucket_ms,op_kind,provider_id,model_id,repo_id,task_class_id,node_id)) WITHOUT ROWID, STRICT;
CREATE INDEX IF NOT EXISTS rollup_1h_model_time ON rollup_1h(model_id,bucket_ms,sample_count,error_count,cost_micro_usd);
CREATE TABLE IF NOT EXISTS rollup_1d (day_utc INTEGER NOT NULL, repo_id INTEGER NOT NULL,
 wave_id INTEGER NOT NULL, provider_id INTEGER NOT NULL, model_id INTEGER NOT NULL,
 task_class_id INTEGER NOT NULL, pr_merged INTEGER NOT NULL, pr_abandoned INTEGER NOT NULL,
 tokens_in INTEGER NOT NULL, tokens_cached INTEGER NOT NULL, tokens_write INTEGER NOT NULL,
 tokens_out INTEGER NOT NULL, tokens_reason INTEGER NOT NULL, cost_micro_usd INTEGER NOT NULL,
 cache_save_micro_usd INTEGER NOT NULL, unpriced_tokens INTEGER NOT NULL, reviews_total INTEGER NOT NULL,
 reviews_first_accept INTEGER NOT NULL, reviews_revise INTEGER NOT NULL, rework_commits_72h INTEGER NOT NULL,
 ci_runs_total INTEGER NOT NULL, ci_rerun_pass_same_sha INTEGER NOT NULL, ci_flake_delay_ms INTEGER NOT NULL,
 ci_flake_hist_blob BLOB NOT NULL, cycle_hist_blob BLOB NOT NULL, review_hist_blob BLOB NOT NULL,
 PRIMARY KEY(day_utc,repo_id,wave_id,provider_id,model_id,task_class_id)) WITHOUT ROWID, STRICT;
CREATE TABLE IF NOT EXISTS pr_outcomes (repo_id INTEGER NOT NULL, pr_number INTEGER NOT NULL,
 day_utc INTEGER NOT NULL, wave_id INTEGER NOT NULL, author_provider_id INTEGER NOT NULL,
 author_model_id INTEGER NOT NULL, task_class_id INTEGER NOT NULL, outcome INTEGER NOT NULL CHECK(outcome IN (1,2)),
 opened_ms INTEGER NOT NULL, ready_ms INTEGER, first_review_ms INTEGER, closed_ms INTEGER NOT NULL,
 review_rounds INTEGER NOT NULL, first_pass_accept INTEGER NOT NULL CHECK(first_pass_accept IN (0,1)),
 rework_commits_72h INTEGER NOT NULL DEFAULT 0, ci_runs_total INTEGER NOT NULL,
 ci_reruns_passed INTEGER NOT NULL, ci_flake_delay_ms INTEGER NOT NULL, repair_attempts INTEGER NOT NULL,
 tokens_processed INTEGER NOT NULL, cost_micro_usd INTEGER NOT NULL,
 cost_complete INTEGER NOT NULL CHECK(cost_complete IN (0,1)), PRIMARY KEY(repo_id,pr_number)) WITHOUT ROWID, STRICT;
CREATE INDEX IF NOT EXISTS pr_outcomes_day ON pr_outcomes(day_utc,outcome,author_model_id);
CREATE TABLE IF NOT EXISTS review_outcomes (review_id TEXT NOT NULL, day_utc INTEGER NOT NULL,
 repo_id INTEGER NOT NULL, author_model_id INTEGER NOT NULL, reviewer_family_id INTEGER NOT NULL,
 task_class_id INTEGER NOT NULL, round_num INTEGER NOT NULL,
 coverage_complete INTEGER NOT NULL CHECK(coverage_complete IN (0,1)),
 verdict INTEGER NOT NULL CHECK(verdict IN (0,1,2)), turnaround_min INTEGER NOT NULL,
 PRIMARY KEY(review_id)) WITHOUT ROWID, STRICT;
CREATE INDEX IF NOT EXISTS review_outcomes_day ON review_outcomes(day_utc,reviewer_family_id,author_model_id);
CREATE TABLE IF NOT EXISTS host_balance_1h (hour_ms INTEGER NOT NULL, node_id INTEGER NOT NULL,
 samples INTEGER NOT NULL, sum_ram_bp INTEGER NOT NULL, sum_cpu_bp INTEGER NOT NULL,
 weight_bp INTEGER NOT NULL, heavy_jobs_cnt INTEGER NOT NULL, guard_breach_s INTEGER NOT NULL,
 peer_idle_s INTEGER NOT NULL, PRIMARY KEY(hour_ms,node_id)) WITHOUT ROWID, STRICT;";

/// Earlier databases have neither measurement flags nor review timestamps.
/// Keep their totals, but never infer measured zeros or a JST review date.
pub(super) fn upgrade(conn: &mut Connection) -> rusqlite::Result<()> {
    let version = |conn: &Connection| conn.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0));
    if version(conn)? >= 2 { return Ok(()); }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if version(&tx)? == 0 {
        tx.execute_batch("
            ALTER TABLE rollup_1d ADD COLUMN incomplete_cost INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE rollup_1d ADD COLUMN missing_rework INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE rollup_1d ADD COLUMN missing_flakes INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE rollup_1d ADD COLUMN missing_delay INTEGER NOT NULL DEFAULT 0;
            UPDATE rollup_1d SET incomplete_cost=pr_merged+pr_abandoned,
                missing_rework=pr_merged, missing_flakes=ci_runs_total, missing_delay=ci_runs_total
                WHERE pr_merged+pr_abandoned>0;
            ALTER TABLE pr_outcomes ADD COLUMN rework_measured INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE pr_outcomes ADD COLUMN flakes_measured INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE pr_outcomes ADD COLUMN delay_measured INTEGER NOT NULL DEFAULT 0;
            CREATE INDEX pr_outcomes_closed ON pr_outcomes(closed_ms);
            ALTER TABLE review_outcomes ADD COLUMN ts_ms INTEGER;
            ALTER TABLE review_outcomes ADD COLUMN first_pass_eligible INTEGER NOT NULL DEFAULT 0;
            CREATE INDEX review_outcomes_time ON review_outcomes(ts_ms);
            PRAGMA user_version=1;
        ")?;
    }
    if version(&tx)? == 1 {
        // Earlier writers used false even when peer idle was never observed.
        tx.execute_batch("
            ALTER TABLE host_balance_1h ADD COLUMN peer_idle_samples INTEGER NOT NULL DEFAULT 0;
            PRAGMA user_version=2;
        ")?;
    }
    tx.commit()
}
