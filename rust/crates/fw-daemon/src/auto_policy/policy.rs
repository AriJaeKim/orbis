impl AutoPolicy {
    /// Validate policy invariants fail-closed.
    pub fn validate(&self) -> Result<(), AutoPolicyError> {
        if self.schema_version != AUTO_POLICY_SCHEMA_VERSION {
            return Err(AutoPolicyError::InvalidInput("invalid_schema_version"));
        }
        if self.high_risk_rules.len() > MAX_HIGH_RISK_RULES {
            return Err(AutoPolicyError::InvalidInput("too_many_high_risk_rules"));
        }
        let mut rule_ids = BTreeSet::new();
        for rule in &self.high_risk_rules {
            rule.validate()?;
            if !rule_ids.insert(rule.id.as_str()) {
                return Err(AutoPolicyError::InvalidInput("duplicate_rule_id"));
            }
        }
        if self.categories.is_empty() || self.categories.len() > MAX_CATEGORIES {
            return Err(AutoPolicyError::InvalidInput("invalid_categories"));
        }
        let mut cat_ids = BTreeSet::new();
        for cat in &self.categories {
            cat.validate()?;
            if !cat_ids.insert(cat.id.as_str()) {
                return Err(AutoPolicyError::InvalidInput("duplicate_category_id"));
            }
        }
        self.resource_guards.validate()?;
        if self.peer_roles.len() > MAX_PEER_ROLES {
            return Err(AutoPolicyError::InvalidInput("too_many_peer_roles"));
        }
        for peer_id in self.peer_roles.keys() {
            if !validate_peer_id(peer_id) {
                return Err(AutoPolicyError::InvalidInput("invalid_peer_id"));
            }
        }
        Ok(())
    }

    /// Deterministically classify `prompt` and `touched_paths` against enabled
    /// high-risk rules and suggest a routing category.
    #[must_use]
    pub fn classify_prompt(
        &self,
        prompt: &str,
        touched_paths: &[String],
    ) -> ClassifyPromptResponse {
        self.classify_risk_text(prompt, prompt, touched_paths)
    }

    fn classify_risk_text(
        &self,
        prompt: &str,
        risk_text: &str,
        touched_paths: &[String],
    ) -> ClassifyPromptResponse {
        let prompt_lower = prompt.to_ascii_lowercase();
        let expanded = (risk_text != prompt).then(|| risk_text.to_ascii_lowercase());
        let risk_lower = expanded.as_deref().unwrap_or(&prompt_lower);
        let paths_lower: Vec<String> = touched_paths
            .iter()
            .map(|p| p.to_ascii_lowercase())
            .collect();

        let mut matched_rules = Vec::new();
        let mut requires_action_confirmation = false;
        for rule in &self.high_risk_rules {
            if rule.matches((risk_text, risk_lower), touched_paths, &paths_lower) {
                matched_rules.push(rule.id.clone());
                if rule.action == RiskAction::EscalateAndConfirm {
                    requires_action_confirmation = true;
                }
            }
        }

        let risk_level = if matched_rules.is_empty() {
            RiskLevel::Normal
        } else {
            RiskLevel::High
        };

        let suggested_category = self.suggest_category(risk_level, &prompt_lower, &paths_lower);

        ClassifyPromptResponse {
            domain: PromptDomain::detect(&prompt_lower, &paths_lower),
            risk_level,
            matched_rules,
            requires_action_confirmation,
            suggested_category,
        }
    }

    fn suggest_category(
        &self,
        risk_level: RiskLevel,
        prompt_lower: &str,
        paths_lower: &[String],
    ) -> String {
        let candidate = if risk_level == RiskLevel::High {
            CATEGORY_HIGH_RISK_SENSITIVE
        } else if contains_any_word(
            prompt_lower,
            &[
                "test",
                "tests",
                "testing",
                "verify",
                "pytest",
                "jest",
                "vitest",
                "cargo test",
                "unit test",
                "coverage",
            ],
        ) || paths_lower.iter().any(|p| is_test_path(p))
        {
            CATEGORY_TESTING_VERIFICATION
        } else if contains_any_word(
            prompt_lower,
            &["review", "audit", "clippy", "lint", "inspect", "qa"],
        ) {
            CATEGORY_REVIEW_QA
        } else if !paths_lower.is_empty()
            || contains_any_word(
                prompt_lower,
                &[
                    "refactor",
                    "implement",
                    "fix",
                    "bug",
                    "compile",
                    "function",
                    "struct",
                    "endpoint",
                    "module",
                    "rust",
                    "typescript",
                    "python",
                ],
            )
        {
            CATEGORY_CODING_REFACTORING
        } else if contains_any_word(
            prompt_lower,
            &[
                "research",
                "analyze",
                "compare",
                "investigate",
                "benchmark",
                "explain",
                "architecture",
            ],
        ) {
            CATEGORY_RESEARCH_ANALYSIS
        } else if contains_any_word(
            prompt_lower,
            &[
                "write",
                "draft",
                "summarize",
                "readme",
                "blog",
                "memo",
                "doc",
            ],
        ) {
            CATEGORY_WRITING_COMMS
        } else {
            CATEGORY_GENERAL_CHAT
        };

        if self.categories.iter().any(|c| c.id == candidate) {
            return candidate.to_owned();
        }
        if self
            .categories
            .iter()
            .any(|c| c.id == CATEGORY_GENERAL_CHAT)
        {
            return CATEGORY_GENERAL_CHAT.to_owned();
        }
        self.categories
            .first()
            .map_or_else(|| candidate.to_owned(), |c| c.id.clone())
    }
}

