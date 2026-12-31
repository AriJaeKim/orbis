use serde::{Deserialize, Serialize};
/// Single recently merged PR entry projected into `merged_prs.items`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergedPrItem {
    pub number: u64,
    pub title: String,
    #[serde(rename = "mergedAt", default, skip_serializing_if = "Option::is_none")]
    pub merged_at: Option<String>,
    #[serde(
        rename = "headRefName",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub head_ref_name: Option<String>,
    #[serde(
        rename = "headRefOid",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub head_ref_oid: Option<String>,
    #[serde(default)]
    pub head_short: Option<String>,
    #[serde(default)]
    pub url: String,
}

pub(crate) type CachedMergedPrs = fn(&std::path::Path) -> Vec<MergedPrItem>;
