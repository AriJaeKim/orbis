//! Exact compact JSON sizing without an intermediate buffer.
#![forbid(unsafe_code)]

use std::io::{self, Write};

struct Counter(usize);

impl Write for Counter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0 += buf.len();
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) fn serialized_len(value: &impl serde::Serialize) -> usize {
    let mut counter = Counter(0);
    serde_json::to_writer(&mut counter, value).map_or(usize::MAX, |_| counter.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::rag_search::{enforce_byte_budget, MAX_LIMIT, MAX_RAG_MCP_BYTES};
    use serde_json::{json, Value};

    fn original(mut payload: Value, cap: usize) -> Value {
        if serde_json::to_vec(&payload).unwrap().len() > cap {
            payload["truncated"] = json!(true);
            while serde_json::to_vec(&payload).unwrap().len() > cap {
                payload["hits"]
                    .as_array_mut()
                    .unwrap()
                    .pop()
                    .expect("envelope fits");
            }
        }
        payload
    }

    #[test]
    fn exact_prefix_matches_serialization_for_every_cutoff() {
        let payload =
            json!({"hits": [null, "\u{65e5}\n\"\\", {"s": [1, true, 42.5]}], "truncated": false});
        let full = serde_json::to_vec(&payload).unwrap().len();
        assert_eq!(serialized_len(&payload), full);
        for cap in serialized_len(&json!({"hits": [], "truncated": true}))..=full {
            assert_eq!(
                enforce_byte_budget(payload.clone(), cap),
                original(payload.clone(), cap)
            );
        }
    }

    #[test]
    #[ignore = "manual timing comparison"]
    fn timing_enforce_byte_budget() {
        use std::hint::black_box;
        use std::time::Instant;
        let hits =
            vec![json!({"score": 1.25, "snippet": "abc\u{65e5}\u{672c}\n".repeat(100)}); MAX_LIMIT];
        let input = json!({"available": true, "hits": hits});
        let run = |trim: fn(Value, usize) -> Value| {
            let start = Instant::now();
            for _ in 0..100 {
                black_box(trim(black_box(input.clone()), MAX_RAG_MCP_BYTES));
            }
            start.elapsed()
        };
        assert_eq!(
            original(input.clone(), MAX_RAG_MCP_BYTES),
            enforce_byte_budget(input.clone(), MAX_RAG_MCP_BYTES)
        );
        let old = run(original);
        let new = run(enforce_byte_budget);
        eprintln!("100 budgets ({MAX_LIMIT} hits): original {old:?}, counted {new:?}");
    }
}
