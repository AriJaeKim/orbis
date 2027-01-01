//! Only the static classification projection is reusable. Recompute task
//! context, grants, feedback and all dynamic restrictions on every selection.
use super::*;
use crate::backlog::Ledger;

// Bump when static rules or projection semantics change between releases.
const CLASSIFIER_SCHEMA_VERSION: u32 = 1;

#[derive(Clone, serde::Deserialize, serde::Serialize)]
struct Projection {
    is_high_risk: bool,
    requires_action_confirmation: bool,
    category: String,
    matched_rules: Vec<String>,
    allowed_providers: Vec<String>,
}

impl Projection {
    fn route(self, policy: &AutoPolicy) -> AutoRoutePolicy {
        AutoRoutePolicy {
            is_high_risk: self.is_high_risk,
            requires_action_confirmation: self.requires_action_confirmation,
            category: self.category,
            matched_rules: self.matched_rules,
            allowed_providers: self.allowed_providers,
            max_concurrent_local_requests: policy.resource_guards.max_concurrent_local_requests
                as usize,
            revision: policy.updated_at_ms,
            delegate_mode: policy.auto_delegate_mode,
            ..Default::default()
        }
    }
}

#[derive(Default)]
pub(in super::super) struct Classifications {
    db: Option<Ledger>,
    policy: Option<AutoPolicy>,
    namespace: [u8; 32],
    entries: BTreeMap<[u8; 32], Projection>,
}

impl Classifications {
    fn key(&mut self, item: (&str, &str, &str), policy: &AutoPolicy) -> [u8; 32] {
        if self.policy.as_ref() != Some(policy) {
            self.entries.clear();
            self.policy = Some(policy.clone());
            let mut namespace = blake3::Hasher::new();
            namespace.update(b"refill-route");
            namespace.update(&CLASSIFIER_SCHEMA_VERSION.to_le_bytes());
            namespace.update(env!("CARGO_PKG_VERSION").as_bytes());
            namespace.update(&[cfg!(feature = "onnx-decision") as u8]);
            // Configured model weights and margins can change across restarts.
            // Scope those decisions to the lifetime of this model instance.
            if serde_json::to_writer(&mut namespace, policy).is_err()
                || std::env::var_os("FW_DECISION_MODEL_DIR").is_some()
            {
                use std::hash::BuildHasher;
                namespace.update(&std::hash::RandomState::new().hash_one(()).to_le_bytes());
            }
            self.namespace = namespace.finalize().into();
        }
        let mut key = blake3::Hasher::new();
        key.update(&self.namespace);
        for part in [item.0, item.1, item.2] {
            key.update(&(part.len() as u64).to_le_bytes());
            key.update(part.as_bytes());
        }
        key.finalize().into()
    }

    pub(super) fn classify(
        &mut self,
        left: &mut usize,
        item: (&str, &str, &str),
        policy: &AutoPolicy,
        store: &AutoPolicyStore,
    ) -> Option<AutoRoutePolicy> {
        let key = self.key(item, policy);
        if let Some(hit) = self.entries.get(&key) {
            return Some(hit.clone().route(policy));
        }
        if self.db.is_none() {
            self.db = Ledger::open_refill_cache(store.state_dir()).ok();
        }
        if let Some(db) = &self.db
            && let Some(bytes) = db.refill_classification(&key)
            && let Ok(hit) = serde_json::from_slice::<Projection>(&bytes)
        {
            self.insert(key, hit.clone());
            return Some(hit.route(policy));
        }
        *left = left.checked_sub(1)?;
        let classified = policy.classify_for_auto(Some(store), item.2, &[]);
        Some(self.remember(item, policy, classified))
    }

    // A shared handle would retain WAL pages between ticks, masking a damaged
    // or replaced backlog file from readers that check dispatch eligibility.
    pub(in super::super) fn finish_tick(mut self) -> Self {
        self.db = None;
        self
    }

    #[cfg(test)]
    pub(super) fn clear_memory(&mut self) {
        self.db = None;
        self.entries.clear();
    }

    fn insert(&mut self, key: [u8; 32], result: Projection) {
        if self.entries.len() >= MAX_POOL_ROWS {
            self.entries.clear();
        }
        self.entries.insert(key, result);
    }

    pub(super) fn remember(
        &mut self,
        item: (&str, &str, &str),
        policy: &AutoPolicy,
        result: crate::auto_policy::AutoClassification,
    ) -> AutoRoutePolicy {
        let transient = matches!(
            result.fallback_reason,
            Some("prediction_unavailable" | "prediction_busy" | "prediction_timeout")
        );
        let route = AutoRoutePolicy::from_classification(policy, result, None);
        if !transient {
            let key = self.key(item, policy);
            let entry = Projection {
                is_high_risk: route.is_high_risk,
                requires_action_confirmation: route.requires_action_confirmation,
                category: route.category.clone(),
                matched_rules: route.matched_rules.clone(),
                allowed_providers: route.allowed_providers.clone(),
            };
            if let Ok(bytes) = serde_json::to_vec(&entry)
                && let Some(db) = &mut self.db
            {
                let _ = db.cache_refill_classification(&key, &bytes);
            }
            self.insert(key, entry);
        }
        route
    }
}
