   use super::*;
   use crate::{
       http::Snapshot,
       storage::tests::temp_root,
       web_host_routes::{WebHostConfig, respond_api_prompt},
   };
   use serde_json::Value;

   fn fixture() -> Value {
       json!({"id":"my-aider","name":"My CLI","command":if cfg!(windows){"python"}else{"python3"},
"args":["-I","-c","import sys; print('echo=' + sys.stdin.read())"],"supports_tools":false})
   }

   #[test]
   fn rejects_reserved_ids_and_unsafe_commands() {
       let mut value = fixture();
       for id in [
           "auto",
           "hermes",
           "claude",
           "codex",
           "codex_api",
           "gemini",
           "agy",
           "local",
           "qwen4",
           "bad--slug",
           "Upper",
       ] {
           value["id"] = json!(id);
           assert!(
               !serde_json::from_value::<Harness>(value.clone())
                   .unwrap()
                   .valid(),
               "{id}"
           );
       }
       let mut value = fixture();
       for command in [
           "cmd.exe",
           "Hermes.exe",
           "hermes-agent",
           "sh",
           "/bin/bash",
           "../tool",
           "agent.cmd",
           "tool;echo",
           "tool\n",
           "tool\0",
           "tool | echo",
       ] {
           value["command"] = json!(command);
           assert!(
               !serde_json::from_value::<Harness>(value.clone())
                   .unwrap()
                   .valid(),
               "{command}"
           );
       }
   }

   #[test]
   fn harness_children_lose_secrets_unless_the_operator_opts_in() {
       const SEEDED: &str = "FW_TEST_HARNESS_ENV_CHILD";
       let name = "harness_children_lose_secrets_unless_the_operator_opts_in";
       if std::env::var_os(SEEDED).is_none() {
           // Rerun with secrets in the parent environment, without touching this process.
           let status = std::process::Command::new(std::env::current_exe().unwrap())
               .args([name, "--nocapture"])
               .envs(["OPENAI_API_KEY", "GH_TOKEN", "ORBIS_API_TOKEN"].map(|key| (key, "seeded")))
               .env(fw_core::child_env::PASSTHROUGH_ENV, "OPENAI_API_KEY,ORBIS_API_TOKEN")
               .env(SEEDED, "1")
               .status()
               .unwrap();
           assert!(status.success());
           return;
       }
       let mut value = fixture();
       value["args"] = json!(["-I", "-c", "import os; print(' '.join(k.upper() for k in os.environ))"]);
       let harness: Harness = serde_json::from_value(value).unwrap();
       let out = harness.run("", None, Duration::from_secs(60), &mut || {}).unwrap();
       let has = |key: &str| out.split_whitespace().any(|name| name == key);
       assert!(has("PATH") && has("OPENAI_API_KEY"), "{out}");
       // Daemon credentials stay out even when the operator names them.
       assert!(!has("GH_TOKEN") && !has("ORBIS_API_TOKEN"), "{out}");
   }

   #[test]
   fn persist_toggle_test_and_delete() {
       let dir = temp_root("orbis-harness-crud");
       let store = CustomProviderStore::new(&dir);
       let mut value = fixture();
       value["command"] = json!("orbis-no-such-program-9184");
       let save = |v: &Value| respond(Some(&store), "POST", None, &serde_json::to_vec(v).unwrap());
       assert_eq!(save(&value).status, 200);
       let response = respond(Some(&store), "GET", None, &[]);
       let data: Value = serde_json::from_slice(&response.body).unwrap();
       assert_eq!(data["harnesses"][0]["installed"], false);
       assert_eq!(data["harnesses"][0]["harness"]["enabled"], true);
       value["name"] = json!("Edited");
       value["enabled"] = json!(false);
       assert_eq!(save(&value).status, 200);
       let list = load(&dir).unwrap();
       assert_eq!(list.len(), 1);
       assert_eq!(list[0].name, "Edited");
       assert!(matches!(lookup(Some(&dir),Some("my-aider")),Err(r) if r.status==403));
       assert_eq!(
           respond(Some(&store), "DELETE", Some("id=my-aider"), &[]).status,
           200
       );
       assert!(load(&dir).unwrap().is_empty());
   }

   #[test]
   fn prompt_round_trip() {
       let dir = temp_root("orbis-harness-prompt");
       let store = CustomProviderStore::new(&dir);
       assert_eq!(
           respond(
               Some(&store),
               "POST",
               None,
               &serde_json::to_vec(&fixture()).unwrap()
           )
           .status,
           200
       );
       let mut cfg = WebHostConfig::new();
       let snap = Snapshot {
           status: &json!({}).into(),
           providers: &json!({}),
       };
       for provider in ["harness:my-aider", "my-aider"] {
           let body = serde_json::to_vec(&json!({"provider":provider,"prompt":"hello & goodbye"}))
               .unwrap();
           if provider.starts_with("harness:") {
               assert_eq!(
                   respond_api_prompt(None, &body, &snap, Some(&cfg), chrono::Utc::now()).status,
                   401
               );
               cfg.harness_dir = Some(dir.clone());
           }
           let r = respond_api_prompt(None, &body, &snap, Some(&cfg), chrono::Utc::now());
           let data: Value = serde_json::from_slice(&r.body).unwrap();
           assert_eq!(r.status, 200, "{data}");
           assert!(
               data["reply"]
                   .as_str()
                   .is_some_and(|s| s.contains("echo=hello & goodbye")),
               "{data}"
           );
       }
   }

   #[test]
   fn recorded_stdin_retries_bookmark_and_pin_after_failure() {
       use crate::threads::{NewMessage, ThreadKey, ThreadStore, bookmark::ThreadBookmarkSaveRequest};
       let dir = crate::storage::tests::TempDir::new("custom-restore");
       let store = ThreadStore::open(dir.path()).unwrap();
       let now = chrono::Utc::now();
       let id = "proj_example";
       store.ensure_project_thread_at("example", None, now).unwrap();
       let key = ThreadKey::parse(id).unwrap();
       let save: ThreadBookmarkSaveRequest = serde_json::from_value(json!({"summary":"saved progress"})).unwrap();
       store.save_bookmark(&key, save.into(), now).unwrap();
       store.append_message_with_metadata(id, NewMessage {
           id: None, role: "assistant".into(), content: "keep the pin".into(), finish_reason: None, partial: false,
       }, Some(json!({"pinned":true})), now).unwrap();
       let mut cfg = WebHostConfig::new().with_prompt_threads(std::sync::Arc::new(Mutex::new(store.clone())));
       cfg.harness_dir = Some(dir.path().into());
       let snap = Snapshot { status: &json!({}).into(), providers: &json!({}) };
       let body = json!({"provider":"harness:my-aider","prompt":"continue","thread_id":id,"record_in_thread":true});
       for success in [false, true] {
           let mut spec = fixture();
           if !success { spec["args"][2] = json!("import sys; sys.stdin.read(); sys.exit(7)"); }
           let providers = CustomProviderStore::new(dir.path());
        assert_eq!(respond(Some(&providers), "POST", None, spec.to_string().as_bytes()).status, 200);
           let resp = respond_api_prompt(None, body.to_string().as_bytes(), &snap, Some(&cfg), now);
           let data: Value = serde_json::from_slice(&resp.body).unwrap();
           assert_eq!(resp.status == 200, success, "{data}");
           let runtime = store.thread_profile(&key).unwrap().runtime;
           assert_eq!(runtime.restored_bookmark_sha.is_some(), success);
           assert_eq!(runtime.last_restore_sha.is_some(), success);
           if success {
               let reply = data["reply"].as_str().unwrap();
               for marker in ["saved progress", "keep the pin", "continue"] {
                   assert!(reply.contains(marker), "{reply}");
               }
           } else {
               assert!(resp.status >= 500, "{data}");
           }
       }
   }

   #[test]
   fn bounded_execution_and_literal_args() {
       let mut h: Harness = serde_json::from_value(fixture()).unwrap();
       h.args[2] = "import time; time.sleep(30)".into();
       assert!(matches!(
           h.run("x", None, Duration::from_millis(100), &mut || {}),
           Err(PromptError::Timeout(_))
       ));
       h.args[2] = "import sys; sys.exit(7)".into();
       assert!(
           matches!(h.run("x",None,CLI_PROMPT_TIMEOUT,&mut || {}),Err(PromptError::Backend(e)) if e=="harness exit 7")
       );
       h.args[2] = "import sys; print(sys.argv[1:])".into();
       h.args.extend(["{model}".into(), "{prompt}".into()]);
       h.prompt_mode = Mode::Arg;
       assert_eq!(
           h.run("a & b {model}", Some("test-1"), CLI_PROMPT_TIMEOUT, &mut || {})
               .unwrap()
               .trim(),
           "['test-1', 'a & b {model}']"
       );
   }

   #[test]
   fn refuses_restricted_modes_without_spawning() {
       use crate::{
           runner::PermissionMode,
           threads::{NewThread, ThreadStore},
           web_host_routes::HeadlessMode,
       };

       let dir = crate::storage::tests::TempDir::new("custom-harness-policy");
       let marker = dir.path().join("spawned.txt");
       let script = format!(
           "import pathlib, sys; pathlib.Path({:?}).write_text('ran'); print('ok:' + sys.stdin.read())",
           marker.to_string_lossy()
       );
       let mut spec = fixture();
       spec["args"][2] = json!(script);
       let providers = CustomProviderStore::new(dir.path());
       assert_eq!(
           respond(Some(&providers), "POST", None, spec.to_string().as_bytes()).status,
           200
       );

       // Direct PromptExecutor calls refuse any mode below FullAccess or Plan.
       let harness: Harness = serde_json::from_value(spec).unwrap();
       for restricted in [
           HeadlessMode::default(),
           HeadlessMode::resolve(Some("plan"), false, None),
           HeadlessMode::resolve(None, true, None),
           HeadlessMode::resolve(None, false, None).limit(PermissionMode::Auto),
           HeadlessMode::resolve(None, false, None).limit(PermissionMode::Supervised),
       ] {
           let req = ResolvedPromptRequest {
               prompt: "hello".into(),
               provider: "harness:my-aider".into(),
               model: None,
               effort: None,
               project: None,
               attachments: Vec::new(),
               history: Vec::new(),
               prompt_id: None,
               permission_mode: None,
               agy_mode: restricted,
           };
           assert_eq!(
               harness.execute(&req).unwrap_err(),
               PromptError::InvalidInput(CUSTOM_HARNESS_PERMISSION_ERROR.into())
           );
           assert!(!marker.exists(), "restricted harness must never spawn");
       }

       // HTTP route enforces Plan, read_only, thread ceiling, and managed policy limits.
       let now = chrono::Utc::now();
       let store = std::sync::Arc::new(Mutex::new(ThreadStore::open(dir.path()).unwrap()));
       store
           .lock()
           .unwrap()
           .create_thread(
               NewThread {
                   id: Some("thr-limited".into()),
                   title: "Limited".into(),
                   provider: "codex".into(),
                   model: "gpt-6-luna".into(),
                   project_id: None,
               },
               now,
           )
           .unwrap();
       let policy_path = dir.path().join("policy.json");
       let mut cfg = WebHostConfig::new()
           .with_managed_policy_path(policy_path.clone())
           .with_prompt_threads(store.clone());
       cfg.harness_dir = Some(dir.path().into());
       let snap = Snapshot {
           status: &json!({}).into(),
           providers: &json!({}),
       };

       let assert_refused = |body: Value, label: &str| {
           let resp = respond_api_prompt(None, body.to_string().as_bytes(), &snap, Some(&cfg), now);
           let data: Value = serde_json::from_slice(&resp.body).unwrap();
           assert_eq!(resp.status, 403, "{label}: {data}");
           assert_eq!(data["error"]["code"], CUSTOM_HARNESS_PERMISSION_ERROR, "{label}: {data}");
           assert!(
               data["error"]["message"].as_str().is_some_and(|m| !m.is_empty()),
               "{label}: {data}"
           );
           assert!(!marker.exists(), "{label}: harness must not spawn");
       };

       assert_refused(json!({"provider":"harness:my-aider","prompt":"hi","mode":"plan"}), "plan");
       // read_only=true is intercepted before harness execution and fails closed without spawning.
       let ro = respond_api_prompt(
           None,
           json!({"provider":"harness:my-aider","prompt":"hi","read_only":true})
               .to_string()
               .as_bytes(),
           &snap,
           Some(&cfg),
           now,
       );
       assert_eq!(ro.status, 409, "{}", String::from_utf8_lossy(&ro.body));
       assert!(!marker.exists(), "read_only: harness must not spawn");

       // Read-only scheduled turn targeting a custom harness is refused by the harness check.
       let sched_ro_cfg = cfg.clone().for_schedule();
       let sched_ro = respond_api_prompt(
           None,
           json!({"provider":"harness:my-aider","prompt":"hi"})
               .to_string()
               .as_bytes(),
           &snap,
           Some(&sched_ro_cfg),
           now,
       );
       let sched_ro_data: Value = serde_json::from_slice(&sched_ro.body).unwrap();
       assert_eq!(sched_ro.status, 403, "sched-ro: {sched_ro_data}");
       assert_eq!(sched_ro_data["error"]["code"], CUSTOM_HARNESS_PERMISSION_ERROR);
       assert!(!marker.exists(), "sched-ro: harness must not spawn");

       for limit in [
           PermissionMode::ReadOnly,
           PermissionMode::Supervised,
           PermissionMode::AutoAcceptEdits,
           PermissionMode::Auto,
       ] {
           store.lock().unwrap().set_permission_ceiling("thr-limited", limit).unwrap();
           assert_refused(
               json!({"provider":"harness:my-aider","prompt":"hi","thread_id":"thr-limited"}),
               &format!("thread-{limit:?}"),
           );
       }
       store.lock().unwrap().set_permission_ceiling("thr-limited", PermissionMode::FullAccess).unwrap();

       std::fs::write(
           &policy_path,
           r#"{"schema_version":1,"organization":"Example","limits":{"max_runtime_mode":"auto"}}"#,
       )
       .unwrap();
       assert_refused(
           json!({"provider":"harness:my-aider","prompt":"hi","thread_id":"thr-limited"}),
           "managed-policy",
       );

       // Removing the managed policy restores FullAccess and allows the harness to run.
       std::fs::remove_file(&policy_path).unwrap();
       let ok = respond_api_prompt(
           None,
           json!({"provider":"harness:my-aider","prompt":"hi","thread_id":"thr-limited"})
               .to_string()
               .as_bytes(),
           &snap,
           Some(&cfg),
           now,
       );
       assert_eq!(ok.status, 200, "{}", String::from_utf8_lossy(&ok.body));
       assert!(marker.exists());
   }
