//! Read-only standalone cutover diagnostics. Only explicit observations count as evidence.
use serde_json::{Value, json};
use std::path::Path;

pub(crate) struct Probes {
    provider_auth: Option<bool>,
    native_schedules: Option<bool>,
    remote_mesh: Option<bool>,
}

impl Probes {
    pub(crate) fn read(status: &Value, skill_dir: Option<&Path>) -> Self {
        let provider_auth = skill_dir.and_then(|dir| {
            let registry =
                fw_core::providers::inspect(fw_core::providers::Source::SkillDir(dir), |name| {
                    std::env::var_os(name).is_some_and(|value| !value.is_empty())
                });
            if registry.source != Some("present") {
                return None;
            }
            if !registry.ok {
                return Some(false);
            }
            let mut enabled = registry.providers.values().filter(|p| p.enabled).peekable();
            if enabled.peek().is_none() {
                return Some(false);
            }
            let mut ready = Some(true);
            for provider in enabled {
                match provider.auth_mode.as_str() {
                    "local" => {}
                    "api_key" if provider.api_key_present => {}
                    "api_key" => return Some(false),
                    // The registry has no live subscription-session probe.
                    _ => ready = None,
                }
            }
            ready
        });
        let observations = &status["cutover_probes"];
        Self {
            provider_auth,
            native_schedules: observations["schedules_native_active"].as_bool(),
            remote_mesh: observations["remote_mesh_healthy"].as_bool(),
        }
    }

    fn observations(&self) -> [(&'static str, Option<bool>); 4] {
        // Successfully routing this authenticated request exercises the local API.
        [
            ("daemon_local_api", Some(true)),
            ("provider_auth_ready", self.provider_auth),
            ("schedules_native_active", self.native_schedules),
            ("remote_mesh_healthy", self.remote_mesh),
        ]
    }

    pub(crate) fn readiness(&self) -> Value {
        let items: serde_json::Map<_, _> = self
            .observations()
            .into_iter()
            .map(|(id, probe)| {
                (
                    id.to_owned(),
                    json!(match probe {
                        Some(true) => "ready",
                        Some(false) => "action_needed",
                        None => "unknown",
                    }),
                )
            })
            .collect();
        json!({"schema_version": 1, "items": items})
    }

    pub(crate) fn console_check(&self) -> Value {
        let steps: Vec<_> = self.observations().into_iter().map(|(id, probe)| {
            json!({"id": id, "status": match probe { Some(true) => "pass", Some(false) => "fail", None => "warn" }})
        }).collect();
        json!({"schema_version": 1, "steps": steps})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_ready_and_partial_observations() {
        let mut probes = Probes {
            provider_auth: Some(true),
            native_schedules: Some(true),
            remote_mesh: Some(true),
        };
        assert_eq!(
            probes.readiness()["items"],
            json!({"daemon_local_api":"ready","provider_auth_ready":"ready","schedules_native_active":"ready","remote_mesh_healthy":"ready"})
        );
        probes.native_schedules = Some(false);
        probes.remote_mesh = None;
        assert_eq!(
            probes.readiness()["items"]["schedules_native_active"],
            "action_needed"
        );
        assert_eq!(
            probes.readiness()["items"]["remote_mesh_healthy"],
            "unknown"
        );
        let result = probes.console_check();
        assert_eq!(result, probes.console_check());
        assert_eq!(
            result["steps"],
            json!([{"id":"daemon_local_api","status":"pass"},{"id":"provider_auth_ready","status":"pass"},{"id":"schedules_native_active","status":"fail"},{"id":"remote_mesh_healthy","status":"warn"}])
        );
    }

    #[test]
    fn cutover_routes_require_auth_and_read_only_typed_evidence() {
        use crate::http::{BearerToken, Snapshot, route_with_auth};
        let status =
            json!({"cutover_probes":{"schedules_native_active":false,"remote_mesh_healthy":"yes"}});
        let snap = Snapshot {
            status: &status.into(),
            providers: &Value::Null,
        };
        let secret = "0123456789abcdef0123456789abcdef";
        let token = BearerToken::new(secret).unwrap();
        let request = |method, path, headers| {
            let raw = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\n{headers}\r\n");
            route_with_auth(raw.as_bytes(), &snap, Some(&token))
        };
        let auth = format!("Authorization: Bearer {secret}\r\n");
        let get = "/v1/cutover/readiness";
        let post = "/v1/cutover/safe-console-check";
        assert_eq!(request("GET", get, "").status, 401);
        assert_eq!(request("POST", post, "").status, 401);
        assert_eq!(request("GET", post, &auth).status, 405);
        let response = request("GET", get, &auth);
        assert_eq!(response.status, 200);
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(
            body["items"],
            json!({"daemon_local_api":"ready","provider_auth_ready":"unknown","schedules_native_active":"action_needed","remote_mesh_healthy":"unknown"})
        );
        let first = request("POST", post, &auth);
        assert_eq!(first.status, 200);
        assert_eq!(first.body, request("POST", post, &auth).body);
    }
}
