use super::*;

#[test]
fn attachments_raw_http_and_json_share_storage_and_validation() {
    use crate::http::{BearerToken, Snapshot, route_with_web_host};
    let dir = crate::storage::tests::temp_root("attachments-raw");
    let web = crate::web_host_routes::WebHostConfig::new().with_uploads_dir(&dir);
    let token = "0123456789abcdef0123456789abcdef";
    let key = BearerToken::new(token).unwrap();
    let snap = Snapshot {
        status: &serde_json::Value::Null.into(),
        providers: &serde_json::Value::Null,
    };
    let send = |query: &str, mime: &str, data: &[u8]| {
        let mut raw = format!(
                "POST /v1/attachments{query} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\n\r\n",
                data.len()
            )
            .into_bytes();
        raw.extend_from_slice(data);
        route_with_web_host(&raw, &snap, &web, Some(&key), Utc::now())
    };
    let png = b"\x89PNG\r\n\x1a\n\x00\xff";
    for mime in ["image/png", "application/octet-stream"] {
        let result = send("?filename=a%2Fb%20c.PNG", mime, png);
        assert_eq!(
            result.status,
            200,
            "{:?}",
            String::from_utf8_lossy(&result.body)
        );
        let body: serde_json::Value = serde_json::from_slice(&result.body).unwrap();
        assert_eq!(body["name"], "ab c.PNG");
        assert_eq!(body["mime"], "image/png");
        let path = resolve_upload_id(&dir, body["upload_id"].as_str().unwrap()).unwrap();
        assert_eq!(std::fs::read(path).unwrap(), png);
    }
    assert_eq!(
        send(
            "",
            "application/json",
            br#"{"data_url":"data:text/plain;base64,YQ=="}"#
        )
        .status,
        200
    );
    assert_eq!(send("", "image/png", b"fake").status, 415);
    assert_eq!(send("", "application/octet-stream", png).status, 400);
    assert_eq!(
        send("?filename=x.exe", "application/octet-stream", png).status,
        400
    );
    assert_eq!(send("?filename=x&filename=y", "image/png", png).status, 400);
    assert_eq!(
        send(
            "",
            "image/png",
            &vec![0; crate::uploads::media_magic::RASTER_LIMIT + 1]
        )
        .status,
        413
    );
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn media_magic_uploads_validate_new_types_and_enforce_svg_cap() {
    let dir = crate::storage::tests::TempDir::new("media-upload");
    for (mime, bytes) in [
        ("audio/mpeg", b"ID3".as_slice()), ("audio/wav", b"RIFF0000WAVE"),
        ("audio/ogg", b"OggS"), ("audio/mp4", b"0000ftypM4A "), ("image/svg+xml", b"<svg/>"),
    ] {
        let send = |body| respond_binary(dir.path(), mime, None, body, Utc::now());
        let resp = send(bytes);
        assert_eq!(resp.status, 200, "{mime}");
        assert_eq!(serde_json::from_slice::<serde_json::Value>(&resp.body).unwrap()["mime"], mime);
        assert_eq!(send(b"not media").status, 415);
    }
    let mut svg = b"<svg/>".to_vec();
    svg.resize(crate::uploads::media_magic::SVG_LIMIT + 1, b' ');
    assert_eq!(respond_binary(dir.path(), "image/svg+xml", None, &svg, Utc::now()).status, 413);
    let req = UploadRequest { data_url: "data:audio/mpeg;base64,SUQz".into(), name: None };
    assert_eq!(respond_upload(dir.path(), &req, Utc::now()).status, 200);
}

#[test]
fn upload_id_rejects_traversal_and_odd_shapes() {
    let dir = std::env::temp_dir();
    for bad in [
        "",
        "..",
        "20260101T000000Z_abc.png",
        "../x",
        "a/b",
        "a\\b",
        ".hidden",
        "a..b",
        "x y",
        "a%00",
    ] {
        assert!(resolve_upload_id(&dir, bad).is_err(), "{bad:?}");
    }
}

#[test]
fn upload_id_requires_existing_file() {
    let dir = std::env::temp_dir().join("fw_attach_test_resolve");
    std::fs::create_dir_all(&dir).unwrap();
    assert!(resolve_upload_id(&dir, "att-20260101T000000Z_abc.png").is_err());
    std::fs::write(dir.join("att-20260101T000000Z_abc.png"), b"x").unwrap();
    assert!(resolve_upload_id(&dir, "att-20260101T000000Z_abc.png").is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn upload_saves_and_rejects_bad_mime() {
    let dir = std::env::temp_dir().join("fw_attach_test_upload");
    let _ = std::fs::remove_dir_all(&dir);
    let now = Utc::now();
    let ok = respond_upload(
        &dir,
        &UploadRequest {
            data_url: "data:text/plain;base64,aGVsbG8=".into(),
            name: Some("a/b.txt".into()),
        },
        now,
    );
    assert_eq!(ok.status, 200);
    let body = String::from_utf8(ok.body).unwrap();
    assert!(body.contains("\"upload_id\""));
    assert!(body.contains("\"name\":\"ab.txt\""));
    assert!(body.contains("\"mime\":\"text/plain\""));
    assert!(!body.contains("saved_path"));
    assert!(!body.contains("fw_attach_test_upload"));
    let bad = respond_upload(
        &dir,
        &UploadRequest {
            data_url: "data:application/x-msdownload;base64,aGVsbG8=".into(),
            name: None,
        },
        now,
    );
    assert_eq!(bad.status, 400);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn upload_rejects_mime_mismatch_and_accepts_magic() {
    let dir = std::env::temp_dir().join("fw_attach_test_magic");
    let _ = std::fs::remove_dir_all(&dir);
    let now = Utc::now();
    let req = |u: &str| UploadRequest {
        data_url: u.into(),
        name: None,
    };
    assert_eq!(
        respond_upload(&dir, &req("data:image/png;base64,aGVsbG8="), now).status,
        415
    );
    assert_eq!(
        respond_upload(&dir, &req("data:image/png;base64,iVBORw0KGgo="), now).status,
        200
    );
    assert_eq!(
        respond_upload(&dir, &req("data:text/plain;base64,/+8="), now).status,
        415
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn audio_allowlist_rejects_non_audio() {
    assert!(
        decode_data_url_with_allowlist(
            "data:image/png;base64,aGVsbG8=",
            AUDIO_MIME_ALLOWLIST,
            MAX_AUDIO_BYTES
        )
        .is_err()
    );
    assert!(
        decode_data_url_with_allowlist(
            "data:audio/webm;codecs=opus;base64,GkXfo3dlYm0=",
            AUDIO_MIME_ALLOWLIST,
            MAX_AUDIO_BYTES
        )
        .is_ok()
    );
}

#[test]
fn attachments_raw_http_accepts_full_video_and_audio_limits() {
    use crate::http::{BearerToken, Snapshot, route_with_web_host};
    let dir = crate::storage::tests::TempDir::new("attachments-limits");
    let web = crate::web_host_routes::WebHostConfig::new().with_uploads_dir(dir.path());
    let token = "0123456789abcdef0123456789abcdef";
    let key = BearerToken::new(token).unwrap();
    let snap = Snapshot { status: &serde_json::Value::Null.into(), providers: &serde_json::Value::Null };
    for (mime, prefix, len) in [
        ("video/mp4", b"\0\0\0\x10ftypisom".as_slice(), 64 << 20),
        ("audio/ogg", b"OggS", 32 << 20),
    ] {
        let mut raw = format!("POST /v1/attachments HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nContent-Type: {mime}\r\nContent-Length: {len}\r\n\r\n").into_bytes();
        let start = raw.len();
        raw.reserve_exact(len + 1);
        raw.extend_from_slice(prefix);
        raw.resize(start + len, 0);
        let response = route_with_web_host(&raw, &snap, &web, Some(&key), Utc::now());
        assert_eq!(response.status, 200, "{mime}");
        let json: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
        let file = resolve_upload_id(dir.path(), json["upload_id"].as_str().unwrap()).unwrap();
        assert_eq!(std::fs::metadata(file).unwrap().len(), len as u64);
        raw.push(0);
        assert_eq!(respond_binary(dir.path(), mime, None, &raw[start..], Utc::now()).status, 413);
    }
}

fn test_python_exe() -> Option<&'static str> {
    #[cfg(windows)]
    let candidates = ["python", "python3"];
    #[cfg(not(windows))]
    let candidates = ["python3", "python"];
    candidates.into_iter().find(|exe| {
        Command::new(exe)
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
}

fn wait_for_ready_port(path: &Path, timeout: Duration) -> u16 {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(raw) = std::fs::read_to_string(path)
            && let Ok(port) = raw.trim().parse::<u16>()
            && port > 0
        {
            return port;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for grandchild port file {}",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn assert_port_closed_promptly(port: u16, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    let addr = format!("127.0.0.1:{port}");
    loop {
        if std::net::TcpStream::connect(&addr).is_err() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "grandchild listening on {addr} survived termination"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn temp_audio_guard_deletes_file_on_ok_err_and_panic() {
    let dir = crate::storage::tests::TempDir::new("transcribe-guard");

    let ok_path = dir.path().join("ok.webm");
    std::fs::write(&ok_path, b"audio").unwrap();
    let res = with_temp_audio_guard(ok_path.clone(), |p| {
        assert!(p.exists());
        Ok::<_, &'static str>("ok")
    });
    assert_eq!(res, Ok("ok"));
    assert!(!ok_path.exists());

    let err_path = dir.path().join("err.webm");
    std::fs::write(&err_path, b"audio").unwrap();
    let res: Result<(), &'static str> = with_temp_audio_guard(err_path.clone(), |p| {
        assert!(p.exists());
        Err("transcribe_failed")
    });
    assert_eq!(res, Err("transcribe_failed"));
    assert!(!err_path.exists());

    let panic_path = dir.path().join("panic.webm");
    std::fs::write(&panic_path, b"audio").unwrap();
    let panicked = std::panic::catch_unwind(|| {
        with_temp_audio_guard(panic_path.clone(), |p| {
            assert!(p.exists());
            panic!("simulated transcriber panic");
        });
    });
    assert!(panicked.is_err());
    assert!(!panic_path.exists());
}

#[test]
fn run_transcriber_command_returns_trimmed_transcript_and_handles_failure() {
    let Some(python) = test_python_exe() else {
        return;
    };
    let mut ok_cmd = Command::new(python);
    ok_cmd.args(["-c", "print('  hello transcript  ')"]);
    assert_eq!(
        run_transcriber_command(ok_cmd, Duration::from_secs(5)),
        Ok("hello transcript".to_owned())
    );

    let mut fail_cmd = Command::new(python);
    fail_cmd.args(["-c", "import sys; sys.exit(2)"]);
    assert_eq!(
        run_transcriber_command(fail_cmd, Duration::from_secs(5)),
        Err("transcribe_failed")
    );
}

#[test]
fn run_transcriber_command_kills_descendant_holding_stdout_on_timeout_and_exit() {
    let Some(python) = test_python_exe() else {
        return;
    };
    let dir = crate::storage::tests::TempDir::new("transcribe-tree");
    let grandchild_code = r#"
import socket, sys, time
s = socket.socket()
s.bind(("127.0.0.1", 0))
s.listen(1)
open(sys.argv[1], "w").write(str(s.getsockname()[1]))
time.sleep(30)
"#;

    // 1. Timeout kills parent + grandchild holding stdout open.
    let timeout_ready = dir.path().join("timeout.port");
    let timeout_parent = r#"
import subprocess, sys, time
subprocess.Popen([sys.executable, "-c", sys.argv[1], sys.argv[2]], stdin=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
time.sleep(30)
"#;
    let mut timeout_cmd = Command::new(python);
    timeout_cmd.args([
        "-c",
        timeout_parent,
        grandchild_code,
        &timeout_ready.to_string_lossy(),
    ]);
    let started = Instant::now();
    let result = run_transcriber_command(timeout_cmd, Duration::from_secs(2));
    let elapsed = started.elapsed();
    assert_eq!(result, Err("transcribe_timeout"));
    assert!(elapsed < Duration::from_secs(10), "timeout took {elapsed:?}");
    let port = wait_for_ready_port(&timeout_ready, Duration::from_secs(1));
    assert_port_closed_promptly(port, Duration::from_secs(3));

    // 2. Normal exit kills surviving grandchild holding stdout open so reader exits promptly.
    let exit_ready = dir.path().join("exit.port");
    let exit_parent = r#"
import os, subprocess, sys, time
subprocess.Popen([sys.executable, "-c", sys.argv[1], sys.argv[2]], stdin=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
deadline = time.time() + 5
while time.time() < deadline:
    if os.path.exists(sys.argv[2]) and open(sys.argv[2]).read().strip():
        break
    time.sleep(0.02)
print("done", flush=True)
"#;
    let mut exit_cmd = Command::new(python);
    exit_cmd.args([
        "-c",
        exit_parent,
        grandchild_code,
        &exit_ready.to_string_lossy(),
    ]);
    let started = Instant::now();
    let result = run_transcriber_command(exit_cmd, Duration::from_secs(10));
    let elapsed = started.elapsed();
    assert_eq!(result, Ok("done".to_owned()), "elapsed={elapsed:?}");
    assert!(elapsed < Duration::from_secs(5), "normal exit hung for {elapsed:?}");
    let port = wait_for_ready_port(&exit_ready, Duration::from_secs(1));
    assert_port_closed_promptly(port, Duration::from_secs(3));
}
