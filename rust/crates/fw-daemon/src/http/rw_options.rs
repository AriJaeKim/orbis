//! HTTP rw options (extracted from `http.rs`).

use super::*;

/// Registry id that backs a provider-test id (the UI's `gemini` is the
/// `antigravity` registry entry).
pub(super) fn registry_provider_id(provider: &str) -> &str {
    match provider {
        "gemini" => "antigravity",
        other => other,
    }
}

/// Whether the CLI that serves a subscription provider is on `PATH`.
/// Providers without a known CLI are treated as installed.
pub(crate) fn provider_cli_installed(id: &str) -> bool {
    if matches!(id, "antigravity" | "gemini") && crate::gemini::cli_path().is_some() {
        return true;
    }
    let candidates: &[&str] = match id {
        "claude" => &["claude", "claude.exe", "claude.cmd"],
        "codex" => &["codex", "codex.exe", "codex.cmd"],
        "antigravity" | "gemini" => &[
            "agy",
            "agy.exe",
            "agy.cmd",
            "gemini",
            "gemini.exe",
            "gemini.cmd",
        ],
        _ => return true,
    };
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    for dir in std::env::split_paths(&path_var) {
        for bin in candidates {
            if dir.join(bin).is_file() {
                return true;
            }
        }
    }
    false
}

/// CLI OAuth readiness rule shared by `/v1/providers/auth` and
/// `/v1/providers/test`: an enabled `subscription` provider whose CLI is installed.
pub(super) fn subscription_auth_ready(p: &fw_core::providers::Provider, installed: bool) -> bool {
    p.auth_mode == "subscription" && p.enabled && installed
}

/// Whether `provider` (a provider-test id) is authenticated through its CLI's
/// OAuth subscription, judged exactly as `/v1/providers/auth` judges it.
pub(crate) fn provider_cli_oauth_ready(skill_dir: &std::path::Path, provider: &str) -> bool {
    provider_cli_oauth_ready_with(skill_dir, provider, provider_cli_installed)
}

pub(super) fn provider_cli_oauth_ready_with(
    skill_dir: &std::path::Path,
    provider: &str,
    cli_installed: impl Fn(&str) -> bool,
) -> bool {
    let registry_id = registry_provider_id(provider);
    let registry = fw_core::providers::inspect(
        fw_core::providers::Source::SkillDir(skill_dir),
        |name| std::env::var_os(name).is_some(),
    );
    registry.providers.iter().any(|(id, p)| {
        (id == registry_id || id == provider)
            && subscription_auth_ready(p, cli_installed(id))
    })
}

