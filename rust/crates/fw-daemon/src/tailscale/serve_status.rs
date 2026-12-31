fn parse_serve_status(bytes: &[u8]) -> ParsedServeStatus {
    let Some(root) = parse_json_object(bytes) else {
        return ParsedServeStatus::default();
    };
    let mut entries = BTreeSet::new();
    let mut covered_ports = BTreeSet::new();
    let mut https_ports = BTreeSet::new();

    if let Some(Value::Object(web)) = root.get("Web") {
        for (host_port, spec) in web {
            let port = host_port
                .rsplit_once(':')
                .map(|(_, p)| p)
                .unwrap_or(host_port)
                .trim();
            if port.is_empty() {
                continue;
            }
            let clean_port = redact_string(port);
            covered_ports.insert(clean_port.clone());

            let mut added_handler = false;
            if let Some(Value::Object(handlers)) = spec.get("Handlers") {
                for handler in handlers.values() {
                    let Some(handler_obj) = handler.as_object() else {
                        continue;
                    };
                    let target = handler_obj
                        .get("Proxy")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(redact_string)
                        .or_else(|| {
                            handler_obj
                                .get("Path")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(redact_string)
                        });
                    if let Some(target) = target {
                        added_handler = true;
                        if entries.len() < MAX_SERVE_PORTS {
                            entries.insert(format!("{clean_port} -> {target}"));
                        }
                    }
                }
            }
            if added_handler {
                if let Some(numeric_port) = parse_valid_port(port) {
                    https_ports.insert(numeric_port);
                }
            } else if entries.len() < MAX_SERVE_PORTS {
                entries.insert(clean_port);
            }
        }
    }

    if let Some(Value::Object(tcp)) = root.get("TCP") {
        for (port, spec) in tcp {
            let trimmed_port = port.trim();
            if spec
                .as_object()
                .and_then(|o| o.get("HTTPS"))
                .and_then(Value::as_bool)
                == Some(true)
                && let Some(numeric_port) = parse_valid_port(trimmed_port)
            {
                https_ports.insert(numeric_port);
            }
            if entries.len() >= MAX_SERVE_PORTS {
                continue;
            }
            let clean_port = redact_string(trimmed_port);
            if clean_port.is_empty() || covered_ports.contains(&clean_port) {
                continue;
            }
            if let Some(target) = spec
                .as_object()
                .and_then(|o| o.get("TCPForward"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(redact_string)
            {
                entries.insert(format!("{clean_port} -> {target}"));
            } else {
                entries.insert(clean_port);
            }
        }
    }

    ParsedServeStatus {
        ports: entries.into_iter().take(MAX_SERVE_PORTS).collect(),
        https_ports,
    }
}

/// Probe Tailscale status and serve configuration, returning a safe, fail-closed summary.
pub fn collect_status(probe: &dyn TailscaleProbe) -> TailscaleStatus {
    collect_status_with_fleet_sharing(probe, FleetSharingConfig::default())
}

/// Probe Tailscale status and serve configuration, embedding `share_tailscale_local_llms`.
pub fn collect_status_with_sharing(
    probe: &dyn TailscaleProbe,
    share_tailscale_local_llms: bool,
) -> TailscaleStatus {
    collect_status_with_fleet_sharing(
        probe,
        FleetSharingConfig {
            local_llms: share_tailscale_local_llms,
            ..FleetSharingConfig::default()
        },
    )
}

/// Probe Tailscale status and serve configuration, embedding `fleet_sharing` and
/// `share_tailscale_local_llms`.
pub fn collect_status_with_fleet_sharing(
    probe: &dyn TailscaleProbe,
    fleet_sharing: FleetSharingConfig,
) -> TailscaleStatus {
    collect_status_with_options(probe, fleet_sharing, &TailscalePairingOptions::default())
}

/// Probe Tailscale status and serve configuration with explicit [`TailscalePairingOptions`].
pub fn collect_status_with_options(
    probe: &dyn TailscaleProbe,
    fleet_sharing: FleetSharingConfig,
    options: &TailscalePairingOptions,
) -> TailscaleStatus {
    let Ok(status_bytes) = probe.status_json() else {
        return TailscaleStatus::unavailable(TAILSCALE_UNAVAILABLE_ERROR, fleet_sharing, options);
    };
    let Some(root) = parse_json_object(&status_bytes) else {
        return TailscaleStatus::unavailable(TAILSCALE_MALFORMED_ERROR, fleet_sharing, options);
    };

    let backend_state = clean_opt_str(&root, "BackendState", false);
    let state = classify_state(backend_state.as_deref());
    let connected = state == STATE_CONNECTED;

    let self_obj = root.get("Self").and_then(Value::as_object);
    let self_host = self_obj.and_then(|s| clean_opt_str(s, "HostName", false));
    let self_dns_name = self_obj.and_then(|s| clean_opt_str(s, "DNSName", true));
    let magicdns_hostname = if connected {
        self_dns_name
            .as_deref()
            .filter(|name| is_valid_magicdns_hostname(name))
            .map(str::to_ascii_lowercase)
    } else {
        None
    };

    let tailnet_obj = root.get("CurrentTailnet").and_then(Value::as_object);
    let tailnet_name = if connected {
        tailnet_obj.and_then(|t| {
            clean_opt_str(t, "Name", true).or_else(|| clean_opt_str(t, "MagicDNSSuffix", true))
        })
    } else {
        None
    };

    let (online_peers, total_peers) = if connected {
        if let Some(Value::Object(peers)) = root.get("Peer") {
            let mut total = 0usize;
            let mut online = 0usize;
            for peer_val in peers.values().take(MAX_TAILSCALE_PEERS) {
                let Some(peer_obj) = peer_val.as_object() else {
                    continue;
                };
                total += 1;
                if peer_obj.get("Online").and_then(Value::as_bool) == Some(true) {
                    online += 1;
                }
            }
            (Some(online), Some(total))
        } else {
            (None, None)
        }
    } else {
        (None, None)
    };

    let parsed_serve = if connected {
        match probe.serve_status_json() {
            Ok(serve_bytes) => parse_serve_status(&serve_bytes),
            Err(_) => ParsedServeStatus::default(),
        }
    } else {
        ParsedServeStatus::default()
    };

    let serve_active = connected && parsed_serve.https_ports.contains(&options.port);
    let serve_port = serve_active.then_some(options.port);
    let pairing_url = if connected {
        build_pairing_url(magicdns_hostname.as_deref(), options)
    } else {
        None
    };
    let next_steps = build_next_steps(
        state,
        magicdns_hostname.is_some(),
        serve_active,
        options.port,
    );

    TailscaleStatus {
        schema_version: SCHEMA_VERSION,
        available: true,
        connected,
        state: state.to_owned(),
        backend_state,
        self_host,
        self_dns_name,
        magicdns_hostname,
        tailnet_name,
        online_peers,
        total_peers,
        serve_active,
        serve_port,
        serve_ports: parsed_serve.ports,
        pairing_url,
        next_steps,
        share_tailscale_local_llms: fleet_sharing.local_llms,
        fleet_sharing,
        error: None,
    }
}

fn decode_percent_ascii(raw: &str) -> Result<String, &'static str> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + PERCENT_SEQ_LEN > bytes.len() {
                return Err("invalid_path");
            }
            let hi = (bytes[i + HEX_HI_OFFSET] as char)
                .to_digit(HEX_RADIX)
                .ok_or("invalid_path")?;
            let lo = (bytes[i + HEX_LO_OFFSET] as char)
                .to_digit(HEX_RADIX)
                .ok_or("invalid_path")?;
            out.push((hi * HEX_RADIX + lo) as u8);
            i += PERCENT_SEQ_LEN;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| "invalid_path")
}

