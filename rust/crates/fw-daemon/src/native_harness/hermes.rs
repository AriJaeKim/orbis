//! Optional, text-only subordinate. Every request goes through Orbis admission,
//! including requests arriving directly at the native harness API.
use super::NativeHarnessError;
use crate::slot_refill_publisher::live::pacing_gate_with_toggles;
use fw_core::slot_refill::ProviderGateDecision;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub(crate) struct Policy {
    dir: PathBuf,
    skill: PathBuf,
    providers: Value,
}

impl Policy {
    pub(crate) fn new(dir: &Path, skill: &Path, providers: &Value) -> Self {
        Self {
            dir: dir.into(),
            skill: skill.into(),
            providers: providers.clone(),
        }
    }

    pub(super) fn admit(&self, model: &str) -> Result<(), NativeHarnessError> {
        let denied = NativeHarnessError::Denied { pacing: false };
        let Some(status) = crate::runtime::load_live_status(&self.dir) else {
            return Err(denied);
        };
        let Ok(toggles) = crate::toggles::ToggleStore::new(&self.dir).load() else {
            return Err(denied);
        };
        if pacing_gate_with_toggles(&status, &status, Some(&toggles), "hermes")
            != ProviderGateDecision::Allow
        {
            return Err(NativeHarnessError::Denied { pacing: true });
        }
        if !crate::web_host_routes::schedule_runner::admission::available(
            &status,
            &self.providers,
            "hermes",
            false,
        ) {
            return Err(denied);
        }
        // Evaluate the same delegation hook with a fixed worker identity. Neither
        // prompt text nor caller-supplied titles can grant a pacing exemption.
        let event = json!({
            "tool_name":"mcp__t3_code_direct__delegate_task",
            "tool_input":{"title":"Hermes","target":{"driverKind":"hermes","model":model}}
        });
        if fw_hooks::dispatch_gate_hook::decide(&event, &self.skill, None, None).is_some()
            || crate::estop::active(&self.dir)
        {
            return Err(denied);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::harness_api::{HarnessConfig, HarnessService};
    use crate::native_harness::tests::spawn_one_shot_server;
    use serde_json::json;
    use std::{fs, sync::Arc};

    fn config(name: &str, url: &str) -> std::io::Result<HarnessConfig> {
        HarnessConfig::from_config(&json!({"native_harness":{"enabled":true,
            "targets":{(name):{"kind":"openai_compatible_local","base_url":url}}}}))
    }

    fn request(name: &str) -> Vec<u8> {
        serde_json::to_vec(&json!({"target":name,"model":"model","prompt":"hello"})).unwrap()
    }

    fn success_body() -> &'static str {
        r#"{"model":"model","choices":[{"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}]}"#
    }

    fn success() -> Vec<u8> {
        let body = success_body();
        format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).into_bytes()
    }

    #[test]
    fn hermes_disabled_parity() {
        assert!(!HarnessConfig::default().targets.contains_key("hermes"));
        let (url, server) = spawn_one_shot_server(success());
        let service = Arc::new(HarnessService::from_config(config("local", &url).unwrap()));
        assert_eq!(service.handle(&request("hermes")).status, 400);
        assert_eq!(service.handle(&request("local")).status, 200);
        assert!(
            server
                .join()
                .unwrap()
                .starts_with(b"POST /v1/chat/completions ")
        );
    }

    #[test]
    fn generic_loopback_can_use_default_hermes_port() {
        use crate::native_harness::{
            ChatTransport, ChatTransportRequest, ChatTransportResponse, NativeHarnessError,
            NativeHarnessRunner,
        };
        struct Local;
        impl ChatTransport for Local {
            fn post_chat_completions(
                &self,
                _: &ChatTransportRequest,
            ) -> Result<ChatTransportResponse, NativeHarnessError> {
                Ok(ChatTransportResponse {
                    status: 200,
                    body: success_body().as_bytes().to_vec(),
                })
            }
        }
        let alias = Arc::new(HarnessService::new(
            config("alias", "http://localhost:8642/v1").unwrap(),
            NativeHarnessRunner::with_transport(Local),
        ));
        assert_eq!(alias.handle(&request("alias")).status, 200);

        let mut cfg = config("alias", "http://localhost:8642/v1").unwrap();
        let worker = config("hermes", "http://127.0.0.1:8642/v1").unwrap();
        cfg.targets.extend(worker.targets);
        let managed = Arc::new(HarnessService::new(cfg, NativeHarnessRunner::with_transport(Local)));
        assert_eq!(managed.handle(&request("alias")).status, 400);
    }

    #[test]
    fn rejects_remote_or_unmanaged_hermes() {
        for url in [
            "http://192.0.2.1:8642/v1",
            "http://localhost.example/v1",
            "http://token@127.0.0.1/v1",
            "https://example.org/v1",
        ] {
            assert!(config("hermes", url).is_err());
        }
        let cfg = HarnessConfig::from_config(&json!({"native_harness":{"enabled":true,
            "targets":{"hermes":{"kind":"openai_compatible_local"}}}}))
        .unwrap();
        assert_eq!(cfg.targets["hermes"].base_url, "http://127.0.0.1:8642/v1");
        assert_eq!(
            Arc::new(HarnessService::from_config(cfg))
                .handle(&request("hermes"))
                .status,
            403
        );
    }

    #[test]
    fn live_gates_prevent_handoff_and_redirects_are_not_followed() {
        let root = crate::storage::tests::temp_root("hermes");
        let dir = root.join("daemon");
        fs::create_dir_all(&dir).unwrap();
        let make = |url: &str| {
            Arc::new(
                HarnessService::from_config(config("hermes", url).unwrap()).with_hermes_policy(
                    &dir,
                    &root,
                    &json!({}),
                ),
            )
        };
        let (url, server) = spawn_one_shot_server(success());
        let service = make(&url);
        let assert_denied = |status| {
            let response = service.handle(&request("hermes"));
            assert_eq!(response.status, status);
            let body: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
            assert_eq!(body["error"], json!({"code":"hermes_admission_denied"}));
        };
        let pace = |mode| {
            fs::write(
                dir.join("status.json"),
                json!({"provider_pacing_modes":{"hermes":mode}}).to_string(),
            )
            .unwrap()
        };
        assert_denied(403);
        pace("hold");
        assert_denied(429);
        pace("normal");
        fs::write(root.join("config.json"),r#"{"dispatch_gate":{"enabled":true,"enforce":true,"pools":{"worker":{"agents":["Hermes"],"meters":["openai/weekly"]}}}}"#).unwrap();
        assert_denied(403);
        fs::write(root.join("config.json"), "{}").unwrap();
        crate::estop::engage(&dir, None, chrono::Utc::now()).unwrap();
        assert_denied(403);
        crate::estop::clear(&dir).unwrap();
        assert_eq!(service.handle(&request("hermes")).status, 200);
        server.join().unwrap();
        let (url,server) = spawn_one_shot_server(b"HTTP/1.1 307 Temporary Redirect\r\nLocation: http://192.0.2.1/\r\nContent-Length: 0\r\n\r\n".to_vec());
        let response = make(&url).handle(&request("hermes"));
        assert_eq!(response.status, 502);
        assert!(String::from_utf8_lossy(&response.body).contains("upstream_http_error"));
        server.join().unwrap();
        let _ = fs::remove_dir_all(root);
    }
}
