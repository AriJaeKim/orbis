//! `GET /v1/hooks/health` and `POST /v1/hooks/repair`: the shared hook doctor
//! (`fw_hooks::doctor`) over the host client hook files and T3 provider homes.
//! Repair is local-session only (peers get 403 in preflight), dry-run by default,
//! backs every changed file up and rewrites only dead or ephemeral targets.
#![forbid(unsafe_code)]

use super::*;
use fw_hooks::{doctor, doctor_repair, registry};
use std::ffi::OsString;
use crate::storage::{PROVIDER_CONFIG_LOCK, lock_provider_files};

use fw_contract::hook_health::HookRepairRequest as RepairRequest;

/// Where hook files live. `var` resolves `CLAUDE_CONFIG_DIR` / `CODEX_HOME`.
pub(crate) struct HookHosts<'a> {
    pub(crate) home: Option<PathBuf>,
    pub(crate) var: &'a dyn Fn(&str) -> Option<OsString>,
    pub(crate) t3_roots: Vec<PathBuf>,
}

impl HookHosts<'static> {
    /// The daemon user's own home, environment and T3 provider homes.
    pub(crate) fn from_env() -> Self {
        let home = crate::live_routes::default_home_dir();
        let t3_roots = home.as_deref().map(doctor::default_t3_providers_root).into_iter().collect();
        Self { home, var: &env_var, t3_roots }
    }
}

fn env_var(name: &str) -> Option<OsString> {
    std::env::var_os(name)
}

pub(crate) fn respond_hooks_health(
    method: &str,
    query: Option<&str>,
    body: &[u8],
    skill_dir: Option<&Path>,
    hosts: &HookHosts<'_>,
) -> Response {
    if query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let Some(skill) = skill_dir else {
        return error(503, "hooks_health_unavailable");
    };
    let files = doctor::discover_files(hosts.home.as_deref(), hosts.var, &hosts.t3_roots);
    if method != "POST" {
        let report = doctor::inspect(&files, skill, hosts.home.as_deref());
        return json_response(200, &json!(report));
    }
    // An empty body is a dry run; only an explicit `{"apply":true}` writes.
    let req = if body.is_empty() {
        RepairRequest { apply: false }
    } else {
        match super::hooks_config::parse_edit(body) {
            Ok(req) => req,
            Err(response) => return response,
        }
    };
    if registry::ephemeral_worktree_root(skill).is_some() {
        return error(409, "skill_dir_in_worktree");
    }
    let _guard = PROVIDER_CONFIG_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _file_lock = if req.apply {
        let Some(home) = hosts.home.as_deref() else {
            return error(503, "home_unavailable");
        };
        match lock_provider_files(home) {
            Ok(lock) => Some(lock),
            Err(_) => return error(409, "provider_storage_unavailable"),
        }
    } else {
        None
    };
    let stamp = Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
    match doctor_repair::repair_hooks(&files, skill, hosts.home.as_deref(), req.apply, &stamp) {
        Ok(report) => json_response(200, &json!(report)),
        Err(_) => error(500, "hooks_repair_failed"),
    }
}

#[cfg(test)]
#[path = "hooks_health_tests.rs"]
mod tests;