/// Request body for `PUT /v1/auto/policy`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutoPolicyUpdate {
    #[serde(default)]
    pub schema_version: Option<u8>,
    pub high_risk_rules: Vec<HighRiskRule>,
    pub categories: Vec<TaskCategory>,
    pub resource_guards: ResourceGuards,
    pub eval_on_add_provider: bool,
    pub auto_adjust_capabilities: bool,
    #[serde(default)]
    pub auto_delegate_mode: AutoDelegateMode,
    #[serde(default)]
    pub peer_roles: BTreeMap<String, PeerRole>,
    #[serde(default)]
    pub auto_route_to_backlog: bool,
    #[serde(default)]
    pub updated_at_ms: Option<i64>,
}

/// Request body for `POST /v1/auto/classify`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClassifyPromptRequest {
    pub prompt: String,
    #[serde(default)]
    pub touched_paths: Vec<String>,
}

impl ClassifyPromptRequest {
    fn validate(&self) -> Result<(), AutoPolicyError> {
        if self.prompt.len() > MAX_CLASSIFY_PROMPT_LEN {
            return Err(AutoPolicyError::InvalidInput("prompt_too_large"));
        }
        if self.touched_paths.len() > MAX_CLASSIFY_TOUCHED_PATHS {
            return Err(AutoPolicyError::InvalidInput("too_many_touched_paths"));
        }
        for path in &self.touched_paths {
            if path.len() > MAX_TOUCHED_PATH_LEN || path.bytes().any(|b| b.is_ascii_control()) {
                return Err(AutoPolicyError::InvalidInput("invalid_touched_path"));
            }
        }
        Ok(())
    }
}

/// Prompt classification with deterministic risk and an advisory category.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClassifyPromptResponse {
    #[serde(default)]
    pub domain: PromptDomain,
    pub risk_level: RiskLevel,
    pub matched_rules: Vec<String>,
    pub requires_action_confirmation: bool,
    pub suggested_category: String,
}

/// Fail-closed errors from [`AutoPolicyStore`] validation or persistence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoPolicyError {
    StoreUnavailable,
    InvalidInput(&'static str),
}

impl fmt::Display for AutoPolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StoreUnavailable => write!(f, "auto policy store unavailable"),
            Self::InvalidInput(code) => write!(f, "invalid auto policy input: {code}"),
        }
    }
}

impl std::error::Error for AutoPolicyError {}

/// A caller that can retry a notification needs the fingerprint of the exact
/// packet denied by policy, including recorded history and project context.
pub(crate) enum DelegateReview<'a> {
    NotificationPending(&'a str),
    Requested,
}

pub(crate) type RecordReview<'a> = &'a dyn Fn(DelegateReview<'_>) -> std::io::Result<()>;

pub(crate) struct DelegatePolicyInput<'a> {
    pub task: &'a crate::dispatch_eval::DispatchEvalRequest,
    pub risk_text: &'a str,
    pub review: Option<RecordReview<'a>>,
}

/// Atomic, fail-closed store for `<state_dir>/auto-policy.json`.
#[derive(Debug, Clone)]
pub struct AutoPolicyStore {
    pub(crate) approvals: crate::approval_inbox::ApprovalInboxStore,
    state_dir: PathBuf,
    security: FrozenSecurityFlags,
    breaker: Arc<Mutex<ConsecutiveDenialBreaker>>,
    #[cfg(feature = "onnx-decision")]
    pub(crate) model: Arc<std::sync::OnceLock<crate::decision_model::OnnxGliClassClassifier>>,
    #[cfg(feature = "onnx-decision")]
    pub(crate) inference_busy: Arc<std::sync::atomic::AtomicBool>,
}

