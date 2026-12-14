use super::{Result, canonical::digest, limits::*};
use crate::thread_rank::Inputs;
use serde_json::json;

pub fn semantic(input: &Inputs) -> Result<String> {
    let mut docs: Vec<_> = input.docs.iter().collect();
    docs.sort_by_key(|d| d.tie_order);
    let normalized: Vec<_> = docs.into_iter().enumerate().map(|(ordinal, d)| json!({
        "len":d.len, "tf":d.tf, "title_hit":d.title_hit, "phrase_hit":d.phrase_hit,
        "trigram_overlap":d.trigram_overlap, "trigram_total":d.trigram_total, "tie_order":ordinal,
    })).collect();
    digest(&json!(["semantic-v1", DOMAIN, ADAPTER, {
        "doc_count":input.doc_count, "total_doc_len":input.total_doc_len,
        "df":input.df, "docs":normalized
    }]))
}
