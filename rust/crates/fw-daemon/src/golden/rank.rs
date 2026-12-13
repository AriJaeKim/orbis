use super::{INVALID, Result, canonical, limits::*, require};
use crate::{
    experiment_engine::MAX_PARAMS_BYTES,
    thread_rag::{MAX_QUERY_BYTES, MAX_SEARCH_LIMIT},
    thread_rank::{Inputs, Params},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeSet;

pub fn alias(id: &str, prefix: &str) -> bool {
    id.strip_prefix(prefix)
        .is_some_and(|n| n.len() == ALIAS_DIGITS && n.bytes().all(|b| b.is_ascii_digit()))
}

pub fn inputs(input: &Inputs) -> Result<()> {
    let terms = input.df.len();
    require((1..=MAX_QUERY_BYTES).contains(&terms) && input.docs.len() <= input.doc_count)?;
    let mut df = vec![0; terms];
    let mut refs = BTreeSet::new();
    let mut ties = BTreeSet::new();
    let mut min_len = input.doc_count - input.docs.len();
    for doc in &input.docs {
        require(
            alias(&doc.alias, "d-")
                && refs.insert(&doc.alias)
                && doc.tie_order < input.docs.len()
                && ties.insert(doc.tie_order)
                && doc.tf.len() == terms
                && doc.title_hit.len() == terms
                && doc.trigram_total == input.docs[0].trigram_total
                && doc.trigram_total <= crate::thread_rag::MAX_TRIGRAM_CHARS
                && doc.trigram_overlap <= doc.trigram_total
                && (!doc.phrase_hit || terms > 1),
        )?;
        let mut count = 0usize;
        for (i, &tf) in doc.tf.iter().enumerate() {
            require(!doc.title_hit[i] || tf > 0)?;
            df[i] += usize::from(tf > 0);
            count = count.checked_add(tf).ok_or(INVALID)?;
        }
        require(count > 0 && count <= doc.len)?;
        min_len = min_len.checked_add(doc.len).ok_or(INVALID)?;
    }
    require(
        input.df == df
            && min_len <= input.total_doc_len
            && (input.docs.len() < input.doc_count || min_len == input.total_doc_len),
    )
}

pub fn refs(input: &Inputs, refs: &[String]) -> Result<()> {
    let mut seen = BTreeSet::new();
    require(
        refs.iter()
            .all(|r| seen.insert(r) && input.docs.iter().any(|d| d.alias == *r)),
    )
}

pub fn params(bytes: &[u8]) -> Result<Params> {
    let v = canonical::parse(bytes, MAX_PARAMS_BYTES)?;
    require(v["search_limit"].as_u64().is_some())?;
    let p: Params = serde_json::from_value(v).map_err(|_| INVALID)?;
    require(
        (1..=MAX_SEARCH_LIMIT).contains(&p.search_limit)
            && (0.0..=1.0).contains(&p.min_multi_term_coverage_ratio)
            && [
                p.title_match_boost,
                p.exact_phrase_bonus,
                p.trigram_bonus_weight,
            ]
            .into_iter()
            .all(|v| (0.0..=MAX_RANK_WEIGHT).contains(&v)),
    )?;
    Ok(p)
}

pub fn param_hash(p: &Params) -> Result<String> {
    use canonical::bits;
    canonical::digest(&json!({
        "search_limit":p.search_limit,
        "title_match_boost":bits(p.title_match_boost),
        "exact_phrase_bonus":bits(p.exact_phrase_bonus),
        "trigram_bonus_weight":bits(p.trigram_bonus_weight),
        "min_multi_term_coverage_ratio":bits(p.min_multi_term_coverage_ratio),
    }))
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Output {
    pub hits: Vec<String>,
}

#[cfg(any(test, target_os = "linux"))]
pub fn run(input: &Inputs, p: &Params) -> Output {
    Output {
        hits: crate::thread_rank::rank(input, p)
            .hits
            .into_iter()
            .map(|(i, _)| input.docs[i].alias.clone())
            .collect(),
    }
}
