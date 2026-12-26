pub(crate) fn parse_and_validate_endpoint(
    raw: &str,
    policy: EndpointPolicy<'_>,
) -> Result<ValidatedEndpoint, NativeHarnessError> {
    if raw.is_empty()
        || raw.chars().count() > MAX_URL_LEN
        || raw.contains('\\')
        || raw
            .chars()
            .any(|c| c.is_ascii_control() || c.is_whitespace())
    {
        return Err(NativeHarnessError::InvalidConfig(
            "base_url must be a non-empty URL without whitespace, backslashes, or control chars"
                .into(),
        ));
    }
    if raw.contains(['?', '#']) {
        return Err(NativeHarnessError::InvalidConfig(
            "base_url must not contain query strings or fragments".into(),
        ));
    }
    if has_url_credentials(raw) || looks_like_raw_secret(raw, false) {
        return Err(NativeHarnessError::InvalidConfig(
            "base_url must not contain embedded credentials or secrets".into(),
        ));
    }

    let (raw_scheme, rest) = raw.split_once("://").ok_or_else(|| {
        NativeHarnessError::InvalidConfig("base_url must include scheme://host".into())
    })?;
    let scheme = match raw_scheme.to_ascii_lowercase().as_str() {
        "http" => EndpointScheme::Http,
        "https" => EndpointScheme::Https,
        _ => {
            return Err(NativeHarnessError::InvalidConfig(
                "base_url scheme must be http:// or https://".into(),
            ));
        }
    };

    let (authority, raw_path) = rest.find('/').map_or((rest, ""), |i| rest.split_at(i));
    let ParsedAuthority {
        host,
        port,
        explicit_port,
        bracketed_ipv6,
    } = parse_authority(authority, scheme, "base_url")?;

    let is_loopback = is_canonical_loopback_host(&host);

    // Global cleartext safety invariant: http:// is ONLY permitted on loopback.
    if scheme == EndpointScheme::Http && !is_loopback {
        return Err(NativeHarnessError::InvalidConfig(
            "cleartext http:// is forbidden for non-loopback endpoints; use https://".into(),
        ));
    }

    match policy {
        EndpointPolicy::LoopbackOnly => {
            if !is_loopback {
                return Err(NativeHarnessError::InvalidConfig(
                    "local provider base_url must target 127.0.0.1, localhost, or [::1]".into(),
                ));
            }
        }
        EndpointPolicy::CloudByok {
            provider,
            allowed_origins,
        } => {
            if scheme != EndpointScheme::Https {
                return Err(NativeHarnessError::InvalidConfig(
                    "BYOK remote provider base_url must use https://".into(),
                ));
            }
            if is_non_public_cloud_host(&host) {
                return Err(NativeHarnessError::InvalidConfig(
                    "BYOK remote provider base_url must not target loopback, private, link-local, or non-public hosts".into(),
                ));
            }
            let origin_approved = if allowed_origins.is_empty() {
                is_default_official_byok_origin(provider, &host, port)
            } else {
                allowed_origins.iter().any(|(allowed_host, allowed_port)| {
                    allowed_host == &host && *allowed_port == port
                })
            };
            if !origin_approved {
                return Err(NativeHarnessError::InvalidConfig(
                    "BYOK remote provider origin is not in the approved HTTPS origin allowlist"
                        .into(),
                ));
            }
        }
    }

    // Validate and canonicalize path to end with `/chat/completions`.
    validate_url_path(raw_path)?;
    let trimmed_path = raw_path.trim_end_matches('/');
    let path = if trimmed_path.is_empty() {
        "/v1/chat/completions".to_owned()
    } else if trimmed_path.ends_with("/chat/completions") {
        trimmed_path.to_owned()
    } else {
        format!("{trimmed_path}/chat/completions")
    };

    Ok(ValidatedEndpoint {
        scheme,
        host,
        port,
        explicit_port,
        bracketed_ipv6,
        path,
        is_loopback,
    })
}