impl AutoPolicyStore {
    /// Construct a store rooted at `state_dir`.
    #[must_use]
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        let state_dir = state_dir.into();
        let security = FrozenSecurityFlags::capture(Self::load_from_disk(&state_dir));
        Self {
            approvals: crate::approval_inbox::ApprovalInboxStore::new(&state_dir),
            state_dir,
            security,
            breaker: Arc::default(),
            #[cfg(feature = "onnx-decision")]
            model: Arc::default(),
            #[cfg(feature = "onnx-decision")]
            inference_busy: Arc::default(),
        }
    }

    pub const fn frozen_security_flags(&self) -> &FrozenSecurityFlags {
        &self.security
    }

    /// Release all breaker slots for a cleared, archived or deleted session.
    pub(crate) fn release_session_denials(&self, session: &str) {
        self.breaker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .reset_session(session);
    }

    /// Classify and record one automatic delegation policy decision for a verified session.
    pub(crate) fn authorize_auto_delegate(
        &self,
        session: &str,
        prompt: &str,
        input: Option<DelegatePolicyInput<'_>>,
        verify_active_session: impl Fn() -> Result<(), (u16, &'static str)>,
    ) -> Result<(AutoRoutePolicy, AutoPolicy, ClassifyPromptResponse), (u16, &'static str)> {
        let policy = self.load().map_err(|_| (503, "auto_policy_unavailable"))?;
        if policy.auto_delegate_mode == AutoDelegateMode::Off {
            return Err((409, "auto_delegate_disabled"));
        }
        let (paths, risk_text) = input.as_ref()
            .map_or((&[][..], prompt), |context| (context.task.paths(), context.risk_text));
        let launch_confirmation = self.security.requires_confirmation(risk_text, paths)?;
        {
            let breaker = self
                .breaker
                .lock()
                .map_err(|_| (503, "auto_policy_unavailable"))?;
            // Reject inactive sessions or tripped breakers before running advisory inference.
            verify_active_session()?;
            breaker.check(session, AUTO_DELEGATE_ACTOR)?;
        }
        // Advisory inference runs outside the breaker mutex so a slow prediction
        // cannot block other sessions or session resets.
        let classified = policy.classify_for_dispatch(Some(self), prompt, risk_text, paths);
        let response = classified.response.clone();
        let mut routing = AutoRoutePolicy::from_classification(&policy, classified, None);
        routing.requires_action_confirmation |= launch_confirmation;
        if let Some(context) = &input {
            routing.apply_delegate_constraints(context.task.has_ml_context(), context.task);
        }
        let mut breaker = self
            .breaker
            .lock()
            .map_err(|_| (503, "auto_policy_unavailable"))?;
        // Re-verify under the breaker lock so archive/delete cleanup cannot race
        // with a decision that would put a removed session back into the table.
        verify_active_session()?;
        breaker.check(session, AUTO_DELEGATE_ACTOR)?;
        if self.security.forbid_unsafe_auto_approve() && routing.needs_delegate_approval() {
            use crate::approval_inbox::{ApprovalError, ApprovalInboxStore};
            let digest = ApprovalInboxStore::review_digest(prompt);
            let review = input.and_then(|context| context.review);
            // Persist the original decision before either counting the denial or
            // notifying. A failed final hold then retries only this digest.
            let unavailable = |_| (503, "account_watch_dispatch_unavailable");
            if let Some(record) = review {
                record(DelegateReview::NotificationPending(&digest)).map_err(unavailable)?;
            }
            breaker.record_denial(session, AUTO_DELEGATE_ACTOR);
            drop(breaker);
            let result = self.approvals
                .request_delegate_review_digest(session, &digest, Utc::now().timestamp_millis());
            result.map_err(|err| match err {
                ApprovalError::QueueFull => (429, "approval_inbox_full"),
                _ => (503, "approval_inbox_unavailable"),
            })?;
            if let Some(record) = review {
                record(DelegateReview::Requested).map_err(unavailable)?;
            }
            return Err((409, "auto_delegate_requires_confirmation"));
        }
        breaker.record_allow(session, AUTO_DELEGATE_ACTOR);
        Ok((routing, policy, response))
    }

    /// Return the configured state directory.
    #[must_use]
    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// Return the resolved `<state_dir>/auto-policy.json` path.
    #[must_use]
    pub fn policy_path(&self) -> PathBuf {
        self.state_dir.join(AUTO_POLICY_FILE_NAME)
    }

    fn load_from_disk(state_dir: &Path) -> Result<AutoPolicy, AutoPolicyError> {
        verify_dir_no_reparse(state_dir).map_err(|_| AutoPolicyError::StoreUnavailable)?;
        let path = state_dir.join(AUTO_POLICY_FILE_NAME);
        if !regular_exists_no_follow(&path).map_err(|_| AutoPolicyError::StoreUnavailable)? {
            return Ok(AutoPolicy::default());
        }
        let bytes = read(&path, MAX_AUTO_POLICY_FILE_BYTES)
            .map_err(|_| AutoPolicyError::StoreUnavailable)?;
        let limits = Limits {
            max_bytes: MAX_AUTO_POLICY_FILE_BYTES,
            ..Limits::default()
        };
        let value = fw_core::json::parse_config(&bytes, limits)
            .map_err(|_| AutoPolicyError::StoreUnavailable)?;
        let policy: AutoPolicy =
            serde_json::from_value(value).map_err(|_| AutoPolicyError::StoreUnavailable)?;
        policy
            .validate()
            .map_err(|_| AutoPolicyError::StoreUnavailable)?;
        Ok(policy)
    }

    /// Load persisted Auto Mode policy, or default policy when absent.
    /// Fails closed on corrupt JSON, invalid schema, or symlink/reparse redirection.
    pub fn load(&self) -> Result<AutoPolicy, AutoPolicyError> {
        let _guard = POLICY_FILE_MUTATIONS
            .lock_file(&self.policy_path())
            .map_err(|_| AutoPolicyError::StoreUnavailable)?;
        Self::load_from_disk(&self.state_dir)
    }

    /// Read `auto_adjust_capabilities` for `state_dir`, failing closed (`false`) if unreadable.
    pub(crate) fn auto_adjust_capabilities_for_dir(state_dir: &Path) -> bool {
        let Ok(_guard) = POLICY_FILE_MUTATIONS.lock_file(&state_dir.join(AUTO_POLICY_FILE_NAME))
        else {
            return false;
        };
        Self::load_from_disk(state_dir)
            .map(|policy| policy.auto_adjust_capabilities)
            .unwrap_or(false)
    }

    /// Validate and atomically persist an updated Auto Mode policy.
    /// Fails closed without overwriting if the existing store is corrupt or redirected.
    pub fn replace(
        &self,
        update: AutoPolicyUpdate,
        now_ms: i64,
    ) -> Result<AutoPolicy, AutoPolicyError> {
        if let Some(version) = update.schema_version
            && version != AUTO_POLICY_SCHEMA_VERSION
        {
            return Err(AutoPolicyError::InvalidInput("invalid_schema_version"));
        }
        let next = AutoPolicy {
            schema_version: AUTO_POLICY_SCHEMA_VERSION,
            high_risk_rules: update.high_risk_rules,
            categories: update.categories,
            resource_guards: update.resource_guards,
            eval_on_add_provider: update.eval_on_add_provider,
            auto_adjust_capabilities: update.auto_adjust_capabilities,
            auto_delegate_mode: update.auto_delegate_mode,
            peer_roles: update.peer_roles,
            auto_route_to_backlog: update.auto_route_to_backlog,
            updated_at_ms: now_ms,
        };
        next.validate()?;

        let _guard = POLICY_FILE_MUTATIONS
            .lock_file(&self.policy_path())
            .map_err(|_| AutoPolicyError::StoreUnavailable)?;
        // Verify existing store is healthy before writing (never overwrite corrupt state).
        let _ = Self::load_from_disk(&self.state_dir)?;
        ensure_dir_no_reparse(&self.state_dir).map_err(|_| AutoPolicyError::StoreUnavailable)?;
        let path = self.policy_path();
        let _ = regular_exists_no_follow(&path).map_err(|_| AutoPolicyError::StoreUnavailable)?;
        let bytes =
            serde_json::to_vec_pretty(&next).map_err(|_| AutoPolicyError::StoreUnavailable)?;
        if bytes.len() > MAX_AUTO_POLICY_FILE_BYTES {
            return Err(AutoPolicyError::InvalidInput("policy_too_large"));
        }
        atomic(&path, &bytes, None).map_err(|_| AutoPolicyError::StoreUnavailable)?;
        Ok(next)
    }

    /// Classify a prompt and optional touched paths using the persisted (or default) policy.
    pub fn classify(
        &self,
        req: &ClassifyPromptRequest,
    ) -> Result<ClassifyPromptResponse, AutoPolicyError> {
        self.classify_with_backend(req).map(|c| c.response)
    }

    fn classify_with_backend(
        &self,
        req: &ClassifyPromptRequest,
    ) -> Result<AutoClassification, AutoPolicyError> {
        req.validate()?;
        let policy = self.load()?;
        Ok(policy.classify_for_auto(Some(self), &req.prompt, &req.touched_paths))
    }
}
