use super::*;
#[test]
fn published_contract_matches_runtime() {
    let spec = template();
    assert!(TEMPLATE.starts_with(&format!("# Custom Core v{}", spec["version"])));
    assert_eq!(
        SCHEMA["$id"],
        format!("urn:orbis:custom-core:{}", spec["version"])
    );
    assert_eq!(spec["template"], TEMPLATE);
    assert_eq!(spec["examples"].as_array().unwrap().len(), 2);
    let fields = &SCHEMA["properties"];
    assert_eq!(fields["id"]["pattern"], ID);
    for key in ["model", "provider", "harness"] {
        assert_eq!(fields[key]["pattern"], TARGET);
    }
    assert_eq!(fields["profile"]["enum"], json!(["inherit", "local-only"]));
    assert_eq!(fields["verification"]["enum"], json!(["none", "evidence"]));
    assert_eq!(SCHEMA["additionalProperties"], false);
    assert_eq!(
        SCHEMA["required"],
        json!([
            "id",
            "name",
            "description",
            "instructions",
            "model",
            "provider",
            "harness",
            "trigger",
            "profile",
            "verification",
            "enabled"
        ])
    );
    assert_eq!(
        fields.as_object().unwrap().len(),
        SCHEMA["required"].as_array().unwrap().len()
    );
    for ex in spec["examples"].as_array().unwrap() {
        assert!(valid(ex));
        for k in SCHEMA["required"].as_array().unwrap() {
            let key = k.as_str().unwrap();
            let f = &fields[key];
            assert!(f["description"].is_string());
            let mut v = ex.clone();
            v.as_object_mut().unwrap().remove(key);
            assert!(!valid(&v));
            if let Some(n) = f["maxLength"].as_u64() {
                v[key] = json!("a".repeat(n as usize + 1));
                assert!(!valid(&v));
            }
        }
    }
    for id in [
        "user-",
        "user--bad",
        "review",
        "user-x/",
        "user-X",
        "user-x-",
    ] {
        assert!(!valid_slug(id))
    }
    assert!(!verified("Evidence:   "));
    assert!(verified("Result\nEvidence: checked"));
}
fn verify_body(endpoint: &str) -> Value {
    let body = serde_json::to_vec(&json!({ "endpoint": endpoint })).unwrap();
    let res = verify_endpoint(&body);
    assert_eq!(res.status, 200);
    serde_json::from_slice(&res.body).unwrap()
}
#[test]
fn verify_refuses_network_device_and_redirected_paths() {
    let fixture = crate::storage::tests::RedirectFixture::new("core-redirect");
    for endpoint in [
        r"\\host\share\core.exe",
        r"\\?\UNC\host\share\core.exe",
        r"\\.\pipe\core",
        r"\\?\GLOBALROOT\Device\core",
        "//host/share/core",
        "unix:////host/share/socket",
        fixture.link.to_str().unwrap(),
        fixture.link.join("core.exe").to_str().unwrap(),
    ] {
        let body = serde_json::to_vec(&json!({ "endpoint": endpoint })).unwrap();
        assert_eq!(verify_endpoint(&body).status, 400, "{endpoint}");
    }
}

#[test]
fn verify_checks_local_binaries_without_running_them() {
    let dir = crate::storage::tests::temp_root("fw-core-verify");
    let name = if cfg!(unix) { "fw-core" } else { "fw-core.exe" };
    let bin = dir.join(name);
    std::fs::write(&bin, b"#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let ok = verify_body(bin.to_str().unwrap());
    assert_eq!(ok["ok"], true);
    assert_eq!(ok["kind"], "binary");
    assert_eq!(ok["executed"], false);
    assert_eq!(ok["checks"].as_array().unwrap().len(), 3);
    let missing = verify_body(dir.join("absent").to_str().unwrap());
    assert_eq!(missing["ok"], false);
    assert_eq!(missing["checks"], json!([{"check": "exists", "ok": false}]));
    let folder = verify_body(dir.to_str().unwrap());
    assert_eq!(
        folder["checks"][1],
        json!({"check": "regular_file", "ok": false})
    );
    let sock = verify_body("unix:///definitely/not/a/fw.sock");
    assert_eq!(sock["ok"], false);
    assert_eq!(sock["kind"], "unix_socket");
    for body in [
        json!({"endpoint": "relative/fw-core"}),
        json!({"endpoint": "/a/../b"}),
        json!({"endpoint": "/a b"}),
        json!({"endpoint": ""}),
        json!({"endpoint": 7}),
        json!({"endpoint": "/x", "extra": 1}),
        json!({"expected_sha256": "a".repeat(64)}),
    ] {
        let res = verify_endpoint(&serde_json::to_vec(&body).unwrap());
        assert_eq!(res.status, 400, "{body}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn verify_compares_an_expected_digest() {
    let dir = crate::storage::tests::temp_root("fw-core-digest");
    let bin = dir.join("fw-core.exe");
    std::fs::write(&bin, b"abc").unwrap();
    let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    let verify = |endpoint: &str, digest: Value| {
        let body = json!({"endpoint": endpoint, "expected_sha256": digest});
        let res = verify_endpoint(&serde_json::to_vec(&body).unwrap());
        (
            res.status,
            serde_json::from_slice::<Value>(&res.body).unwrap(),
        )
    };
    let last = |v: &Value| v["checks"].as_array().unwrap().last().unwrap().clone();
    let path = bin.to_str().unwrap();
    let (status, same) = verify(path, json!(abc));
    assert_eq!(
        (status, last(&same)),
        (200, json!({"check": "sha256", "ok": true}))
    );
    let (_, other) = verify(path, json!("0".repeat(64)));
    assert_eq!(other["ok"], false);
    assert_eq!(
        last(&other),
        json!({"check": "sha256", "ok": false, "reason": "mismatch"})
    );
    assert!(
        !other.to_string().contains(abc),
        "the actual digest is not disclosed"
    );
    let large = json!({"check": "sha256", "ok": false, "reason": "too_large"});
    assert_eq!(digest_check(&bin, abc, 2), large);
    assert_eq!(digest_check(&bin, abc, 3)["ok"], true);
    for digest in [
        json!(abc.to_uppercase()),
        json!(&abc[1..]),
        json!(""),
        json!(7),
        Value::Null,
    ] {
        let (status, body) = verify(path, digest);
        assert_eq!(
            (status, &body["error"]["code"]),
            (400, &json!("invalid_expected_sha256"))
        );
    }
    let (status, body) = verify("unix:///tmp/fw.sock", json!(abc));
    assert_eq!(
        (status, &body["error"]["code"]),
        (400, &json!("digest_needs_binary"))
    );
    let (_, folder) = verify(dir.to_str().unwrap(), json!(abc));
    assert_eq!(last(&folder), json!({"check": "regular_file", "ok": false}));
    std::fs::remove_dir_all(&dir).unwrap();
}
