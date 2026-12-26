use serde::{Deserialize, Serialize};
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupBy {
    #[default]
    None,
    Model,
    Repo,
    TaskClass,
    Wave,
}

#[derive(Debug, Clone)]
pub struct ScorecardQuery {
    pub window_label: String,
    pub start_day: i32,
    pub end_day: i32,
    pub repo: Option<String>,
    pub group_by: GroupBy,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DataCompleteness {
    pub pr_outcomes_coverage: String,
    pub cost_complete: bool,
    pub unpriced_tokens: i64,
    pub hosts_sampled: u64,
    pub merged_prs: i64,
    pub abandoned_prs: i64,
    pub reviews_total: i64,
    pub ci_runs_total: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FleetKpis {
    pub first_pass_accept_rate: Option<f64>,
    pub rework_ratio: Option<f64>,
    pub tokens_per_merged_pr: Option<f64>,
    pub usd_per_merged_pr: Option<f64>,
    pub priced_usd_per_merged_pr: Option<f64>,
    pub cache_net_savings_usd: Option<f64>,
    pub cache_hit_pct: Option<f64>,
    pub ci_flake_delay_ms_total: Option<i64>,
    pub ci_flake_delay_ms_p50: Option<u64>,
    pub ci_flake_delay_ms_p95: Option<u64>,
    pub ci_flake_rate: Option<f64>,
    pub load_balance_jain_index: Option<f64>,
    pub guard_breach_asymmetry_pct: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct QuantileSummary {
    pub p50: Option<u64>,
    pub p95: Option<u64>,
    pub sample_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BreakdownRow {
    pub group: String,
    pub merged_prs: i64,
    pub reviews_total: i64,
    pub first_pass_accept_rate: Option<f64>,
    pub rework_ratio: Option<f64>,
    pub tokens_per_merged_pr: Option<f64>,
    pub usd_per_merged_pr: Option<f64>,
    pub cache_net_savings_usd: Option<f64>,
    pub ci_flake_rate: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FleetScorecard {
    pub window_label: String,
    pub start_day: i32,
    pub end_day: i32,
    pub data_completeness: DataCompleteness,
    pub kpis: FleetKpis,
    pub cycle_time_minutes: QuantileSummary,
    pub review_turnaround_minutes: QuantileSummary,
    pub breakdown: Vec<BreakdownRow>,
}
