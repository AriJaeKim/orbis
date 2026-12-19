use super::ingest::ANTHROPIC_API_VERSION;
use super::*;
use crate::http::{BearerToken, Snapshot, route_with_custom_providers};
use crate::storage::tests::temp_root;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::{
    io::{Read, Write},
    sync::{Arc, Mutex},
};

mod ingestion;
mod loopback;
mod providers;

const TEST_TOKEN: &str = "provider-ingest-test-token-0123456789abcdef";

fn fixed_now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-09T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn bearer() -> BearerToken {
    BearerToken::new(TEST_TOKEN).unwrap()
}

fn http_req(method: &str, path: &str, body: Option<&[u8]>, auth: Option<&str>) -> Vec<u8> {
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n");
    if let Some(tok) = auth {
        req.push_str(&format!("Authorization: Bearer {tok}\r\n"));
    }
    if let Some(b) = body {
        req.push_str(&format!("Content-Length: {}\r\n", b.len()));
        req.push_str("\r\n");
        let mut out = req.into_bytes();
        out.extend_from_slice(b);
        out
    } else {
        req.push_str("\r\n");
        req.into_bytes()
    }
}

#[derive(Default)]
struct MapSecretLookup {
    entries: BTreeMap<String, String>,
}

impl MapSecretLookup {
    fn with(mut self, key: &str, val: &str) -> Self {
        self.entries.insert(key.to_owned(), val.to_owned());
        self
    }
}

impl SecretLookup for MapSecretLookup {
    fn lookup(&self, env_name: &str) -> Option<String> {
        self.entries.get(env_name).cloned()
    }
}

type MockHandler =
    Box<dyn Fn(&TransportRequest) -> Result<TransportResponse, IngestTransportError> + Send + Sync>;

struct MockTransport {
    calls: Mutex<Vec<TransportRequest>>,
    handler: MockHandler,
}

impl MockTransport {
    fn new(
        handler: impl Fn(&TransportRequest) -> Result<TransportResponse, IngestTransportError>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            handler: Box::new(handler),
        }
    }

    fn recorded_calls(&self) -> Vec<TransportRequest> {
        self.calls.lock().unwrap().clone()
    }
}

impl ProviderIngestTransport for MockTransport {
    fn execute(
        &self,
        request: &TransportRequest,
    ) -> Result<TransportResponse, IngestTransportError> {
        self.calls.lock().unwrap().push(request.clone());
        (self.handler)(request)
    }
}

#[test]
fn canonical_effort_levels_include_extended_tiers() {
    for level in ["low", "medium", "high", "xhigh", "max", "ultra", "persistent", "ultrathink"] {
        assert!(
            CANONICAL_EFFORT_LEVELS.contains(&level),
            "missing canonical effort level {level}"
        );
    }
}
