use super::*;

#[test]
fn image_attachment_decode_and_safe_save_accepts_png_jpeg_and_rejects_unsafe_inputs() {
    let dir = temp_dir("uploads-ok");
    let png_bytes = b"\x89PNG\r\n\x1a\nfake-png-payload";
    let jpg_bytes = b"\xff\xd8\xff\xe0fake-jpeg-payload";
    let png_url = format!("data:image/png;base64,{}", encode_base64(png_bytes));
    let jpg_url = format!("data:image/jpeg;base64,{}", encode_base64(jpg_bytes));

    let executor = Arc::new(StubPromptExecutor::new("inspected screenshot"));
    let cfg = WebHostConfig::new()
        .with_prompt_executor(executor.clone())
        .with_uploads_dir(&dir);
    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };

    let payload = serde_json::to_vec(&json!({
        "prompt": "Check these screenshots",
        "provider": "claude",
        "attachments": [
            { "name": "shot1.png", "data_url": png_url },
            { "name": "shot2.jpg", "data_url": jpg_url }
        ]
    }))
    .unwrap();
    let resp = route_with_web_host(
        &http_post(V1_PROMPT_PATH, &payload, ""),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(resp.status, 200);

    let recorded = executor.recorded.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    let sent = &recorded[0];
    let saved_1 = PathBuf::from(sent.attachments[0]["saved_path"].as_str().unwrap());
    let saved_2 = PathBuf::from(sent.attachments[1]["saved_path"].as_str().unwrap());
    assert!(saved_1.starts_with(&dir));
    assert!(saved_2.starts_with(&dir));
    assert_eq!(saved_1.extension().and_then(|e| e.to_str()), Some("png"));
    assert_eq!(saved_2.extension().and_then(|e| e.to_str()), Some("jpg"));
    assert_eq!(fs::read(&saved_1).unwrap(), png_bytes);
    assert_eq!(fs::read(&saved_2).unwrap(), jpg_bytes);
    assert!(sent.prompt.contains(&format!("uploads/{}", saved_1.file_name().unwrap().to_string_lossy())));
    assert!(!sent.prompt.contains(&dir.display().to_string()));
    assert!(sent.attachments[0].get("data_url").is_none());

    // The legacy image decoder remains raster-only. Reject spoofed SVG in both paths.
    assert!(decode_image_data_url("data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=").is_err());
    for bad_url in [
        "data:image/svg+xml;base64,R0lGODlh",
        "data:text/html;base64,PGgxPmgxPC9oMT4=",
        "data:image/png,raw-not-base64",
        "data:image/png;base64,",
        "data:image/png;base64,not*valid*b64!",
        "data:image/png;base64,abc",
        "data:image/png;base64,a===",
        "data:image/png;base64,AB==",
    ] {
        assert!(
            decode_image_data_url(bad_url).is_err(),
            "expected reject for {bad_url}"
        );
        let bad_body = serde_json::to_vec(&json!({
            "prompt": "bad upload",
            "provider": "claude",
            "attachments": [{ "data_url": bad_url }]
        }))
        .unwrap();
        let resp = route_with_web_host(
            &http_post(V1_PROMPT_PATH, &bad_body, ""),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp.status, 400, "bad_url={bad_url}");
    }

    // Legacy decode_image_data_url rejects > 6 MiB decoded with TooLarge, while POST /v1/prompt
    // rejects attachments > 12 MiB decoded (MAX_PROMPT_ATTACHMENT_BYTES) with 413.
    let over_6mib_raw = vec![0x42u8; MAX_PROMPT_IMAGE_BYTES + 1];
    let over_6mib_url = format!("data:image/png;base64,{}", encode_base64(&over_6mib_raw));
    assert_eq!(
        decode_image_data_url(&over_6mib_url),
        Err(ImageAttachmentError::TooLarge)
    );
    let huge_raw = vec![0x42u8; MAX_PROMPT_ATTACHMENT_BYTES + 1];
    let huge_url = format!("data:image/png;base64,{}", encode_base64(&huge_raw));
    let huge_body = serde_json::to_vec(&json!({
        "prompt": "too big",
        "provider": "claude",
        "attachments": [{ "data_url": huge_url }]
    }))
    .unwrap();
    let huge_resp = route_with_web_host(
        &http_post(V1_PROMPT_PATH, &huge_body, ""),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(huge_resp.status, 413);

    // Traversal and symlink/junction uploads_dir are rejected.
    let traversal_dir = dir.join("..").join("escaped");
    assert!(matches!(
        save_image_attachment(&traversal_dir, &png_url, fixed_now()),
        Err(ImageAttachmentError::UnsafePath(_))
    ));

    let fx = crate::storage::tests::RedirectFixture::new("fw-uploads-reparse");
    assert!(matches!(
        save_image_attachment(&fx.link, &png_url, fixed_now()),
        Err(ImageAttachmentError::UnsafePath(_))
    ));
    let cfg_reparse = WebHostConfig::new()
        .with_prompt_executor(executor.clone())
        .with_uploads_dir(&fx.link);
    let reparse_resp = route_with_web_host(
        &http_post(V1_PROMPT_PATH, &payload, ""),
        &snap,
        &cfg_reparse,
        None,
        fixed_now(),
    );
    assert_eq!(reparse_resp.status, 403);
    assert!(fs::read_dir(&fx.target).unwrap().next().is_none());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn harness_prompt_executor_forwards_when_enabled_and_fails_closed_when_unavailable() {
    let base_req = ResolvedPromptRequest {
        prompt: "Inspect C:/tmp/shot.png".into(),
        provider: "bonsai".into(),
        model: None,
        effort: None,
        project: None,
        attachments: Vec::new(),
        history: vec![ChatMessage::assistant("restored handoff")],
        prompt_id: None,
        permission_mode: None,
        agy_mode: Default::default(),
    };

    // 1. No HarnessService attached -> PromptError::Unavailable.
    let unavail = HarnessPromptExecutor::unavailable();
    assert!(matches!(
        unavail.execute(&base_req),
        Err(PromptError::Unavailable(_))
    ));

    // 2. Disabled HarnessConfig -> PromptError::Unavailable.
    let disabled_transport = MockHarnessTransport::ok("unused", "bonsai-2.5-27b");
    let disabled_runner = crate::native_harness::NativeHarnessRunner::new(
        disabled_transport,
        Arc::new(crate::native_harness::MapSecretProvider::new()),
    );
    let disabled_svc = Arc::new(HarnessService::new(
        crate::harness_api::HarnessConfig::default(),
        disabled_runner,
    ));
    let disabled_exec = HarnessPromptExecutor::from_service(disabled_svc);
    assert!(matches!(
        disabled_exec.execute(&base_req),
        Err(PromptError::Unavailable(_))
    ));

    // 3. Enabled HarnessService forwards prompt & returns output.
    let transport = MockHarnessTransport::ok("looks good", "bonsai-2.5-27b");
    let runner = crate::native_harness::NativeHarnessRunner::new(
        transport.clone(),
        Arc::new(crate::native_harness::MapSecretProvider::new()),
    );
    let cfg = crate::harness_api::HarnessConfig {
        enabled: true,
        ..Default::default()
    };
    let svc = Arc::new(HarnessService::new(cfg, runner));
    let exec = HarnessPromptExecutor::from_service(svc.clone());
    let permits: Vec<_> = std::iter::from_fn(|| svc.try_acquire()).collect();
    let mut submissions = 0;
    let busy = exec.execute_with_handoff(&base_req, None, None, &mut || submissions += 1);
    assert!(matches!(busy, Err(PromptError::Unavailable(_))));
    assert_eq!(submissions, 0);
    assert!(transport.captured_bodies.lock().unwrap().is_empty());
    drop(permits);

    let out = exec.execute_with_handoff(&base_req, None, None, &mut || submissions += 1).unwrap();
    assert_eq!(submissions, 1);
    assert_eq!(out.reply, "looks good");
    assert_eq!(out.provider, "bonsai");
    assert_eq!(out.model, "bonsai-2.5-27b");
    let body: Value = serde_json::from_str(&transport.captured_bodies.lock().unwrap()[0]).unwrap();
    assert_eq!(body["messages"], json!([
        {"role":"assistant","content":"restored handoff"},
        {"role":"user","content":"Inspect C:/tmp/shot.png"}
    ]));

    // 4. Unconfigured target provider fails closed with Unavailable.
    let bad_provider = ResolvedPromptRequest {
        provider: "unknown-target".into(),
        ..base_req.clone()
    };
    assert!(matches!(
        exec.execute(&bad_provider),
        Err(PromptError::Unavailable(_))
    ));

    // 5. Forbidden model fails closed with ForbiddenModel.
    let bad_model = ResolvedPromptRequest {
        model: Some("gemini-4-blocked".into()),
        ..base_req
    };
    assert!(matches!(
        exec.execute(&bad_model),
        Err(PromptError::ForbiddenModel(_))
    ));
}

#[test]
fn loopback_server_persists_over_64kib_image_attachment_and_forwards_to_cli() {
    let dir = temp_dir("loopback-upload");
    let token_raw = "0123456789abcdef0123456789abcdef";
    let token = BearerToken::new(token_raw).unwrap();
    let auth_hdr = format!("Authorization: Bearer {token_raw}\r\n");

    let cli = Arc::new(MockCliPromptRunner::new("screenshot analyzed"));
    let exec = Arc::new(HarnessPromptExecutor::unavailable().with_cli_runner(cli.clone()));

    let server = LoopbackServer::bind(0, Some(token))
        .unwrap()
        .with_toggle_store(ToggleStore::new(&dir))
        .with_prompt_executor(exec)
        .with_uploads_dir(dir.clone());

    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };

    // An 80 KiB decoded image exceeds the 64 KiB text cap after encoding.
    let mut img_bytes = b"RIFF\0\0\0\0WEBP".to_vec();
    img_bytes.resize(80 * 1024, 0x55);
    let data_url = format!("data:image/webp;base64,{}", encode_base64(&img_bytes));
    let body = serde_json::to_vec(&json!({
        "prompt": "Analyze attached screenshot",
        "provider": "codex",
        "attachments": [{ "name": "screen.webp", "data_url": data_url }]
    }))
    .unwrap();
    assert!(body.len() > MAX_PROMPT_BODY_BYTES);

    let raw_resp = send_loopback_request(&server, &snap, &http_post(V1_PROMPT_PATH, &body, &auth_hdr));
    assert!(raw_resp.starts_with("HTTP/1.1 200 OK\r\n"), "resp={raw_resp}");
    assert!(raw_resp.contains("\"reply\":\"screenshot analyzed\""));

    let saved_files: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(saved_files.len(), 1);
    assert_eq!(saved_files[0].extension().and_then(|e| e.to_str()), Some("webp"));
    assert_eq!(fs::read(&saved_files[0]).unwrap(), img_bytes);
    let captured = cli.recorded.lock().unwrap();
    let (_, args) = build_cli_command_spec(&captured[0]).unwrap();
    assert!(args.windows(2).any(|pair| pair[0] == "--image" && Path::new(&pair[1]) == saved_files[0]));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn upload_route_then_prompt_references_upload_id_and_transcribe_fails_closed() {
    let dir = temp_dir("upload-then-prompt");
    let token_raw = "0123456789abcdef0123456789abcdef";
    let token = BearerToken::new(token_raw).unwrap();
    let auth_hdr = format!("Authorization: Bearer {token_raw}\r\n");

    let cli = Arc::new(MockCliPromptRunner::new("got it"));
    let exec = Arc::new(HarnessPromptExecutor::unavailable().with_cli_runner(cli.clone()));
    let server = LoopbackServer::bind(0, Some(token))
        .unwrap()
        .with_toggle_store(ToggleStore::new(&dir))
        .with_prompt_executor(exec)
        .with_uploads_dir(dir.clone());
    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let json_body = |raw: &str| -> Value {
        serde_json::from_str(raw.split("\r\n\r\n").nth(1).unwrap_or("{}")).unwrap_or(Value::Null)
    };

    // 1. Upload an image, receive an upload_id.
    let data_url = format!("data:image/png;base64,{}", encode_base64(b"\x89PNG\r\n\x1a\n-pad"));
    let up = serde_json::to_vec(&json!({ "data_url": data_url, "name": "a.png" })).unwrap();
    let raw = send_loopback_request(&server, &snap, &http_post("/v1/attachments", &up, &auth_hdr));
    assert!(raw.starts_with("HTTP/1.1 200 OK\r\n"), "resp={raw}");
    let upload_id = json_body(&raw)["upload_id"].as_str().unwrap().to_owned();

    // 2. Disallowed MIME is rejected.
    let bad = serde_json::to_vec(&json!({ "data_url": "data:application/x-msdownload;base64,AAAA" })).unwrap();
    let raw = send_loopback_request(&server, &snap, &http_post("/v1/attachments", &bad, &auth_hdr));
    assert!(raw.starts_with("HTTP/1.1 400"), "resp={raw}");

    let spoof = serde_json::to_vec(&json!({
        "data_url": format!("data:image/png;base64,{}", encode_base64(b"GIF89a")),
        "name": "spoof.png",
    })).unwrap();
    let raw = send_loopback_request(&server, &snap, &http_post("/v1/attachments", &spoof, &auth_hdr));
    assert!(raw.starts_with("HTTP/1.1 415"), "resp={raw}");

    // 3. Prompt references upload_id; empty data_url on a text file no longer 400s.
    let prompt = serde_json::to_vec(&json!({
        "prompt": "look",
        "provider": "codex",
        "attachments": [
            { "name": "a.png", "upload_id": upload_id },
            { "name": "n.txt", "type": "text/plain", "content": "hi", "data_url": "" }
        ]
    }))
    .unwrap();
    let raw = send_loopback_request(&server, &snap, &http_post(V1_PROMPT_PATH, &prompt, &auth_hdr));
    assert!(raw.starts_with("HTTP/1.1 200 OK\r\n"), "resp={raw}");
    let recorded = cli.recorded.lock().unwrap();
    assert!(recorded[0].prompt.contains(&upload_id));
    assert_eq!(Path::new(recorded[0].attachments[0]["saved_path"].as_str().unwrap())
        .file_name().unwrap().to_str(), Some(upload_id.as_str()));

    // 4. Unknown / traversal upload ids are refused.
    for id in ["nope.png", "../x.png"] {
        let p = serde_json::to_vec(&json!({
            "prompt": "x", "provider": "codex",
            "attachments": [{ "name": "z", "upload_id": id }]
        }))
        .unwrap();
        let raw = send_loopback_request(&server, &snap, &http_post(V1_PROMPT_PATH, &p, &auth_hdr));
        assert!(raw.starts_with("HTTP/1.1 404") || raw.starts_with("HTTP/1.1 400"), "resp={raw}");
    }

    // 5. Transcribe with no backend configured fails closed with a clear error.
    if std::env::var_os(crate::attachments_routes::TRANSCRIBE_CMD_ENV).is_none() {
        let audio = format!("data:audio/webm;base64,{}", encode_base64(&[1u8; 512]));
        let t = serde_json::to_vec(&json!({ "data_url": audio })).unwrap();
        let raw = send_loopback_request(&server, &snap, &http_post("/v1/transcribe", &t, &auth_hdr));
        assert!(raw.starts_with("HTTP/1.1 503"), "resp={raw}");
        assert!(raw.contains("transcribe_backend_unconfigured"));
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn media_and_document_attachments_decode_save_append_and_fail_closed() {
    let dir = temp_dir("media-doc-uploads");
    let executor = Arc::new(StubPromptExecutor::new("analyzed media and docs"));
    let cfg = WebHostConfig::new()
        .with_prompt_executor(executor.clone())
        .with_uploads_dir(&dir);
    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };

    // 1. All allowlisted photo, video, and document MIME types decode with expected extensions.
    let cases = [
        ("image/png", "png", b"\x89PNG\r\n\x1a\nphoto".as_slice()),
        ("image/jpeg", "jpg", b"\xff\xd8\xff\xe0jpeg".as_slice()),
        ("image/jpg", "jpg", b"\xff\xd8\xff\xe0jpg".as_slice()),
        ("image/webp", "webp", b"RIFF\x00\x00\x00\x00WEBP".as_slice()),
        ("image/gif", "gif", b"GIF89a".as_slice()),
        ("video/mp4", "mp4", b"\x00\x00\x00\x18ftypmp42".as_slice()),
        ("video/webm;codecs=vp9", "webm", b"\x1a\x45\xdf\xa3webm".as_slice()),
        ("video/quicktime", "mov", b"\x00\x00\x00\x14ftypqt  ".as_slice()),
        ("application/pdf", "pdf", b"%PDF-1.7\n...".as_slice()),
        ("text/plain;charset=utf-8", "txt", b"hello notes\n".as_slice()),
        ("text/markdown", "md", b"# Heading\n".as_slice()),
        ("application/json", "json", br#"{"ok":true}"#.as_slice()),
        ("text/csv", "csv", b"a,b\n1,2\n".as_slice()),
        ("application/zip", "zip", b"PK\x03\x04zip".as_slice()),
    ];

    for (mime, expected_ext, raw) in cases {
        let url = format!("data:{mime};base64,{}", encode_base64(raw));
        let (ext, decoded) = decode_attachment_data_url(&url).unwrap_or_else(|e| {
            panic!("expected {mime} to decode, got {e}");
        });
        assert_eq!(ext, expected_ext, "mime={mime}");
        assert_eq!(decoded, raw, "mime={mime}");
    }

    // Legacy decode_image_data_url stays backward-compatible (rejects videos/docs).
    assert!(matches!(
        decode_image_data_url(&format!("data:video/mp4;base64,{}", encode_base64(b"mp4"))),
        Err(ImageAttachmentError::UnsupportedMime(_))
    ));
    assert!(matches!(
        decode_image_data_url(&format!(
            "data:application/pdf;base64,{}",
            encode_base64(b"%PDF-1.7")
        )),
        Err(ImageAttachmentError::UnsupportedMime(_))
    ));

    // 2. Route test: upload photo + videos + documents in one request (<= MAX_PROMPT_ATTACHMENTS).
    let route_samples = [
        ("photo.png", "image/png", "png", b"\x89PNG\r\n\x1a\np".as_slice()),
        ("photo.jpg", "image/jpeg", "jpg", b"\xff\xd8\xff\xe0j".as_slice()),
        ("clip.mp4", "video/mp4", "mp4", b"\x00\x00\x00\x18ftypmp42".as_slice()),
        ("clip.webm", "video/webm", "webm", b"\x1a\x45\xdf\xa3webm".as_slice()),
        ("clip.mov", "video/quicktime", "mov", b"\x00\x00\x00\x14ftypqt  ".as_slice()),
        ("spec.pdf", "application/pdf", "pdf", b"%PDF-1.7".as_slice()),
        ("notes.txt", "text/plain;charset=utf-8", "txt", b"plain text".as_slice()),
        ("data.json", "application/json", "json", br#"{"k":"v"}"#.as_slice()),
    ];
    let attachments_json: Vec<Value> = route_samples
        .iter()
        .map(|(name, mime, _, raw)| {
            json!({
                "name": name,
                "data_url": format!("data:{mime};base64,{}", encode_base64(raw)),
            })
        })
        .collect();
    let payload = serde_json::to_vec(&json!({
        "prompt": "Review all attached media and files",
        "provider": "claude",
        "attachments": attachments_json,
    }))
    .unwrap();
    let resp = route_with_web_host(
        &http_post(V1_PROMPT_PATH, &payload, ""),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(resp.status, 200);

    let recorded = executor.recorded.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    let sent = &recorded[0];
    assert_eq!(sent.attachments.len(), route_samples.len());
    for (idx, (_, _, expected_ext, raw)) in route_samples.iter().enumerate() {
        let saved = PathBuf::from(sent.attachments[idx]["saved_path"].as_str().unwrap());
        assert!(saved.starts_with(&dir));
        assert_eq!(
            saved.extension().and_then(|e| e.to_str()),
            Some(*expected_ext)
        );
        assert_eq!(fs::read(&saved).unwrap(), *raw);
        assert!(sent.prompt.contains(&format!("uploads/{}", saved.file_name().unwrap().to_string_lossy())));
        assert!(!sent.prompt.contains(&dir.display().to_string()));
        assert!(sent.attachments[idx].get("data_url").is_none());
    }
    drop(recorded);

    // 3. Video > 6 MiB and <= 12 MiB succeeds (proving 12 MiB cap + 24 MiB body cap).
    let mut seven_mib = b"\0\0\0\x18ftypmp42".to_vec();
    seven_mib.resize(7 * 1024 * 1024, 0x2a);
    let seven_mib_url = format!("data:video/mp4;base64,{}", encode_base64(&seven_mib));
    let seven_mib_body = serde_json::to_vec(&json!({
        "prompt": "Inspect 7 MiB video",
        "provider": "claude",
        "attachments": [{ "name": "big.mp4", "data_url": seven_mib_url }],
    }))
    .unwrap();
    assert!(seven_mib_body.len() <= MAX_PROMPT_WITH_IMAGES_BODY_BYTES);
    let seven_mib_resp = route_with_web_host(
        &http_post(V1_PROMPT_PATH, &seven_mib_body, ""),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(seven_mib_resp.status, 200);

    // 4. Dangerous and unknown MIME types fail closed (400 invalid_attachment).
    for bad_url in [
        "data:image/svg+xml;base64,R0lGODlh",
        "data:text/html;base64,PGgxPmgxPC9oMT4=",
        "data:application/javascript;base64,YWxlcnQoMSk=",
        "data:application/x-msdownload;base64,TVqQAAMAAAA=",
        "data:application/x-executable;base64,f0VMRg==",
        "data:application/octet-stream;base64,AQID",
        "data:video/x-msvideo;base64,UklGRg==",
        "data:text/plain;image/svg+xml;base64,SGVsbG8=",
        "data:text/plain,raw-not-base64",
    ] {
        assert!(
            decode_attachment_data_url(bad_url).is_err(),
            "expected reject for {bad_url}"
        );
        let bad_body = serde_json::to_vec(&json!({
            "prompt": "bad media upload",
            "provider": "claude",
            "attachments": [{ "data_url": bad_url }]
        }))
        .unwrap();
        let bad_resp = route_with_web_host(
            &http_post(V1_PROMPT_PATH, &bad_body, ""),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(bad_resp.status, 400, "bad_url={bad_url}");
    }

    // 5. Oversized (> 12 MiB decoded) is rejected fail-closed with TooLarge / 413.
    let huge_raw = vec![0x42u8; MAX_PROMPT_ATTACHMENT_BYTES + 1];
    let huge_url = format!("data:video/mp4;base64,{}", encode_base64(&huge_raw));
    assert_eq!(
        decode_attachment_data_url(&huge_url),
        Err(ImageAttachmentError::TooLarge)
    );
    let huge_body = serde_json::to_vec(&json!({
        "prompt": "too big video",
        "provider": "claude",
        "attachments": [{ "data_url": huge_url }]
    }))
    .unwrap();
    assert!(huge_body.len() <= MAX_PROMPT_WITH_IMAGES_BODY_BYTES);
    let huge_resp = route_with_web_host(
        &http_post(V1_PROMPT_PATH, &huge_body, ""),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(huge_resp.status, 413);

    // 6. Reparse-point uploads_dir fails closed (UnsafePath / 403) with zero writes.
    let fx = crate::storage::tests::RedirectFixture::new("fw-media-uploads-reparse");
    let pdf_url = format!("data:application/pdf;base64,{}", encode_base64(b"%PDF-1.7"));
    assert!(matches!(
        save_attachment(&fx.link, &pdf_url, fixed_now()),
        Err(ImageAttachmentError::UnsafePath(_))
    ));
    let cfg_reparse = WebHostConfig::new()
        .with_prompt_executor(executor)
        .with_uploads_dir(&fx.link);
    let reparse_body = serde_json::to_vec(&json!({
        "prompt": "reparse upload",
        "provider": "claude",
        "attachments": [{ "name": "doc.pdf", "data_url": pdf_url }]
    }))
    .unwrap();
    let reparse_resp = route_with_web_host(
        &http_post(V1_PROMPT_PATH, &reparse_body, ""),
        &snap,
        &cfg_reparse,
        None,
        fixed_now(),
    );
    assert_eq!(reparse_resp.status, 403);
    assert!(fs::read_dir(&fx.target).unwrap().next().is_none());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn loopback_server_persists_12mib_video_attachment_within_24mib_body_cap() {
    let dir = temp_dir("loopback-12mib-video");
    let token_raw = "0123456789abcdef0123456789abcdef";
    let token = BearerToken::new(token_raw).unwrap();
    let auth_hdr = format!("Authorization: Bearer {token_raw}\r\n");

    let transport = MockHarnessTransport::ok("video analyzed", "bonsai-2.5-27b");
    let runner = crate::native_harness::NativeHarnessRunner::new(
        transport.clone(),
        Arc::new(crate::native_harness::MapSecretProvider::new()),
    );
    let svc = Arc::new(HarnessService::new(
        crate::harness_api::HarnessConfig {
            enabled: true,
            ..Default::default()
        },
        runner,
    ));
    let exec = Arc::new(HarnessPromptExecutor::from_service(svc));

    let server = LoopbackServer::bind(0, Some(token))
        .unwrap()
        .with_toggle_store(ToggleStore::new(&dir))
        .with_prompt_executor(exec)
        .with_uploads_dir(dir.clone());

    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };

    // 12 MiB exact decoded video -> > 16 MiB JSON body (above old 16 MiB cap, within 24 MiB cap).
    let mut video_bytes = b"\0\0\0\x18ftypmp42".to_vec();
    video_bytes.resize(MAX_PROMPT_ATTACHMENT_BYTES, 0x33);
    let data_url = format!("data:video/mp4;base64,{}", encode_base64(&video_bytes));
    let body = serde_json::to_vec(&json!({
        "prompt": "Analyze attached video",
        "provider": "bonsai",
        "attachments": [{ "name": "clip.mp4", "data_url": data_url }]
    }))
    .unwrap();
    assert!(body.len() > 16 * 1024 * 1024);
    assert!(body.len() <= MAX_PROMPT_WITH_IMAGES_BODY_BYTES);

    let raw_request = http_post(V1_PROMPT_PATH, &body, &auth_hdr);
    let addr = server.local_addr().unwrap();
    let client = thread::spawn(move || {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream.write_all(&raw_request).unwrap();
        let _ = stream.shutdown(std::net::Shutdown::Write);
        let mut out = Vec::new();
        let _ = stream.read_to_end(&mut out);
        String::from_utf8_lossy(&out).into_owned()
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if server.serve_one(&snap).unwrap() {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    let raw_resp = client.join().unwrap();
    assert!(raw_resp.starts_with("HTTP/1.1 200 OK\r\n"), "resp={raw_resp}");
    assert!(raw_resp.contains("\"reply\":\"video analyzed\""));

    let saved_files: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(saved_files.len(), 1);
    assert_eq!(saved_files[0].extension().and_then(|e| e.to_str()), Some("mp4"));
    assert_eq!(fs::read(&saved_files[0]).unwrap(), video_bytes);
    let captured_json: Value =
        serde_json::from_str(&transport.captured_bodies.lock().unwrap()[0]).unwrap();
    let user_content = captured_json["messages"][0]["content"].as_str().unwrap();
    assert!(user_content.contains(&format!("uploads/{}", saved_files[0].file_name().unwrap().to_string_lossy())));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn post_v1_prompt_routes_to_prompt_executor_and_requires_auth() {
    let dir = temp_dir("orchestrator-chat");
    let token_raw = "0123456789abcdef0123456789abcdef";
    let token = BearerToken::new(token_raw).unwrap();
    let auth_hdr = format!("Authorization: Bearer {token_raw}\r\n");

    let executor = Arc::new(StubPromptExecutor::new("orchestrator dispatched"));
    let server = LoopbackServer::bind(0, Some(token))
        .unwrap()
        .with_rw_options(dir.clone(), dir.clone())
        .with_prompt_executor(executor.clone());

    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };

    let payload = serde_json::to_vec(&json!({
        "prompt": "Always Active enabled for Codex; dispatch highest priority task.",
        "provider": "codex",
        "model": "gpt-5.3-codex",
        "effort": "high",
        "project": "fleet-watch",
        "attachments": [{"name": "queue.txt"}]
    }))
    .unwrap();

    let unauth = send_loopback_request(
        &server,
        &snap,
        &http_post(V1_PROMPT_PATH, &payload, ""),
    );
    assert!(unauth.starts_with("HTTP/1.1 401 Unauthorized\r\n"));

    let ok = send_loopback_request(
        &server,
        &snap,
        &http_post(V1_PROMPT_PATH, &payload, &auth_hdr),
    );
    assert!(ok.starts_with("HTTP/1.1 200 OK\r\n"), "resp={ok}");
    assert!(ok.contains("\"ok\":true"));
    assert!(ok.contains("\"reply\":\"orchestrator dispatched\""));
    assert!(ok.contains("\"provider\":\"codex\""));

    let recorded = executor.recorded.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].provider, "codex");
    assert_eq!(recorded[0].model.as_deref(), Some("gpt-5.3-codex"));
    assert_eq!(recorded[0].effort.as_deref(), Some("high"));
    assert_eq!(recorded[0].project.as_deref(), Some("fleet-watch"));
    assert_eq!(recorded[0].attachments.len(), 1);

    // Forbidden model rejected on /v1/prompt too.
    let bad_payload = serde_json::to_vec(&json!({
        "prompt": "bad",
        "provider": "gemini",
        "model": "gemini-4-blocked"
    }))
    .unwrap();
    let bad = send_loopback_request(
        &server,
        &snap,
        &http_post(V1_PROMPT_PATH, &bad_payload, &auth_hdr),
    );
    assert!(bad.starts_with("HTTP/1.1 400 Bad Request\r\n"));
    assert!(bad.contains("forbidden_model"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn prompt_provider_selection_routes_raw_media_past_local_models() {
    for (model, mime) in [
        (None, "audio/wav"),
        (Some("bonsai-2.5-27b"), "video/mp4"),
        (Some("qwen4"), "audio/wav"),
    ] {
        let exec = Arc::new(SequencedFallbackExecutor {
            outcomes: Mutex::new(BTreeMap::from([("codex".into(), Ok("done".into()))])),
            calls: Mutex::new(vec![]),
            supports_local: true,
            vision_providers: vec![],
        });
        let cfg = WebHostConfig::new().with_prompt_executor(exec.clone());
        let body = json!({"prompt":"Summarize changes","provider":"auto","model":model,
            "attachments":[{"mime_type":mime,"text":"caption"}]});
        let status = quota_status_with_meters(10., 10., 20., 20., 80., 80., json!({}));
        let providers = json!({"claude":{"enabled":false},"codex":{"enabled":true},
            "antigravity":{"enabled":false},"bonsai":{"enabled":true},"qwen4":{"enabled":true}});
        let snap = Snapshot { status: &status.into(), providers: &providers };
        let raw = http_post("/v1/prompt", body.to_string().as_bytes(), "");
        let response = route_with_web_host(&raw, &snap, &cfg, None, fixed_now());
        let calls = exec.calls.lock().unwrap();
        assert_eq!(response.status, 200, "{model:?}: {calls:?} {:?}", parse_json_body(&response));
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "codex");
        assert_ne!(calls[0].1.as_deref(), model);
    }
}
