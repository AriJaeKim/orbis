use super::*;
use crate::thread_rank::Params;
use canonical::{encode, excluding, hash};
use serde_json::{Value, json};

mod parity;
mod schema;
mod scoring;
mod suite;

fn vector() -> Value {
    serde_json::from_str(include_str!("vector.json")).unwrap()
}
fn resign(mut value: Value) -> Vec<u8> {
    value["content_sha256"] = json!(hash(&excluding(&value, "content_sha256").unwrap()));
    encode(&value).unwrap()
}
fn rows(count: usize) -> Vec<u8> {
    let mut bytes = Vec::new();
    for n in 1..=count {
        let mut case = vector();
        case["trace_id"] = json!(format!("c-{n:06}"));
        case["inputs"]["total_doc_len"] = json!(15 + n);
        bytes.extend(resign(case));
        bytes.push(b'\n');
    }
    bytes
}
fn bundle() -> DevelopmentBundle {
    seal_development(&rows(3), 0.5, None, Some(vec!["c-000003".into()]), 42, 1).unwrap()
}
fn accepted(bytes: &[u8]) -> bool {
    super::schema::ValidatedTrace::read(bytes).is_ok()
}
mod isolation;
