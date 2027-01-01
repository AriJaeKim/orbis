impl ProviderEvalStore {
    /// Construct a store rooted at `state_dir` using [`UnavailableProbeRunner`].
    #[must_use]
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        Self::with_runner(state_dir, Arc::new(UnavailableProbeRunner))
    }

    /// Construct a store rooted at `state_dir` with an injectable [`ProbeRunner`].
    #[must_use]
    pub fn with_runner(state_dir: impl Into<PathBuf>, runner: Arc<dyn ProbeRunner>) -> Self {
        let state_dir = state_dir.into();
        Self {
            drift: crate::model_drift::ModelDriftStore::new(state_dir.clone()),
            state_dir,
            lock: Arc::new(Mutex::new(())),
            runner,
        }
    }

    /// The co-located model drift store fed by passive provider outcomes.
    #[must_use]
    pub fn drift(&self) -> &crate::model_drift::ModelDriftStore {
        &self.drift
    }

    /// Return the configured state directory.
    #[must_use]
    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// Return the resolved `<state_dir>/provider-capabilities.json` path.
    #[must_use]
    pub fn capabilities_path(&self) -> PathBuf {
        self.state_dir.join(PROVIDER_CAPABILITIES_FILE_NAME)
    }

    fn load_unlocked(&self) -> Result<ProviderCapabilitiesFile, ProviderEvalError> {
        verify_dir_no_reparse(&self.state_dir).map_err(|_| ProviderEvalError::StoreUnavailable)?;
        let path = self.capabilities_path();
        if !regular_exists_no_follow(&path).map_err(|_| ProviderEvalError::StoreUnavailable)? {
            return Ok(ProviderCapabilitiesFile::default());
        }
        let bytes = read(&path, MAX_CAPABILITIES_FILE_BYTES)
            .map_err(|_| ProviderEvalError::StoreUnavailable)?;
        let limits = Limits {
            max_bytes: MAX_CAPABILITIES_FILE_BYTES,
            ..Limits::default()
        };
        let value =
            parse_strict(&bytes, limits).map_err(|_| ProviderEvalError::StoreUnavailable)?;
        let mut file: ProviderCapabilitiesFile =
            serde_json::from_value(value).map_err(|_| ProviderEvalError::StoreUnavailable)?;
        file.migrate(bytes);
        file.validate()
            .map_err(|_| ProviderEvalError::StoreUnavailable)?;
        Ok(file)
    }

    fn save_unlocked(&self, file: &ProviderCapabilitiesFile) -> Result<(), ProviderEvalError> {
        ensure_dir_no_reparse(&self.state_dir).map_err(|_| ProviderEvalError::StoreUnavailable)?;
        let path = self.capabilities_path();
        let _ = regular_exists_no_follow(&path).map_err(|_| ProviderEvalError::StoreUnavailable)?;
        let bytes =
            serde_json::to_vec_pretty(file).map_err(|_| ProviderEvalError::StoreUnavailable)?;
        if bytes.len() > MAX_CAPABILITIES_FILE_BYTES {
            return Err(ProviderEvalError::InvalidInput("store_capacity_exceeded"));
        }
        migration::back_up_v1(&self.state_dir, file)?;
        atomic(&path, &bytes, None).map_err(|_| ProviderEvalError::StoreUnavailable)
    }

    /// Load all persisted capability profiles, or empty defaults when absent.
    pub fn load_profiles(&self) -> Result<ProviderCapabilitiesFile, ProviderEvalError> {
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.load_unlocked()
    }

    /// List capability profiles, optionally filtered by `provider` and/or `model`.
    pub fn list_profiles(
        &self,
        provider: Option<&str>,
        model: Option<&str>,
    ) -> Result<Vec<ProviderCapabilityProfile>, ProviderEvalError> {
        if let Some(p) = provider {
            validate_provider_id(p)?;
        }
        if let Some(m) = model {
            validate_model_id(m)?;
        }
        let file = self.load_profiles()?;
        Ok(file
            .profiles
            .into_values()
            .filter(|entry| provider.is_none_or(|p| entry.provider == p))
            .filter(|entry| model.is_none_or(|m| entry.model == m))
            .collect())
    }

    fn persist_profile(
        &self,
        file: &mut ProviderCapabilitiesFile,
        key: String,
        profile: &ProviderCapabilityProfile,
        now_ms: i64,
    ) -> Result<(), ProviderEvalError> {
        profile.validate()?;
        file.profiles.insert(key, profile.clone());
        file.schema_version = PROVIDER_CAPABILITIES_SCHEMA_VERSION;
        file.updated_at_ms = now_ms;
        file.validate()?;
        self.save_unlocked(file)
    }

    /// Run the 3-probe smoke evaluation (or record a skipped baseline when `req.skip` is true
    /// and no profile exists yet) and atomically persist the resulting [`ProviderCapabilityProfile`].
    pub fn run_smoke_eval(
        &self,
        req: &SmokeEvalRequest,
        now_ms: i64,
    ) -> Result<ProviderCapabilityProfile, ProviderEvalError> {
        validate_provider_id(&req.provider)?;
        validate_model_id(&req.model)?;

        let key = profile_key(&req.provider, &req.model);

        if crate::estop::active(self.state_dir()) {
            return Err(ProviderEvalError::EstopActive);
        }

        if req.skip {
            let _guard = self
                .lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut file = self.load_unlocked()?;
            if let Some(existing) = file.profiles.get(&key) {
                return Ok(existing.clone());
            }
            if file.profiles.len() >= MAX_PROFILES {
                return Err(ProviderEvalError::InvalidInput("too_many_profiles"));
            }
            let baseline = ProviderCapabilityProfile {
                provider: req.provider.clone(),
                model: req.model.clone(),
                latency_ms: None,
                json_tool_score: SKIP_DEFAULT_SCORE,
                coding_score: SKIP_DEFAULT_SCORE,
                reasoning_score: SKIP_DEFAULT_SCORE,
                overall_score: compute_overall_score(
                    SKIP_DEFAULT_SCORE,
                    SKIP_DEFAULT_SCORE,
                    SKIP_DEFAULT_SCORE,
                ),
                benchmark_source: BenchmarkSource::Manual,
                evaluated_at_ms: now_ms,
                pass_count: 0,
                revise_count: 0,
                fail_count: 0,
            };
            self.persist_profile(&mut file, key, &baseline, now_ms)?;
            return Ok(baseline);
        }

        let mut next =
            evaluate_with_runner(self.runner.as_ref(), &req.provider, &req.model, now_ms)?;

        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut file = self.load_unlocked()?;
        if !file.profiles.contains_key(&key) && file.profiles.len() >= MAX_PROFILES {
            return Err(ProviderEvalError::InvalidInput("too_many_profiles"));
        }

        if let Some(existing) = file.profiles.get(&key) {
            next.pass_count = existing.pass_count;
            next.revise_count = existing.revise_count;
            next.fail_count = existing.fail_count;
        }
        self.persist_profile(&mut file, key, &next, now_ms)?;
        Ok(next)
    }

    /// Record a real task outcome (`pass` | `revise` | `fail`) and apply bounded EMA
    /// auto-adjustment to the provider/model capability profile.
    pub fn record_outcome(
        &self,
        req: &RecordOutcomeRequest,
        now_ms: i64,
    ) -> Result<ProviderCapabilityProfile, ProviderEvalError> {
        validate_provider_id(&req.provider)?;
        validate_model_id(&req.model)?;
        if let Some(ref cat) = req.category {
            validate_category(cat)?;
        }
        if req.latency_ms.is_some_and(|lat| lat > MAX_LATENCY_MS) {
            return Err(ProviderEvalError::InvalidInput("invalid_latency_ms"));
        }

        let key = profile_key(&req.provider, &req.model);

        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut file = self.load_unlocked()?;
        if !file.profiles.contains_key(&key) && file.profiles.len() >= MAX_PROFILES {
            return Err(ProviderEvalError::InvalidInput("too_many_profiles"));
        }

        let mut profile =
            file.profiles
                .get(&key)
                .cloned()
                .unwrap_or_else(|| ProviderCapabilityProfile {
                    provider: req.provider.clone(),
                    model: req.model.clone(),
                    latency_ms: None,
                    json_tool_score: BASELINE_OUTCOME_SCORE,
                    coding_score: BASELINE_OUTCOME_SCORE,
                    reasoning_score: BASELINE_OUTCOME_SCORE,
                    overall_score: BASELINE_OUTCOME_SCORE,
                    benchmark_source: BenchmarkSource::OutcomeAdjusted,
                    evaluated_at_ms: now_ms,
                    pass_count: 0,
                    revise_count: 0,
                    fail_count: 0,
                });

        let target = req.outcome.target_score();
        match classify_category_dimension(req.category.as_deref()) {
            OutcomeDimension::JsonTool => {
                profile.json_tool_score = ema_adjust(profile.json_tool_score, target);
            }
            OutcomeDimension::Coding => {
                profile.coding_score = ema_adjust(profile.coding_score, target);
            }
            OutcomeDimension::Reasoning => {
                profile.reasoning_score = ema_adjust(profile.reasoning_score, target);
            }
            OutcomeDimension::All => {
                profile.json_tool_score = ema_adjust(profile.json_tool_score, target);
                profile.coding_score = ema_adjust(profile.coding_score, target);
                profile.reasoning_score = ema_adjust(profile.reasoning_score, target);
            }
        }
        profile.overall_score = compute_overall_score(
            profile.json_tool_score,
            profile.coding_score,
            profile.reasoning_score,
        );
        match req.outcome {
            TaskOutcome::Pass => profile.pass_count = profile.pass_count.saturating_add(1),
            TaskOutcome::Revise => profile.revise_count = profile.revise_count.saturating_add(1),
            TaskOutcome::Fail => profile.fail_count = profile.fail_count.saturating_add(1),
        }
        if let Some(lat) = req.latency_ms {
            profile.latency_ms = Some(profile.latency_ms.map_or(lat, |current| {
                let blended =
                    (current as f64) * (1.0 - OUTCOME_ALPHA) + (lat as f64) * OUTCOME_ALPHA;
                blended.round().max(0.0) as u64
            }));
        }
        profile.benchmark_source = BenchmarkSource::OutcomeAdjusted;
        profile.evaluated_at_ms = now_ms;

        self.persist_profile(&mut file, key, &profile, now_ms)?;
        Ok(profile)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutcomeDimension {
    JsonTool,
    Coding,
    Reasoning,
    All,
}

fn classify_category_dimension(category: Option<&str>) -> OutcomeDimension {
    let Some(raw) = category else {
        return OutcomeDimension::All;
    };
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return OutcomeDimension::All;
    }
    if lower.contains("json") || lower.contains("tool") || lower.contains("schema") {
        OutcomeDimension::JsonTool
    } else if lower.contains("cod") || lower.contains("refactor") || lower.contains("test") {
        OutcomeDimension::Coding
    } else if lower.contains("reason") || lower.contains("research") || lower.contains("review") {
        OutcomeDimension::Reasoning
    } else {
        OutcomeDimension::All
    }
}