pub(super) fn rw_options_response(
    res: Resource<'_>, head: &Head<'_>, rw: Option<&RwOptions>, toggles: Option<&ToggleStore>,
) -> Response {
    let Some(rw) = rw else {
        return error(503, "endpoint_unavailable");
    };
    match res {
        Resource::CodexApiSettings => crate::codex_api::save(&rw.skill_dir, head.body),
        Resource::ProviderPacingMode => {
            let body = match parse_json_body::<PacingModeBody>(head.body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            if !crate::toggles::validate_pacing_mode(&body.mode) {
                return error(400, "invalid_pacing_mode");
            }
            if !valid_provider_id(&body.provider_id) {
                return error(400, "unknown_provider");
            }
            let Some(store) = toggles else { return error(503, "endpoint_unavailable") };
            let Ok(patch) = serde_json::from_value(json!({
                "provider_pacing": { (body.provider_id.clone()): { "mode": body.mode } }
            })) else { return error(400, "invalid_pacing_mode") };
            match save_pacing_patch(&rw.skill_dir, store, &patch, chrono::Utc::now().timestamp_millis(), Some(&body.provider_id), |_| Ok(None)) {
                Ok((_, modes)) => json_response(200, &json!({"provider_pacing_modes":modes})),
                Err(resp) => resp,
            }
        }
        Resource::ProviderAuth => {
            const LOCAL_PROBE_TIMEOUT_MS: u64 = 100;
            fn probe_local_loopback_endpoint(base_url: Option<&str>) -> bool {
                let Some(raw) = base_url.map(str::trim).filter(|s| !s.is_empty()) else {
                    return false;
                };
                let rest = raw
                    .strip_prefix("http://")
                    .or_else(|| raw.strip_prefix("https://"))
                    .unwrap_or(raw);
                let host_port = rest.split('/').next().unwrap_or("").trim();
                let (host, port_str) = if let Some(after_bracket) = host_port.strip_prefix('[') {
                    let Some((h, tail)) = after_bracket.split_once(']') else {
                        return false;
                    };
                    (h, tail.strip_prefix(':').unwrap_or("80"))
                } else {
                    match host_port.rsplit_once(':') {
                        Some((h, p)) => (h, p),
                        None => (host_port, "80"),
                    }
                };
                if !matches!(host, "127.0.0.1" | "localhost" | "::1") {
                    return false;
                }
                let Ok(port) = port_str.parse::<u16>() else {
                    return false;
                };
                let ip = if host == "::1" {
                    std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)
                } else {
                    std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
                };
                let addr = std::net::SocketAddr::new(ip, port);
                std::net::TcpStream::connect_timeout(
                    &addr,
                    Duration::from_millis(LOCAL_PROBE_TIMEOUT_MS),
                )
                .is_ok()
            }
            let registry = fw_core::providers::inspect(
                fw_core::providers::Source::SkillDir(&rw.skill_dir),
                |name| std::env::var_os(name).is_some(),
            );
            let ok = registry.ok;
            let mut providers = Map::new();
            let mut root = Map::new();
            root.insert("schema_version".into(), json!(1));
            root.insert("ok".into(), json!(ok));
            for (id, p) in registry.providers {
                if fw_core::providers::codex_api_id(&id).is_some() {
                    continue;
                }
                let installed = match p.auth_mode.as_str() {
                    "subscription" => provider_cli_installed(&id),
                    _ => true,
                };
                let local_up = if p.auth_mode == "local" {
                    probe_local_loopback_endpoint(p.base_url.as_deref())
                } else {
                    false
                };
                let auth_ready = match p.auth_mode.as_str() {
                    "none" => true,
                    "local" => local_up,
                    "subscription" => subscription_auth_ready(&p, installed),
                    "api_key" => p.api_key_present,
                    _ => p.unmetered || p.api_key_present,
                };
                let auth_method = match p.auth_mode.as_str() {
                    "subscription" => "cli_oauth",
                    "api_key" => {
                        if p.api_key_present {
                            "api_key_env"
                        } else {
                            "none"
                        }
                    }
                    "local" => "local",
                    _ => "none",
                };
                let status = if !p.enabled {
                    "offline"
                } else if !installed {
                    "not_installed"
                } else if p.auth_mode == "local" {
                    if local_up { "connected" } else { "offline" }
                } else if auth_ready {
                    "connected"
                } else {
                    "auth_required"
                };
                let mut entry = Map::new();
                entry.insert("enabled".into(), json!(p.enabled));
                entry.insert("installed".into(), json!(installed));
                entry.insert("authenticated".into(), json!(auth_ready));
                entry.insert("auth_ready".into(), json!(auth_ready));
                entry.insert("auth_mode".into(), json!(p.auth_mode));
                entry.insert("auth_method".into(), json!(auth_method));
                entry.insert("status".into(), json!(status));
                if let Some(ep) = p.base_url {
                    entry.insert("endpoint".into(), json!(ep));
                }
                let val = Value::Object(entry);
                if !matches!(id.as_str(), "schema_version" | "ok" | "providers") {
                    root.insert(id.clone(), val.clone());
                }
                providers.insert(id, val);
            }
            if !root.contains_key("gemini")
                && let Some(agy) = providers.get("antigravity")
            {
                root.insert("gemini".into(), agy.clone());
            }
            if !root.contains_key("qwen4")
                && let Some(qwen) = providers.get("qwen-local")
            {
                root.insert("qwen4".into(), qwen.clone());
            }
            // A damaged API store must not take subscription probes offline.
            let profiles = crate::codex_api::views(&rw.skill_dir).unwrap_or_else(|_| {
                root.insert("codex_api_error".into(), json!("store_unavailable"));
                Default::default()
            });
            for (id, view) in profiles {
                root.insert(id.clone(), view.clone());
                providers.insert(id, view);
            }
            root.insert("providers".into(), Value::Object(providers));
            json_response(200, &Value::Object(root))
        }
        _ => error(404, "not_found"),
    }
}

