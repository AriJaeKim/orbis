/// Parse `xcrun simctl list devices booted -j` JSON output into structured [`DeviceInfo`] entries.
pub fn parse_simctl_devices_output(stdout: &str) -> Vec<DeviceInfo> {
    let Ok(val) = parse_strict(stdout.as_bytes(), Limits::default()) else {
        return Vec::new();
    };
    let Some(runtime_map) = val.get("devices").and_then(|v| v.as_object()) else {
        return Vec::new();
    };
    let mut devices = Vec::new();
    for (runtime, list) in runtime_map {
        let Some(items) = list.as_array() else {
            continue;
        };
        let runtime_label = runtime
            .rsplit('.')
            .next()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        for item in items {
            let Some(obj) = item.as_object() else {
                continue;
            };
            if obj.get("isAvailable").and_then(|v| v.as_bool()) == Some(false) {
                continue;
            }
            let Some(udid) = obj.get("udid").and_then(|v| v.as_str()) else {
                continue;
            };
            let state = obj.get("state").and_then(|v| v.as_str()).unwrap_or("");
            if !state.eq_ignore_ascii_case("booted") {
                continue;
            }
            if validate_device_id(udid).is_err() {
                continue;
            }
            let name = obj
                .get("name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            devices.push(DeviceInfo {
                id: udid.to_owned(),
                platform: DevicePlatform::Ios,
                state: "booted".to_owned(),
                model: runtime_label.clone(),
                name,
                transport_id: None,
            });
        }
    }
    devices
}

enum BoundedCmdError {
    NotFound,
    SpawnFailed,
    Timeout,
    NonZeroExit,
}

fn run_bounded_command(
    program: &str,
    args: &[String],
    timeout: Duration,
    max_stdout: usize,
) -> Result<Vec<u8>, BoundedCmdError> {
    let mut command = fw_core::child_env::command(program, fw_core::child_env::Child::Tool);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(BoundedCmdError::NotFound);
        }
        Err(_) => return Err(BoundedCmdError::SpawnFailed),
    };
    let mut stdout = child.stdout.take().ok_or(BoundedCmdError::SpawnFailed)?;
    let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
    // Detached reader prevents a lingering descendant holding stdout open from stalling the daemon.
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut stdout)
            .take((max_stdout as u64).saturating_add(1))
            .read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return Err(BoundedCmdError::NonZeroExit);
                }
                let remaining = timeout.saturating_sub(start.elapsed());
                let Ok(out) = rx.recv_timeout(remaining.max(Duration::from_millis(50))) else {
                    return Err(BoundedCmdError::Timeout);
                };
                if out.len() > max_stdout {
                    return Err(BoundedCmdError::NonZeroExit);
                }
                return Ok(out);
            }
            Ok(None) if start.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(25));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(BoundedCmdError::Timeout);
            }
        }
    }
}

/// Build the exact argv list for an Android `adb` action (never passed through a local shell).
pub fn build_adb_action_args(device_id: &str, action: &ValidatedAction) -> Vec<String> {
    let mut args = vec!["-s".to_owned(), device_id.to_owned(), "shell".to_owned()];
    match action {
        ValidatedAction::Tap { x, y } => {
            args.extend([
                "input".to_owned(),
                "tap".to_owned(),
                x.to_string(),
                y.to_string(),
            ]);
        }
        ValidatedAction::Text { text } => {
            args.extend([
                "input".to_owned(),
                "text".to_owned(),
                encode_adb_input_text(text),
            ]);
        }
        ValidatedAction::Keyevent { keyevent } => {
            args.extend(["input".to_owned(), "keyevent".to_owned(), keyevent.clone()]);
        }
        ValidatedAction::OpenUrl { url } => {
            args.extend([
                "am".to_owned(),
                "start".to_owned(),
                "-a".to_owned(),
                "android.intent.action.VIEW".to_owned(),
                "-d".to_owned(),
                url.clone(),
            ]);
        }
    }
    args
}

impl DeviceBackend for SystemDeviceBackend {
    fn discover(&self) -> DeviceDiscovery {
        let mut devices = Vec::new();
        let adb_args = vec!["devices".to_owned(), "-l".to_owned()];
        let adb_available =
            match run_bounded_command("adb", &adb_args, DISCOVERY_TIMEOUT, MAX_TEXT_OUTPUT_BYTES) {
                Ok(bytes) => {
                    let text = String::from_utf8_lossy(&bytes);
                    devices.extend(parse_adb_devices_output(&text));
                    true
                }
                Err(BoundedCmdError::NotFound) => false,
                Err(_) => true,
            };

        #[cfg(target_os = "macos")]
        let simctl_available = {
            let sim_args = vec![
                "simctl".to_owned(),
                "list".to_owned(),
                "devices".to_owned(),
                "booted".to_owned(),
                "-j".to_owned(),
            ];
            match run_bounded_command("xcrun", &sim_args, DISCOVERY_TIMEOUT, MAX_TEXT_OUTPUT_BYTES)
            {
                Ok(bytes) => {
                    let text = String::from_utf8_lossy(&bytes);
                    devices.extend(parse_simctl_devices_output(&text));
                    true
                }
                Err(BoundedCmdError::NotFound) => false,
                Err(_) => true,
            }
        };

        #[cfg(not(target_os = "macos"))]
        let simctl_available = false;

        DeviceDiscovery {
            devices,
            adb_available,
            simctl_available,
        }
    }

