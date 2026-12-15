use super::{
    DESKTOP_TOKEN_BUDGET, DYNAMIC_RAG_POLICY_FILE_NAME, DYNAMIC_RAG_POLICY_SCHEMA_VERSION,
    MAX_RAG_INJECT_BYTES, MAX_RAG_POLICY_BODY_BYTES, MAX_RAG_POLICY_FILE_BYTES,
    RAG_STAGE_TIMEOUT_MS, RagPolicyConfig, RagPolicyError, RagPolicyUpdate,
    THIN_WEARABLE_TOKEN_BUDGET,
};
use crate::{
    http::{Head, Response, SCHEMA_VERSION, error, error_with_allow, json_response},
    personal_rag,
    storage::{
        atomic, ensure_dir_no_reparse, read, regular_exists_no_follow, verify_dir_no_reparse,
    },
};
use chrono::{DateTime, Utc};
use fw_core::json::{Limits, parse_strict};
use serde_json::json;
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

pub(super) const HTTP_OK: u16 = 200;
pub(super) const HTTP_BAD_REQUEST: u16 = 400;
const HTTP_METHOD_NOT_ALLOWED: u16 = 405;
const HTTP_PAYLOAD_TOO_LARGE: u16 = 413;
const HTTP_SERVICE_UNAVAILABLE: u16 = 503;

/// Atomic, fail-closed persistent store for `<state_dir>/rag-policy.json`.
#[derive(Debug, Clone)]
pub struct RagPolicyStore {
    state_dir: PathBuf,
    lock: Arc<Mutex<()>>,
}

impl RagPolicyStore {
    /// Construct a store rooted at `state_dir`.
    #[must_use]
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        Self {
            state_dir: state_dir.into(),
            lock: Arc::new(Mutex::new(())),
        }
    }

    /// Return the configured state directory.
    #[must_use]
    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// Return the resolved `<state_dir>/rag-policy.json` path.
    #[must_use]
    pub fn policy_path(&self) -> PathBuf {
        self.state_dir.join(DYNAMIC_RAG_POLICY_FILE_NAME)
    }

    fn load_unlocked(&self) -> Result<RagPolicyConfig, RagPolicyError> {
        verify_dir_no_reparse(&self.state_dir).map_err(|_| RagPolicyError::StoreUnavailable)?;
        let path = self.policy_path();
        if !regular_exists_no_follow(&path).map_err(|_| RagPolicyError::StoreUnavailable)? {
            return Ok(RagPolicyConfig::default());
        }
        let bytes =
            read(&path, MAX_RAG_POLICY_FILE_BYTES).map_err(|_| RagPolicyError::StoreUnavailable)?;
        RagPolicyConfig::from_json_bytes(&bytes).map_err(|_| RagPolicyError::StoreUnavailable)
    }

    /// Load persisted Dynamic RAG policy, or defaults when absent.
    /// Fails closed on corrupt JSON, schema errors, or symlink/reparse redirection.
    pub fn load(&self) -> Result<RagPolicyConfig, RagPolicyError> {
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.load_unlocked()
    }

    /// Validate and atomically persist an updated Dynamic RAG policy.
    /// Never overwrites a corrupt or redirected existing store.
    pub fn replace(
        &self,
        update: RagPolicyUpdate,
        now_ms: i64,
    ) -> Result<RagPolicyConfig, RagPolicyError> {
        if let Some(ver) = update.schema_version
            && ver != DYNAMIC_RAG_POLICY_SCHEMA_VERSION
        {
            return Err(RagPolicyError::InvalidInput("invalid_schema_version"));
        }
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let previous = self.load_unlocked()?;
        let mut next = RagPolicyConfig {
            schema_version: DYNAMIC_RAG_POLICY_SCHEMA_VERSION,
            rag_auto_inject: update.rag_auto_inject.unwrap_or(previous.rag_auto_inject),
            device_tier: update.device_tier,
            max_inject_bytes: update.max_inject_bytes,
            stage_timeout_ms: update.stage_timeout_ms,
            federated_peer_available: update.federated_peer_available,
            mode_defaults: update.mode_defaults,
            project_overrides: update.project_overrides,
            custom_sources: update.custom_sources,
            pc_indexing_enabled: previous.pc_indexing_enabled,
            pc_roots: previous.pc_roots,
            withdrawn_roots: previous.withdrawn_roots,
            excluded_paths: update.excluded_paths.unwrap_or(previous.excluded_paths),
            updated_at_ms: update.updated_at_ms.unwrap_or(now_ms),
        };
        if let Some(roots) = update.pc_roots {
            Self::set_roots(&mut next, roots);
        }
        if let Some(enabled) = update.pc_indexing_enabled {
            next.pc_indexing_enabled = enabled;
        }
        self.save_unlocked(next)
    }

    pub(crate) fn replace_sources(
        &self,
        pc_roots: Vec<String>,
        excluded_paths: Vec<String>,
        now_ms: i64,
    ) -> Result<RagPolicyConfig, RagPolicyError> {
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut next = self.load_unlocked()?;
        personal_rag::validate_source_update(&pc_roots, &excluded_paths)?;
        Self::set_roots(&mut next, pc_roots);
        next.excluded_paths = excluded_paths;
        next.updated_at_ms = now_ms;
        self.save_unlocked(next)
    }

    // A registered repo is independent of personal search until explicitly withdrawn.
    // Persist the difference in the same atomic file so multiple edits and restarts
    // before the next tick cannot lose a removal. Re-adding a root cancels it.
    fn set_roots(policy: &mut RagPolicyConfig, roots: Vec<String>) {
        let key = |s: &String| personal_rag::path_key(Path::new(s));
        let mut seen: std::collections::BTreeSet<_> = roots.iter().map(key).collect();
        let old = std::mem::replace(&mut policy.pc_roots, roots);
        // Built-in defaults are suggestions until a policy has been saved.
        // First-time setup must not deselect every unrelated repo under Documents.
        if policy.pc_indexing_enabled || old != personal_rag::default_roots() {
            policy.withdrawn_roots.extend(old);
        }
        // Never evict an older withdrawal to make space: that would silently
        // re-enable a child of a retained root. Validation rejects overflow.
        policy.withdrawn_roots.retain(|root| seen.insert(key(root)));
    }

    fn save_unlocked(&self, next: RagPolicyConfig) -> Result<RagPolicyConfig, RagPolicyError> {
        next.validate()?;
        ensure_dir_no_reparse(&self.state_dir).map_err(|_| RagPolicyError::StoreUnavailable)?;
        let path = self.policy_path();
        let _ = regular_exists_no_follow(&path).map_err(|_| RagPolicyError::StoreUnavailable)?;
        let mut stored = json!(next);
        if !next.withdrawn_roots.is_empty() {
            stored["withdrawn_roots"] = json!(next.withdrawn_roots);
        }
        let bytes =
            serde_json::to_vec_pretty(&stored).map_err(|_| RagPolicyError::StoreUnavailable)?;
        if bytes.len() > MAX_RAG_POLICY_FILE_BYTES {
            return Err(RagPolicyError::InvalidInput("policy_too_large"));
        }
        atomic(&path, &bytes, None).map_err(|_| RagPolicyError::StoreUnavailable)?;
        Ok(next)
    }
}