pub(super) fn valid_provider_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id != "schema_version"
        && (id.as_bytes()[0].is_ascii_lowercase() || id.as_bytes()[0].is_ascii_digit())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-".contains(&b))
}

// Lock config before toggles on both routes. Mirror the validated state, including
// alias updates, and restore the previous config if the toggle commit fails.
pub(crate) fn save_pacing_patch<'a>(
    dir: &std::path::Path,
    store: &ToggleStore,
    patch: &crate::toggles::TogglePatch,
    now_ms: i64,
    registry_provider: Option<&str>,
    mirror_context: impl FnOnce(&crate::toggles::ToggleState) -> Result<Option<crate::toggles::ContextWrite<'a>>, crate::toggles::ToggleError>,
) -> Result<(crate::toggles::ToggleState, Map<String, Value>), Response> {
    let changed: Vec<String> = patch.provider_pacing.iter().flatten()
        .filter(|(_, entry)| entry.as_ref().is_none_or(|p| p.mode.is_some()))
        .map(|(id, _)| id.clone()).collect();
    save_pacing_modes(dir, registry_provider, |mirror| {
        store.apply_patch_with_mirror(patch, now_ms, |state| {
            mirror(state, &changed)?;
            mirror_context(state)
        })
    })
}

type PacingMirror<'a> =
    &'a mut dyn FnMut(&crate::toggles::ToggleState, &[String]) -> Result<(), crate::toggles::ToggleError>;

/// `commit` saves the toggles. Just before its atomic write, it calls the mirror with
/// the new state and the providers whose mode changed.
pub(crate) fn save_pacing_modes(
    dir: &std::path::Path,
    registry_provider: Option<&str>,
    commit: impl FnOnce(PacingMirror<'_>) -> Result<crate::toggles::ToggleState, crate::toggles::ToggleError>,
) -> Result<(crate::toggles::ToggleState, Map<String, Value>), Response> {
    let path = dir.join("config.json");
    match crate::storage::regular_exists_no_follow(&path) {
        Ok(true) => {}
        Ok(false) => return Err(error(503, "config_unavailable")),
        Err(_) => return Err(error(500, "config_unavailable")),
    }
    let lock_path = dir.join("config.json.lock");
    let Ok(_lock) = fw_core::storage::lock_sidecar(
        &lock_path,
        Duration::from_millis(500),
        Duration::from_millis(25),
    ) else {
        return Err(error(503, "config_unavailable"));
    };
    let mut config = match read_existing_json_object(&path) {
        Ok(v) => v,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(error(503, "config_unavailable"));
        }
        Err(_) => return Err(error(500, "config_unavailable")),
    };
    if let Some(provider) = registry_provider {
        let registry = fw_core::providers::inspect(
            fw_core::providers::Source::File(&path),
            |name| std::env::var_os(name).is_some(),
        );
        match registry.source {
            Some("missing") => return Err(error(503, "config_unavailable")),
            Some("present") => {}
            _ => return Err(error(500, "config_unavailable")),
        }
        if !registry.ok || !registry.providers.contains_key(registry_provider_id(provider)) {
            return Err(error(400, "unknown_provider"));
        }
    }
    let previous = config.clone();
    let mut modes = match config.remove("provider_pacing_modes") {
        None => Map::new(),
        Some(Value::Object(v)) => v,
        Some(_) => return Err(error(500, "config_unavailable")),
    };
    let mut written = false;
    let mut failed = false;
    let result = commit(&mut |state, changed| {
        for id in changed {
            crate::runtime::clear_cloud_aliases(&mut modes, id);
            modes.remove(id);
        }
        for (id, settings) in &state.provider_pacing {
            if let Some(mode) = &settings.mode {
                modes.insert(id.clone(), Value::String(mode.clone()));
            }
        }
        config.insert("provider_pacing_modes".into(), Value::Object(modes.clone()));
        write_json_object(&path, &config).map_err(|_| {
            failed = true;
            crate::toggles::ToggleError::StoreUnavailable
        })?;
        written = true;
        Ok(())
    });
    match result {
        Ok(state) => Ok((state, modes)),
        Err(_) if written && write_json_object(&path, &previous).is_err() => Err(error(500, "config_unavailable")),
        Err(_) if failed || registry_provider.is_some() => Err(error(500, "config_write_failed")),
        Err(err) => Err(crate::toggles::map_toggle_error(err)),
    }
}
