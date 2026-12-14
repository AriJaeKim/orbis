use super::{
    HELD, Mode, Result,
    canonical::{bits, digest, encode},
    limits::*,
    provenance::Build,
    runner::{Scores, Side},
    suite::Suite,
};
use crate::{
    experiment_eval::{ScoreSource, split_scores, validate_case_scores},
    storage,
};
use serde_json::{Value, json};

fn means(suite: &Suite, scores: &Scores) -> Result<(f64, Option<f64>)> {
    let m = &suite.manifest;
    match suite.mode {
        Mode::Search => {
            validate_case_scores(scores).map_err(|_| HELD)?;
            if scores.is_empty() || !scores.keys().eq(&m.search_ids) {
                return Err(HELD);
            }
            Ok((scores.values().sum::<f64>() / scores.len() as f64, None))
        }
        Mode::Evaluate => {
            if !scores.keys().eq(m.case_digests.keys()) {
                return Err(HELD);
            }
            let result = split_scores(scores, &m.heldout_ids).map_err(|_| HELD)?;
            Ok((result.search, Some(result.heldout)))
        }
    }
}

fn split(scheduled: usize, measured: Option<(f64, f64)>) -> Value {
    let count = measured.map(|_| scheduled);
    json!({
        "status":if measured.is_some(){"complete"}else{"not_run"},
        "scheduled":scheduled,"evaluable":count,"stable":count,"unknown":measured.map(|_|0),
        "baseline_mean":measured.map(|(a,_)|bits(a)),
        "candidate_mean":measured.map(|(_,b)|bits(b)),
        "delta":measured.map(|(a,b)|bits(b-a)),
        "metrics":measured.map(|_|"reciprocal_rank_or_abstention"),
    })
}

pub fn standalone(
    suite: &Suite,
    build: &Build,
    source: ScoreSource,
    baseline: Side,
    candidate: Side,
) -> Result<Vec<u8>> {
    let m = &suite.manifest;
    let (a, ah) = means(suite, &baseline.scores)?;
    let (b, bh) = means(suite, &candidate.scores)?;
    let n = suite.cases.len();
    let mut receipt = json!({
        "version":VERSION,"kind":"standalone","recordable":false,"mode":suite.mode,
        "build_trust":build.trust,"commit_sha":build.commit,"target":env!("ORBIS_BUILD_TARGET"),
        "worker_sha256":build.worker,"artifact_manifest_sha256":build.manifest,"protocol":VERSION,
        "suite_sha256":m.suite_sha256,"split_sha256":m.split()?,"split_ratio":m.split_ratio,
        "domain":DOMAIN,"adapter":ADAPTER,"scorer":SCORER,
        "baseline_params_sha256":baseline.params_sha256,"candidate_params_sha256":candidate.params_sha256,
        "seed":m.seed,"virtual_start_ms":m.virtual_start_ms,"source":source,
        "coverage":{"scheduled":n,"evaluable":n,"stable":n,"unknown":0},
        "violations":0,"determinism":{"repeats":REPEAT_COUNT,"stable":true},
        "split_metrics":{"search":split(m.search_ids.len(),Some((a,b))),
            "heldout":split(m.heldout_ids.len(),ah.zip(bh))}
    });
    let comparison = digest(&(
        &receipt,
        &build.cli,
        baseline.evidence_sha256,
        candidate.evidence_sha256,
    ))?;
    receipt["comparison_sha256"] = json!(comparison);
    receipt["run_id"] = json!(storage::nonce().map_err(|_| HELD)?);
    receipt["status"] = json!("complete");
    encode(&receipt)
}