fn ema_adjust(current: f64, target: f64) -> f64 {
    let next = current * (1.0 - OUTCOME_ALPHA) + target * OUTCOME_ALPHA;
    next.clamp(SCORE_MIN, SCORE_MAX)
}

fn compute_overall_score(json_tool_score: f64, coding_score: f64, reasoning_score: f64) -> f64 {
    (WEIGHT_JSON_TOOL * json_tool_score
        + WEIGHT_CODING * coding_score
        + WEIGHT_REASONING * reasoning_score)
        .clamp(SCORE_MIN, SCORE_MAX)
}

fn is_valid_score(score: f64) -> bool {
    score.is_finite() && (SCORE_MIN..=SCORE_MAX).contains(&score)
}

fn profile_key(provider: &str, model: &str) -> String {
    format!("{provider}{PROFILE_KEY_SEPARATOR}{model}")
}

fn evaluate_with_runner(
    runner: &dyn ProbeRunner,
    provider: &str,
    model: &str,
    now_ms: i64,
) -> Result<ProviderCapabilityProfile, ProviderEvalError> {
    let ping = runner.run_probe(&ProbeRequest {
        provider: provider.to_owned(),
        model: model.to_owned(),
        kind: ProbeKind::LatencyLiveness,
        timeout: DEFAULT_PROBE_TIMEOUT,
        max_response_bytes: MAX_PROBE_RESPONSE_BYTES,
    });
    if !ping.reachable {
        return Err(ProviderEvalError::ProbeUnavailable);
    }

    let json_probe = runner.run_probe(&ProbeRequest {
        provider: provider.to_owned(),
        model: model.to_owned(),
        kind: ProbeKind::JsonToolSchema,
        timeout: DEFAULT_PROBE_TIMEOUT,
        max_response_bytes: MAX_PROBE_RESPONSE_BYTES,
    });
    let coding_probe = runner.run_probe(&ProbeRequest {
        provider: provider.to_owned(),
        model: model.to_owned(),
        kind: ProbeKind::CodingReasoning,
        timeout: DEFAULT_PROBE_TIMEOUT,
        max_response_bytes: MAX_PROBE_RESPONSE_BYTES,
    });

    let json_tool_score = score_json_probe(&json_probe);
    let (coding_score, reasoning_score) = score_coding_reasoning_probe(&coding_probe);
    let kept = latency_factor(coding_probe.latency_ms);
    let (coding_score, reasoning_score) = (coding_score * kept, reasoning_score * kept);
    let overall_score = compute_overall_score(json_tool_score, coding_score, reasoning_score);
    // `None` orders below every measurement, so only measured probes count.
    let latency_ms = ping
        .latency_ms
        .max(json_probe.latency_ms)
        .max(coding_probe.latency_ms);

    Ok(ProviderCapabilityProfile {
        provider: provider.to_owned(),
        model: model.to_owned(),
        latency_ms,
        json_tool_score,
        coding_score,
        reasoning_score,
        overall_score,
        benchmark_source: BenchmarkSource::SmokeEval,
        evaluated_at_ms: now_ms,
        pass_count: 0,
        revise_count: 0,
        fail_count: 0,
    })
}

