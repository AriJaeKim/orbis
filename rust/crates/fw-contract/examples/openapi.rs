#![forbid(unsafe_code)]
//! Run cargo run --manifest-path rust/Cargo.toml -p fw-contract --example openapi
//! to regenerate docs/openapi.v1.json. Pass -- --stdout for drift checks.

use fw_contract::{AUTH_LOGOUT, CANONICAL_V1_ROUTES};
use serde_json::{Value, to_value};
use std::collections::BTreeMap;
use std::path::Path;

// Serialize sorted entries even if another crate enables serde_json/preserve_order.
fn object<const N: usize>(entries: [(&str, Value); N]) -> Value {
    to_value(BTreeMap::from(entries)).unwrap()
}

const SESSION: &str = "sessionCookie";
const STAGING_SESSION: &str = "stagingSessionCookie";

fn cookie(name: &str) -> Value {
    object([
        ("type", "apiKey".into()),
        ("in", "cookie".into()),
        ("name", name.into()),
    ])
}

fn main() {
    let mut paths = BTreeMap::new();
    for route in CANONICAL_V1_ROUTES {
        let security = if route.path == AUTH_LOGOUT {
            // Logout also clears a stale or missing cookie. A bearer cannot select the session.
            vec![
                object([(SESSION, Value::Array(vec![]))]),
                object([(STAGING_SESSION, Value::Array(vec![]))]),
                object([]),
            ]
        } else if route.requires_auth {
            vec![object([("bearerAuth", Value::Array(vec![]))])]
        } else {
            vec![]
        };
        let response = object([("description", "Successful operation".into())]);
        let mut operation = BTreeMap::from([
            ("summary", route.summary.into()),
            ("x-audience", format!("{:?}", route.audience).into()),
            ("security", Value::Array(security)),
            ("responses", object([("2XX", response)])),
        ]);
        if route.path.contains("{id}") {
            operation.insert("parameters", Value::Array(vec![object([
                ("name", "id".into()),
                ("in", "path".into()),
                ("required", true.into()),
                ("schema", object([("type", "string".into())])),
            ])]));
        }
        if let Some(target) = route.alias_of {
            operation.insert("x-alias-of", target.into());
        }
        let methods = paths.entry(route.path).or_insert_with(BTreeMap::new);
        let previous = methods.insert(route.method.to_ascii_lowercase(), operation);
        assert!(previous.is_none(), "duplicate operation: {route:?}");
    }
    let bearer = object([("type", "http".into()), ("scheme", "bearer".into())]);
    let schemes = object([
        ("bearerAuth", bearer),
        (SESSION, cookie("fw_session")),
        (STAGING_SESSION, cookie("fw_session_staging")),
    ]);
    let doc = object([
        ("openapi", "3.0.3".into()),
        (
            "info",
            object([
                ("title", "Orbis daemon core operations".into()),
                ("version", "1.0.0".into()),
            ]),
        ),
        ("components", object([("securitySchemes", schemes)])),
        ("paths", to_value(paths).unwrap()),
    ]);
    let output = serde_json::to_string_pretty(&doc).unwrap() + "\n";
    if std::env::args().nth(1).as_deref() == Some("--stdout") {
        print!("{output}");
    } else {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        std::fs::write(root.join("docs/openapi.v1.json"), output).unwrap();
    }
}
