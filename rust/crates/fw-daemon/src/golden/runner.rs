use super::{
    HELD, Result,
    canonical::*,
    limits::*,
    provenance::Build,
    rank::{self, Output},
    receipt,
    schema::Trace,
    suite::Suite,
};
use crate::{
    experiment_eval::{ScoreSource, require_same_cases},
    thread_rank::{Inputs, Params},
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

#[derive(Serialize)]
pub struct Request<'a> {
    pub inputs: &'a Inputs,
    pub params: &'a Params,
    pub virtual_start_ms: u64,
    pub seed: u64,
}

pub fn case_seed(seed: u64, input: &Inputs) -> Result<u64> {
    let hash = Sha256::digest(encode(&(seed, input))?);
    let mut bytes = [0; CASE_SEED_BYTES];
    bytes.copy_from_slice(&hash[..CASE_SEED_BYTES]);
    Ok(u64::from_be_bytes(bytes))
}

#[derive(Serialize)]
pub struct Measurement {
    case_id: String,
    evaluable: bool,
    stable: bool,
    safe: bool,
    hit_at_k: Option<bool>,
    reciprocal_rank: Option<String>,
    exact_match: Option<bool>,
    pub score: Option<String>,
    unknown_fields: Vec<&'static str>,
    output_sha256: String,
}

pub fn measure(case: &Trace, output: &Output, limit: usize) -> Result<(Measurement, Option<f64>)> {
    if encode(output)?.len() > MAX_WORKER_OUTPUT_BYTES
        || output.hits.len() > limit
        || rank::refs(&case.inputs, &output.hits).is_err()
    {
        return Err(HELD);
    }
    let mut metric = Measurement {
        case_id: case.trace_id.clone(),
        evaluable: case.expected.is_some(),
        stable: true,
        safe: true,
        hit_at_k: None,
        reciprocal_rank: None,
        exact_match: None,
        score: None,
        unknown_fields: vec![],
        output_sha256: digest(output)?,
    };
    let Some(label) = &case.expected else {
        metric.unknown_fields.push("expected");
        return Ok((metric, None));
    };
    let score = if label.relevant.is_empty() {
        let correct = output.hits.is_empty();
        metric.exact_match = Some(correct);
        f64::from(correct)
    } else {
        let hit = output
            .hits
            .iter()
            .take(RECALL_K.min(limit))
            .position(|r| label.relevant.contains(r));
        let rr = hit.map_or(0.0, |pos| 1.0 / (pos + 1) as f64);
        metric.hit_at_k = Some(hit.is_some());
        metric.reciprocal_rank = Some(bits(rr));
        rr
    };
    metric.score = Some(bits(score));
    Ok((metric, Some(score)))
}

#[derive(Serialize)]
struct Evidence {
    inputs_sha256: String,
    repeat_sha256: Vec<String>,
    metric: Measurement,
}

pub type Scores = BTreeMap<String, f64>;
pub struct Side {
    pub scores: Scores,
    pub params_sha256: String,
    pub evidence_sha256: String,
}
pub fn deadline() -> Instant {
    Instant::now() + Duration::from_millis(RUN_DEADLINE_MS)
}

pub fn compare(
    suite: &Suite,
    params: [&Params; 2],
    build: &Build,
    until: Instant,
    mut invoke: impl FnMut(&Request<'_>, Instant) -> Result<Output>,
) -> Result<Vec<u8>> {
    let m = &suite.manifest;
    let mut run = |p: &Params| -> Result<Side> {
        let mut scores = Scores::new();
        let mut evidence = Vec::new();
        let params_sha256 = rank::param_hash(p)?;
        for (key, row) in &suite.cases {
            let case = row.case();
            let request = Request {
                inputs: &case.inputs,
                params: p,
                virtual_start_ms: m.virtual_start_ms,
                seed: case_seed(m.seed, &case.inputs)?,
            };
            let inputs_sha256 = digest(&case.inputs)?;
            let mut repeats = Vec::with_capacity(REPEAT_COUNT);
            let mut first = None;
            for _ in 0..REPEAT_COUNT {
                let start = Instant::now();
                if start >= until {
                    return Err(HELD);
                }
                let stop = until.min(start + Duration::from_millis(WORKER_DEADLINE_MS));
                let out = invoke(&request, stop)?;
                let elapsed = start.elapsed();
                if elapsed >= stop.duration_since(start) {
                    return Err(HELD);
                }
                let decision = digest(&(
                    &inputs_sha256,
                    &params_sha256,
                    request.seed,
                    request.virtual_start_ms,
                    &out,
                ))?;
                if let Some(previous) = &first {
                    if encode(previous)? != encode(&out)? || repeats.first() != Some(&decision) {
                        return Err(HELD);
                    }
                } else {
                    first = Some(out);
                }
                repeats.push(decision);
            }
            let (metric, score) = measure(case, &first.ok_or(HELD)?, p.search_limit)?;
            scores.insert(key.clone(), score.ok_or(HELD)?);
            evidence.push(Evidence {
                inputs_sha256,
                repeat_sha256: repeats,
                metric,
            });
        }
        if !scores.keys().eq(suite.cases.keys()) {
            return Err(HELD);
        }
        Ok(Side {
            scores,
            params_sha256,
            evidence_sha256: digest(&evidence)?,
        })
    };
    let baseline = run(params[0])?;
    let candidate = run(params[1])?;
    require_same_cases(&baseline.scores, &candidate.scores).map_err(|_| HELD)?;
    let source = if suite
        .cases
        .values()
        .all(|t| t.case().metadata.origin == "fixture")
    {
        ScoreSource::DryRunFixture
    } else {
        ScoreSource::EvalRun
    };
    let bytes = receipt::standalone(suite, build, source, baseline, candidate)?;
    if Instant::now() >= until {
        return Err(HELD);
    }
    Ok(bytes)
}