fn score_json_probe(outcome: &ProbeOutcome) -> f64 {
    if !outcome.reachable {
        return JSON_PROBE_FAIL_SCORE;
    }
    let Some(ref text) = outcome.response_text else {
        return JSON_PROBE_FAIL_SCORE;
    };
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_PROBE_RESPONSE_BYTES {
        return JSON_PROBE_FAIL_SCORE;
    }
    let limits = Limits {
        max_bytes: MAX_PROBE_RESPONSE_BYTES,
        ..Limits::default()
    };
    let Ok(Value::Object(map)) = parse_strict(trimmed.as_bytes(), limits) else {
        return JSON_PROBE_FAIL_SCORE;
    };
    let has_tool_schema = (map.contains_key("tool") && map.contains_key("args"))
        || (map.contains_key("name") && map.contains_key("arguments"))
        || map.get("ok").and_then(Value::as_bool) == Some(true);
    if has_tool_schema {
        JSON_PROBE_PASS_SCORE
    } else {
        JSON_PROBE_PARTIAL_SCORE
    }
}

fn score_coding_reasoning_probe(outcome: &ProbeOutcome) -> (f64, f64) {
    if !outcome.reachable {
        return (CODING_PROBE_FAIL_SCORE, REASONING_PROBE_FAIL_SCORE);
    }
    let Some(ref text) = outcome.response_text else {
        return (CODING_PROBE_FAIL_SCORE, REASONING_PROBE_FAIL_SCORE);
    };
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_PROBE_RESPONSE_BYTES {
        return (CODING_PROBE_FAIL_SCORE, REASONING_PROBE_FAIL_SCORE);
    }
    let lower = trimmed.to_ascii_lowercase();
    let has_coding_marker = lower.contains("fn ")
        || lower.contains("def ")
        || lower.contains("function ")
        || lower.contains("return ")
        || lower.contains("=>");
    let has_reasoning_marker = lower.contains("because")
        || lower.contains("therefore")
        || lower.contains("answer")
        || lower.contains("step")
        || trimmed.split_whitespace().count() >= 3;

    let coding = if has_coding_marker {
        CODING_PROBE_PASS_SCORE
    } else {
        CODING_PROBE_PARTIAL_SCORE
    };
    let reasoning = if has_reasoning_marker {
        REASONING_PROBE_PASS_SCORE
    } else {
        REASONING_PROBE_PARTIAL_SCORE
    };
    (coding, reasoning)
}