fn validate_pairing_path(raw: &str) -> Result<String, &'static str> {
    let decoded = decode_percent_ascii(raw)?;
    if decoded.is_empty() || decoded == "/" {
        return Ok(String::new());
    }
    if decoded.len() > MAX_PAIRING_PATH_LEN
        || !decoded.starts_with('/')
        || decoded.starts_with("//")
        || decoded.contains('\\')
        || decoded.contains('?')
        || decoded.contains('#')
        || decoded.contains('@')
        || decoded
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err("invalid_path");
    }
    for segment in decoded.split('/').skip(1) {
        if segment == "." || segment == ".." || segment.is_empty() {
            return Err("invalid_path");
        }
    }
    Ok(decoded)
}

fn parse_pairing_query(query: Option<&str>) -> Result<TailscalePairingOptions, &'static str> {
    let mut options = TailscalePairingOptions::default();
    let Some(raw_query) = query.filter(|q| !q.is_empty()) else {
        return Ok(options);
    };
    let mut seen_port = false;
    let mut seen_path = false;
    for pair in raw_query.split('&') {
        if pair.is_empty() {
            return Err("invalid_query_parameter");
        }
        let Some((key, value)) = pair.split_once('=') else {
            return Err("invalid_query_parameter");
        };
        match key {
            "port" => {
                if seen_port {
                    return Err("duplicate_query_parameter");
                }
                seen_port = true;
                options.port = parse_valid_port(value).ok_or("invalid_port")?;
            }
            "path" => {
                if seen_path {
                    return Err("duplicate_query_parameter");
                }
                seen_path = true;
                options.path = validate_pairing_path(value)?;
            }
            _ => return Err("unexpected_query_parameter"),
        }
    }
    Ok(options)
}

/// Handle `GET`/`HEAD /v1/tailscale/status`.
pub(crate) fn respond(
    head: &Head,
    probe: &dyn TailscaleProbe,
    fleet_sharing: FleetSharingConfig,
) -> Response {
    let options = match parse_pairing_query(head.query) {
        Ok(opts) => opts,
        Err(code) => return error(HTTP_BAD_REQUEST, code),
    };
    let status = collect_status_with_options(probe, fleet_sharing, &options);
    json_response(
        HTTP_OK,
        &serde_json::to_value(&status).expect("serializable tailscale status"),
    )
}
