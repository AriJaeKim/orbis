fn validate_port(port_str: &str) -> bool {
    if port_str.is_empty()
        || port_str.starts_with('0')
        || !port_str.bytes().all(|b| b.is_ascii_digit())
    {
        return false;
    }
    matches!(port_str.parse::<u16>(), Ok(p) if p >= MIN_PORT)
}

fn validate_dns_host(host: &str) -> bool {
    if host.is_empty() || host.len() > MAX_DNS_NAME_LEN {
        return false;
    }
    let valid_labels = host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= MAX_DNS_LABEL_LEN
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    });
    if !valid_labels {
        return false;
    }
    // Reject alternate numeric IPv4 spellings (e.g. `127.1`, `2130706433`, `0x7f000001`).
    let last_label = host.rsplit('.').next().unwrap_or_default();
    let numeric_tail = last_label.bytes().all(|b| b.is_ascii_digit())
        || last_label.to_ascii_lowercase().starts_with("0x");
    !numeric_tail
}

#[cfg(test)]
mod rag_config_tests {
    use super::*;

    #[test]
    fn external_bge_query_vector_opt_in_defaults_false_and_skips_generic() {
        let default_cfg = RagEngineConfig::default();
        assert!(!default_cfg.send_local_bge_query_vector);
        assert!(!default_cfg.allows_external_bge_query_vector());

        // Legacy persisted JSON without `send_local_bge_query_vector` deserializes to false.
        let legacy: RagEngineConfig = serde_json::from_str(
            r#"{"schema_version":1,"engine":"external_http","external_url":"http://127.0.0.1:6333","external_adapter":"qdrant","updated_at_ms":1}"#,
        )
        .unwrap();
        assert!(!legacy.send_local_bge_query_vector);
        assert!(!legacy.allows_external_bge_query_vector());

        // Opt-in enables Qdrant and Chroma, while Generic and unset adapter still skip vectors.
        for (adapter, expected) in [
            (None, false),
            (Some(ExternalRagAdapter::Generic), false),
            (Some(ExternalRagAdapter::Qdrant), true),
            (Some(ExternalRagAdapter::Chroma), true),
        ] {
            let cfg = RagEngineConfig {
                engine: RagEngineType::ExternalHttp,
                external_url: Some("http://127.0.0.1:6333".into()),
                external_adapter: adapter,
                send_local_bge_query_vector: true,
                ..Default::default()
            };
            assert_eq!(cfg.allows_external_bge_query_vector(), expected, "{adapter:?}");
        }
    }
}
