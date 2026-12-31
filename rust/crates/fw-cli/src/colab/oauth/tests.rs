use super::*;

#[test]
fn consent_uses_exact_scope_and_rfc7636_s256_vector() {
    let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    let url = consent("id&scope=bad", "http://127.0.0.1:1234/", "random", verifier).unwrap();
    let params: std::collections::HashMap<_, _> = url.query_pairs().collect();
    assert_eq!(url.host_str(), Some("accounts.google.com"));
    assert_eq!(
        params["scope"],
        "https://www.googleapis.com/auth/colaboratory"
    );
    assert_eq!(params["code_challenge_method"], "S256");
    assert_eq!(
        params["code_challenge"],
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
    );
    assert_eq!(params["state"], "random");
    assert!(!url.as_str().contains(verifier));
}

#[test]
fn callback_binds_state_and_refuses_duplicates_and_denials() {
    assert_eq!(
        callback("GET /?state=s&code=a%2Bb HTTP/1.1", "s").unwrap(),
        "a+b"
    );
    for query in [
        "state=x&code=a",
        "code=a",
        "state=s&code=a&code=b",
        "state=s&state=s&code=a",
        "state=s&code=a&error=denied",
        "state=s&code=",
    ] {
        assert_eq!(
            callback(&format!("GET /?{query} HTTP/1.1"), "s"),
            Err(CALLBACK)
        );
    }
}

fn sample() -> Token {
    issued(&serde_json::to_vec(&json!({"access_token":"access-marker","refresh_token":"refresh-marker","scope":SCOPE,"token_type":"Bearer","expires_in":3600})).unwrap(),"client".into(),None).unwrap()
}

#[test]
fn refresh_preserves_omitted_scope_and_refresh_token_only_from_prior_grant() {
    let response = br#"{"access_token":"next","token_type":"Bearer","expires_in":3600}"#;
    assert!(issued(response, "client".into(), None).is_err());
    let next = issued(response, "client".into(), Some(sample())).unwrap();
    assert_eq!(next.refresh_token, "refresh-marker");
    assert_eq!(next.access_token, "next");
    let wrong =
        br#"{"access_token":"private","token_type":"Bearer","scope":"wrong","expires_in":3600}"#;
    assert_eq!(
        issued(wrong, "client".into(), Some(next)).err(),
        Some(INVALID)
    );
}

#[test]
fn private_token_round_trip_redacts_status_and_rejects_unsafe_paths() {
    let root = std::env::temp_dir().join(fs::nonce().unwrap());
    fs::private_dir(&root, false).unwrap();
    let file = root.join("token");
    save(&file, &sample()).unwrap();
    let token = read(&file).unwrap().unwrap();
    assert_eq!(token.access_token, "access-marker");
    assert!(!summary(Some(&token)).to_string().contains("marker"));
    assert!(save(&root, &token).is_err());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(read(&file).err(), Some(STORE));
    }
    fs::remove_if_present(&file).unwrap();
    assert!(read(&file).unwrap().is_none());
    std::fs::remove_dir(root).unwrap();
}