/// Handle `GET` / `HEAD` / `PUT /v1/rag/policy` (and `/api/rag/policy`).
pub(crate) fn respond_rag_policy(
    head: &Head<'_>,
    store: Option<&RagPolicyStore>,
    now: DateTime<Utc>,
) -> Response {
    let Some(store) = store else {
        return error(HTTP_SERVICE_UNAVAILABLE, "rag_policy_unavailable");
    };
    if head.query.is_some_and(|q| !q.is_empty()) {
        return error(HTTP_BAD_REQUEST, "unknown_query_parameter");
    }
    match head.method {
        "GET" | "HEAD" => match store.load() {
            Ok(policy) => json_response(
                HTTP_OK,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "ok": true,
                    "policy": policy,
                    "limits": {
                        "max_inject_bytes": MAX_RAG_INJECT_BYTES,
                        "stage_timeout_ms": RAG_STAGE_TIMEOUT_MS,
                        "desktop_token_budget": DESKTOP_TOKEN_BUDGET,
                        "thin_wearable_token_budget": THIN_WEARABLE_TOKEN_BUDGET,
                    },
                }),
            ),
            Err(_) => error(HTTP_SERVICE_UNAVAILABLE, "rag_policy_unavailable"),
        },
        "PUT" => {
            if head.body.is_empty() {
                return error(HTTP_BAD_REQUEST, "empty_body");
            }
            if head.body.len() > MAX_RAG_POLICY_BODY_BYTES {
                return error(HTTP_PAYLOAD_TOO_LARGE, "payload_too_large");
            }
            let limits = Limits {
                max_bytes: MAX_RAG_POLICY_BODY_BYTES,
                ..Limits::default()
            };
            let value = match parse_strict(head.body, limits) {
                Ok(v) => v,
                Err(_) => return error(HTTP_BAD_REQUEST, "invalid_json"),
            };
            let update: RagPolicyUpdate = match serde_json::from_value(value) {
                Ok(v) => v,
                Err(_) => return error(HTTP_BAD_REQUEST, "invalid_request"),
            };
            match store.replace(update, now.timestamp_millis()) {
                Ok(policy) => json_response(
                    HTTP_OK,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "ok": true,
                        "policy": policy,
                    }),
                ),
                Err(RagPolicyError::InvalidInput(code)) => error(HTTP_BAD_REQUEST, code),
                Err(RagPolicyError::StoreUnavailable) => {
                    error(HTTP_SERVICE_UNAVAILABLE, "rag_policy_unavailable")
                }
            }
        }
        _ => error_with_allow(
            HTTP_METHOD_NOT_ALLOWED,
            "method_not_allowed",
            Some("GET, HEAD, PUT"),
        ),
    }
}