    fn screenshot(
        &self,
        device_id: &str,
        platform: DevicePlatform,
    ) -> Result<Vec<u8>, DeviceBackendError> {
        match platform {
            DevicePlatform::Android => {
                let args = vec![
                    "-s".to_owned(),
                    device_id.to_owned(),
                    "exec-out".to_owned(),
                    "screencap".to_owned(),
                    "-p".to_owned(),
                ];
                let bytes = run_bounded_command("adb", &args, SCREENSHOT_TIMEOUT, MAX_PNG_BYTES)
                    .map_err(|e| match e {
                        BoundedCmdError::NotFound => {
                            DeviceBackendError::ToolUnavailable("adb_not_found")
                        }
                        BoundedCmdError::Timeout => DeviceBackendError::Timeout,
                        _ => DeviceBackendError::CommandFailed("adb_screenshot_failed"),
                    })?;
                if !is_valid_png(&bytes) {
                    return Err(DeviceBackendError::InvalidScreenshot);
                }
                Ok(bytes)
            }
            DevicePlatform::Ios => {
                #[cfg(not(target_os = "macos"))]
                {
                    let _ = device_id;
                    Err(DeviceBackendError::UnsupportedPlatform(
                        "ios_unsupported_on_platform",
                    ))
                }
                #[cfg(target_os = "macos")]
                {
                    let tag = crate::storage::nonce().map_err(|_| {
                        DeviceBackendError::CommandFailed("ios_screenshot_tmp_failed")
                    })?;
                    let tmp_path =
                        std::env::temp_dir().join(format!("fw-ios-cap-{}.png", &tag[..16]));
                    let args = vec![
                        "simctl".to_owned(),
                        "io".to_owned(),
                        device_id.to_owned(),
                        "screenshot".to_owned(),
                        "--type=png".to_owned(),
                        tmp_path.to_string_lossy().into_owned(),
                    ];
                    let res = run_bounded_command(
                        "xcrun",
                        &args,
                        SCREENSHOT_TIMEOUT,
                        MAX_TEXT_OUTPUT_BYTES,
                    );
                    let read_result = match res {
                        Ok(_) => crate::storage::read(&tmp_path, MAX_PNG_BYTES)
                            .map_err(|_| DeviceBackendError::InvalidScreenshot),
                        Err(BoundedCmdError::NotFound) => {
                            Err(DeviceBackendError::ToolUnavailable("simctl_not_found"))
                        }
                        Err(BoundedCmdError::Timeout) => Err(DeviceBackendError::Timeout),
                        Err(_) => Err(DeviceBackendError::CommandFailed(
                            "simctl_screenshot_failed",
                        )),
                    };
                    let _ = crate::storage::remove_if_present(&tmp_path);
                    let bytes = read_result?;
                    if !is_valid_png(&bytes) {
                        return Err(DeviceBackendError::InvalidScreenshot);
                    }
                    Ok(bytes)
                }
            }
        }
    }

    fn perform_action(
        &self,
        device_id: &str,
        platform: DevicePlatform,
        action: &ValidatedAction,
    ) -> Result<(), DeviceBackendError> {
        match platform {
            DevicePlatform::Android => {
                let args = build_adb_action_args(device_id, action);
                run_bounded_command("adb", &args, ACTION_TIMEOUT, MAX_TEXT_OUTPUT_BYTES).map_err(
                    |e| match e {
                        BoundedCmdError::NotFound => {
                            DeviceBackendError::ToolUnavailable("adb_not_found")
                        }
                        BoundedCmdError::Timeout => DeviceBackendError::Timeout,
                        _ => DeviceBackendError::CommandFailed("adb_action_failed"),
                    },
                )?;
                Ok(())
            }
            DevicePlatform::Ios => {
                #[cfg(not(target_os = "macos"))]
                {
                    let _ = (device_id, action);
                    Err(DeviceBackendError::UnsupportedPlatform(
                        "ios_unsupported_on_platform",
                    ))
                }
                #[cfg(target_os = "macos")]
                {
                    match action {
                        ValidatedAction::OpenUrl { url } => {
                            let args = vec![
                                "simctl".to_owned(),
                                "openurl".to_owned(),
                                device_id.to_owned(),
                                url.clone(),
                            ];
                            run_bounded_command(
                                "xcrun",
                                &args,
                                ACTION_TIMEOUT,
                                MAX_TEXT_OUTPUT_BYTES,
                            )
                            .map_err(|e| match e {
                                BoundedCmdError::NotFound => {
                                    DeviceBackendError::ToolUnavailable("simctl_not_found")
                                }
                                BoundedCmdError::Timeout => DeviceBackendError::Timeout,
                                _ => DeviceBackendError::CommandFailed("simctl_action_failed"),
                            })?;
                            Ok(())
                        }
                        _ => Err(DeviceBackendError::UnsupportedAction(
                            "ios_action_unsupported",
                        )),
                    }
                }
            }
        }
    }
}

