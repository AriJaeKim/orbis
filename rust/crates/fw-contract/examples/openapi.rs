#![forbid(unsafe_code)]
//! Run cargo run --manifest-path rust/Cargo.toml -p fw-contract --example openapi
//! to regenerate docs/openapi.v1.json. Pass -- --stdout for drift checks.

use fw_contract::CANONICAL_V1_ROUTES;
use serde_json::json;
use std::path::Path;

fn main() {
    let mut doc = json!({
        "openapi": "3.0.3",
        "info": {"title": "Orbis daemon core operations", "version": "1.0.0"},
        "components": {"securitySchemes": {"bearerAuth": {"type": "http", "scheme": "bearer"}}},
        "paths": {}
    });
    for route in CANONICAL_V1_ROUTES {
        let operation = &mut doc["paths"][route.path][route.method.to_ascii_lowercase()];
        assert!(operation.is_null(), "duplicate operation: {route:?}");
        *operation = json!({
            "summary": route.summary,
            "x-audience": format!("{:?}", route.audience),
            "security": if route.requires_auth { json!([{"bearerAuth": []}]) } else { json!([]) },
            "responses": {"2XX": {"description": "Successful operation"}}
        });
        if let Some(target) = route.alias_of {
            operation["x-alias-of"] = json!(target);
        }
    }
    let output = serde_json::to_string_pretty(&doc).unwrap() + "\n";
    if std::env::args().nth(1).as_deref() == Some("--stdout") {
        print!("{output}");
    } else {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        std::fs::write(root.join("docs/openapi.v1.json"), output).unwrap();
    }
}
