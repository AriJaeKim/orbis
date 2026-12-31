use super::*;
use crate::storage::tests::temp_root;
use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
};

fn for_listener(listener: &TcpListener) -> Config {
    Config {
        port: listener.local_addr().unwrap().port(),
        ..Config::default()
    }
}

fn send_health(listener: &TcpListener, status: &str, body: &str) {
    let (mut stream, _) = listener.accept().unwrap();
    stream
        .set_read_timeout(Some(Duration::from_millis(LOCAL_LLM_HEALTH_TIMEOUT_MS)))
        .unwrap();
    let mut reader = BufReader::new(&stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    assert_eq!(line, "GET /health HTTP/1.1\r\n");
    while line != "\r\n" {
        line.clear();
        assert_ne!(reader.read_line(&mut line).unwrap(), 0);
    }
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
}

#[test]
fn rejects_unsafe_or_ambiguous_config() {
    let invalid: &[&[u8]] = &[
        br#"{"host":"0.0.0.0"}"#,
        br#"{"host":"127.0.0.1.invalid"}"#,
        br#"{"port":0}"#,
        br#"{"port":65536}"#,
        br#"{"port":8020,"port":8021}"#,
        br#"{"unknown":true}"#,
        br#"{"binary_path":"llama-server"}"#,
        br#"{"model_path":"../weights.gguf"}"#,
        br#"{"extra_args":["--host","0.0.0.0"]}"#,
        br#"{"extra_args":["--port=8080"]}"#,
        br#"{"extra_args":["--config","config.json"]}"#,
        br#"{"extra_args":["-m","other.gguf"]}"#,
        br#"{"extra_args":["-ngl","--host","0.0.0.0"]}"#,
        br#"{"extra_args":["--temp","1;echo"]}"#,
        br#"{"extra_args":["--temp","1\u0000"]}"#,
    ];
    for input in invalid {
        assert!(parse_config(input).is_err(), "accepted {input:?}");
    }
    for host in ["127.0.0.1", "localhost", "::1"] {
        let config = parse_config(
            &serde_json::to_vec(&json!({
                "host": host,
                "alias": "custom model",
                "extra_args": ["-ngl", "-1", "--parallel", "2"],
            }))
            .unwrap(),
        )
        .unwrap();
        let command = build_command(
            Path::new("fixture-llama-server"),
            Path::new("model path/model.gguf"),
            &config,
            Endpoint::from_config(&config),
        );
        assert_eq!(command.get_program(), "fixture-llama-server");
        assert_eq!(
            command
                .get_args()
                .map(|arg| arg.to_str().unwrap())
                .collect::<Vec<_>>(),
            [
                "--model",
                "model path/model.gguf",
                "--host",
                if host == "localhost" {
                    "127.0.0.1"
                } else {
                    host
                },
                "--port",
                "8096",
                "-ngl",
                "-1",
                "--parallel",
                "2",
                "--alias",
                "custom model",
            ],
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn macos_brew_server_requires_an_executable_in_the_formula_cellar() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = temp_root("fw-macos-brew");
    let bin = root.join("bin/llama-server");
    let formula = root.join("Cellar/llama.cpp/123/bin/llama-server");
    fs::create_dir_all(bin.parent().unwrap()).unwrap();
    fs::create_dir_all(formula.parent().unwrap()).unwrap();
    fs::write(&formula, "").unwrap();
    symlink(&formula, &bin).unwrap();
    assert_eq!(brew_server(&root), None);
    fs::set_permissions(&formula, fs::Permissions::from_mode(0o755)).unwrap();
    let prefixes = [root.to_str().unwrap()];
    assert_eq!(resolve_brew_link(&bin, &prefixes), Some(formula));
    assert_eq!(resolve_brew_link(&bin, &["/unrelated"]), None);
    fs::remove_file(&bin).unwrap();
    symlink("/bin/sh", &bin).unwrap();
    assert_eq!(brew_server(&root), None);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn config_creation_edit_and_discovery_round_trip() {
    let root = temp_root("fw-local-llm-config");
    let models = root.join("models").join("nested");
    fs::create_dir_all(&models).unwrap();
    let model = models.join("a-00001-of-00002.gguf");
    fs::write(&model, "").unwrap();
    fs::write(models.join("A-00002-of-00002.gguf"), "").unwrap();
    let bin_dir = root.join("tools").join("llama-cpp").join("build");
    fs::create_dir_all(&bin_dir).unwrap();
    let binary = bin_dir.join(if cfg!(windows) {
        "llama-server.exe"
    } else {
        "llama-server"
    });
    fs::write(&binary, "").unwrap();
    let config = Config::default();
    let files = Files::resolve(&root, &config);
    assert_eq!(files.model, Some(model.clone()));
    assert_eq!(files.binary, Some(binary.clone()));
    assert!(
        !FileKind::Model.valid_path(
            &models
                .join("..")
                .join("nested")
                .join(model.file_name().unwrap())
        )
    );

    let port_guard = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let llm = LocalLlm::default();
    let mut custom = for_listener(&port_guard);
    drop(port_guard);
    custom.binary_path = Some(binary);
    custom.model_path = Some(model);
    custom.alias = Some("custom".into());
    let config_file = root.join(CONFIG_FILE);
    for alias in ["custom", "edited"] {
        custom.alias = Some(alias.into());
        let response = llm
            .handle(Action::Config, &root, &serde_json::to_vec(&custom).unwrap())
            .unwrap();
        assert_eq!(response["config"]["alias"], alias);
        assert_eq!(response["binary_configured"], true);
        assert_eq!(response["model_configured"], true);
        assert_eq!(load_config(&config_file).unwrap(), custom);
    }
    let mut invalid = custom.clone();
    invalid.model_path = Some(models.join("missing.gguf"));
    assert_eq!(
        llm.respond(
            Action::Config,
            &root,
            &serde_json::to_vec(&invalid).unwrap()
        )
        .status,
        400
    );
    assert_eq!(load_config(&config_file).unwrap(), custom);
    fs::write(&config_file, vec![b' '; MAX_CONFIG_BYTES + 1]).unwrap();
    let response = llm.handle(Action::Status, &root, b"").unwrap();
    assert_eq!(response["status"], "unknown");
    assert!(response["port"].is_null());
    assert!(response["config"].is_null());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn external_healthy_start_is_idempotent_and_stop_keeps_listener() {
    let root = temp_root("fw-local-llm-external");
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let config = for_listener(&listener);
    fs::write(root.join(CONFIG_FILE), serde_json::to_vec(&config).unwrap()).unwrap();
    let fixture = thread::spawn(move || {
        for _ in 0..3 {
            send_health(&listener, "200 OK", r#"{"status":"ok"}"#);
        }
    });
    let llm = LocalLlm::default();
    let response = llm.handle(Action::Start, &root, b"").unwrap();
    assert_eq!(response["already_running"], true);
    assert_eq!(response["external"], true);
    assert_eq!(response["status"], "running");
    assert!(response["managed_pid"].is_null());
    assert!(response["model_name"].is_null());
    let error = llm.handle(Action::Stop, &root, b"").unwrap_err();
    assert_eq!(error.0, 409);
    assert!(error.2.contains("original launcher"));
    assert_eq!(
        llm.handle(Action::Status, &root, b"").unwrap()["status"],
        "running"
    );
    fixture.join().unwrap();
    // Another test can claim the port as soon as the fixture drops its listener.
    let state = llm.state.lock().unwrap();
    assert_eq!(
        status(&root, &state, config, Some(Probe::Closed), false)["status"],
        "stopped"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn health_rejects_unverified_and_distinguishes_loading() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let endpoint = Endpoint::from_config(&for_listener(&listener));
    let fixture = thread::spawn(move || {
        send_health(&listener, "200 OK", r#"{"ready":true}"#);
        send_health(
            &listener,
            "503 Service Unavailable",
            r#"{"error":{"type":"unavailable_error","message":"Loading model"}}"#,
        );
    });
    assert_eq!(endpoint.probe(), Probe::Unverified);
    assert_eq!(endpoint.probe(), Probe::Loading);
    fixture.join().unwrap();
}

// The child gets its own executable instance and can outlive a failed test
// until this watchdog exits. Ordinary test discovery exits immediately.
#[test]
fn local_llm_toggle_requires_ownership_to_stop() {
    let source = include_str!("../../../../../web/assets/bundles/dashboard/57-fetch-live.js");
    let (_, controls) = source
        .split_once("function initLocalLlmControls() {")
        .unwrap();
    let (render, _) = controls.split_once("async function request(").unwrap();
    let script = [
        r#"const assert = require("node:assert/strict");
               const $ = () => ({querySelector: () => ({}), closest: () => ({open:false})});"#,
        render,
        r#"bearer = "fixture";
               for (const status of ["running", "starting", "unknown"]) {
                 snapshot = { status, managed_pid: null, external: status === "unknown" };
                 render();
                 assert.equal(toggle.textContent, "Stop");
                 assert.equal(toggle.disabled, true);
                 assert.match(toggle.title, /outside Orbis/);
               }
               snapshot = {status:"running", managed_pid:123};
               render();
               assert.equal(toggle.textContent, "Stop");
               assert.equal(toggle.disabled, false);
               assert.equal(toggle.title, "");
               snapshot = {status:"stopped", managed_pid:null};
               render();
               assert.equal(toggle.textContent, "Start");
               assert.equal(toggle.disabled, false);"#,
    ]
    .join("\n");
    let mut node = Command::new("node");
    node.args(["-e", &script]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        node.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    assert!(node.status().expect("Node.js for UI test").success());
}

#[test]
fn managed_child_fixture() {
    if let Some(marker) = std::env::var_os("ORBIS_TEST_LOCAL_LLM_READY") {
        let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let pending = Path::new(&marker).with_extension("pending");
        fs::write(&pending, socket.local_addr().unwrap().to_string()).unwrap();
        fs::rename(pending, marker).unwrap();
        thread::sleep(Duration::from_secs(15));
    }
}

fn managed_fixture(root: &Path) -> (LocalLlm, u32) {
    let port_guard = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let config = for_listener(&port_guard);
    drop(port_guard);
    fs::write(root.join(CONFIG_FILE), serde_json::to_vec(&config).unwrap()).unwrap();
    let marker = root.join("ready");
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", "local_llm::tests::managed_child_fixture"])
        .env("ORBIS_TEST_LOCAL_LLM_READY", &marker)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = ChildGuard::spawn_in_tree(&mut command).unwrap();
    let pid = child.child_mut().id();
    let llm = LocalLlm::default();
    llm.state.lock().unwrap().managed = Some(Managed {
        child,
        pid,
        endpoint: Endpoint::from_config(&config),
        started_at: Utc::now(),
        model_name: "synthetic".into(),
        runtime: "llama.cpp",
    });
    let deadline = Instant::now() + Duration::from_millis(LOCAL_LLM_STOP_TIMEOUT_MS);
    while !marker.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(STOP_POLL_INTERVAL_MS));
    }
    assert!(marker.exists());
    (llm, pid)
}

#[test]
fn dropping_service_releases_managed_child_socket() {
    let root = temp_root("fw-local-llm-drop");
    let (llm, _) = managed_fixture(&root);
    let address: SocketAddr = fs::read_to_string(root.join("ready"))
        .unwrap()
        .parse()
        .unwrap();
    assert!(TcpListener::bind(address).is_err());
    drop(llm);
    TcpListener::bind(address).expect("child socket released on drop");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn stop_reaps_only_owned_child_and_confirms_port_release() {
    let root = temp_root("fw-local-llm-managed");
    let (llm, pid) = managed_fixture(&root);
    let status = llm.handle(Action::Status, &root, b"").unwrap();
    let stopped = llm.handle(Action::Stop, &root, b"").unwrap();
    assert_eq!(status["status"], "starting");
    assert_eq!(status["managed_pid"], pid);
    assert_eq!(stopped["status"], "stopped");
    assert!(stopped["managed_pid"].is_null());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn overlapping_status_reads_do_not_return_busy_and_warm_hits_use_cache() {
    use std::sync::{Arc, mpsc};

    let root = temp_root("fw-local-llm-overlap");
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let config = for_listener(&listener);
    fs::write(root.join(CONFIG_FILE), serde_json::to_vec(&config).unwrap()).unwrap();

    let (first_accepted_tx, first_accepted_rx) = mpsc::channel();
    let (release_first_tx, release_first_rx) = mpsc::channel();
    let server = thread::spawn(move || {
        // Hold connection #1 until the overlapping second status call finishes.
        let (mut first_stream, _) = listener.accept().unwrap();
        first_accepted_tx.send(()).unwrap();

        // Connection #2 arrives while #1 is still blocked inside endpoint.probe().
        send_health(&listener, "200 OK", r#"{"status":"ok"}"#);

        // Now release connection #1.
        release_first_rx.recv().unwrap();
        first_stream
            .set_read_timeout(Some(Duration::from_millis(LOCAL_LLM_HEALTH_TIMEOUT_MS)))
            .unwrap();
        let mut reader = BufReader::new(&first_stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        while line != "\r\n" {
            line.clear();
            assert_ne!(reader.read_line(&mut line).unwrap(), 0);
        }
        let body = r#"{"status":"ok"}"#;
        write!(
            first_stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });

    let llm = Arc::new(LocalLlm::default());
    let llm_t1 = Arc::clone(&llm);
    let root_t1 = root.clone();
    let t1 = thread::spawn(move || llm_t1.handle(Action::Status, &root_t1, b""));

    // Wait until Thread 1 is blocked inside endpoint.probe().
    first_accepted_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("first probe should reach listener");

    // Overlapping read MUST NOT return 503 local_llm_busy.
    let second = llm
        .handle(Action::Status, &root, b"")
        .expect("overlapping status read must succeed without local_llm_busy");
    assert_eq!(second["status"], "running");

    release_first_tx.send(()).unwrap();
    let first = t1
        .join()
        .unwrap()
        .expect("first status read must succeed");
    assert_eq!(first["status"], "running");
    server.join().unwrap();

    // Listener is now closed; a warm Status hit within TTL still returns cached "running"
    // without touching the socket.
    let warm = llm.handle(Action::Status, &root, b"").unwrap();
    assert_eq!(warm["status"], "running");

    fs::remove_dir_all(root).unwrap();
}

#[test]
fn mutations_invalidate_cached_status() {
    let root = temp_root("fw-local-llm-cache-invalidation");
    let (llm, _pid) = managed_fixture(&root);

    // Populate status cache while managed process is starting.
    let cached = llm.handle(Action::Status, &root, b"").unwrap();
    assert_eq!(cached["status"], "starting");

    // Stop invalidates the cached status immediately.
    let stopped = llm.handle(Action::Stop, &root, b"").unwrap();
    assert_eq!(stopped["status"], "stopped");
    let post_stop = llm.handle(Action::Status, &root, b"").unwrap();
    assert_eq!(post_stop["status"], "stopped");

    // Config update invalidates the cached status immediately.
    let mut cfg = load_config(&root.join(CONFIG_FILE)).unwrap();
    cfg.alias = Some("updated-alias".into());
    llm.handle(Action::Config, &root, &serde_json::to_vec(&cfg).unwrap())
        .unwrap();
    let post_config = llm.handle(Action::Status, &root, b"").unwrap();
    assert_eq!(post_config["config"]["alias"], "updated-alias");

    fs::remove_dir_all(root).unwrap();
}