/// Check that captured bytes begin with the 8-byte PNG signature.
pub fn is_valid_png(bytes: &[u8]) -> bool {
    bytes.len() >= PNG_MAGIC.len() && bytes.starts_with(PNG_MAGIC)
}

/// Format an absolute file path as a normalized `file:///` URL.
pub(crate) fn path_to_file_url(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    if raw.starts_with('/') {
        format!("file://{raw}")
    } else {
        format!("file:///{raw}")
    }
}

/// Resolve the screenshot destination directory from `web_host.uploads_dir`, `daemon_dir`, or temp dir.
pub(crate) fn resolve_screenshot_dir(
    web_host: Option<&dyn UploadConfig>,
    daemon_dir: Option<&Path>,
    fallback_subdir: &str,
) -> PathBuf {
    if let Some(dir) = web_host.and_then(UploadConfig::uploads_dir) {
        return dir.to_path_buf();
    }
    if let Some(dir) = daemon_dir {
        return dir.join("uploads");
    }
    std::env::temp_dir().join(fallback_subdir)
}

fn parse_optional_json<T: for<'de> Deserialize<'de>>(
    body: &[u8],
    cap: usize,
) -> Result<Option<T>, Response> {
    if body.is_empty() {
        return Ok(None);
    }
    if body.len() > cap {
        return Err(error(413, "payload_too_large"));
    }
    let val = parse_strict(
        body,
        Limits {
            max_bytes: cap,
            ..Limits::default()
        },
    )
    .map_err(|_| error(400, "invalid_json"))?;
    let parsed = serde_json::from_value::<T>(val).map_err(|_| error(400, "invalid_request"))?;
    Ok(Some(parsed))
}

fn map_backend_error(err: DeviceBackendError) -> Response {
    match err {
        DeviceBackendError::ToolUnavailable(code) => error(503, code),
        DeviceBackendError::UnsupportedPlatform(code) => error(501, code),
        DeviceBackendError::UnsupportedAction(code) => error(501, code),
        DeviceBackendError::Timeout => error(504, "device_command_timeout"),
        DeviceBackendError::CommandFailed(code) => error(502, code),
        DeviceBackendError::InvalidScreenshot => error(502, "invalid_device_screenshot"),
    }
}

fn map_save_error(err: ImageAttachmentError) -> Response {
    match err {
        ImageAttachmentError::TooLarge => error(413, "payload_too_large"),
        ImageAttachmentError::UnsafePath(_) => error(403, "uploads_forbidden"),
        ImageAttachmentError::Io(_) => error(500, "screenshot_write_failed"),
        _ => error(500, "screenshot_write_failed"),
    }
}

/// Handle `GET /v1/devices` using the production system backend.
pub fn respond_list(query: Option<&str>) -> Response {
    respond_list_with_backend(query, &SystemDeviceBackend)
}

/// Handle `GET /v1/devices` with an injectable backend.
pub fn respond_list_with_backend(query: Option<&str>, backend: &dyn DeviceBackend) -> Response {
    if query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let discovery = backend.discover();
    json_response(
        200,
        &json!({
            "ok": true,
            "schema_version": SCHEMA_VERSION,
            "devices": discovery.devices,
            "count": discovery.devices.len(),
            "platforms": {
                "android": { "available": discovery.adb_available },
                "ios": { "available": discovery.simctl_available },
            },
        }),
    )
}

/// Handle `POST /v1/devices/{id}/screenshot` using the production system backend.
pub fn respond_screenshot(
    device_id: &str,
    query: Option<&str>,
    body: &[u8],
    web_host: Option<&dyn UploadConfig>,
    daemon_dir: Option<&Path>,
    now: DateTime<Utc>,
) -> Response {
    let dir = resolve_screenshot_dir(web_host, daemon_dir, "fleet-watch-device-screenshots");
    respond_screenshot_with_backend(device_id, query, body, &dir, &SystemDeviceBackend, now)
}
