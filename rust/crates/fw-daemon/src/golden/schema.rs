use super::{Result, canonical, limits::*, rank, require};
use crate::{experiment_eval::validate_case_id, thread_rag::MAX_SEARCH_LIMIT, thread_rank::Inputs};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Trace {
    pub version: u32,
    pub domain: String,
    pub trace_id: String,
    pub captured_at_utc: Option<String>,
    pub inputs: Inputs,
    pub observed: Option<rank::Output>,
    pub expected: Option<Oracle>,
    pub metadata: Metadata,
    pub content_sha256: String,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Oracle {
    pub relevant: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Metadata {
    adapter: String,
    redactor: u32,
    pub origin: String,
    latency_ms: Option<u64>,
    cost_nanousd: Option<u64>,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
}

pub fn id(s: &str) -> bool {
    rank::alias(s, "c-") && validate_case_id(s).is_ok()
}

pub struct ValidatedTrace(Trace);
impl ValidatedTrace {
    pub fn read(line: &[u8]) -> Result<Self> {
        let case: Trace = canonical::sealed(line, MAX_CASE_BYTES)?;
        let meta = &case.metadata;
        require(
            case.version == VERSION
                && case.domain == DOMAIN
                && id(&case.trace_id)
                && meta.adapter == ADAPTER
                && meta.redactor == VERSION
                && matches!(meta.origin.as_str(), "capture" | "fixture" | "authored"),
        )?;
        if let Some(time) = &case.captured_at_utc {
            let format = "%Y-%m-%dT%H:%M:%SZ";
            let dt =
                chrono::NaiveDateTime::parse_from_str(time, format).map_err(|_| super::INVALID)?;
            require(dt.format(format).to_string() == *time)?;
        } else {
            require(meta.origin == "authored")?;
        }
        rank::inputs(&case.inputs)?;
        if let Some(out) = &case.observed {
            require(out.hits.len() <= MAX_SEARCH_LIMIT)?;
            rank::refs(&case.inputs, &out.hits)?;
        }
        if let Some(label) = &case.expected {
            rank::refs(&case.inputs, &label.relevant)?;
        }
        require(
            canonical::hash(&canonical::excluding(&case, "content_sha256")?) == case.content_sha256,
        )?;
        Ok(Self(case))
    }

    pub fn case(&self) -> &Trace {
        &self.0
    }
}
