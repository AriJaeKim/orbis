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
           status: &json!({}),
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
       let snap = Snapshot { status: &json!({}), providers: &json!({}) };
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
