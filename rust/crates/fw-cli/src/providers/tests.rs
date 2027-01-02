use super::*;
use fw_core::secrets::is_forbidden_secret_field;
use serde_json::json;

#[test]
fn validates_byok_and_local_and_rejects_raw_secrets() {
    let valid = json!({
        "providers_schema_version": 1,
        "burn_mode": { "openrouter": true },
        "providers": {
            "openrouter": {
                "display_name": "OpenRouter",
                "auth_mode": "api_key",
                "protocol": "openai",
                "base_url": "https://openrouter.ai/api/v1/",
                "api_key_env": "OPENROUTER_API_KEY",
                "models": ["anthropic/claude-sonnet-4"],
                "caps": { "monthly_usd": 50.0 }
            },
            "local-lm": {
                "auth_mode": "local",
                "protocol": "openai",
                "base_url": "http://127.0.0.1:8443/v1/"
            }
        }
    });
    let res = validate_providers(&valid, |name| name == "OPENROUTER_API_KEY");
    assert!(res.ok, "{:?}", res.errors);
    assert_eq!(res.providers["openrouter"].base_url.as_deref(), Some("https://openrouter.ai/api/v1"));
    assert!(res.providers["openrouter"].api_key_present);
    assert!(res.providers["openrouter"].burn_mode);
    assert!(res.providers["local-lm"].unmetered);

    let leaked_key = ["sk", "-proj-", "secret1234567890"].concat();
    let leaked = json!({
        "providers": {
            "bad": {
                "auth_mode": "api_key",
                "protocol": "openai",
                "api_key_env": leaked_key
            }
        }
    });
    let bad_res = validate_providers(&leaked, |_| false);
    assert!(!bad_res.ok);
    assert!(bad_res.providers.is_empty());
    assert_eq!(bad_res.errors[0].code, "embedded_secret");
    assert!(!bad_res.errors[0].message.contains(["sk", "-proj-"].concat().as_str()));
}

#[test]
fn hyphenated_and_camel_case_credential_fields_are_forbidden() {
    for field in ["x-api-key", "accessToken", "clientSecret", "headers", "API-KEY"] {
        let cfg = json!({"providers": {"p": {
            "auth_mode": "api_key", "protocol": "openai", "api_key_env": "P_KEY",
            field: "v"
        }}});
        let res = validate_providers(&cfg, |_| true);
        assert!(
            res.errors.iter().any(|e| e.code == "forbidden_secret_field"),
            "{field}: {:?}",
            res.errors
        );
    }
    for field in [
        "schema_version", "enabled", "display_name", "auth_mode", "protocol", "base_url",
        "api_key_env", "models", "burn_mode", "burn_model_policy", "caps",
    ] {
        assert!(is_allowed_provider_field(field) && !is_forbidden_secret_field(field), "{field}");
    }
}
